use super::*;

impl Service {
    /// Read the route after refresh_worker has intersected the published
    /// registration with private readiness for the same worker generation.
    pub fn ims_start_ready(&self, owner: Binding) -> Result<bool, Error> {
        self.lane(owner).map(Lane::can_dial)
    }

    /// Admission is shared by MM and the authority adapter. Choose the worker
    /// only from the object's own binding, never from a current preference.
    pub fn prepare<'a>(
        &mut self,
        b: &mut Backend,
        owner: Binding,
        serial: u64,
        now_ns: u64,
        request: impl Into<Request<'a>>,
    ) -> Result<Update<'a>, Error> {
        let lane = self.begin_request(b, owner, serial, now_ns)?;
        self.prepare_admitted(b, owner, lane, request.into())
    }

    pub(super) fn begin_request(
        &mut self,
        b: &Backend,
        owner: Binding,
        serial: u64,
        now_ns: u64,
    ) -> Result<Lane, Error> {
        let lane = self.check(b, owner, now_ns)?;
        if serial <= self.last_serial {
            return Err(Error::Stale);
        }
        self.last_serial = serial;
        Ok(lane)
    }

    pub(super) fn prepare_admitted<'a>(
        &mut self,
        b: &mut Backend,
        owner: Binding,
        lane: Lane,
        request: Request<'a>,
    ) -> Result<Update<'a>, Error> {
        let serial = self.last_serial;
        let now_ns = self.now;
        let req = match request {
            Request::ListCalls => {
                return Ok(Update {
                    calls: Some(self.list(b, owner)?),
                    ..Update::done(owner, serial)
                })
            }
            Request::Automatic(op) => {
                if !self.available() || !lane.ready || lane.stopped {
                    return Err(Error::WrongState);
                }
                match op {
                    Automatic::EnableMulti if !self.multi || lane.enable_issued || lane.multi => {
                        return Err(Error::WrongState)
                    }
                    Automatic::Busy if !lane.busy_due => return Err(Error::Stale),
                    _ => (),
                }
                self.can_issue(b)?;
                let token = self.token(owner, serial, Operation::Automatic(op))?;
                let lane = &mut self.lanes[owner.slot as usize];
                match op {
                    Automatic::EnableMulti => lane.enable_issued = true,
                    Automatic::Busy => lane.busy_due = false,
                }
                return Ok(self.issue(token, false));
            }
            Request::Fallback { candidate, allowed } => {
                if self.candidate != Some(candidate)
                    || candidate.binding != owner
                    || phase(b, candidate.id)? != Phase::Dialing
                {
                    return Err(Error::Stale);
                }
                if !allowed || !self.fallback_allowed(b, candidate) {
                    b.call_observed(owner, candidate.id, Phase::Ended, Reason::Failed)?;
                    self.candidate = None;
                    return Ok(Update {
                        audio_changed: true,
                        ..Update::done(owner, serial)
                    });
                }
                self.can_issue(b)?;
                let token = self.token(owner, serial, Operation::Fallback(candidate))?;
                self.candidate = None;
                return Ok(self.issue(token, false));
            }
            Request::SendDtmf { call, tones } => {
                // Every member hears the one channel to the server.
                let call = match self.dialog.as_ref().and_then(Dialog::speaker) {
                    Some(speaker) if self.conference_member(call) => speaker,
                    _ => call,
                };
                self.tone_allowed(b, owner, call)?;
                return Ok(Update {
                    intent: Some(Intent::Tone {
                        binding: owner,
                        serial,
                        call,
                        tones,
                    }),
                    ..Update::default()
                });
            }
            Request::Join(id) => return self.request_join(b, owner, serial, id),
            Request::Voice(v) => v,
        };
        use cs::Request::*;
        // The native dispatcher may already hold a journalled ticket.
        // Never reinterpret a claimed CS ticket as a new IMS request after
        // a registration change.
        let prior = if let Submit(t) = req {
            if t.owner() != owner || t.action() == Action::Send {
                return Err(Error::InvalidArgs);
            }
            b.check_voice_submission(t, now_ns)?;
            if self.cs.pending(t.object()) && t.action() == Action::Start || self.flight.is_some() {
                return Err(Error::InProgress);
            }
            Some(t)
        } else {
            None
        };
        let target = match req {
            Start(id) | Answer(id) | Hangup(id) | Delete(id) | SetHeld(id, _) => Some(id),
            Submit(t) => Some(t.object()),
            _ => None,
        };
        if let Some(id) = target {
            let o = b.object(id)?;
            if o.owner != owner {
                return Err(Error::InvalidArgs);
            }
            self.voice_lane(b, id)?;
            let current = phase(b, id)?;
            if current == Phase::Ended {
                match req {
                    Delete(_) => {
                        b.delete(owner, id)?;
                        self.finishes.retain(|f| f.id != id);
                    }
                    Hangup(_) => (),
                    _ => return Err(Error::WrongState),
                }
                return Ok(Update::done(owner, serial));
            }
            if matches!(req, Start(_)) && matches!(current, Phase::Dialing | Phase::Alerting) {
                if o.direction != a22x_telephony::backend::Direction::Outgoing
                    || self.current_call(b, owner)? != Some(id)
                {
                    return Err(Error::WrongState);
                }
                return Ok(Update::done(owner, serial));
            }
        }
        let aside = match req {
            SetHeld(..) | HoldAndAccept | HangupAndAccept => true,
            Answer(id) => phase(b, id)? == Phase::Waiting,
            _ => false,
        };
        if aside && self.emergency_talk(b, owner) {
            return Err(Error::WrongState);
        }
        if matches!(req, HangupAll) && !current(b).is_some_and(|(o, _)| o == owner) {
            return Ok(Update::done(owner, serial));
        }
        if let Some(c) = self.candidate {
            if c.binding == owner
                && target.is_none_or(|id| id == c.id)
                && matches!(req, Delete(_) | Hangup(_) | HangupAll)
            {
                b.reserve(2)?;
                b.call_observed(owner, c.id, Phase::Ended, Reason::Ended)?;
                if matches!(req, Delete(_)) {
                    b.delete(owner, c.id)?
                }
                self.candidate = None;
                return Ok(Update {
                    audio_changed: true,
                    ..Update::done(owner, serial)
                });
            }
            return Err(Error::InProgress);
        }
        if let Some(d) = self.dialog.as_ref() {
            if d.owner != owner {
                return Err(Error::WrongState);
            }
            if !self.available() || lane.stopped {
                return Err(Error::WrongState);
            }
            if matches!(req, Start(_)) && !d.grouped() && phase(b, d.primary)? != Phase::Draft {
                return Err(Error::WrongState);
            }
            if d.grouped() {
                if let Create(raw) = req {
                    return self.create_added(b, owner, serial, raw);
                }
                if let Some(update) = self.request_added(b, owner, serial, req)? {
                    return Ok(update);
                }
                return self.multi_request(b, owner, serial, req);
            }
            let action = match req {
                Start(_) => Action::Start,
                Submit(t) => t.action(),
                Answer(_) => Action::Answer,
                Hangup(_) | Delete(_) | HangupAll => Action::Hangup,
                CallWaitingQuery => return Err(Error::Unsupported),
                _ => return Err(Error::WrongState),
            };
            let id = d.primary;
            if target.is_some_and(|i| i != id) {
                return Err(Error::WrongState);
            }
            if action == Action::Answer && phase(b, id)? != Phase::Incoming {
                return Err(Error::WrongState);
            }
            if let Some(old) = d.attempt {
                if action != Action::Hangup || old.action() == Action::Hangup {
                    return Err(if old.action() == action && now_ns < old.deadline() {
                        Error::InProgress
                    } else {
                        Error::WrongState
                    });
                }
            }
            if action == Action::Hangup && phase(b, id)? == Phase::Draft {
                return Err(Error::WrongState);
            }
            let ticket = if let Some(t) = prior {
                t
            } else if let Some(p) = self.flight {
                let Operation::Single(t) = p.token.operation else {
                    return Err(Error::InProgress);
                };
                if !p.answering || p.uncertain || action != Action::Hangup || t.object() != id {
                    return Err(Error::InProgress);
                }
                b.supersede_answer(t, now_ns)?
            } else {
                let a22x_telephony::backend::Start::Submit(t) = b.begin(id, action, now_ns)? else {
                    return Err(Error::WrongState);
                };
                t
            };
            self.dialog.as_mut().ok_or(Error::Protocol)?.attempt = Some(ticket);
            let token = self.token(owner, serial, Operation::Single(ticket))?;
            return Ok(self.issue(token, matches!(req, Delete(_))));
        }
        if self.flight.is_some() {
            return Err(Error::InProgress);
        }
        let start = match req {
            Start(id) => Some(id),
            Submit(t) if t.action() == Action::Start => Some(t.object()),
            _ => None,
        };
        if let Some(id) = start {
            if lane.can_dial()
                && self.available()
                && !self.gate.ims_owns_voice
                && b.in_service(owner)
            {
                let t = if let Some(t) = prior {
                    t
                } else {
                    self.can_issue(b)?;
                    let a22x_telephony::backend::Start::Submit(t) =
                        b.begin(id, Action::Start, now_ns)?
                    else {
                        return Ok(Update::done(owner, serial));
                    };
                    t
                };
                let mut d = Dialog::new(owner, id, Some(serial));
                d.attempt = Some(t);
                self.dialog = Some(d);
                let token = self.token(owner, serial, Operation::Single(t))?;
                return Ok(self.issue(token, false));
            }
        }
        self.gate_cs();
        match self.cs.prepare(b, owner, serial, now_ns, req)? {
            cs::Intent::Created(id) => Ok(Update {
                created: Some(id),
                announce: [Some(id), None],
                audio_changed: true,
                ..Update::done(owner, serial)
            }),
            cs::Intent::Noop => Ok(Update {
                audio_changed: true,
                ..Update::done(owner, serial)
            }),
            intent => Ok(Update {
                cancel_tones: if matches!(intent, cs::Intent::Manage(_)) {
                    self.active(b).map(|p| p.1)
                } else {
                    None
                },
                intent: Some(Intent::Cs(intent)),
                audio_changed: true,
                ..Update::default()
            }),
        }
    }

    pub(super) fn can_issue(&self, b: &Backend) -> Result<(), Error> {
        if self.flight.is_some() || b.unresolved().is_some() || self.cs.uncertain().is_some() {
            Err(Error::InProgress)
        } else {
            Ok(())
        }
    }

    pub(super) fn token(
        &self,
        binding: Binding,
        serial: u64,
        operation: Operation,
    ) -> Result<Token, Error> {
        let deadline_ns = match operation {
            Operation::Single(t) => t.deadline(),
            _ => self.now.checked_add(WINDOW).ok_or(Error::Protocol)?,
        };
        Ok(Token {
            binding,
            serial,
            operation,
            deadline_ns,
        })
    }
    pub(super) fn issue<'a>(&mut self, token: Token, delete: bool) -> Update<'a> {
        let affected = match token.operation {
            Operation::Single(t) => [Some(t.object()), None],
            Operation::Fallback(c) => [Some(c.id), None],
            Operation::Add { id } => [
                Some(id),
                self.dialog
                    .as_ref()
                    .and_then(|d| d.group.iter().flatten().next())
                    .map(|l| l.id),
            ],
            Operation::Multi { .. } | Operation::Join { .. } | Operation::DropAll => self
                .dialog
                .as_ref()
                .map(|d| d.group.map(|leg| leg.map(|l| l.id)))
                .unwrap_or_default(),
            Operation::Automatic(_) => [None; 2],
        };
        self.flight = Some(Pending {
            token,
            affected,
            taken: false,
            uncertain: false,
            replied: false,
            answering: false,
            receive_worker: None,
            delete,
        });
        let intent = if matches!(token.operation, Operation::Fallback(_)) {
            Intent::CsFallback(token)
        } else {
            Intent::Ims(token)
        };
        Update {
            intent: Some(intent),
            ..Update::default()
        }
    }

    fn fallback_allowed(&self, b: &Backend, c: Candidate) -> bool {
        self.available()
            && !self.gate.ims_owns_voice
            && self.dialog.is_none()
            && self
                .lane(c.binding)
                .is_ok_and(|l| l.cs && !l.stopped && l.ending.is_none())
            && b.line(c.binding.slot).state.registered()
            && self.visible(b, c.binding, c.id)
            && phase(b, c.id) == Ok(Phase::Dialing)
    }

    fn preflight(&mut self, b: &Backend, t: Token, now: u64) -> Result<Lane, Error> {
        let l = self.check(b, t.binding, now)?;
        if !self
            .flight
            .is_some_and(|p| p.token == t && !p.taken && !p.uncertain)
        {
            return Err(Error::Stale);
        }
        if now >= t.deadline_ns {
            return Err(Error::Timeout);
        }
        if !self.available() || l.stopped {
            return Err(Error::WrongState);
        }
        if !matches!(t.operation, Operation::Single(_)) && b.unresolved().is_some() {
            return Err(Error::InProgress);
        }
        Ok(l)
    }
    /// Borrow the destination from the native backend only for this one write.
    pub fn take_ims<'a>(
        &mut self,
        b: &'a Backend,
        t: Token,
        now_ns: u64,
    ) -> Result<ims::Command<'a>, Error> {
        let l = self.preflight(b, t, now_ns)?;
        if !l.ready {
            return Err(Error::WrongState);
        }
        self.check_group_flight(t)?;
        let cmd = match t.operation {
            Operation::Single(ticket) => {
                b.check_voice_submission(ticket, now_ns)?;
                // A first Active leg may have turned the original dialog
                // into a group while a single-call release was queued.
                // Never reinterpret that release as a group command.
                if !self.dialog.as_ref().is_some_and(|d| {
                    d.owner == t.binding
                        && d.primary == ticket.object()
                        && d.attempt == Some(ticket)
                        && !d.grouped()
                }) {
                    return Err(Error::Stale);
                }
                match ticket.action() {
                    Action::Start if l.can_dial() && !self.gate.ims_owns_voice => {
                        ims::Command::Dial(&b.object(ticket.object())?.number)
                    }
                    Action::Answer => ims::Command::Answer,
                    Action::Hangup => ims::Command::Hangup,
                    _ => return Err(Error::WrongState),
                }
            }
            Operation::Automatic(Automatic::EnableMulti) => ims::Command::EnableMulti,
            Operation::Automatic(Automatic::Busy) => ims::Command::Busy,
            Operation::Multi { action, key } => {
                self.check_multi(b, l, key, action)?;
                ims::Command::Multi { action, key }
            }
            Operation::Add { id }
                if self.addition_reserved(t) && self.addition_ready(b, t.binding, id) =>
            {
                ims::Command::DialLeg(&b.object(id)?.number)
            }
            Operation::Join { id } => {
                self.check_join(b, l, t, id)?;
                // The owner of the operator's settings puts the address in.
                // Without it the client refuses to write the line.
                ims::Command::Join("")
            }
            Operation::DropAll
                if l.multi
                    && self
                        .dialog
                        .as_ref()
                        .is_some_and(|d| d.grouped() && !d.draining) =>
            {
                ims::Command::DropAll
            }
            _ => return Err(Error::WrongState),
        };
        self.flight.as_mut().ok_or(Error::Stale)?.taken = true;
        Ok(cmd)
    }
    pub fn take_fallback<'a>(
        &mut self,
        b: &'a Backend,
        t: Token,
        now_ns: u64,
    ) -> Result<&'a str, Error> {
        self.preflight(b, t, now_ns)?;
        let Operation::Fallback(c) = t.operation else {
            return Err(Error::InvalidArgs);
        };
        if !self.fallback_allowed(b, c) {
            return Err(Error::WrongState);
        }
        let number = &b.object(c.id)?.number;
        self.flight.as_mut().ok_or(Error::Stale)?.taken = true;
        Ok(number)
    }

    /// Synchronous adapter for an owner-supplied, bounded ims-runtime submit.
    /// The callback journals and authorizes before writing. Its Err means
    /// definite refusal before a write. Entered writes must return a Receipt,
    /// even for short or failed writes (Delivery::Unknown).
    pub fn dispatch_ims(
        &mut self,
        b: &mut Backend,
        t: Token,
        now_ns: u64,
        submit: impl FnOnce(Binding, u64, ims::Command<'_>) -> Result<ims::Receipt, Error>,
    ) -> Result<Update<'static>, Error> {
        self.dispatch_ims_timed(b, t, now_ns, || Ok(now_ns), submit)
    }

    /// Sample BOOTTIME again after the owner has returned a pipe receipt.
    /// A sleep can cross the ticket deadline inside submit. A missing or
    /// reversed clock cannot prove that the command was never written.
    pub fn dispatch_ims_timed(
        &mut self,
        b: &mut Backend,
        t: Token,
        now_ns: u64,
        stamp: impl FnOnce() -> Result<u64, Error>,
        submit: impl FnOnce(Binding, u64, ims::Command<'_>) -> Result<ims::Receipt, Error>,
    ) -> Result<Update<'static>, Error> {
        self.dispatch_ims_kept(b, t, now_ns, stamp, || false, submit)
    }

    /// `unsent` is asked only after a refusal. True is the owner's proof
    /// that a Start has not reached the pipe, and gives the draft back: the
    /// error is returned and the same object can be started again.
    pub fn dispatch_ims_kept(
        &mut self,
        b: &mut Backend,
        t: Token,
        now_ns: u64,
        stamp: impl FnOnce() -> Result<u64, Error>,
        unsent: impl FnOnce() -> bool,
        submit: impl FnOnce(Binding, u64, ims::Command<'_>) -> Result<ims::Receipt, Error>,
    ) -> Result<Update<'static>, Error> {
        let cmd = self.take_ims(b, t, now_ns)?;
        match submit(t.binding, t.serial, cmd) {
            Ok(receipt) => match stamp() {
                Ok(at) if at >= now_ns => self.delivered(b, t, at, receipt),
                _ => self.handoff(b, t, Outcome::Unknown),
            },
            Err(error) if unsent() && self.withdraw_start(b, t).is_ok() => Err(error),
            Err(error) => {
                let mut u = self.handoff(b, t, Outcome::Rejected)?;
                if let Some(reply) = u.reply.as_mut() {
                    reply.result = Err(error)
                }
                Ok(u)
            }
        }
    }

    /// The same for a Start on the circuit path, on the owner's word that
    /// the driver has got nothing.
    pub fn withdraw_circuit_start(&mut self, b: &mut Backend, t: Ticket) -> Result<(), Error> {
        if self.flight.is_some() || self.dialog.is_some() || self.fallback_live.is_some() {
            return Err(Error::Stale);
        }
        self.cs.withdraw_start(b, t)
    }

    /// The only call of this line over IMS, while its INVITE has no answer.
    /// Never one for help: it does not go over IMS.
    pub fn unanswered(&self, b: &Backend, owner: Binding) -> Option<Id> {
        let d = self.dialog.as_ref().filter(|d| d.owner == owner)?;
        let open = d.dial.is_some()
            && d.preinvite
            && !d.active
            && !d.grouped()
            && self.flight.is_none()
            && self.candidate.is_none()
            && self.lane(owner).is_ok_and(|l| l.ending.is_none())
            && phase(b, d.primary) == Ok(Phase::Dialing);
        let number = &b.object(d.primary).ok()?.number;
        (open && !emergency(b, owner, number)).then_some(d.primary)
    }

    /// Asked anew in every turn. None takes it back for this line only.
    pub fn expect_retry(&mut self, owner: Binding, call: Option<Id>) {
        match call {
            Some(id) => self.retry = Some((owner, id)),
            None => {
                self.retry.take_if(|(line, _)| *line == owner);
            }
        }
    }

    fn withdraw_start(&mut self, b: &mut Backend, t: Token) -> Result<(), Error> {
        let Operation::Single(ticket) = t.operation else {
            return Err(Error::Stale);
        };
        let ours = self
            .flight
            .is_some_and(|p| p.token == t && !p.uncertain && !p.replied && !p.answering)
            && self.dialog.as_ref().is_some_and(|d| {
                d.owner == t.binding
                    && d.primary == ticket.object()
                    && d.attempt == Some(ticket)
                    && d.dial == Some(t.serial)
                    && d.preinvite
                    && !d.active
                    && !d.grouped()
            });
        if !ours || ticket.action() != Action::Start {
            return Err(Error::Stale);
        }
        b.withdraw_start(ticket)?;
        self.dialog = None;
        self.flight = None;
        Ok(())
    }

    /// Convert one independently attributed IMS pipe delivery into a MM result.
    pub fn delivered(
        &mut self,
        b: &mut Backend,
        token: Token,
        now_ns: u64,
        receipt: ims::Receipt,
    ) -> Result<Update<'static>, Error> {
        if receipt.key.binding != token.binding
            || receipt.serial != Some(token.serial)
            || matches!(token.operation, Operation::Fallback(_))
        {
            return Err(Error::Stale);
        }
        let outcome = match receipt.delivery {
            ims::Delivery::Written => Outcome::Confirmed,
            ims::Delivery::Unknown => Outcome::Unknown,
        };
        self.observe(b, token.binding, now_ns, Event::Handoff { token, outcome })
    }

    pub(super) fn handoff(
        &mut self,
        b: &mut Backend,
        t: Token,
        outcome: Outcome,
    ) -> Result<Update<'static>, Error> {
        let p = self.flight.filter(|p| p.token == t).ok_or(Error::Stale)?;
        if (!p.taken && outcome != Outcome::Rejected)
            || (p.answering && outcome != Outcome::Unknown)
            || (p.uncertain && outcome == Outcome::Unknown)
        {
            return Err(Error::Stale);
        }
        let owner = t.binding;
        let mut u = Update::default();
        let late = self.now >= t.deadline_ns && !p.uncertain;
        let result = if late {
            Err(Error::Timeout)
        } else {
            match outcome {
                Outcome::Confirmed => Ok(()),
                Outcome::Rejected => Err(Error::Rejected),
                Outcome::Unknown => Err(Error::Timeout),
            }
        };
        if !p.replied {
            u.reply = Some(cs::Reply {
                binding: owner,
                serial: t.serial,
                result,
            })
        }
        if outcome == Outcome::Unknown {
            if let Operation::Single(ticket) = t.operation {
                if b.finish(ticket, Outcome::Unknown, self.now) != Err(Error::Timeout) {
                    return Err(Error::Stale);
                }
            }
            if let Some(d) = self.dialog.as_mut().filter(|d| d.owner == owner) {
                d.preinvite = false
            }
            // The worker may already have switched or dropped the active
            // leg. Never carry the rest of an existing DTMF queue across
            // that uncertainty, even when no new request is admitted.
            if let Some((line, id)) = self.active(b) {
                if line == owner && p.affected.contains(&Some(id)) {
                    u.cancel_tones = Some(id);
                    u.audio_changed = true;
                }
            }
            if t.operation == Operation::Automatic(Automatic::Busy) {
                // This worker's caller cannot be presented any more.
                u.missed = self.missed_worker(owner);
            }
            self.flight = Some(Pending {
                uncertain: true,
                replied: true,
                ..p
            });
            return Ok(u);
        }
        let accepted = outcome == Outcome::Confirmed;
        match t.operation {
            Operation::Single(ticket) => {
                if b.unresolved() != Some(ticket) {
                    return Err(Error::Stale);
                }
                b.reserve(2)?;
                if late {
                    if b.finish(ticket, Outcome::Unknown, self.now) != Err(Error::Timeout) {
                        return Err(Error::Stale);
                    }
                    if let Some(d) = self.dialog.as_mut() {
                        d.preinvite = false
                    }
                }
                let stopped = self.lanes[owner.slot as usize].stopped;
                if !stopped && accepted && ticket.action() == Action::Answer {
                    self.flight = Some(Pending {
                        answering: true,
                        replied: true,
                        uncertain: late || p.uncertain,
                        ..p
                    });
                    return Ok(u);
                }
                // A late pipe delivery after worker loss does not prove
                // media activation. Release only this exact native fence.
                let outcome = if stopped && ticket.action() == Action::Answer {
                    Outcome::Rejected
                } else {
                    outcome
                };
                let result = if p.uncertain || late {
                    b.reconcile(ticket, outcome)
                } else {
                    b.finish(ticket, outcome, self.now)
                };
                if !matches!(result, Ok(()) | Err(Error::Rejected)) {
                    return Err(result.unwrap_err());
                }
                if stopped && phase(b, ticket.object())? != Phase::Ended {
                    b.call_observed(owner, ticket.object(), Phase::Ended, Reason::Failed)?;
                    u.cancel_tones = Some(ticket.object());
                    self.dialog = None;
                }
                if ticket.action() == Action::Start && !accepted {
                    self.dialog = None
                }
                if ticket.action() == Action::Hangup && accepted {
                    let d = self.dialog.take().ok_or(Error::Protocol)?;
                    self.lanes[owner.slot as usize].ending = (!stopped).then_some(Ending {
                        id: Some(ticket.object()),
                        serial: t.serial,
                        dial: d.dial,
                        active: d.active,
                    });
                    if p.delete {
                        b.delete(owner, ticket.object())?
                    }
                    u.cancel_tones = Some(ticket.object());
                }
                u.audio_changed = true;
            }
            Operation::Automatic(Automatic::Busy) if accepted => {
                self.lanes[owner.slot as usize].ending = Some(Ending {
                    id: None,
                    serial: t.serial,
                    dial: None,
                    active: false,
                });
                u.missed = self.missed_worker(owner);
            }
            Operation::Automatic(Automatic::EnableMulti) if accepted => {
                self.lanes[owner.slot as usize].enable_serial = Some(t.serial);
            }
            Operation::Automatic(_) => (),
            Operation::Multi { .. } | Operation::Join { .. } | Operation::DropAll if accepted => {
                self.group_written(b, p, &mut u)?
            }
            Operation::Multi { .. } | Operation::Join { .. } | Operation::DropAll => (),
            Operation::Add { .. } => self.added_written(b, t, accepted, &mut u)?,
            Operation::Fallback(c) => {
                if accepted {
                    self.fallback_live = Some((owner, c.id));
                    self.gate_cs();
                    let _ = self.cs.observe(b, owner, self.now, cs::Event::Tick)?;
                } else {
                    b.call_observed(owner, c.id, Phase::Ended, Reason::Failed)?
                }
                u.audio_changed = true;
            }
        }
        self.flight = None;
        Ok(u)
    }
}
