use a22x_profile_auto as auto;
use apn_core::{Apn as Selected, INITIAL_PROFILE_LEN};

use super::{
    operation, Apn, Binding, Clocks, Completion, Effect, Error, Gate, Home, HomeChange, Permit,
    Profile, Recheck, Slot, Snapshot, Ticket, Update, Work,
};

/// One opportunity for the MM identity owner to supply a paired answer.
/// No authorization for a device action is conveyed by this token.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Fallback {
    original: Ticket,
    observed: auto::Observation,
    requested: Clocks,
}

impl Fallback {
    pub fn binding(self) -> Binding {
        self.original.binding()
    }
    pub fn card(self) -> auto::CardKey {
        self.original.card()
    }
    pub fn serial(self) -> u64 {
        self.original.serial()
    }
}

struct Prepared {
    token: Profile,
    bytes: [u8; INITIAL_PROFILE_LEN],
    revision: Option<std::sync::Weak<()>>,
}

/// Keep one state machine for the lifetime of the owner, including across
/// card changes. Never reconstruct it to clear an unresolved write.
pub struct Service {
    state: auto::State,
    owner: Option<Binding>,
    generation: u64,
    retiring: bool,
    candidate: Option<(Home, Option<Selected>)>,
    active: Option<Selected>,
    prepared: Option<Prepared>,
    held: Option<(Ticket, auto::Observation)>,
    fallback: Option<Fallback>,
}

impl Service {
    /// Disabled mode still resolves the secondary home for data selection.
    pub fn new(enabled: bool) -> Self {
        Self {
            state: auto::State::new(enabled),
            owner: None,
            generation: 0,
            retiring: false,
            candidate: None,
            active: None,
            prepared: None,
            held: None,
            fallback: None,
        }
    }

    pub fn binding(&self) -> Option<Binding> {
        self.owner
    }

    pub fn pending(&self) -> Option<Ticket> {
        self.state.pending()
    }

    pub fn unresolved(&self) -> Option<Ticket> {
        self.state.unresolved()
    }

    pub fn uncertain(&self) -> bool {
        self.unresolved().is_some()
    }

    pub fn gate(&self) -> Gate {
        self.state.gate()
    }

    pub fn work(&self) -> Work {
        self.state.work()
    }

    pub fn registration(&self) -> auto::Registration {
        self.state.registration()
    }

    /// Fetch only the verdict actually observed for this line and both
    /// domain events. Reading it never starts or extends the CS interval.
    pub fn registration_for(&self, binding: Binding, s: Snapshot) -> Option<auto::Registration> {
        if self.owner != Some(binding) || self.retiring {
            return None;
        }
        self.state.registration_for(binding, s)
    }

    /// Public detail of a rejected evidence check on this owner only.
    pub fn diagnosis(&self) -> Option<auto::Diagnosis> {
        self.card().and_then(|_| self.state.diagnosis())
    }

    /// Static refusal text for an unresolved HOME. No read, clock or ticket.
    pub fn pending_home_reason(
        &self,
        binding: Binding,
        current: Option<auto::Observation>,
    ) -> &'static str {
        if self.owner == Some(binding)
            && !self.retiring
            && self.home().is_none()
            && self.work() == Work::Idle
            && self.pending().is_none()
            && !self.uncertain()
            && self.gate() == Gate::Registration
            && matches!(
                self.diagnosis(),
                Some(auto::Diagnosis::Registration {
                    packet: Some(2 | 6),
                    ..
                })
            )
            && current.is_some_and(|s| self.state.nr_data_current(s))
        {
            "packet SA without confirmed home"
        } else {
            "home network unknown"
        }
    }

    pub fn legacy_wait(&self) -> Option<auto::LegacyWait> {
        self.card().and_then(|_| self.state.legacy_wait())
    }

    /// First reason for the caller's current MM line and independent sample.
    /// This read neither advances registration nor issues a profile ticket.
    pub fn why(
        &self,
        binding: Binding,
        key: auto::CardKey,
        clocks: Clocks,
        mut s: Snapshot,
        legacy: bool,
    ) -> auto::Diagnosis {
        s.evidence.current_line &= self.owner == Some(binding) && !self.retiring;
        self.state.why_observed(key, clocks, s, legacy)
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        self.state.deadline_ns()
    }

    pub fn home(&self) -> Option<Home> {
        self.owner
            .filter(|_| !self.retiring)
            .and_then(|_| self.state.home())
    }

    /// Keep a resolved HOME across temporary loss of service. The APN is
    /// visible again only after a real, consistent registration observation.
    /// The caller still checks its independent dwell, route and data guards.
    pub fn apn(&self, binding: Binding) -> Option<Apn<'_>> {
        if !self.state.apn_current() {
            return None;
        }
        self.selected_apn(binding)
    }

    /// Data lane only. No fallback lookup, initial attach or new selection.
    pub fn retained_nr_apn(&self, binding: Binding, current: auto::Observation) -> Option<Apn<'_>> {
        if self.pending().is_some() || !self.state.nr_data_current(current) {
            return None;
        }
        self.selected_apn(binding)
    }

    fn selected_apn(&self, binding: Binding) -> Option<Apn<'_>> {
        if self.owner != Some(binding) || self.uncertain() || self.home().is_none() {
            return None;
        }
        let (kind, name, user, password) = self.active.as_ref()?.fields();
        Apn::new(kind, name, user, password).ok()
    }

    fn require(&self, binding: Binding) -> Result<(), Error> {
        (self.owner == Some(binding))
            .then_some(())
            .ok_or(Error::Stale)
    }

    fn require_ticket(&self, ticket: Ticket) -> Result<(), Error> {
        self.require(ticket.binding())?;
        (self.pending() == Some(ticket))
            .then_some(())
            .ok_or(Error::Stale)
    }

    /// A duplicate bind is idempotent. Retired generations cannot be rebound.
    pub fn bind(&mut self, binding: Binding) -> Result<Update, Error> {
        if self.owner == Some(binding) {
            return Ok(Update::default());
        }
        if binding.slot != Slot::Two || binding.generation <= self.generation {
            return Err(Error::Stale);
        }
        let out = match self.owner {
            Some(previous) => self.interrupt(previous)?,
            None => Update::default(),
        };
        self.generation = binding.generation;
        self.owner = Some(binding);
        Ok(out)
    }

    pub fn interrupt(&mut self, binding: Binding) -> Result<Update, Error> {
        self.require(binding)?;
        let out = if self.state.card().is_some() {
            self.state.interrupt(binding)?
        } else {
            Update::default()
        };
        self.withdraw();
        Ok(out)
    }

    fn withdraw(&mut self) {
        self.owner = None;
        self.held = None;
        self.fallback = None;
        self.retiring = false;
        self.active = None;
        self.candidate = None;
        self.prepared = None;
    }

    // A validated line can change before the owner processes its withdrawal.
    // Missing evidence is handled by the reducer's ordinary observation gates.
    fn lost(&self, snapshot: Snapshot) -> bool {
        let e = snapshot.evidence;
        self.retiring
            || self.state.card().is_some_and(|card| {
                card != snapshot.current.key()
                    || e.crosscheck.is_some_and(|other| other.key() != card)
                    || matches!((e.observed_generation,e.line_generation),
                    (Some(observed),Some(line)) if observed!=line)
                    || self.state.line_generation().is_some_and(|previous| {
                        [e.observed_generation, e.line_generation]
                            .into_iter()
                            .flatten()
                            .any(|value| value != previous)
                    })
            })
    }

    pub fn observe(
        &mut self,
        binding: Binding,
        clocks: Clocks,
        snapshot: Snapshot,
    ) -> Result<Update, Error> {
        self.require(binding)?;
        if self.lost(snapshot) {
            return self.interrupt(binding);
        }
        let out = self.state.track(binding, clocks, snapshot);
        if out.is_err() || self.registration_for(binding, snapshot).is_none() {
            self.held = None;
            self.fallback = None;
        } else {
            self.held = self.held.filter(|(_, seen)| *seen == snapshot.current);
            self.fallback = self
                .fallback
                .filter(|request| request.observed == snapshot.current);
        }
        self.finish(out?)
    }

    /// Consume an exact one-shot completion. A result from a different owner,
    /// operation, or phase never consumes the current request.
    pub fn complete(
        &mut self,
        ticket: Ticket,
        clocks: Clocks,
        result: Completion<'_>,
        snapshot: Snapshot,
    ) -> Result<Update, Error> {
        self.require_ticket(ticket)?;
        let lost = self.lost(snapshot);
        let mut candidate = None;
        let mut built = None;
        let completion = match result {
            Completion::Inspected { cut, lookup } => auto::Completion::Inspected { cut, lookup },
            Completion::Claimed(outcome) => auto::Completion::Claimed(outcome),
            Completion::Begun(outcome) => auto::Completion::Begun(outcome),
            Completion::Waiting => auto::Completion::Waiting,
            Completion::Unsent => auto::Completion::Unsent,
            Completion::Resolved { cut, home, inputs } => {
                let allowed = !lost && inputs.networks().is_ok_and(|set| set.known(home.as_str()));
                if allowed {
                    candidate = Some((home, inputs.select(home.as_str(), false).apn));
                }
                auto::Completion::Resolved { cut, home, allowed }
            }
            Completion::Settings(decision) => {
                if decision.op != operation(ticket) {
                    return Err(Error::Stale);
                }
                auto::Completion::Settings(decision.allowed())
            }
            Completion::Build(_) if lost => auto::Completion::Built(None),
            Completion::Build(inputs) => {
                if !matches!(ticket.effect(), Effect::Build) {
                    return Err(Error::Protocol);
                }
                let home = self.home().ok_or(Error::WrongState)?;
                let selection = inputs.select(home.as_str(), true);
                let profile = selection
                    .body
                    .as_ref()
                    .map(|body| Profile::new(ticket.serial(), body))
                    .transpose()?;
                built = Some((
                    selection.apn.filter(|_| !inputs.override_exists),
                    profile.zip(selection.body).map(|(token, bytes)| Prepared {
                        token,
                        bytes,
                        revision: inputs.initial.revision(),
                    }),
                ));
                auto::Completion::Built(profile)
            }
            Completion::Submitted(outcome) => auto::Completion::Submitted(outcome),
            Completion::Failed => auto::Completion::Failed,
        };
        if lost {
            // Validate the operation and phase before spending this owner.
            // A cancellation alone loses the disposition of a returned write.
            let out = self.state.retire_completed(ticket, completion)?;
            self.withdraw();
            return Ok(out);
        }
        let out = self.state.complete(ticket, clocks, snapshot, completion)?;
        if self.work() == Work::Held
            && self.home().is_none()
            && !self.uncertain()
            && self
                .registration_for(ticket.binding(), snapshot)
                .is_some_and(|via| via != auto::Registration::Wait)
        {
            self.held = Some((ticket, snapshot.current));
        }
        if let Some(value) = candidate {
            self.candidate = Some(value);
        }
        if let Some((apn, profile)) = built {
            if self
                .pending()
                .is_some_and(|t| t.effect() == Effect::ClaimAttach)
            {
                self.active = apn;
                self.prepared = profile;
            } else if apn.is_none() {
                // A fresh negative lookup supersedes the earlier APN, even
                // when there is no initial profile and hence no claim.
                self.active = None;
            }
        }
        self.finish(out)
    }

    fn finish(&mut self, out: Update) -> Result<Update, Error> {
        match out.home {
            HomeChange::Clear => self.active = None,
            HomeChange::Publish(home) => {
                let (candidate, apn) = self.candidate.take().ok_or(Error::WrongState)?;
                if home != candidate {
                    self.active = None;
                    return Err(Error::Stale);
                }
                self.active = apn;
            }
            HomeChange::None => {}
        }
        if !matches!(
            self.pending().map(Ticket::effect),
            Some(Effect::ClaimPair(_))
        ) {
            self.candidate = None;
        }
        if !matches!(
            self.pending().map(Ticket::effect),
            Some(Effect::ClaimAttach | Effect::Submit(_))
        ) {
            self.prepared = None;
        }
        Ok(out)
    }

    /// Immediately before dispatch, spend the first recheck on this ticket.
    /// A failed rebuild also spends it, so changing inputs back cannot rearm it.
    pub fn authorize(
        &mut self,
        ticket: Ticket,
        clocks: Clocks,
        snapshot: Snapshot,
        check: Recheck<'_>,
    ) -> Result<Permit<'_>, Error> {
        self.require_ticket(ticket)?;
        if self.lost(snapshot) {
            // The adapter still owes one rejection, which returns the
            // cancellation and withdrawal update to the MM owner.
            self.retiring = true;
            self.active = None;
            self.candidate = None;
            self.prepared = None;
            return Err(Error::Stale);
        }
        match (ticket.effect(), check) {
            (Effect::Begin, Recheck::Begin(cut)) => self
                .state
                .authorize(ticket, clocks, snapshot, auto::Recheck::Begin(cut))
                .then_some(Permit::Begin)
                .ok_or(Error::Rejected),
            (Effect::Begin, Recheck::FreshBegin(checked)) => {
                let (previous, current) = checked.cuts();
                self.state
                    .authorize(
                        ticket,
                        clocks,
                        snapshot,
                        auto::Recheck::FreshBegin { previous, current },
                    )
                    .then_some(Permit::Begin)
                    .ok_or(Error::Rejected)
            }
            (Effect::Submit(expected), Recheck::Submit(inputs)) => {
                let home = self.home().ok_or(Error::WrongState)?;
                let prepared = self.prepared.as_ref().ok_or(Error::WrongState)?;
                let rebuilt = inputs.select(home.as_str(), true);
                let same_selection = inputs.initial.confirms(prepared.revision.as_ref())
                    && self
                        .active
                        .as_ref()
                        .zip(rebuilt.apn.as_ref())
                        .is_some_and(|(a, b)| a.fields() == b.fields());
                let check = auto::Recheck::Submit {
                    profile: prepared.token,
                    original: &prepared.bytes,
                    rebuilt: rebuilt.body.as_ref().map_or(&[], |body| body.as_slice()),
                    same_selection: same_selection && prepared.token == expected,
                };
                if !self.state.authorize(ticket, clocks, snapshot, check) {
                    if !same_selection {
                        self.active = None;
                    }
                    return Err(Error::Rejected);
                }
                Ok(Permit::Submit(&prepared.bytes))
            }
            _ => Err(Error::Protocol),
        }
    }

    /// Return the active witness only while this generation is bound.
    pub fn card(&self) -> Option<auto::CardKey> {
        self.owner
            .filter(|_| !self.retiring)
            .and_then(|_| self.state.card())
    }

    /// Inform the shared owner whether it must keep the common home-reader
    /// window free. A claim or a pending resolution also owns that window.
    pub fn reading_home(&self) -> bool {
        self.fallback.is_some()
            || self.uncertain()
            || self.work() == Work::Reading
            || self.pending().is_some_and(|t| {
                matches!(
                    t.effect(),
                    Effect::Inspect
                        | Effect::ClaimLookup
                        | Effect::Begin
                        | Effect::Poll
                        | Effect::Restore(_)
                        | Effect::ClaimPair(_)
                )
            })
    }

    /// Publish only a generation-checked result from mm-sim-state. Keep the
    /// secondary identity separate from the serving network and SIM1.
    pub fn begin_fallback(
        &mut self,
        binding: Binding,
        now: Clocks,
        s: Snapshot,
    ) -> Result<Option<Fallback>, Error> {
        self.require(binding)?;
        if self.lost(s) || self.card() != Some(s.current.key()) {
            return Err(Error::Stale);
        }
        if self.work() != Work::Held
            || self.home().is_some()
            || self.reading_home()
            || self.pending().is_some()
            || !s.quiet(now)
            || self
                .registration_for(binding, s)
                .is_none_or(|via| s.guard(s.current.key(), now, via, false) != Gate::Open)
        {
            return Ok(None);
        }
        let Some((original, observed)) = self.held.take() else {
            return Ok(None);
        };
        if observed != s.current {
            return Err(Error::Stale);
        }
        if now.boottime_ns < original.issued_ns() {
            self.held = Some((original, observed));
            return Err(Error::Stale);
        }
        let request = Fallback {
            original,
            observed,
            requested: now,
        };
        self.fallback = Some(request);
        Ok(Some(request))
    }

    /// The caller attests that the identity owner's paired result was
    /// delivered for this exact request. No raw SIM data is accepted.
    /// A terminal failure, timeout or unknown network spends the opportunity.
    pub fn complete_fallback(
        &mut self,
        request: Fallback,
        now: Clocks,
        s: Snapshot,
        answer: Option<Home>,
        inputs: super::Inputs<'_>,
    ) -> Result<Update, Error> {
        self.require(request.binding())?;
        if self.fallback != Some(request) {
            return Err(Error::Stale);
        }
        self.fallback = None;
        if self.lost(s) {
            return self.interrupt(request.binding());
        }
        if s.current != request.observed || self.registration_for(request.binding(), s).is_none() {
            return Err(Error::Stale);
        }
        let elapsed = now
            .monotonic_ns
            .checked_sub(request.requested.monotonic_ns)
            .ok_or(Error::Stale)?;
        let boot = now
            .boottime_ns
            .checked_sub(request.requested.boottime_ns)
            .ok_or(Error::Stale)?;
        if elapsed > 10_000_000_000 || boot.abs_diff(elapsed) >= auto::MAX_CLOCK_DRIFT_NS {
            return Err(Error::Timeout);
        }
        let Some(home) = answer else {
            return Ok(Update::default());
        };
        let apn = inputs
            .select(home.as_str(), false)
            .apn
            .ok_or(Error::Rejected)?;
        let (kind, name, user, password) = apn.fields();
        if !user.is_empty()
            || !password.is_empty()
            || Apn::new(kind, name, user, password).is_err()
            || !inputs.networks()?.known(home.as_str())
        {
            return Err(Error::Rejected);
        }
        let update = self.state.accept_fallback(request.original, now, s, home)?;
        self.candidate = Some((home, Some(apn)));
        self.finish(update)
    }

    /// A flight-mode transition or wake discontinuity ends the uninterrupted
    /// CS interval even when the owner has no new registration sample.
    pub fn interrupt_registration(&mut self, binding: Binding) -> Result<(), Error> {
        self.require(binding)?;
        self.state.interrupt_registration();
        self.held = None;
        self.fallback = None;
        Ok(())
    }

    pub fn policy_changed(&mut self, clocks: Clocks) -> Result<Update, Error> {
        let out = self.state.policy_changed(clocks)?;
        self.finish(out)
    }

    /// Only a separate, conclusive observation may clear this barrier.
    /// See `State::give_up`.
    pub fn give_up(&mut self, ticket: Ticket) -> Result<Update, Error> {
        let out = self.state.give_up(ticket)?;
        self.finish(out)
    }

    pub fn reconcile(&mut self, ticket: Ticket, outcome: auto::Outcome) -> Result<Update, Error> {
        let out = self.state.reconcile(ticket, outcome)?;
        self.finish(out)
    }
}
