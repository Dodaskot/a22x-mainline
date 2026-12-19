use super::{
    evidence::Gate, Apn, Binding, Clocks, Completion, Control, Effect, Error, Home, Inputs,
    Outcome, Permit, Recheck, Slot, Snapshot, Ticket, Update,
};
use apn_core::INITIAL_PROFILE_LEN;

mod explicit;
pub use explicit::Explicit;

const RETRY_NS: u64 = 60_000_000_000;

#[derive(Clone, Copy, Eq, PartialEq)]
struct Owner {
    binding: Binding,
    run_ns: u64,
    card_event: u32,
}
impl Owner {
    fn matches(self, s: Snapshot) -> bool {
        self.run_ns == s.run_ns && self.card_event == s.card_event
    }
}

#[derive(Eq, PartialEq)]
struct Wanted {
    name: Box<str>,
    kind: u8,
    reopen: bool,
}

struct Prepared {
    wanted: Wanted,
    body: Option<[u8; INITIAL_PROFILE_LEN]>,
    control: Control,
    revision: Option<std::sync::Weak<()>>,
    explicit: bool,
}
struct Initial {
    home: Home,
    name: Box<str>,
    revision: u32,
    policy: Option<std::sync::Weak<()>>,
}

fn select(
    owner: Owner,
    inputs: Inputs<'_>,
    home: Home,
    s: Snapshot,
    control: Control,
    explicit: Option<Explicit<'_>>,
) -> Option<Prepared> {
    if let Some(policy) = explicit {
        return policy.prepare(owner, inputs, s, control);
    }
    if inputs.override_exists {
        return None;
    }
    let selected = inputs.select(home.as_str(), true);
    let apn = selected.apn?;
    let (kind, name, user, password) = apn.fields();
    // The automatic path never takes ownership of a manual or credentialed profile.
    if !user.is_empty() || !password.is_empty() || Apn::new(kind, name, "", "").is_err() {
        return None;
    }
    Some(Prepared {
        wanted: Wanted {
            kind,
            name: name.into(),
            reopen: s.session,
        },
        control,
        body: selected.body,
        revision: inputs.initial.revision(),
        explicit: false,
    })
}

/// Retain this instance across subscriptions. Losing a generation cannot
/// discharge an uncertain Set or Submit. All deadlines use CLOCK_BOOTTIME.
#[derive(Default)]
pub struct Service {
    owner: Option<Owner>,
    generation: u64,
    serial: u64,
    clocks: Clocks,
    home: Option<Home>,
    pending: Option<Ticket>,
    prepared: Option<Prepared>,
    dispatched: bool,
    unresolved: Option<Ticket>,
    last: Option<(Wanted, u64)>,
    initial: Option<Initial>,
    deadline: Option<u64>,
}

impl Service {
    pub fn binding(&self) -> Option<Binding> {
        self.owner.map(|o| o.binding)
    }
    pub fn pending(&self) -> Option<Ticket> {
        self.pending
    }
    pub fn initial_pending(&self) -> bool {
        self.initial.is_some()
    }
    pub fn unresolved(&self) -> Option<Ticket> {
        self.unresolved
    }
    pub fn uncertain(&self) -> bool {
        self.unresolved.is_some()
    }
    pub fn deadline_ns(&self) -> Option<u64> {
        self.deadline
    }

    pub fn bind(
        &mut self,
        binding: Binding,
        run_ns: u64,
        card_event: u32,
    ) -> Result<Update, Error> {
        let owner = Owner {
            binding,
            run_ns,
            card_event,
        };
        if self.owner == Some(owner) {
            return Ok(Update::default());
        }
        if binding.slot != Slot::One
            || binding.generation <= self.generation
            || run_ns == 0
            || card_event == 0
        {
            return Err(Error::Stale);
        }
        let out = self.forget();
        self.owner = Some(owner);
        self.generation = binding.generation;
        Ok(out)
    }

    fn require(&self, binding: Binding) -> Result<Owner, Error> {
        self.owner
            .filter(|o| o.binding == binding)
            .ok_or(Error::Stale)
    }
    fn advance(&mut self, clocks: Clocks) -> Result<(), Error> {
        if clocks.monotonic_ns < self.clocks.monotonic_ns
            || clocks.boottime_ns < self.clocks.boottime_ns
        {
            return Err(Error::Stale);
        }
        self.clocks = clocks;
        Ok(())
    }
    fn forget(&mut self) -> Update {
        let cancel = self.pending.take();
        if self.dispatched {
            self.unresolved = cancel
        }
        self.dispatched = false;
        self.home = None;
        self.last = None;
        self.initial = None;
        self.prepared = None;
        self.deadline = None;
        Update {
            cancel,
            ticket: None,
        }
    }

    pub fn interrupt(&mut self, binding: Binding) -> Result<Update, Error> {
        self.require(binding)?;
        self.owner = None;
        Ok(self.forget())
    }

    fn issue(&mut self, owner: Owner, effect: Effect) -> Result<Update, Error> {
        self.serial = self.serial.checked_add(1).ok_or(Error::TooMany)?;
        let ticket = Ticket {
            binding: owner.binding,
            run_ns: owner.run_ns,
            card_event: owner.card_event,
            serial: self.serial,
            issued_ns: self.clocks.boottime_ns,
            effect,
        };
        self.pending = Some(ticket);
        self.deadline = None;
        Ok(Update {
            ticket: Some(ticket),
            cancel: None,
        })
    }

    /// The caller invokes this on each real poll or policy change. A delayed
    /// retry limits only the same APN line, including the reopen bit.
    pub fn observe(
        &mut self,
        binding: Binding,
        clocks: Clocks,
        s: Snapshot,
    ) -> Result<Update, Error> {
        let owner = self.require(binding)?;
        self.advance(clocks)?;
        if !owner.matches(s) {
            return self.interrupt(binding);
        }
        if !s.ready || !s.received || s.home.is_none() {
            return Ok(self.forget());
        }
        if self.home.is_some() && self.home != s.home {
            return self.interrupt(binding);
        }
        self.home = s.home;
        if self.uncertain() || self.pending.is_some() {
            return Ok(Update::default());
        }
        self.issue(owner, Effect::Build)
    }

    fn gate(&mut self, s: Snapshot) -> bool {
        if !s.idle.allows() {
            return false;
        }
        match s.legacy.map(|l| l.gate(self.clocks.monotonic_ns)) {
            Some(Gate::Open) => return true,
            Some(Gate::Done) => self.initial = None,
            Some(Gate::Until(t)) => self.delay(t),
            _ => {}
        }
        false
    }
    fn delay(&mut self, monotonic_ns: u64) {
        self.deadline = self
            .clocks
            .boottime_ns
            .checked_add(monotonic_ns.saturating_sub(self.clocks.monotonic_ns));
    }
    fn build(
        &mut self,
        owner: Owner,
        s: Snapshot,
        inputs: Inputs<'_>,
        control: Option<Control>,
        explicit: Option<Explicit<'_>>,
    ) -> Result<Update, Error> {
        let home = self.home.ok_or(Error::Stale)?;
        let noop = Ok(Update::default());
        if self
            .initial
            .as_ref()
            .is_some_and(|todo| !inputs.initial.confirms(todo.policy.as_ref()))
        {
            self.initial = None;
        }
        let Some(control) = control else {
            if inputs.override_exists || inputs.select(home.as_str(), false).apn.is_none() {
                self.initial = None
            }
            return noop;
        };
        let Some(p) = select(owner, inputs, home, s, control, explicit) else {
            self.initial = None;
            return noop;
        };
        if p.control.pending() {
            return noop;
        }
        let w = &p.wanted;
        let effect = if p.control.same(w.kind, &w.name) {
            let Some(todo) = self.initial.as_ref() else {
                return noop;
            };
            if todo.home != home
                || todo.name != w.name
                || !p.control.confirms(todo.revision)
                || p.body.is_none()
            {
                self.initial = None;
                return noop;
            }
            if !self.gate(s) {
                return noop;
            }
            Effect::Submit
        } else {
            self.initial = None;
            if let Some((line, at)) = &self.last {
                if line == w && self.clocks.monotonic_ns - *at < RETRY_NS {
                    self.delay(at.saturating_add(RETRY_NS));
                    return noop;
                }
            }
            Effect::Set
        };
        let out = self.issue(owner, effect)?;
        self.prepared = Some(p);
        Ok(out)
    }

    /// Before dispatch, repeat the complete policy and control read. An error
    /// consumes this permit attempt. No callback is required on rejection.
    pub fn authorize(
        &mut self,
        ticket: Ticket,
        clocks: Clocks,
        s: Snapshot,
        check: Recheck<'_>,
    ) -> Result<Permit<'_>, Error> {
        self.authorize_with(ticket, clocks, s, check, None, |_, _, _, _| false)
    }

    fn authorize_with(
        &mut self,
        ticket: Ticket,
        clocks: Clocks,
        s: Snapshot,
        check: Recheck<'_>,
        explicit: Option<Explicit<'_>>,
        approve: impl FnOnce(Ticket, u32, &Apn<'_>, bool) -> bool,
    ) -> Result<Permit<'_>, Error> {
        if self.pending != Some(ticket) || self.dispatched {
            return Err(Error::Stale);
        }
        if ticket.effect == Effect::Build {
            return Err(Error::Protocol);
        }
        let owner = self.require(ticket.binding)?;
        self.pending = None;
        let mut original = self.prepared.take().ok_or(Error::WrongState)?;
        self.advance(clocks)?;
        if !owner.matches(s) || s.home != self.home || !s.received || !s.ready {
            self.owner = None;
            let _ = self.forget();
            return Err(Error::Stale);
        }
        let home = self.home.ok_or(Error::Stale)?;
        let rebuilt = select(owner, check.inputs, home, s, check.control, explicit);
        if !check.inputs.initial.confirms(original.revision.as_ref())
            || !rebuilt.as_ref().is_some_and(|p| {
                p.explicit == original.explicit
                    && p.wanted == original.wanted
                    && p.control == original.control
                    && p.body == original.body
            })
        {
            self.initial = None;
            return Err(Error::Rejected);
        }
        if ticket.effect == Effect::Submit {
            if !self.gate(s) {
                return Err(Error::Rejected);
            }
            self.initial = None;
        } else {
            let w = &original.wanted;
            if let Some(policy) = explicit {
                let apn = Apn::new(w.kind, &w.name, "", "")?;
                if !approve(ticket, policy.revision, &apn, w.reopen) {
                    return Err(Error::Rejected);
                }
            }
            self.last = Some((
                Wanted {
                    name: w.name.clone(),
                    kind: w.kind,
                    reopen: w.reopen,
                },
                clocks.monotonic_ns,
            ));
            // No initial ticket may be generated for an epoch-aware interface.
            if original.control.next().is_none() {
                original.body = None
            }
        }
        self.pending = Some(ticket);
        self.prepared = Some(original);
        self.dispatched = true;
        let p = self.prepared.as_ref().ok_or(Error::WrongState)?;
        match ticket.effect {
            Effect::Set => Ok(Permit::Set {
                apn: Apn::new(p.wanted.kind, &p.wanted.name, "", "")?,
                reopen: p.wanted.reopen,
            }),
            Effect::Submit => Ok(Permit::Submit(p.body.as_ref().ok_or(Error::WrongState)?)),
            Effect::Build => Err(Error::Protocol),
        }
    }

    pub fn complete(
        &mut self,
        ticket: Ticket,
        clocks: Clocks,
        result: Completion<'_>,
        s: Snapshot,
    ) -> Result<Update, Error> {
        self.complete_with(ticket, clocks, result, s, None)
    }

    fn complete_with(
        &mut self,
        ticket: Ticket,
        clocks: Clocks,
        result: Completion<'_>,
        s: Snapshot,
        explicit: Option<Explicit<'_>>,
    ) -> Result<Update, Error> {
        if self.pending != Some(ticket) {
            return Err(Error::Stale);
        }
        let owner = self.require(ticket.binding)?;
        self.advance(clocks)?;
        let outcome = match (ticket.effect, &result) {
            (Effect::Build, Completion::Build { .. }) => None,
            (Effect::Set, Completion::Set(out)) | (Effect::Submit, Completion::Submitted(out))
                if self.dispatched =>
            {
                Some(*out)
            }
            (_, Completion::Failed) => self.dispatched.then_some(Outcome::Unknown),
            _ => return Err(Error::Protocol),
        };
        self.pending = None;
        self.dispatched = false;
        let prepared = self.prepared.take();
        if outcome == Some(Outcome::Unknown) {
            self.unresolved = Some(ticket)
        }
        if !owner.matches(s) || s.home != self.home || !s.ready || !s.received {
            self.owner = None;
            return Ok(self.forget());
        }
        if let Completion::Build { inputs, control } = result {
            return self.build(owner, s, inputs, control, explicit);
        }
        if ticket.effect == Effect::Set && outcome == Some(Outcome::Confirmed) {
            let p = prepared.ok_or(Error::WrongState)?;
            if let (Some(revision), Some(home), Some(_)) =
                (p.control.next(), self.home, p.body.as_ref())
            {
                self.initial = Some(Initial {
                    home,
                    name: p.wanted.name,
                    revision,
                    policy: p.revision,
                })
            }
        }
        Ok(Update::default())
    }

    /// Reconciliation requires an independent conclusive receipt for this
    /// exact operation. It never schedules a speculative initial submit.
    pub fn reconcile(&mut self, ticket: Ticket, outcome: Outcome) -> Result<(), Error> {
        if self.unresolved != Some(ticket) {
            return Err(Error::Stale);
        }
        if outcome == Outcome::Unknown {
            return Err(Error::WrongState);
        }
        self.unresolved = None;
        Ok(())
    }
}
