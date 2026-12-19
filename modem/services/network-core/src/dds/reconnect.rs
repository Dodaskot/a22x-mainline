//! One exact profile may be reactivated after a verified DDS mode transfer.
//! The caller owns all observations, delivery and the durable request barrier.
use super::{
    executor::{Authorization, Recovery, Report, Scope},
    Stop, LTE, NR,
};
use crate::{
    need,
    nm::{Bound, Connection, Link, Modem, Read},
    nm_choice,
    snapshot::{checked_pair, Policy},
    within, Binding, Error, FinalRead, Mode, Operation, Outcome, Slot, Target, PORTS,
    READ_BUDGET_NS,
};

/// Keep the physical card proof independent of the MM authority generation.
/// The owner supplies data permission and a separate, profile-bound consent
/// expiry. Zero means no consent. All observation times use BOOTTIME.
#[derive(Clone, Copy)]
pub struct Witness {
    pub scope: Scope,
    pub card_epoch: u64,
    pub card_event: u64,
    pub nm_epoch: u64,
    pub consent_until_ns: u64,
    pub data_enabled: bool,
    pub pdn: u64,
    pub mm_state: i32,
    pub bearer: bool,
}

/// Complete, owner-consistent profile list and device observations. Supply
/// only the existing policy projections, without secrets or APN contents.
pub struct Survey<'a> {
    pub profiles: &'a [Connection<'a>],
    pub first: Read<'a>,
    pub second: Read<'a>,
    pub end: FinalRead<'a>,
    pub modem: Modem<'a>,
    pub roaming: bool,
}

impl<'a> Survey<'a> {
    fn check(
        self,
        slot: Slot,
        previous: Option<Link<'_>>,
        active: bool,
    ) -> Result<Link<'a>, Error> {
        let owner = self.first.owner;
        let choice = nm_choice(owner, self.profiles, self.end.owner)?;
        let policy = Policy {
            owner,
            slot,
            modem: self.modem,
            roaming: self.roaming,
            per_sim: true,
            previous,
            resumed: false,
            mode: if active { Mode::Watch } else { Mode::Up },
        };
        let link = checked_pair(policy, self.first, self.second, self.end)?;
        need(
            (link.active != "/") == active
                && choice.selected() == Some(slot)
                && choice.unique_high == Some((link.profile.path, link.profile.version)),
        )?;
        if let Some(mut saved) = previous {
            // A replay of the pre-change active object is not new proof.
            need(!active || saved.active != link.active)?;
            saved.active = link.active;
            need(saved == link)?;
        }
        Ok(link)
    }
}

impl Witness {
    fn check(self, target: Slot, now_ns: u64, active: bool) -> Result<(), Error> {
        within(self.scope.now_ns, now_ns, READ_BUDGET_NS)?;
        let cut = self
            .scope
            .cut(target, self.consent_until_ns)
            .map_err(|_| Error::Rejected)?;
        need(
            self.scope.authorization == Authorization::Apply
                && cut.request.permits(target as usize)
                && self.card_epoch != 0
                && self.card_event != 0
                && self.nm_epoch != 0
                && now_ns < self.consent_until_ns
                && self.data_enabled
                && self.pdn == 5
                && self.bearer == active
                && self.mm_state == if active { 11 } else { 8 },
        )
    }
}

#[must_use]
pub struct Activation<'a> {
    pub op: Operation,
    pub owner: &'a str,
    pub device: &'a str,
    pub target: Target<'a>,
    pub version: u64,
    pub deadline_ns: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    Remembered,
    Pending,
    AwaitingProof,
    Uncertain,
    Stopped,
    Confirmed(Binding),
}

/// Allocate once for a reserved mode transaction. No timer or retry queue.
pub struct Planner {
    before: Witness,
    saved: Bound,
    op: Operation,
    phase: Phase,
    last_ns: u64,
    deadline_ns: u64,
    min_generation: u64,
}

impl Planner {
    /// Capture the previously connected profile *before* changing modes.
    pub fn remember(
        target: Slot,
        now_ns: u64,
        before: Witness,
        survey: Survey<'_>,
    ) -> Result<Self, Error> {
        before.check(target, now_ns, true)?;
        let saved = Bound::store(survey.check(target, None, true)?);
        let op = Operation {
            binding: before.scope.cards[target as usize],
            serial: before.scope.serial,
        };
        Ok(Self {
            before,
            saved,
            op,
            phase: Phase::Remembered,
            last_ns: now_ns,
            deadline_ns: before.consent_until_ns,
            min_generation: op.binding.generation,
        })
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    fn recheck(&self, now: u64, w: Witness, active: bool) -> Result<Binding, Error> {
        let old = self.before;
        let slot = self.op.binding.slot;
        w.check(slot, now, active)?;
        let binding = w.scope.cards[slot as usize];
        let mut current = w.scope;
        current.now_ns = old.scope.now_ns;
        if active && binding.generation > self.op.binding.generation {
            // A new MM presentation needs a new full witness for this card.
            current.cards[slot as usize] = self.op.binding;
        }
        if current != old.scope
            || w.card_epoch != old.card_epoch
            || w.card_event != old.card_event
            || w.nm_epoch != old.nm_epoch
            || w.scope.now_ns <= self.last_ns
            || binding.generation < self.min_generation
            || now >= old.consent_until_ns
        {
            return Err(Error::Stale);
        }
        Ok(binding)
    }

    /// The caller must pass the report of this same reserved request.
    /// Even a refused plan consumes the opportunity to activate.
    pub fn plan(
        &mut self,
        now_ns: u64,
        report: Report,
        down: Witness,
        survey: Survey<'_>,
    ) -> Result<Activation<'_>, Error> {
        if self.phase != Phase::Remembered {
            return Err(Error::WrongState);
        }
        self.phase = Phase::Stopped;
        self.recheck(now_ns, down, false)?;
        let slot = self.op.binding.slot;
        let i = slot as usize;
        need(
            report.stop == Stop::Complete
                && report.recovery == Recovery::None
                && report.original[i] == Some(LTE)
                && report.original[1 - i] == Some(NR)
                && report.verified[i] == Some(NR)
                && report.verified[1 - i] == Some(LTE),
        )?;
        let link = self.saved.link();
        survey.check(slot, Some(link), false)?;
        self.deadline_ns = self
            .deadline_ns
            .min(down.consent_until_ns)
            .min(down.scope.now_ns.saturating_add(READ_BUDGET_NS));
        self.phase = Phase::Pending;
        self.last_ns = now_ns;
        Ok(Activation {
            op: self.op,
            owner: link.owner,
            device: link.device,
            version: link.profile.version,
            target: Target {
                interface: PORTS[i],
                path: Some(link.profile.path),
            },
            deadline_ns: self.deadline_ns,
        })
    }

    /// An accepted NM action alone cannot establish data ownership.
    pub fn completed(&mut self, op: Operation, now_ns: u64, outcome: Outcome) -> Result<(), Error> {
        if self.phase != Phase::Pending || op != self.op || now_ns < self.last_ns {
            return Err(Error::Stale);
        }
        self.last_ns = now_ns;
        if now_ns >= self.deadline_ns {
            self.phase = Phase::Uncertain;
            return Err(Error::Timeout);
        }
        self.phase = match outcome {
            Outcome::Confirmed => Phase::AwaitingProof,
            Outcome::Rejected => Phase::Stopped,
            Outcome::Unknown => Phase::Uncertain,
        };
        Ok(())
    }

    /// A later independent observation can resolve uncertainty without a
    /// second request. No active path or binding is published before this.
    pub fn confirm(
        &mut self,
        now_ns: u64,
        up: Witness,
        survey: Survey<'_>,
    ) -> Result<Binding, Error> {
        if !matches!(self.phase, Phase::AwaitingProof | Phase::Uncertain) {
            return Err(Error::WrongState);
        }
        let binding = self.recheck(now_ns, up, true);
        self.last_ns = self.last_ns.max(now_ns);
        self.phase = Phase::Uncertain;
        let binding = binding?;
        self.min_generation = binding.generation;
        survey.check(binding.slot, Some(self.saved.link()), true)?;
        self.phase = Phase::Confirmed(binding);
        Ok(binding)
    }

    pub fn interrupt(&mut self) {
        self.phase = match self.phase {
            Phase::Pending | Phase::AwaitingProof | Phase::Uncertain => Phase::Uncertain,
            _ => Phase::Stopped,
        };
    }
}
