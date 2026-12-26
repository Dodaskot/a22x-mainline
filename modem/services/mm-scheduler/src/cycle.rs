//! One checked pass of the existing owner. The supplied snapshot is a
//! coherent observation, never evidence to perform an external action.
//! The caller retains the data ledger and rechecks every effect separately.
use crate::{Binding, Clock, Error, Facts, Scheduler, Slot, Step, SLEEP_NS};
use a22x_network_core::{primary_state, Mode};
pub use a22x_network_core::{Primary, Status};
use a22x_radio_core::access;
use a22x_signal_core as signal;
use a22x_telephony::subscription::LineState;

/// Validated fields of a single SIM1 sample. An invalid or unreadable state
/// is represented by None in Frame. Operator lookup belongs to the owner.
#[derive(Clone, Copy, Default)]
pub struct Sample<'a> {
    pub status: Status,
    /// Domain of the latest registration report, if individually observed.
    pub domain: Option<u8>,
    pub act: u8,
    pub scg: u8,
    pub rsrp: Option<i32>,
    pub nr_rsrp: Option<i32>,
    pub operator: Option<(&'a str, &'a str)>,
    pub unlock: u32,
    pub data_off: bool,
    pub link_missing: bool,
    pub managed: bool,
    pub missing: bool,
    pub ready: bool,
    pub alias: bool,
    pub addresses: bool,
    pub addresses_changed: bool,
    pub secondary_ims: bool,
    pub authority_current: bool,
}

/// Both bindings were observed before collecting the frame. Never repair a
/// stale frame by filling in a later generation from the manager.
pub struct Frame<'a> {
    pub epoch: u32,
    pub primary: Binding,
    pub secondary: Option<Binding>,
    pub now: Clock,
    pub sample: Option<Sample<'a>>,
    pub present: bool,
    pub connected: bool,
    pub recovery_bound: bool,
    /// Last property as seen after dropping a missing network link.
    pub old_state: i32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Properties<'a> {
    pub unlock: u32,
    pub state: i32,
    pub technologies: u32,
    pub quality: (u32, bool),
    pub registration: u32,
    pub operator_code: &'a str,
    pub operator_name: &'a str,
    pub packet: u32,
}

impl<'a> Sample<'a> {
    fn properties(self, frame: &Frame<'_>, data2: bool) -> Result<Properties<'a>, Error> {
        let reg = self.status.registered.unwrap_or_default() != 0;
        let packet = self.domain == Some(3)
            && matches!(self.status.registered, Some(8 | 12))
            && matches!(self.status.state, Some(2 | 6));
        let technologies =
            access::primary_with_ps(frame.primary, reg, packet, self.act, self.scg)?.technologies();
        let up = frame.connected && !self.link_missing;
        let line = match (reg, self.status.state) {
            (false, _) => LineState::Searching,
            (true, Some(6)) => LineState::Roaming,
            _ => LineState::Home,
        };
        let (operator_code, operator_name) = self
            .operator
            .filter(|(code, _)| {
                reg && matches!(code.len(), 5 | 6) && code.bytes().all(|b| b.is_ascii_digit())
            })
            .unwrap_or_default();
        Ok(Properties {
            unlock: self.unlock,
            state: if self.unlock == 1 {
                primary_state(self.data_off, reg, up, data2)
            } else {
                2
            },
            technologies,
            quality: if technologies == access::NR {
                signal::primary(Slot::One, line, self.nr_rsrp, None)
            } else {
                signal::primary(Slot::One, line, self.rsrp, self.nr_rsrp)
            }
            .as_tuple(),
            registration: match line {
                LineState::Home => 1,
                LineState::Roaming => 5,
                _ => 2,
            },
            operator_code,
            operator_name,
            packet: if reg { 2 } else { 1 },
        })
    }
}

/// Properties describe the update before any subsequent bearer withdrawal.
/// A missing state never manufactures a property update or session result.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct View<'a> {
    pub properties: Option<Properties<'a>>,
    pub session: Option<bool>,
    pub present: bool,
    pub connected: bool,
    pub transition: Option<(i32, i32, u32)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reply {
    Done,
    /// DataPolicy already withdrew the bearer. Re-read connectivity before
    /// deciding whether to remember it, request recovery or withdraw again.
    Revoked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    Runtime,
    Io,
    Key,
    Type,
    Bus,
    Other,
    /// A possibly delivered action is never an optional callback failure.
    Unknown,
    Abort(Error),
}

impl Fault {
    fn recoverable(self, step: Step) -> bool {
        use Step::*;
        match (self, step) {
            (Self::Unknown | Self::Abort(_), _) => false,
            (Self::Runtime | Self::Io | Self::Key | Self::Type, BluetoothAuto) => true,
            (Self::Bus, Authority) => true,
            (_, SecondaryData | SecondaryReady | SecondaryHome | SelectData) => true,
            _ => false,
        }
    }
}

impl Scheduler {
    fn check_frame(&self, frame: &Frame<'_>) -> Result<(), Error> {
        self.owned()?;
        if self.epoch != frame.epoch
            || self.binding(Slot::One) != Some(frame.primary)
            || frame.secondary != self.binding(Slot::Two)
            || self.config.secondary && frame.secondary.is_none()
            || self
                .mark
                .abs_diff(self.clock.boot_ns - self.clock.monotonic_ns)
                >= SLEEP_NS
        {
            return Err(Error::Stale);
        }
        Ok(())
    }

    /// The callback may interrupt, rebind or stop the owner. Every step
    /// checks both generations again. A nested turn or pass is rejected.
    /// On an unknown result the caller must retain its journal and stop.
    pub fn dispatch_poll<'a>(
        &mut self,
        frame: Frame<'a>,
        primary: &mut Primary,
        mut callback: impl FnMut(&mut Scheduler, Step, View<'a>) -> Result<Reply, Fault>,
    ) -> Result<View<'a>, Error> {
        if self.polling {
            return Err(Error::InProgress);
        }
        self.check_frame(&frame)?;
        let mark = frame.now.check(self.clock)?;
        if self.mark.abs_diff(mark) >= SLEEP_NS {
            return Err(Error::Stale);
        }
        self.clock = frame.now;
        self.polling = true;
        let result = self.pass(&frame, primary, &mut callback);
        self.polling = false;
        result
    }

    fn pass<'a>(
        &mut self,
        frame: &Frame<'a>,
        primary: &mut Primary,
        callback: &mut impl FnMut(&mut Scheduler, Step, View<'a>) -> Result<Reply, Fault>,
    ) -> Result<View<'a>, Error> {
        let cfg = self.config;
        let mut view = View {
            present: frame.present,
            connected: frame.connected,
            ..View::default()
        };
        let mut visit = |step, view: &mut View<'a>| {
            self.check_frame(frame)?;
            let result = callback(self, step, *view);
            match result {
                Ok(Reply::Done) => (),
                Ok(Reply::Revoked) if step == Step::DataPolicy => view.connected = false,
                Ok(Reply::Revoked) => return Err(Error::Protocol),
                Err(f) if f.recoverable(step) => (),
                Err(Fault::Unknown) => {
                    self.failed = true;
                    return Err(Error::Aborted);
                }
                Err(Fault::Abort(e)) => return Err(e),
                Err(_) => return Err(Error::Protocol),
            }
            self.check_frame(frame)?;
            match step {
                Step::Show => view.present = true,
                Step::Hide => view.present = false,
                Step::Disconnect | Step::Withdraw | Step::WithdrawChanged => view.connected = false,
                _ => (),
            }
            Ok(())
        };

        // Preserve the established callback order. Properties and session
        // are computed only after the respective source observations.
        for step in cfg.observation(frame.sample.is_some()) {
            visit(step, &mut view)?;
        }
        let Some(s) = frame.sample else {
            return Ok(view);
        };
        let p = s.properties(frame, cfg.secondary_data)?;
        view.properties = Some(p);
        let mut facts = Facts {
            state_available: true,
            present: frame.present,
            connected: frame.connected,
            link_missing: s.link_missing,
            locked: s.unlock != 1,
            data_off: s.data_off,
            recovery_bound: frame.recovery_bound,
            state_changed: frame.old_state != p.state,
            secondary_ims: s.secondary_ims,
            authority_current: s.authority_current,
            ..Facts::default()
        };
        for step in cfg.publication(facts) {
            if step == Step::StateChanged {
                view.transition = Some((frame.old_state, p.state, 0));
            }
            visit(step, &mut view)?;
        }
        let mono = frame.now.monotonic_ns;
        let usable = s.status.pdn == Some(5)
            && s.alias
            && primary.fresh(mono / crate::MS, s.managed, s.missing, s.ready, s.status);
        let session = primary.session(mono, usable, view.present, s.addresses);
        view.session = Some(session);
        for step in cfg.policy(facts) {
            visit(step, &mut view)?;
        }

        // A successful policy check may have revoked an old grant. A
        // changed address withdraws once and delays recovery by four seconds.
        facts.connected = view.connected;
        facts.session = session;
        facts.addresses_changed = s.addresses_changed;
        let changed = session && view.connected && s.addresses_changed;
        if !changed {
            facts.recovery_due =
                primary.recovery_mode(mono, session, view.connected, true, s.data_off)
                    == Some(Mode::Up);
        }
        for step in cfg.recovery(facts) {
            visit(step, &mut view)?;
            if step == Step::WithdrawChanged {
                primary.defer_recovery(mono, 4_000_000_000);
            }
        }
        Ok(view)
    }
}
