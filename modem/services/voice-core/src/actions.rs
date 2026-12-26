use super::*;
use a22x_telephony::{
    backend::{Reason, Start},
    subscription::{LineState, Selection},
};

/// Without a card some more numbers count, as on every phone.
fn help_number(backend: &Backend, owner: Binding, number: &str) -> bool {
    wire::emergency(number, backend.line(owner.slot).state != LineState::Absent)
}

impl State {
    /// Validate the exact unacknowledged CS write against the current owner,
    /// roster and gate. The transport must consume it once and journal it.
    /// A pending native Answer may already have been written.
    pub fn check_write(
        &self,
        backend: &Backend,
        now_ns: u64,
        intent: &Intent,
    ) -> Result<(), Error> {
        if now_ns < self.now {
            return Err(Error::Protocol);
        }
        if !self.gate.available() {
            return Err(Error::WrongState);
        }
        let owner = self.binding.ok_or(Error::Stale)?;
        let current = backend.objects().filter_map(|o| match o.state {
            ObjectState::Call(phase, _) if phase != Phase::Ended => Some((o.owner, o.id, phase)),
            _ => None,
        });
        if backend.line(owner.slot).owner != owner
            || !self
                .legs
                .iter()
                .flatten()
                .map(|l| (owner, l.id, l.phase))
                .eq(current)
        {
            return Err(Error::Stale);
        }
        match intent {
            Intent::Submit {
                binding,
                serial,
                ticket,
            } => {
                if *binding != owner
                    || ticket.owner() != owner
                    || !self.flight.is_some_and(|p| {
                        p.ticket == *ticket && p.serial == *serial && !p.uncertain && !p.answered
                    })
                {
                    return Err(Error::Stale);
                }
                backend.check_voice_submission(*ticket, now_ns)?;
                if let Some(until) = ticket.cs_answer_until() {
                    let (_, ring) = self.confirmed_mt(owner, ticket.object())?;
                    if ring
                        .observed_ns
                        .checked_add(a22x_telephony::backend::CS_LIST_NS)
                        != Some(until)
                    {
                        return Err(Error::WrongState);
                    }
                }
                if ticket.action() == Action::Start
                    && !self.route(owner, &backend.object(ticket.object())?.number, false)
                {
                    return Err(Error::WrongState);
                }
                Ok(())
            }
            Intent::Manage(c) => {
                if c.binding != owner {
                    return Err(Error::Stale);
                }
                if backend.unresolved().is_some() {
                    return Err(Error::InProgress);
                }
                self.manager.check_change(self.live(), c, now_ns, self.gate)
            }
            _ => Err(Error::InvalidArgs),
        }
    }

    /// serial is a strictly increasing MM operation number, independent of
    /// Ticket::serial(). Capture the gate and line immediately before calling.
    pub fn prepare(
        &mut self,
        backend: &mut Backend,
        binding: Binding,
        serial: u64,
        now_ns: u64,
        request: Request<'_>,
    ) -> Result<Intent, Error> {
        self.time(now_ns)?;
        self.check(backend, binding)?;
        if serial <= self.serial {
            return Err(Error::Stale);
        }
        self.serial = serial;
        self.sync(backend)?;

        use Request::*;
        if let Create(raw) = request {
            let number = wire::normalize(raw)?;
            if self.binding.is_some() || self.flight.is_some() {
                return Err(Error::InProgress);
            }
            let help =
                (self.gate.flight || self.gate.limited) && help_number(backend, binding, &number);
            let ahead = (help || self.gate.moving)
                && backend.line(binding.slot).state == LineState::Searching
                || help && backend.helps(binding);
            // Which way it goes is asked at its Start.
            if !self.gate.available() || !ahead && !self.route(binding, &number, true) {
                return Err(Error::WrongState);
            }
            let id = if ahead {
                backend.create_ahead(binding, number)?
            } else {
                backend.create_call(Selection::Explicit(binding.slot), number)?
            };
            self.sync(backend)?;
            return Ok(Intent::Created(id));
        }
        let target = match request {
            Submit(t) => {
                if t.owner() != binding || t.action() == Action::Send {
                    return Err(Error::InvalidArgs);
                }
                Some(t.object())
            }
            Start(id) | Answer(id) | Hangup(id) | Delete(id) | SetHeld(id, _) => Some(id),
            _ => None,
        };
        if let Some(id) = target {
            let object = backend.object(id)?;
            if object.owner != binding {
                return Err(Error::InvalidArgs);
            }
            let ObjectState::Call(phase, _) = object.state else {
                return Err(Error::InvalidArgs);
            };
            if phase == Phase::Ended {
                return match request {
                    Hangup(_) => Ok(Intent::Noop),
                    Delete(_) => {
                        backend.delete(binding, id)?;
                        Ok(Intent::Noop)
                    }
                    _ => Err(Error::WrongState),
                };
            }
        }
        if matches!(request, HangupAll) && (self.binding != Some(binding) || self.manager.closing())
        {
            return Ok(Intent::Noop);
        }
        if matches!(request, CallWaitingQuery) {
            return Err(Error::Unsupported);
        }
        if self.binding != Some(binding) {
            return Err(Error::WrongState);
        }

        match request {
            Submit(ticket) => self.submit(backend, ticket, serial, false, false),
            Start(id) => {
                let l = self.leg(id).ok_or(Error::NotFound)?;
                if l.direction != Direction::Outgoing {
                    return Err(Error::WrongState);
                }
                if matches!(l.phase, Phase::Dialing | Phase::Alerting) {
                    return Ok(Intent::Noop);
                }
                if l.phase != Phase::Draft {
                    return Err(Error::WrongState);
                }
                // A definite admission failure releases the draft before any
                // ticket. An attempted handoff or an IMS-owned call never does.
                let number = &backend.object(id)?.number;
                let help = self.helping(backend, binding, number);
                if (!self.gate.available()
                    || !(backend.line(binding.slot).state.registered() || help)
                    || !self.route(binding, number, true))
                    && !self.gate.ims_owns_voice
                    && l.attempt.is_none()
                    && backend.unresolved().is_none()
                {
                    backend.refuse_draft(binding, id)?;
                    self.sync(backend)?;
                    return Err(Error::WrongState);
                }
                if !self.route(binding, number, false) {
                    return Err(Error::WrongState);
                }
                self.direct(backend, id, Action::Start, serial, false, false)
            }
            Answer(id) => {
                let l = self.leg(id).ok_or(Error::NotFound)?;
                if l.direction != Direction::Incoming {
                    return Err(Error::WrongState);
                }
                match l.phase {
                    Phase::Waiting => {
                        self.manage(backend, binding, serial, Manage::HoldAndAccept, false)
                    }
                    Phase::Incoming if self.live().lone().is_some() => {
                        self.direct(backend, id, Action::Answer, serial, false, false)
                    }
                    _ => Err(Error::WrongState),
                }
            }
            Hangup(id) | Delete(id) => self.release(
                backend,
                binding,
                id,
                serial,
                matches!(request, Delete(_)),
                false,
            ),
            HangupAll => {
                let live = self.live();
                if live.0[1].is_some() {
                    let target = live
                        .get(Phase::Waiting)
                        .or_else(|| live.get(Phase::Held))
                        .ok_or(Error::WrongState)?;
                    self.release(backend, binding, target.id, serial, false, true)
                } else {
                    let id = self.legs[0].ok_or(Error::WrongState)?.id;
                    self.release(backend, binding, id, serial, false, false)
                }
            }
            SetHeld(id, held) => {
                let l = self.leg(id).ok_or(Error::NotFound)?;
                if !matches!(l.phase, Phase::Active | Phase::Held) || !self.can_hold() {
                    return Err(Error::WrongState);
                }
                if held == (l.phase == Phase::Held) {
                    return Ok(Intent::Noop);
                }
                self.manage(backend, binding, serial, Manage::HoldAndAccept, false)
            }
            HoldAndAccept => self.manage(backend, binding, serial, Manage::HoldAndAccept, false),
            HangupAndAccept => {
                self.manage(backend, binding, serial, Manage::ReleaseAndAccept, false)
            }
            CallWaitingQuery | Create(_) => Err(Error::Unsupported),
        }
    }

    fn release(
        &mut self,
        backend: &mut Backend,
        binding: Binding,
        id: Id,
        serial: u64,
        delete: bool,
        all: bool,
    ) -> Result<Intent, Error> {
        let l = *self.leg(id).ok_or(Error::NotFound)?;
        if l.phase == Phase::Draft {
            if l.attempt.is_some() || backend.unresolved().is_some_and(|t| t.object() == id) {
                return Err(Error::WrongState);
            }
            backend.reserve(1 + usize::from(delete))?;
            backend.call_observed(binding, id, Phase::Ended, Reason::Ended)?;
            if delete {
                backend.delete(binding, id)?;
            }
            self.sync(backend)?;
            return Ok(Intent::Noop);
        }
        if self.live().0[1].is_some() {
            let op = if l.phase == Phase::Waiting {
                Manage::DropWaiting
            } else {
                Manage::Release(l.ident.ok_or(Error::WrongState)?)
            };
            return self.manage(backend, binding, serial, op, all);
        }
        // The only allowed replacement of a live ticket is one confirmed
        // Answer handoff followed by a release of that exact incoming object.
        if let Some(p) = self
            .flight
            .filter(|p| p.ticket.object() == id && p.answered && !p.uncertain)
        {
            if !self.gate.available() {
                return Err(Error::WrongState);
            }
            let t = backend.supersede_answer(p.ticket, self.now)?;
            self.flight = None;
            return self.submit(backend, t, serial, delete, false);
        }
        self.direct(backend, id, Action::Hangup, serial, delete, false)
    }

    fn manage(
        &mut self,
        backend: &Backend,
        binding: Binding,
        serial: u64,
        operation: Manage,
        all: bool,
    ) -> Result<Intent, Error> {
        if !self.multi {
            return Err(Error::Unsupported);
        }
        if !self.gate.available() {
            return Err(Error::WrongState);
        }
        if self.flight.is_some() || backend.unresolved().is_some() {
            return Err(Error::InProgress);
        }
        let change = Change {
            binding,
            serial,
            operation,
        };
        self.manager
            .begin(self.live(), &change, self.now, self.gate, all)?;
        Ok(Intent::Manage(change))
    }

    fn admit(&self, id: Id, action: Action) -> Result<(), Error> {
        if !self.gate.available() {
            return Err(Error::WrongState);
        }
        let leg = self.leg(id).ok_or(Error::NotFound)?;
        match (action, leg.direction, leg.phase) {
            (Action::Start, Direction::Outgoing, Phase::Draft) => (),
            (Action::Answer, Direction::Incoming, Phase::Incoming)
                if self.live().lone().is_some() => {}
            (Action::Hangup, _, phase)
                if roster::is_live(phase) && self.live().lone().is_some() => {}
            _ => return Err(Error::WrongState),
        }
        if let Some(prior) = leg.attempt {
            if action != Action::Hangup || prior.action == Action::Hangup {
                return Err(if action == prior.action && self.now < prior.deadline {
                    Error::InProgress
                } else {
                    Error::WrongState
                });
            }
        }
        if self.flight.is_some() {
            return Err(Error::InProgress);
        }
        Ok(())
    }

    fn confirmed_mt(&self, owner: Binding, id: Id) -> Result<(CsIncoming, Ringing), Error> {
        let leg = self.leg(id).ok_or(Error::WrongState)?;
        let origin = leg.origin.ok_or(Error::WrongState)?;
        let ring = leg.ringing.ok_or(Error::WrongState)?;
        let cursor = self.cursors[owner.slot as usize];
        if self.binding != Some(owner)
            || owner.slot != Slot::Two
            || cursor.generation != owner.generation
            || cursor.sequence != ring.sequence
            || origin.object() != id
            || leg.ident.is_none()
            || leg.phase != Phase::Incoming
            || leg.direction != Direction::Incoming
            || self.live().lone().is_none()
        {
            return Err(Error::WrongState);
        }
        Ok((origin, ring))
    }

    /// This line has no network, and none is there. The number is for help.
    fn helping(&self, backend: &Backend, owner: Binding, number: &str) -> bool {
        self.gate.limited
            && (backend.line(owner.slot).state == LineState::Searching || backend.helps(owner))
            && help_number(backend, owner, number)
    }

    pub(super) fn direct(
        &mut self,
        backend: &mut Backend,
        id: Id,
        action: Action,
        serial: u64,
        delete: bool,
        replied: bool,
    ) -> Result<Intent, Error> {
        self.admit(id, action)?;
        let owner = self.binding.ok_or(Error::WrongState)?;
        if action == Action::Answer && backend.line(owner.slot).state == LineState::Searching {
            let (origin, ring) = self.confirmed_mt(owner, id)?;
            let ticket =
                backend.begin_cs_answer(origin, ring.sequence, ring.observed_ns, self.now)?;
            return self.submit(backend, ticket, serial, delete, replied);
        }
        let help =
            action == Action::Start && self.helping(backend, owner, &backend.object(id)?.number);
        let start = if help {
            backend.begin_ahead(id, self.now)?
        } else {
            backend.begin(id, action, self.now)?
        };
        match start {
            Start::Submit(ticket) => self.submit(backend, ticket, serial, delete, replied),
            Start::AlreadyStarted => Ok(Intent::Noop),
        }
    }

    fn submit(
        &mut self,
        backend: &Backend,
        ticket: Ticket,
        serial: u64,
        delete: bool,
        replied: bool,
    ) -> Result<Intent, Error> {
        backend.check_voice_submission(ticket, self.now)?;
        if ticket.action() == Action::Start
            && !self.route(
                ticket.owner(),
                &backend.object(ticket.object())?.number,
                false,
            )
        {
            return Err(Error::WrongState);
        }
        self.admit(ticket.object(), ticket.action())?;
        let leg = self.leg_mut(ticket.object()).ok_or(Error::NotFound)?;
        leg.attempt = Some(Attempt {
            action: ticket.action(),
            deadline: ticket.deadline(),
        });
        self.flight = Some(Pending {
            ticket,
            serial,
            delete,
            uncertain: false,
            answered: false,
            replied,
        });
        Ok(Intent::Submit {
            binding: ticket.owner(),
            serial,
            ticket,
        })
    }
}
