// SPDX-License-Identifier: MIT
//! Optional automatic SIM2 display. No observation authorizes a command,
//! changes the selected data lane or supplies a registration to the modem.
use super::Sidecar;
use crate::{
    Binding, CardKey, Context, Error, LineState, Publisher, Quality, ReadOnlySlot2, Reading, Slot,
    Slot2Domains, Snapshot, Status,
};
use a22x_signal_core::{self as core, Evidence};

#[path = "automatic.rs"]
mod automatic;
pub use automatic::*;

/// The settings owner supplies the exact current secondary binding and
/// a distinct nonzero serial for each bus connection it owns.
pub struct ReceiverTurn<'a> {
    pub context: Context,
    pub active: Option<Binding>,
    pub owner_bus: Option<u64>,
    pub contact: Option<u64>,
    pub candidate: Option<CardKey>,
    pub fence: Option<(u64, u64)>,
    pub ready: Option<CardKey>,
    pub last: Option<Snapshot>,
    pub closed: bool,
    pub query_pending: bool,
    pub dormant: bool,
    pub signal_on: bool,
    pub started_boot_ns: u64,
    pub domains: &'a Slot2Domains,
}

/// A fresh independent read, bracketed by the caller's current MM owner.
/// The public state is checked again after the read.
pub struct SignalRecord<'a> {
    pub raw: &'a [u8],
    pub after: Snapshot,
    pub current: Snapshot,
    pub context: Context,
}

/// The independent passive incoming-call observer owns its own lifetime.
#[derive(Clone, Copy, Default)]
pub struct IncomingObservation {
    pub listening: bool,
    pub published: bool,
    pub tracking: bool,
}

pub trait ReceiverPort: Publisher {
    /// Only a verified absence returns Ok(None). An identity, framing
    /// or read failure must return Err and close the display for this turn.
    fn signal(
        &mut self,
        owner: Binding,
        sample: Snapshot,
    ) -> Result<Option<SignalRecord<'_>>, Error>;
    /// Return only an independently bracketed and generation-confirmed
    /// data_lane report. A raw driver counter alone cannot prove ownership.
    fn lane(&mut self, owner: Binding, sample: Snapshot) -> Option<SignalRecord<'_>>;
    fn incoming(&self) -> IncomingObservation;
    fn poll_incoming(&mut self) -> Result<(), Error>;
    fn close_incoming(&mut self);
}

impl ReadOnlySlot2 {
    pub fn signal_admitted(&self, turn: &ReceiverTurn<'_>, event: Snapshot) -> bool {
        let (Some(shown), Some(since)) = (self.previous(), self.floor()) else {
            return false;
        };
        if event.status() != Status::Ready || self.selected().is_none_or(|o| o.sample() != event) {
            return false;
        }
        for (domain, prior) in [(event.cs(), shown.cs), (event.ps(), shown.ps)] {
            let Some(d) = domain else { continue };
            if d.event > since {
                if prior != Some(Reading::from(d)) {
                    return false;
                }
            } else if prior.is_some()
                || !turn
                    .domains
                    .confirms_signal(event, turn.context, turn.started_boot_ns)
            {
                return false;
            }
        }
        true
    }

    fn signal_read(
        &self,
        turn: &ReceiverTurn<'_>,
        event: Snapshot,
        port: &mut impl ReceiverPort,
    ) -> Quality {
        let ctx = turn.context;
        let check = |r: &SignalRecord<'_>| {
            let t = r.context;
            t.binding == ctx.binding
                && t.radio_on
                && r.after == event
                && r.current == event
                && t.clocks.boottime_ns >= ctx.clocks.boottime_ns
                && t.clocks.monotonic_ns >= ctx.clocks.monotonic_ns
                && (crate::drift_mark(t.clocks) - crate::drift_mark(ctx.clocks)).abs()
                    < i128::from(crate::MAX_CLOCK_DRIFT_NS)
        };
        let state = match [event.cs(), event.ps()]
            .into_iter()
            .flatten()
            .find(|d| d.registered())
        {
            Some(d) if d.code == 2 => LineState::Home,
            Some(_) => LineState::Roaming,
            None => LineState::Searching,
        };
        let evidence = |after| Evidence {
            slot: Slot::Two,
            state,
            confirmed: event.key(),
            before: event,
            after,
        };
        if self.signal_admitted(turn, event) {
            let Ok(read) = port.signal(ctx.binding, event) else {
                return Quality::UNKNOWN;
            };
            if let Some(record) = read {
                if !check(&record) {
                    return Quality::UNKNOWN;
                }
                let post = ReceiverTurn {
                    context: record.context,
                    ..*turn
                };
                if !self.signal_admitted(&post, event) {
                    return Quality::UNKNOWN;
                }
                let Some(level) = core::checked_secondary(
                    &evidence(record.after),
                    record.raw,
                    record.context.clocks.boottime_ns,
                ) else {
                    return Quality::UNKNOWN;
                };
                if level.recent {
                    return level;
                }
            }
        }
        let Some(record) = port.lane(ctx.binding, event) else {
            return Quality::UNKNOWN;
        };
        if !check(&record) {
            return Quality::UNKNOWN;
        }
        core::from_lane(
            &evidence(record.after),
            record.raw,
            ctx.clocks.boottime_ns / 1_000_000,
            record.context.clocks.boottime_ns / 1_000_000,
        )
    }
}

impl Sidecar {
    /// Automatic display withdrawal clears the optional signal and domain
    /// supplement before retiring the registered objects.
    pub fn withdraw_receivers(
        &mut self,
        signal_on: bool,
        domains: &mut Slot2Domains,
        port: &mut impl ReceiverPort,
    ) -> Result<(), Error> {
        self.stop_receivers(signal_on, port);
        domains.clear();
        self.interrupt(port)
    }

    /// Stop the display before retiring the optional incoming observer.
    pub fn stop_receivers(&mut self, signal_on: bool, port: &mut impl ReceiverPort) {
        if signal_on {
            self.output.signal_set(Quality::UNKNOWN, port);
        }
        let mt = port.incoming();
        if mt.listening || mt.published {
            port.close_incoming();
        }
    }

    pub fn receivers(&mut self, turn: &ReceiverTurn<'_>, port: &mut impl ReceiverPort) {
        let mt = port.incoming();
        if !turn.signal_on && !mt.listening {
            return;
        }
        let ctx = turn.context;
        let bus = self.state.bus();
        let event = self.state.selected().map(|o| o.sample()).filter(|e| {
            let key = e.key();
            ctx.binding.slot == Slot::Two
                && ctx.binding.generation != 0
                && turn.active == Some(ctx.binding)
                && turn.owner_bus == Some(bus)
                && bus != 0
                && ctx.radio_on
                && !turn.closed
                && turn.candidate == Some(key)
                && turn.fence == Some((key.run_ns, key.epoch))
        });
        let Some(event) = event else {
            self.stop_receivers(turn.signal_on, port);
            return;
        };
        if !self.output.published()
            || self.output.bus() != bus
            || turn.contact != Some(bus)
            || turn.ready != Some(event.key())
            || turn.last != Some(event)
            || turn.query_pending
            || turn.dormant
        {
            if turn.signal_on {
                self.output.signal_set(Quality::UNKNOWN, port);
            }
            if mt.tracking {
                port.close_incoming();
            }
            return;
        }
        if turn.signal_on {
            let quality = self.state.signal_read(turn, event, port);
            self.output.signal_set(quality, port);
        }
        if mt.listening && port.poll_incoming().is_err() {
            port.close_incoming();
        }
    }
}
