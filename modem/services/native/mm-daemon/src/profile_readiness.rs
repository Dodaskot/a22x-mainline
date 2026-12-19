//! Per-turn IMS and foreground state for the two profile engines. The
//! kernel port, file stamps, bus owner and profile permits remain separate.
use super::{ims_adapter::profile_port::Port, ims_journal::Journal, ims_owner::Queue, Work};
use a22x_telephony::{
    backend::{Backend, CallState, State},
    subscription::{Line, Slot},
};
use a22x_ussd_service::Phase;

type Ports = [Port; 2];

/// The scheduler is the sole mutator of Queue/Journal. A fresh observation
/// can be consumed by only one data turn, including an early return.
#[derive(Default)]
pub(super) struct Observation {
    tracked: bool,
    busy: bool,
    revision: u64,
    fresh: Option<Ports>,
}

pub(crate) struct Turn {
    revision: u64,
    lines: [Line; 2],
    ports: Ports,
    verified: bool,
}

impl Observation {
    pub(super) fn invalidate(&mut self) {
        self.fresh = None;
        self.revision = self.revision.saturating_add(1);
    }
    fn observe(&mut self, ports: Ports, idle: bool) {
        self.invalidate();
        // Even after the worker leaves, a queued response or journal entry
        // can still belong to the previous generation. Stay on the observed
        // path until a fresh, complete, empty snapshot has been seen.
        self.tracked = !idle || !ports.iter().all(|p| p.empty());
        self.busy = !idle;
        self.fresh = idle.then_some(ports);
    }
    fn take(&mut self, core: &Backend, ports: Ports) -> Turn {
        let fresh = self.fresh.take();
        self.invalidate();
        // A deployment which has never had an IMS owner and has no worker
        // or pending start continues to use the verified CS-only path.
        let verified = fresh == Some(ports) || (!self.tracked && ports.iter().all(|p| p.empty()));
        Turn {
            revision: self.revision,
            lines: Slot::ALL.map(|s| core.line(s)),
            ports,
            verified,
        }
    }
}

impl Turn {
    fn current(&self, observation: &Observation, core: &Backend, ports: Ports) -> bool {
        self.verified
            && !observation.busy
            && observation.revision != u64::MAX
            && observation.revision == self.revision
            && ports == self.ports
            && self.lines.iter().zip(ports).all(|(line, port)| {
                core.line(line.owner.slot) == *line && port.quiet(line.owner, line.state.unlocked())
            })
    }
}

/// Read-only inputs, not an authorization to write the port.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Ready {
    pub(crate) idle: bool,
    pub(crate) no_call: bool,
    pub(crate) ims_quiet: bool,
    pub(crate) ims_unregistered: bool,
    pub(crate) outbox_empty: bool,
    pub(crate) no_ussd: bool,
    pub(crate) no_ussi: bool,
    pub(crate) ussd_state: u32,
}

impl Work {
    /// Call immediately before the single data pass, after consuming all IMS
    /// notifications for this turn. No queue or payload is copied into MM.
    #[allow(dead_code)] // called by the service-loop integration
    pub(crate) fn profile_ims_owner(&mut self, queue: &Queue, journal: &Journal) {
        self.profile_owner
            .observe(self.ims.profile_ports(), queue.idle() && journal.idle());
    }

    pub(crate) fn profile_turn(&mut self, core: &Backend) -> Turn {
        self.profile_owner.take(core, self.ims.profile_ports())
    }

    pub(crate) fn profile_ready(&self, core: &Backend, turn: &Turn) -> Ready {
        let ports = self.ims.profile_ports();
        let quiet = turn.current(&self.profile_owner, core, ports);
        self.evaluate(core, quiet, ports.iter().all(|p| p.unregistered()))
    }

    /// Shutdown/retirement and exclusive radio changes require actual drain.
    /// A loss of LTE or a worker in its startup interval cannot satisfy it.
    pub(super) fn profile_retirable(&self, core: &Backend) -> bool {
        !self.profile_owner.busy
            && self.ims.profile_ports().iter().all(|p| p.stopped())
            && self.evaluate(core, true, true).idle
    }

    /// Whether the service loop may leave out a turn. Unlike a retirement, a
    /// running registration that is quiet on its own line is no open work:
    /// its worker reports through descriptors, and its timers stay in the
    /// scheduler's deadline. Any command, call, message or USSD is.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn profile_resting(&self, core: &Backend) -> bool {
        let lines = Slot::ALL.map(|slot| {
            let line = core.line(slot);
            (line.owner, line.state.unlocked())
        });
        self.profile_idle(core)
            || (!self.profile_owner.busy
                && self.ims.settled(lines)
                && self.evaluate(core, true, true).idle)
    }

    pub(crate) fn no_foreground_call(&self, core: &Backend) -> bool {
        self.inventory.is_none()
            && self.active.is_none()
            && self.call.is_none()
            && self.switch.is_none()
            && self.pair_lease.is_none()
            && self.survivor.is_none()
            && !self.voice.closing()
            && !self.voice.switching()
            && self.voice.uncertain().is_none()
            && self.voice.cs().uncertain().is_none()
            && !core
                .objects()
                .any(|o| matches!(o.state,State::Call(state,_) if state!=CallState::Ended))
    }

    fn evaluate(&self, core: &Backend, quiet: bool, unregistered: bool) -> Ready {
        let no_call = self.no_foreground_call(core);
        let outbox_empty = self.message.is_none()
            && self.previous_part.is_none()
            && self.sms.head().is_none()
            && Slot::ALL.into_iter().all(|s| !self.sms.uncertain(s));
        let no_ussd = self.session.is_none()
            && self.dialogue.is_none()
            && self.ussd.owner().is_none()
            && self.ussd.active().is_none()
            && self.ussd.pending().is_none()
            && self.ussd.fence().is_none()
            && self.ussd.uncertain().is_none()
            && Slot::ALL
                .into_iter()
                .all(|s| self.ussd.properties(s).state == Phase::Idle);
        let no_ussi = self.ims_ussd.profile_idle(&self.ims)
            && !self.ussd.ussi_selected()
            && self.ussd.cleanup_due().is_none();
        let ims_quiet = quiet && self.ims_journal.idle() && self.ims_voice.idle() && no_ussi;
        let idle = no_call
            && outbox_empty
            && no_ussd
            && ims_quiet
            && self.mms_idle()
            && self
                .incoming
                .as_ref()
                .is_none_or(|rx| !rx.faulted() && !rx.inbox.busy())
            && self
                .audio
                .as_ref()
                .is_none_or(crate::audio::Controller::idle)
            && core.unresolved().is_none();
        Ready {
            idle,
            no_call,
            ims_quiet,
            ims_unregistered: ims_quiet && unregistered,
            outbox_empty,
            no_ussd,
            no_ussi,
            ussd_state: self.ussd.properties(Slot::One).state.mm(),
        }
    }
}

#[cfg(test)]
#[path = "profile_readiness_tests.rs"]
mod tests;
