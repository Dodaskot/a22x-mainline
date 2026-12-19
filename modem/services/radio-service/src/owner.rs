// SPDX-License-Identifier: GPL-2.0-or-later
//! Owner callbacks for D18. The dispatcher supplies one event turn and
//! retains the journal, timers and sole transport. No callback may re-enter.
use crate::{
    events::{Mode, Pending, Probe},
    Action, Authority, Binding, DataChange, Effects, Error, Observation, RadioEvents, Result,
    Scope, Service, Slot,
};

/// An optional event reader. Absence, a stopped reader and a polling
/// fallback are different states. The owner mirrors timer_armed with one
/// periodic source, including while probing for the first v1 notification.
#[derive(Default)]
pub struct Callbacks {
    reader: Option<RadioEvents>,
    histories: Histories,
}

/// Scan-local signals from the USSD, call and broadcast history readers.
/// A later successful history must not erase a preceding fault.
#[derive(Default)]
pub struct Histories {
    fault: bool,
    arm: bool,
}

impl Histories {
    pub fn radio_fault(&mut self) {
        self.fault = true;
    }

    pub fn radio_deadline(&mut self) {
        self.arm = true;
    }
}

pub enum Notification<'a> {
    Poll(Probe<'a>),
    Ready {
        readable: bool,
        fault: bool,
        token: &'a [u8],
    },
    Tick(Pending),
}

impl Callbacks {
    pub fn new(use_v1: bool) -> Self {
        Self {
            reader: Some(RadioEvents::new(use_v1)),
            ..Self::default()
        }
    }

    pub fn mode(&self) -> Option<Mode> {
        self.reader.as_ref().map(RadioEvents::mode)
    }

    pub fn timer_armed(&self) -> bool {
        self.reader.as_ref().is_some_and(RadioEvents::timer_armed)
    }

    pub fn radio_deadline(&mut self) {
        if let Some(reader) = self.reader.as_mut() {
            reader.arm();
        }
    }

    pub fn radio_fault(&mut self) {
        if self.reader.is_some() {
            self.histories.radio_fault();
        }
    }

    pub fn faulted(&self) -> bool {
        self.histories.fault
    }

    pub fn stop(&mut self) {
        if let Some(reader) = self.reader.as_mut() {
            reader.stop();
        }
    }

    /// The caller acknowledges readiness before reading any histories.
    /// On a failed scan the shared policy detaches a watch even if another
    /// history succeeded. Only the next actual scan resets the fault.
    #[must_use]
    pub fn scan(
        &mut self,
        input: Notification<'_>,
        poll: impl FnOnce(&mut Histories) -> Pending,
    ) -> bool {
        let Some(reader) = self.reader.as_mut() else {
            return false;
        };
        let tick = matches!(input, Notification::Tick(_));
        let Some(scan) = (match input {
            Notification::Poll(probe) => reader.check(probe),
            Notification::Ready {
                readable,
                fault,
                token,
            } => reader.ready(readable, fault, token),
            Notification::Tick(pending) => reader.tick(pending),
        }) else {
            return false;
        };
        self.histories = Histories::default();
        let pending = poll(&mut self.histories);
        scan.finish(pending, self.histories.fault);
        // A tick with no work left disarms the existing timer. An arm
        // nested in a regular poll/readiness callback creates one instead.
        if self.histories.arm && !tick {
            reader.arm();
        }
        !self.histories.fault
    }
}

/// A verified local request or WwanEnabled notification. The event identity
/// includes the MM/NM owner and signal generation, not merely its value.
/// current() must also verify the journal, line and owner for this turn.
/// Follow-up callbacks notify the sole owner, never a second transport.
/// The radio callback requests a fresh Flight evaluation with IMS evidence.
pub trait Tile {
    type Event: Eq;
    fn current(&self, owner: Binding, serial: u64) -> Option<Self::Event>;
    fn enabled(event: &Self::Event) -> bool;
    fn forget_recovery(&mut self);
    fn cancel_prepare(&mut self);
    fn disconnect(&mut self);
    fn radio(&mut self);
    fn poll(&mut self);
}

impl Service {
    /// Apply one authenticated primary tile event in D18 order. No callback
    /// runs on a no-op, and an ambiguous marker never schedules a side effect.
    /// Flags consumed here cannot be replayed by the caller of this method.
    pub fn enable<T: Tile>(
        &mut self,
        auth: Authority,
        owner: Binding,
        serial: u64,
        obs: Observation,
        event: &T::Event,
        tile: &mut T,
    ) -> Result<Effects> {
        self.admit(auth)?;
        self.current(owner)?;
        if owner.slot != Slot::One
            || serial == 0
            || tile.current(owner, serial).as_ref() != Some(event)
        {
            return Err(Error::Stale);
        }
        let mut effects = self.set_data_checked(
            auth,
            Scope::Line(owner),
            serial,
            obs,
            T::enabled(event),
            || {
                if tile.current(owner, serial).as_ref() != Some(event) {
                    return Err(Error::Stale);
                }
                tile.forget_recovery();
                if tile.current(owner, serial).as_ref() != Some(event) {
                    return Err(Error::Stale);
                }
                Ok(())
            },
        )?;
        if let Action::DataChanged { change, .. } = effects.action {
            effects.forget_data_recovery = false;
            if change == DataChange::Disable {
                tile.cancel_prepare();
                tile.disconnect();
                effects.cancel_data_prepare = false;
                effects.disconnect_data = false;
            }
            tile.radio();
            tile.poll();
            effects.rescan = false;
        }
        Ok(effects)
    }
}
