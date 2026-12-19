use super::*;
use crate::{
    roster::{Call, Edit, Proof},
    wire::{Rows, Signal},
};
use a22x_telephony::backend::{Reason, MAX_OBJECTS};

impl State {
    pub fn observe(
        &mut self,
        backend: &mut Backend,
        binding: Binding,
        now_ns: u64,
        event: Event<'_>,
    ) -> Result<Update, Error> {
        self.observe_with_roster(backend, binding, now_ns, event, &mut |_| {})
    }

    /// Requests audio once after every successfully applied table, before
    /// testing for a confirmed survivor. Invalid or stale tables do neither.
    pub fn observe_with_roster(
        &mut self,
        backend: &mut Backend,
        binding: Binding,
        now_ns: u64,
        event: Event<'_>,
        on_roster: &mut dyn FnMut(RosterEvent),
    ) -> Result<Update, Error> {
        self.time(now_ns)?;
        if let Event::Receipt { ticket, outcome } = event {
            if ticket.owner() != binding {
                return Err(Error::Stale);
            }
            if backend.line(binding.slot).owner != binding {
                // A late receipt can only retire the old generation's fence.
                if self.flight.is_some_and(|p| p.ticket == ticket)
                    && backend.unresolved() == Some(ticket)
                {
                    let _ = backend.reconcile(ticket, outcome);
                    if backend.unresolved() != Some(ticket) {
                        self.flight = None;
                    }
                }
                return Err(Error::Stale);
            }
        }
        self.check(backend, binding)?;
        self.sync(backend)?;
        let before = self.legs;
        let mut u = Update::default();
        if let Event::Frame(frame) = event {
            let cursor = &mut self.cursors[binding.slot as usize];
            if frame.sequence <= cursor.sequence {
                return Err(Error::Stale);
            }
            cursor.sequence = frame.sequence;
        }
        if self.binding.is_some_and(|owner| owner != binding) {
            return Err(Error::WrongState);
        }

        match event {
            Event::Receipt { ticket, outcome } => self.receipt(backend, ticket, outcome, &mut u)?,
            Event::Frame(frame) => {
                if !self.gate.available() {
                    return Err(Error::WrongState);
                }
                self.frame(backend, binding, frame, &mut u, on_roster)?;
            }
            Event::Management { serial, outcome } => {
                let first = self.manager.handoff(serial, outcome)?;
                u.reply = first.then_some(Reply {
                    binding,
                    serial,
                    result: match outcome {
                        Outcome::Confirmed => Ok(()),
                        Outcome::Rejected => Err(Error::Rejected),
                        Outcome::Unknown => Err(Error::Timeout),
                    },
                });
                if outcome == Outcome::Rejected {
                    self.ask(binding, &mut u);
                }
            }
            Event::SecVerdict { sequence, code } => {
                self.verdict(binding, Some(sequence), code, &mut u)?;
            }
            Event::ReadFailed { token } => self.manager.read_failed(token, self.now)?,
            Event::Tick => {
                if let Some(p) = self
                    .flight
                    .filter(|p| !p.uncertain && p.ticket.deadline() <= now_ns)
                {
                    self.receipt(backend, p.ticket, Outcome::Unknown, &mut u)?;
                }
                for l in self.legs.iter_mut().flatten() {
                    if l.announce.is_some_and(|t| t <= now_ns) {
                        l.announce = None;
                        u.announce(l.id);
                    }
                }
                if let Some(serial) = self.manager.expired(now_ns) {
                    u.reply = Some(Reply {
                        binding,
                        serial,
                        result: Err(Error::Timeout),
                    });
                }
                if self.gate.available() {
                    u.intent = self
                        .manager
                        .tick(binding, self.live(), now_ns)
                        .map(Intent::Read);
                }
            }
        }
        self.sync(backend)?;
        self.transitions(before, &mut u);
        Ok(u)
    }

    fn verdict(
        &mut self,
        binding: Binding,
        sequence: Option<u64>,
        code: u16,
        u: &mut Update,
    ) -> Result<(), Error> {
        let pending = self.manager.unanswered();
        self.manager.verdict(sequence, code != 0x8000)?;
        if code != 0x8000 {
            u.reply = pending.map(|serial| Reply {
                binding,
                serial,
                result: Err(Error::Rejected),
            });
            self.ask(binding, u);
        }
        Ok(())
    }

    fn transitions(&self, before: [Option<Leg>; 2], u: &mut Update) {
        let mut out = u.transitions.iter_mut();
        for old in before.iter().flatten() {
            let next = self.leg(old.id).map_or(Phase::Ended, |l| l.phase);
            if old.phase != next {
                if let Some(slot) = out.next() {
                    *slot = Some(Transition {
                        id: old.id,
                        before: Some(old.phase),
                        after: next,
                    });
                }
            }
        }
        for leg in self.legs.iter().flatten() {
            if !before.iter().flatten().any(|old| old.id == leg.id) {
                if let Some(slot) = out.next() {
                    *slot = Some(Transition {
                        id: leg.id,
                        before: None,
                        after: leg.phase,
                    });
                }
            }
        }
        if let [Some(a), Some(b)] = u.transitions {
            if a.after == Phase::Active && b.before.is_some() {
                u.transitions.swap(0, 1);
            }
        }
    }

    fn receipt(
        &mut self,
        backend: &mut Backend,
        ticket: Ticket,
        outcome: Outcome,
        u: &mut Update,
    ) -> Result<(), Error> {
        let p = self
            .flight
            .as_mut()
            .filter(|p| p.ticket == ticket)
            .ok_or(Error::Stale)?;
        if backend.unresolved() != Some(ticket) || p.answered && outcome != Outcome::Unknown {
            return Err(Error::Stale);
        }
        let serial = p.serial;
        let replied = p.replied;
        let late = !p.uncertain && self.now >= ticket.deadline();
        if late && outcome != Outcome::Unknown {
            // Do not discard the only exact receipt when the scheduler wakes
            // after both the deadline and delivery of the handoff result.
            let _ = self.finish(backend, Outcome::Unknown)?;
        }
        let result = if ticket.action() == Action::Answer && outcome == Outcome::Confirmed {
            // A successful submission is not an ACTIVE indication.
            let p = self.flight.as_mut().ok_or(Error::Stale)?;
            p.answered = true;
            p.replied = true;
            Ok(())
        } else {
            self.finish(backend, outcome)?
        };
        if !replied {
            u.reply = Some(Reply {
                binding: ticket.owner(),
                serial,
                result: if late { Err(Error::Timeout) } else { result },
            });
        }
        Ok(())
    }

    /// The outer error describes invalid evidence. An inner error is the one
    /// terminal reply for this MM request. A timeout preserves its ticket.
    fn finish(
        &mut self,
        backend: &mut Backend,
        outcome: Outcome,
    ) -> Result<Result<(), Error>, Error> {
        let p = self.flight.as_mut().ok_or(Error::Stale)?;
        let t = p.ticket;
        if p.delete && outcome == Outcome::Confirmed {
            backend.reserve(2)?;
        }
        let result = if p.uncertain {
            backend.reconcile(t, outcome)
        } else {
            backend.finish(t, outcome, self.now)
        };
        match result {
            Err(Error::Timeout) => {
                p.uncertain = true;
                p.replied = true;
            }
            Ok(()) | Err(Error::Rejected) => {
                let delete = p.delete;
                self.flight = None;
                if result.is_ok() && delete {
                    backend.delete(t.owner(), t.object())?;
                }
            }
            Err(other) => return Err(other),
        }
        Ok(result)
    }

    fn ask(&mut self, owner: Binding, u: &mut Update) {
        if self.gate.available() && u.intent.is_none() {
            u.intent = self
                .manager
                .ask(owner, self.live(), self.now, true)
                .map(Intent::Read);
        }
    }

    fn announce(&mut self, id: Id, u: &mut Update) {
        if self.leg_mut(id).and_then(|l| l.announce.take()).is_some() {
            u.announce(id);
        }
    }

    fn frame(
        &mut self,
        backend: &mut Backend,
        owner: Binding,
        frame: Frame<'_>,
        u: &mut Update,
        on_roster: &mut dyn FnMut(RosterEvent),
    ) -> Result<(), Error> {
        let live = self.live();
        match frame.signal()? {
            Signal::Incoming if self.binding.is_none() => {
                let origin = backend.incoming_cs(owner, frame.sequence)?;
                self.sync(backend)?;
                let at = self.now.saturating_add(manage::ANNOUNCE);
                let leg = self.leg_mut(origin.object()).ok_or(Error::Protocol)?;
                leg.origin = Some(origin);
                leg.announce = Some(at);
                self.ask(owner, u);
            }
            Signal::Incoming if self.multi => {
                self.manager.incoming();
                self.ask(owner, u);
            }
            Signal::Refresh if self.multi => self.ask(owner, u),
            Signal::List(table) if live.first().is_some() => {
                self.list(backend, owner, frame.sequence, &table, u, on_roster)?
            }
            Signal::Status { ident, code } if live.first().is_some() => {
                let target = live
                    .0
                    .into_iter()
                    .flatten()
                    .find(|t| t.ident == Some(ident))
                    .or_else(|| live.lone().filter(|t| t.ident.is_none()));
                let Some(t) = target else {
                    self.ask(owner, u);
                    return Ok(());
                };
                if code == 4 {
                    self.terminal_or_active(backend, owner, t.id, Phase::Ended)?;
                    self.announce(t.id, u);
                    self.sync(backend)?;
                    self.manager.changed(self.live(), false, self.now);
                    if live.0[1].is_some() {
                        self.ask(owner, u);
                    }
                } else if live.0[1].is_some()
                    || self.manager.switching()
                    || matches!(t.phase, Phase::Held | Phase::Waiting)
                {
                    self.ask(owner, u);
                } else if code == 3 {
                    self.terminal_or_active(backend, owner, t.id, Phase::Active)?;
                } else if t.phase == Phase::Dialing {
                    backend.call_observed(owner, t.id, Phase::Alerting, Reason::Started)?;
                } else {
                    self.ask(owner, u);
                }
            }
            Signal::Dial(code) if code != 0x8000 => {
                if let Some(t) = live.get(Phase::Dialing) {
                    backend.call_observed(owner, t.id, Phase::Ended, Reason::Failed)?;
                }
            }
            Signal::Manage(code) if self.manager.switching() => {
                self.verdict(owner, None, code, u)?;
            }
            Signal::Tone(code) => u.tone_refused = code != 0x8000,
            _ => (),
        }
        Ok(())
    }

    fn terminal_or_active(
        &mut self,
        backend: &mut Backend,
        owner: Binding,
        id: Id,
        phase: Phase,
    ) -> Result<(), Error> {
        if self
            .flight
            .is_some_and(|p| p.ticket.object() == id && p.answered)
        {
            backend.reserve(2)?;
            let outcome = if phase == Phase::Active {
                Outcome::Confirmed
            } else {
                Outcome::Rejected
            };
            // A late network indication first expires the native deadline.
            // Reconcile only the very same written Answer ticket.
            if let Err(Error::Timeout) = self.finish(backend, outcome)? {
                let _ = self.finish(backend, outcome)?;
            }
        }
        let reason = if phase == Phase::Ended {
            Reason::Ended
        } else {
            Reason::Accepted
        };
        backend.call_observed(owner, id, phase, reason)
    }

    fn snapshot<'a>(&self, backend: &'a Backend) -> Result<[Option<Call<'a>>; 2], Error> {
        let mut calls = [None; 2];
        for (i, l) in self
            .legs
            .iter()
            .flatten()
            .filter(|l| roster::is_live(l.phase))
            .enumerate()
        {
            calls[i] = Some(Call {
                id: l.id,
                direction: l.direction,
                phase: l.phase,
                ident: l.ident,
                number: &backend.object(l.id)?.number,
            });
        }
        Ok(calls)
    }

    fn list(
        &mut self,
        backend: &mut Backend,
        owner: Binding,
        sequence: u64,
        table: &Rows<'_>,
        u: &mut Update,
        on_roster: &mut dyn FnMut(RosterEvent),
    ) -> Result<(), Error> {
        let live = self.live();
        let solicited = match self.manager.solicited(live) {
            Ok(valid) => valid,
            Err(Error::Stale) => {
                if live.lone().is_some() {
                    self.ask(owner, u);
                }
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        let [first, second] = self.snapshot(backend)?;
        let a = first.ok_or(Error::WrongState)?;
        let calls = [a, second.unwrap_or(a)];
        let proof = Proof {
            solicited,
            managing: self.manager.switching(),
            multi: self.multi,
        };
        let plan = roster::plan(&calls[..1 + usize::from(second.is_some())], table, proof)?;
        // Two states plus two possible number changes. A validated
        // HangupAll survivor may also require the two-slot begin reserve.
        backend.reserve(4 + 2 * usize::from(self.manager.closing()))?;
        for edit in plan.edits() {
            self.validate_edit(backend, owner, edit)?;
        }
        for edit in plan.edits() {
            match edit.id {
                Some(id) => {
                    let old = self.leg(id).ok_or(Error::Protocol)?.phase;
                    if old != edit.phase {
                        if matches!(edit.phase, Phase::Active | Phase::Ended) {
                            self.terminal_or_active(backend, owner, id, edit.phase)?;
                        } else {
                            backend.call_observed(owner, id, edit.phase, edit.reason)?;
                        }
                    }
                    if !edit.number.is_empty() {
                        backend.call_number(owner, id, edit.number.into_string())?;
                    }
                    let observed_ns = self.now;
                    let leg = self.leg_mut(id).ok_or(Error::Protocol)?;
                    leg.ident = edit.ident;
                    // The plan validated the whole roster, including direction,
                    // modem ID and caller number if known. A later frame, even
                    // a malformed one, advances the cursor and voids this proof.
                    leg.ringing = (edit.phase == Phase::Incoming
                        && leg.attempt.is_none()
                        && leg.ident.is_some())
                    .then_some(Ringing {
                        sequence,
                        observed_ns,
                    });
                    if edit.phase != Phase::Ended {
                        self.announce(id, u);
                    }
                }
                None => {
                    let id =
                        backend.incoming_waiting(owner, sequence, edit.number.into_string())?;
                    self.sync(backend)?;
                    self.leg_mut(id).ok_or(Error::Protocol)?.ident = edit.ident;
                    u.announce(id);
                }
            }
        }
        let recheck = self.manager.applied(self.now);
        // sync can drop the manager with the last ended leg. Preserve the
        // pre-change flags for the one audio batch even in that case.
        let (switching, closing) = (self.switching(), self.closing());
        self.sync(backend)?;
        let live = self.live();
        u.roster_applied = true;
        on_roster(RosterEvent::Audio(CsAudio {
            binding: owner,
            calls: live.0.map(|target| target.map(|t| (t.id, t.phase))),
            switching,
            closing,
        }));
        let survivor = self.manager.changed(live, solicited, self.now);
        on_roster(RosterEvent::Changed {
            binding: owner,
            switching: self.switching(),
            closing: self.closing(),
        });
        if let Some((id, serial)) = survivor {
            u.intent = Some(self.direct(backend, id, Action::Hangup, serial, false, true)?);
        } else if recheck && self.live().lone().is_some()
            || self.manager.closing() && !self.manager.switching()
        {
            // An unsolicited table can race the first scheduled read. The
            // survivor still needs a fresh, solicited inventory witness.
            self.ask(owner, u);
        }
        Ok(())
    }

    fn validate_edit(
        &self,
        backend: &Backend,
        owner: Binding,
        edit: Edit<'_>,
    ) -> Result<(), Error> {
        use Phase::*;
        let Some(id) = edit.id else {
            if backend.objects().count() >= MAX_OBJECTS {
                return Err(Error::TooMany);
            }
            if !backend.line(owner.slot).state.registered() {
                return Err(Error::WrongState);
            }
            if backend.unresolved().is_some() && !self.flight.is_some_and(|p| p.answered) {
                return Err(Error::InProgress);
            }
            return Ok(());
        };
        let old = self.leg(id).ok_or(Error::NotFound)?.phase;
        if old == edit.phase {
            return Ok(());
        }
        if backend.unresolved().is_some_and(|t| t.object() == id)
            && !self
                .flight
                .is_some_and(|p| p.answered && matches!(edit.phase, Active | Ended))
        {
            return Err(Error::InProgress);
        }
        if matches!(
            (old, edit.phase),
            (_, Ended)
                | (Dialing | Alerting, Dialing | Alerting)
                | (Dialing | Alerting | Incoming | Waiting | Held, Active)
                | (Dialing | Alerting | Incoming | Waiting | Active, Held)
                | (Waiting, Incoming)
                | (Incoming, Waiting)
        ) {
            Ok(())
        } else {
            Err(Error::WrongState)
        }
    }
}
