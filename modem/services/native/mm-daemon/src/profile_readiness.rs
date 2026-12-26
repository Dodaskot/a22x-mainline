//! Per-turn IMS and foreground state for the two profile engines. The
//! kernel port, file stamps, bus owner and profile permits remain separate.
use super::{ims_adapter::profile_port::Port, ims_journal::Journal, ims_owner::Queue, Work};
use a22x_telephony::{
    backend::{Backend, CallState, State},
    subscription::{Binding, Line, Slot},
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
    /// Per SIM: the registration of one says nothing about the other.
    pub(crate) ims_unregistered: [bool; 2],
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
        self.evaluate(core, quiet, ports.map(|p| p.unregistered()))
    }

    /// Explain an already refused data selection without refreshing the
    /// scheduler, consuming the turn again, or issuing another operation.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn profile_wait(&self, core: &Backend, turn: &Turn) -> &'static str {
        let r = self.profile_ready(core, turn);
        match () {
            _ if self.profile_owner.busy => "IMS queue or journal",
            _ if !r.no_call => "voice",
            _ if !r.outbox_empty => "outbox",
            _ if !r.no_ussd || !r.no_ussi => "dialogue",
            _ if !self.ims_journal.idle() => "IMS pending write",
            _ if !self.ims_voice.idle() => "IMS voice",
            _ if !r.ims_quiet => "IMS worker or changed turn",
            _ if !r.idle => "foreground work",
            _ => "owner or selection",
        }
    }

    /// Shutdown/retirement and exclusive radio changes require actual drain.
    /// A loss of LTE or a worker in its startup interval cannot satisfy it.
    pub(super) fn profile_retirable(&self, core: &Backend) -> bool {
        !self.profile_owner.busy
            && self.ims.profile_ports().iter().all(|p| p.stopped())
            && self.evaluate(core, true, [true; 2]).idle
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
                && self.evaluate(core, true, [true; 2]).idle)
    }

    /// Whether this line may open its IMS session or start its client. The
    /// other line may wait for an answer of its operator meanwhile: on 23.12.
    /// such a wait of 24 s kept a line with a ready session from registering.
    /// Nor does it wait for a message or a dialogue of the other line, which
    /// can stay open until the user answers. The queue and the journal, which
    /// both lines share, have to be empty, and a call of either line and
    /// every message and dialogue of this one go first.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn client_clear(&self, core: &Backend, slot: Slot) -> bool {
        let line = core.line(slot);
        if self.profile_owner.busy || !self.ims.settled_on((line.owner, line.state.unlocked())) {
            return false;
        }
        let ready = self.evaluate(core, true, [true; 2]);
        ready.idle
            || ready.no_call
                && self.ims_voice.idle()
                && self.receivers_idle()
                && self.own_work_done(core, slot, ready)
    }

    /// For a trial only: a conversation of the other line goes on meanwhile.
    /// Never beside a call of this line, a call which is not up yet or has
    /// not ended, or a call for help.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn client_beside_call(&self, core: &Backend, slot: Slot) -> bool {
        let line = core.line(slot);
        let mut calls = core
            .objects()
            .filter_map(|o| match o.state {
                State::Call(state, _) if state != CallState::Ended => Some((o, state)),
                _ => None,
            })
            .peekable();
        calls.peek().is_some()
            && calls.all(|(o, state)| {
                o.owner.slot != slot
                    && state == CallState::Active
                    && !a22x_voice_service::emergency(core, o.owner, &o.number)
            })
            && !self.profile_owner.busy
            && self.ims.settled_on((line.owner, line.state.unlocked()))
            && self.own_work_done(core, slot, self.evaluate(core, true, [true; 2]))
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    fn own_work_done(&self, core: &Backend, slot: Slot, ready: Ready) -> bool {
        self.ims_journal.idle()
            && (ready.outbox_empty || self.outbox_elsewhere(slot))
            && (ready.no_ussd || self.dialogue_elsewhere(slot))
            && (ready.no_ussi || self.ussi_elsewhere(slot))
            && core.unresolved().is_none_or(|t| t.owner().slot != slot)
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    fn outbox_elsewhere(&self, slot: Slot) -> bool {
        self.message.is_none_or(|(a, _)| a.owner.slot != slot)
            && self.previous_part.is_none_or(|(a, _)| a.owner.slot != slot)
            && self.sms.head().is_none_or(|i| i.owner.slot != slot)
            && Slot::ALL.into_iter().all(|s| !self.sms.uncertain(s))
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    fn dialogue_elsewhere(&self, slot: Slot) -> bool {
        self.session.is_none_or(|a| a.owner.slot != slot)
            && self.dialogue.is_none_or(|(a, _)| a.owner.slot != slot)
            && self.ussd.owner().is_none_or(|b| b.slot != slot)
            && self.ussd.properties(slot).state == Phase::Idle
            && self.ussd.fence().is_none()
            && self.ussd.uncertain().is_none()
    }

    /// What the user has begun on this line and the modem has not finished.
    /// A registered client is at rest, and nothing of the other line counts.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn line_work(&self, core: &Backend, slot: Slot) -> Option<&'static str> {
        let on = |b: Binding| b.slot == slot;
        if self.message.is_some_and(|(a, _)| on(a.owner))
            || self.previous_part.is_some_and(|(a, _)| on(a.owner))
            || self.sms.head().is_some_and(|i| on(i.owner))
        {
            return Some("a message of this SIM is on its way");
        }
        if self.session.is_some_and(|a| on(a.owner))
            || self.dialogue.is_some_and(|(a, _)| on(a.owner))
            || self.ussd.owner().is_some_and(on)
            || self.ussd.properties(slot).state != Phase::Idle
            || self.ims_ussd.line() == Some(slot) && !self.ims_ussd.profile_idle(&self.ims)
        {
            return Some("a request to the operator of this SIM is open");
        }
        core.unresolved()
            .is_some_and(|t| on(t.owner()))
            .then_some("this SIM has other work")
    }

    /// Supplementary services over IMS belong to one registration.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    fn ussi_elsewhere(&self, slot: Slot) -> bool {
        self.ims_ussd.line().is_some_and(|s| s != slot) && self.ussd.cleanup_due().is_none()
    }

    /// Waiting without issuing anything can overlap a registration update.
    /// Keep every call, outbox, dialogue, journal and unresolved-work veto.
    /// Actual mode reads and writes still require profile_resting.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn mode_wait_clear(&self, core: &Backend) -> bool {
        self.readiness(
            core,
            true,
            [true; 2],
            self.ims_ussd.mode_sample_gap(&self.ims, core),
        )
        .idle
    }

    /// Only static categories leave this method. Do not query the modem
    /// for a diagnostic, or use these descriptions as admission evidence.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn mode_block_reason(&self, core: &Backend) -> &'static str {
        let ready = self.evaluate(core, true, [true; 2]);
        match () {
            _ if !ready.no_call => "foreground call",
            _ if !ready.outbox_empty => "foreground message",
            _ if !ready.no_ussd => "foreground dialogue",
            _ if !ready.no_ussi => "foreground supplementary",
            _ if !ready.ims_quiet => "foreground registration",
            _ if self
                .incoming
                .as_ref()
                .is_some_and(|rx| rx.faulted() || rx.inbox.busy()) =>
            {
                "foreground inbox"
            }
            _ if core.unresolved().is_some() => "foreground operation",
            _ => "foreground work",
        }
    }

    /// A call of this very line, over whichever path.
    pub(crate) fn line_call(&self, core: &Backend, owner: Binding) -> bool {
        core.objects().any(|o| {
            o.owner == owner
                && matches!(o.state, State::Call(state, _) if state != CallState::Ended)
        })
    }

    /// The user lets this line use its own data during its call, and the call
    /// is settled: answered, alone on the phone, with nothing on its way to
    /// the modem. Everything else keeps its veto as without a call.
    #[cfg(not(feature = "guest"))]
    pub(crate) fn data_in_call(&self, core: &Backend, owner: Binding) -> bool {
        if self.call_data != Some(owner) {
            return false;
        }
        let mut calls = core.objects().filter_map(|o| match o.state {
            State::Call(phase, _) if phase != CallState::Ended => Some((o.owner, phase)),
            _ => None,
        });
        let settled = calls.next().is_some_and(|first| {
            std::iter::once(first).chain(calls).all(|(of, phase)| {
                of == owner && matches!(phase, CallState::Active | CallState::Held)
            })
        });
        let ready = self.readiness(core, true, [true; 2], false);
        settled
            && self.inventory.is_none()
            && self.call.is_none()
            && self.switch.is_none()
            && self.pair_lease.is_none()
            && self.survivor.is_none()
            && !self.voice.closing()
            && !self.voice.switching()
            && self.voice.uncertain().is_none()
            && self.voice.cs().uncertain().is_none()
            && ready.outbox_empty
            && ready.no_ussd
            && ready.no_ussi
            && self.ims_journal.idle()
            && self.mms_idle()
            && self
                .incoming
                .as_ref()
                .is_none_or(|rx| !rx.faulted() && !rx.inbox.busy())
            && core.unresolved().is_none()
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

    /// The inbox, a multimedia message and the sound.
    fn receivers_idle(&self) -> bool {
        self.mms_idle()
            && self
                .incoming
                .as_ref()
                .is_none_or(|rx| !rx.faulted() && !rx.inbox.busy())
            && self
                .audio
                .as_ref()
                .is_none_or(crate::audio::Controller::idle)
    }

    fn evaluate(&self, core: &Backend, quiet: bool, unregistered: [bool; 2]) -> Ready {
        self.readiness(core, quiet, unregistered, false)
    }

    fn readiness(
        &self,
        core: &Backend,
        quiet: bool,
        unregistered: [bool; 2],
        waiting_for_sample: bool,
    ) -> Ready {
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
        let no_ussi = (self.ims_ussd.profile_idle(&self.ims) || waiting_for_sample)
            && !self.ussd.ussi_selected()
            && self.ussd.cleanup_due().is_none();
        let ims_quiet = quiet && self.ims_journal.idle() && self.ims_voice.idle() && no_ussi;
        let idle = no_call
            && outbox_empty
            && no_ussd
            && ims_quiet
            && self.receivers_idle()
            && core.unresolved().is_none();
        Ready {
            idle,
            no_call,
            ims_quiet,
            ims_unregistered: unregistered.map(|clear| ims_quiet && clear),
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
