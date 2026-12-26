use super::*;

impl Service {
    /// Each operation is attributed to one binding, including timer callbacks.
    pub fn observe(
        &mut self,
        b: &mut Backend,
        owner: Binding,
        now_ns: u64,
        event: Event<'_>,
    ) -> Result<Update<'static>, Error> {
        self.observe_with_roster(b, owner, now_ns, event, &mut |_| {})
    }

    /// The callback sees an atomic audio request followed by the result of
    /// roster management. Keep all physical writes outside the callback.
    pub fn observe_with_roster(
        &mut self,
        b: &mut Backend,
        owner: Binding,
        now_ns: u64,
        event: Event<'_>,
        on_roster: &mut dyn FnMut(cs::RosterEvent),
    ) -> Result<Update<'static>, Error> {
        if b.line(owner.slot).owner != owner {
            // A late exact result may release the old fence, never a new call.
            match event {
                Event::Handoff { token, outcome }
                    if token.binding == owner
                        && outcome != Outcome::Unknown
                        && self.flight.is_some_and(|p| {
                            p.token == token
                                && p.uncertain
                                && (p.taken || outcome == Outcome::Rejected)
                        }) =>
                {
                    if let Operation::Single(t) = token.operation {
                        if b.unresolved() == Some(t) {
                            let _ = b.reconcile(t, outcome);
                        }
                        if b.unresolved() == Some(t) {
                            return Err(Error::Stale);
                        }
                    }
                    self.flight = None;
                }
                Event::Cs(e @ cs::Event::Receipt { .. }) => {
                    let _ = self.cs.observe(b, owner, now_ns, e);
                }
                _ => (),
            }
            return Err(Error::Stale);
        }
        let lane = self.check(b, owner, now_ns)?;
        match event {
            Event::Ims(n) if n.binding == owner && lane.worker_epoch.is_none() => self.notice(b, n),
            Event::Handoff { token, outcome } if token.binding == owner => {
                self.handoff(b, token, outcome)
            }
            Event::Tick | Event::Cs(cs::Event::Tick) => {
                if let Some(p) = self.flight.filter(|p| {
                    p.token.binding == owner && !p.uncertain && now_ns >= p.token.deadline_ns
                }) {
                    let outcome = if p.taken {
                        Outcome::Unknown
                    } else {
                        Outcome::Rejected
                    };
                    return self.handoff(b, p.token, outcome);
                }
                if self.cs_busy(b, owner) {
                    return Ok(Update::default());
                }
                self.cs_input(b, owner, cs::Event::Tick)
            }
            Event::Cs(cs::Event::Frame(f)) => {
                if lane.calls_floor.is_none_or(|floor| f.sequence <= floor) {
                    return Err(Error::Stale);
                }
                self.lanes[owner.slot as usize].calls_floor = Some(f.sequence);
                self.frame(b, owner, f, on_roster)
            }
            Event::Cs(e) => {
                if self.cs_busy(b, owner) {
                    return Err(Error::WrongState);
                }
                self.cs_input(b, owner, e)
            }
            _ => Err(Error::Stale),
        }
    }

    pub(super) fn notice(
        &mut self,
        b: &mut Backend,
        n: &ims::Notice,
    ) -> Result<Update<'static>, Error> {
        use ims::NoticeKind::*;
        let owner = n.binding;
        let l = &mut self.lanes[owner.slot as usize];
        let mut u = Update::default();
        match &n.kind {
            Publish(EventKind::Ready) if !l.stopped => {
                l.ready = true;
                if self.multi && !l.enable_issued && !l.multi {
                    u.automatic = Some(Automatic::EnableMulti)
                }
            }
            Publish(EventKind::MultiReady)
                if !l.stopped
                    && l.ready
                    && l.enable_serial.is_some()
                    && (n.serial.is_none() || n.serial == l.enable_serial) =>
            {
                l.multi = true;
                u.audio_changed = true;
            }
            Publish(EventKind::Registered) if !l.stopped => {
                l.published_registration = true;
                l.registered = true;
                self.cs.registration(owner, l.cs, true)?;
                u.audio_changed = true;
            }
            // The conversation and its channel stay. Only the microphone and
            // the display follow.
            Publish(EventKind::PeerHold(holds)) if !l.stopped => {
                if let Some(d) = self.dialog.as_mut().filter(|d| d.owner == owner) {
                    u.audio_changed = d.peer_hold != *holds;
                    d.peer_hold = *holds;
                }
            }
            Publish(EventKind::Media(flow)) if !l.stopped => l.sound.flow(*flow),
            // At once: the call itself can follow within the same turn.
            Publish(EventKind::EmergencyCallback) if !l.stopped => {
                b.pause_call_rules(true);
                u.emergency_callback = true;
            }
            // Answered with 486 before this service saw a call. The attempt is
            // over, and nothing about the current conversation changed.
            Publish(EventKind::CallerRefused(number)) if !l.stopped => {
                u.missed = Some(Missed {
                    owner,
                    number: incoming_number(number.as_deref()),
                });
            }
            Withdraw(EventKind::Unregistered(_)) => {
                l.published_registration = false;
                l.registered = false;
                l.usable = false;
                self.cs.registration(owner, l.cs, false)?;
                u.audio_changed = true;
            }
            Withdraw(EventKind::Fault(_) | EventKind::Exited { .. }) => {
                let mut lost = self.worker_lost(b, owner)?;
                if lost.missed.is_none() {
                    lost.missed = self.missed_worker(owner);
                }
                return Ok(lost);
            }
            Voice(e) if l.ready && !l.stopped => return self.voice_event(b, owner, n.serial, e),
            _ => (),
        }
        Ok(u)
    }

    fn worker_lost(&mut self, b: &mut Backend, owner: Binding) -> Result<Update<'static>, Error> {
        let l = &mut self.lanes[owner.slot as usize];
        l.stopped = true;
        l.published_registration = false;
        l.ready = false;
        l.multi = false;
        l.registered = false;
        l.usable = false;
        l.sound = Default::default();
        l.clear_ending();
        l.busy_due = false;
        l.deferred = None;
        self.cs.registration(owner, l.cs, false)?;
        if let Some(c) = self.candidate.filter(|c| c.binding == owner) {
            b.call_observed(owner, c.id, Phase::Ended, Reason::Failed)?;
            self.candidate = None;
            return Ok(Update::changed());
        }
        let mut u = Update::default();
        if let Some(p) = self.flight.filter(|p| p.token.binding == owner) {
            if p.taken && matches!(p.token.operation, Operation::Fallback(_)) {
                return Ok(u);
            }
            if p.answering {
                self.answer_event(b, p, Outcome::Rejected)?;
            } else if !p.uncertain {
                let outcome = if p.taken {
                    Outcome::Unknown
                } else {
                    Outcome::Rejected
                };
                u = self.handoff(b, p.token, outcome)?;
            }
        }
        if let Some(d) = self.dialog.as_ref().filter(|d| d.owner == owner) {
            if d.grouped() {
                let mut done = self.finish_group(b, owner)?;
                done.reply = u.reply;
                return Ok(done);
            }
            if b.unresolved().is_none_or(|t| t.object() != d.primary) {
                b.call_observed(owner, d.primary, Phase::Ended, Reason::Failed)?;
                u.cancel_tones = Some(d.primary);
                u.audio_changed = true;
                self.dialog = None;
            }
        }
        Ok(u)
    }

    fn voice_event(
        &mut self,
        b: &mut Backend,
        owner: Binding,
        serial: Option<u64>,
        e: &EventKind,
    ) -> Result<Update<'static>, Error> {
        let mut u = Update::default();
        let unrefused = self.unrefused(owner);
        let draft = self.sole_draft(b);
        let emergency = self.emergency_draft(b);
        let lane = &mut self.lanes[owner.slot as usize];
        if let Some(end) = lane.ending {
            if serial.is_some_and(|s| s != end.serial && Some(s) != end.dial) {
                return Err(Error::Stale);
            }
            match e {
                // A written Hangup can overtake the outgoing Active. Keep
                // the original dial eligible for its final MultiDone without
                // reopening the released (possibly deleted) MM object.
                EventKind::Outgoing {
                    dial,
                    event: CallEvent::Active,
                } if end.id.is_some() && end.dial == Some(*dial) && serial == Some(*dial) => {
                    lane.ending = Some(Ending {
                        active: true,
                        ..end
                    });
                }
                EventKind::Outgoing {
                    dial,
                    event: CallEvent::Ended(_) | CallEvent::Fallback(_),
                } if end.dial == Some(*dial) && lane.retiring_leg.is_none() => lane.clear_ending(),
                EventKind::Ended(_) if end.dial.is_none() && lane.retiring_leg.is_none() => {
                    lane.clear_ending()
                }
                EventKind::Leg { key, state, .. } if lane.retires(end, *key, *state, serial) => {
                    lane.last_leg = key.serial;
                    lane.retiring_leg = Some(RetiringLeg {
                        release: end.serial,
                        key: *key,
                        ended: *state == LegState::Ended,
                    });
                }
                EventKind::MultiDone if end.active && lane.multi => lane.clear_ending(),
                _ => (),
            }
            return Ok(u);
        }
        match e {
            EventKind::Leg { key, state, detail } => {
                return self.leg_event(b, owner, *key, *state, detail.as_deref())
            }
            EventKind::MultiRefused(_) => return self.added_refused(b, owner, serial),
            EventKind::MultiDone if lane.multi => return self.finish_group(b, owner),
            EventKind::Incoming(number) => {
                let conference = ims::client::conference(number.as_deref());
                let (number, forwarded) = ims::client::caller(number.as_deref());
                if self.dialog.as_ref().is_some_and(|d| d.owner == owner)
                    || lane.busy_due
                    || lane.deferred.is_some()
                    || self.flight.is_some_and(|p| {
                        p.token.binding == owner
                            && p.token.operation == Operation::Automatic(Automatic::Busy)
                    })
                {
                    self.update_withheld_worker(owner, incoming_number(number));
                    return Ok(u);
                }
                // The rule of the user comes first, before a draft, the audio or
                // an object is touched. The caller gets the one Busy which also
                // answers a caller during another conversation, and leaves one
                // record without an alert.
                let known = incoming_number(number);
                if serial.is_none()
                    && self.gate.present
                    && self.gate.owns_bus_name
                    && !self.gate.blocked
                    && !super::emergency(b, owner, &known)
                    && b.refuses_caller(owner, &known)
                {
                    lane.busy_due = true;
                    u.blocked_caller = true;
                    self.withhold_worker(owner, known);
                    u.automatic = Some(Automatic::Busy);
                    return Ok(u);
                }
                // A pre-INVITE proposal is not an issued CS call. An actual
                // incoming dialog from this worker takes priority until the
                // one-shot CS write has been taken. Never retire an uncertain
                // write, a live call, or another subscription's proposal.
                let reserved = self.flight.and_then(|p| match p.token.operation {
                    Operation::Fallback(c) if !p.taken && !p.uncertain && !p.replied => {
                        Some((c, p.token.serial))
                    }
                    _ => None,
                });
                let candidate = match (self.candidate, self.flight) {
                    (Some(c), None) => Some(c),
                    (None, _) => reserved.map(|(c, _)| c),
                    _ => None,
                };
                let can_replace = serial.is_none()
                    && self.dialog.is_none()
                    && self.fallback_live.is_none()
                    && lane.registered
                    && self.gate.present
                    && self.gate.owns_bus_name
                    && !self.gate.blocked
                    && !self.gate.ims_owns_voice
                    && b.unresolved().is_none()
                    && self.cs.uncertain().is_none();
                // A draft of the other line gives way as well, while nothing
                // has been made of it. A started call keeps its rights.
                let home = b.line(owner.slot).state.registered();
                let prior = current(b).filter(|found| {
                    can_replace && !emergency && (found.0 == owner || home && draft == Some(*found))
                });
                let replace = prior.and_then(|(line, id)| match phase(b, id) {
                    Ok(Phase::Draft)
                        if self.flight.is_none()
                            && self.candidate.is_none()
                            && !self.cs.pending(id)
                            && !self.cs.action_pending(id) =>
                    {
                        Some((line, id, Phase::Draft))
                    }
                    Ok(Phase::Dialing)
                        if candidate.is_some_and(|c| c.binding == owner && c.id == id) =>
                    {
                        Some((line, id, Phase::Dialing))
                    }
                    _ => None,
                });
                if let Some((line, id, previous)) = replace {
                    // Searching can keep the same binding and a pending IMS
                    // registration notice. Backend::incoming still requires a
                    // registered line. Do not retire a draft or revoke a CS
                    // proposal before that admission check has passed.
                    if !b.line(owner.slot).state.registered() {
                        return Err(Error::WrongState);
                    }
                    b.reserve_call_replacement(
                        owner,
                        lane.inbound.checked_add(1).ok_or(Error::TooMany)?,
                    )?;
                    if previous == Phase::Draft {
                        // Backend::incoming permits a draft to coexist while
                        // publishing. Explicitly release this unstarted object,
                        // so its old path can never acquire a later Start.
                        b.refuse_draft(line, id)?;
                    } else {
                        b.call_observed(owner, id, Phase::Ended, Reason::Failed)?;
                    }
                    self.candidate = None;
                    if let Some((_, serial)) = reserved {
                        self.flight = None;
                        u.reply = Some(cs::Reply {
                            binding: owner,
                            serial,
                            result: Err(Error::Aborted),
                        });
                    }
                }
                let yields = lane.registered && serial.is_none() && home;
                if let Some(dial) = yields.then(|| self.yielding_dial(b, owner)).flatten() {
                    let marks = [forwarded, conference];
                    return Ok(self.defer_worker(owner, dial, incoming_number(number), marks));
                }
                let lane = &mut self.lanes[owner.slot as usize];
                if self.dialog.is_some()
                    || current(b).is_some()
                    || !self.gate.present
                    || self.gate.blocked
                    || !self.gate.owns_bus_name
                {
                    // The normal due, flight and ending guards above coalesce this
                    // worker's repeated indications. A planned Busy has no result yet.
                    if serial.is_none()
                        && self.gate.present
                        && self.gate.owns_bus_name
                        && !self.gate.blocked
                        && current(b).is_some_and(|(line, _)| line.slot != owner.slot)
                    {
                        u.peer_collision = Some(PeerCollision::ImsBusyPlanned);
                    }
                    lane.busy_due = true;
                    self.withhold_worker(owner, incoming_number(number));
                    u.automatic = Some(Automatic::Busy);
                    return Ok(u);
                }
                // A command receipt cannot create a new worker dialog.
                if serial.is_some() {
                    return Err(Error::Stale);
                }
                let id = b.incoming(owner, lane.next()?, incoming_number(number), None)?;
                self.dialog = Some(Dialog::new(owner, id, None));
                self.present_worker(owner);
                u.forwarded = forwarded.then_some(id);
                u.conference = conference.then_some(id);
                u.announce[0] = Some(id);
                u.audio_changed = true;
                return Ok(u);
            }
            // The caller can leave before Busy is written, or after the owner
            // has definitely not written it. Neither case has an MM object.
            EventKind::Ended(_) if lane.busy_due || unrefused => {
                lane.busy_due = false;
                lane.deferred = None;
                u.missed = self.missed_worker(owner);
                return Ok(u);
            }
            _ => (),
        }
        // A contradictory worker notification observed before an authorized
        // fallback write revokes the candidate, even if the owner has already
        // reserved a serial. Never create a second bearer after progress.
        if let EventKind::Outgoing { dial, event } = e {
            let waiting = self.flight.and_then(|p| match p.token.operation {
                Operation::Fallback(c) if !p.taken => Some(c),
                _ => None,
            });
            if let Some(c) = self
                .candidate
                .or(waiting)
                .filter(|c| c.binding == owner && c.serial == *dial)
            {
                if matches!(event, CallEvent::Fallback(_)) {
                    return Ok(u);
                }
                if serial.is_some_and(|s| s != *dial) {
                    return Err(Error::Stale);
                }
                b.reserve(1)?;
                self.candidate = None;
                if waiting.is_some() {
                    let token = self.flight.take().ok_or(Error::Stale)?.token;
                    u.reply = Some(cs::Reply {
                        binding: owner,
                        serial: token.serial,
                        result: Err(Error::Aborted),
                    });
                }
                let mut prior = Dialog::new(owner, c.id, Some(*dial));
                prior.preinvite = false;
                self.dialog = Some(prior);
                u.audio_changed = true;
            }
        }
        let Some(d) = self
            .dialog
            .as_mut()
            .filter(|d| d.owner == owner && !d.grouped())
        else {
            return Ok(u);
        };
        match e {
            EventKind::Outgoing { dial, event } if d.dial == Some(*dial) => {
                if serial.is_some_and(|s| s != *dial) && !matches!(event, CallEvent::Ended(_)) {
                    return Err(Error::Stale);
                }
                if matches!(
                    event,
                    CallEvent::Progress | CallEvent::Ringing | CallEvent::Active
                ) {
                    d.preinvite = false
                }
            }
            EventKind::Active | EventKind::Ended(_) if d.dial.is_none() => {
                let answer = self
                    .flight
                    .filter(|p| p.answering && p.affected.contains(&Some(d.primary)));
                if serial.is_some() && serial != answer.map(|p| p.token.serial) {
                    return Err(Error::Stale);
                }
            }
            _ => return Ok(u),
        }
        let id = d.primary;
        let current = phase(b, id)?;
        let eligible = d.preinvite
            && self.flight.is_none()
            && !lane.stopped
            && self.gate.present
            && self.gate.owns_bus_name
            && !self.gate.blocked;
        let Some(step) = mm::transition(e, current, eligible) else {
            return Ok(u);
        };
        if let Some(p) = self
            .flight
            .filter(|p| matches!(p.token.operation,Operation::Single(t) if t.object()==id))
        {
            if !p.answering {
                return Err(Error::InProgress);
            }
            let result = match step {
                mm::Transition::Active => Outcome::Confirmed,
                mm::Transition::Terminated(_) => Outcome::Rejected,
                _ => return Err(Error::Stale),
            };
            b.reserve(2)?;
            self.answer_event(b, p, result)?;
        }
        let d = self.dialog.as_mut().ok_or(Error::Stale)?;
        match step {
            mm::Transition::Ringing => {
                b.call_observed(owner, id, Phase::Alerting, Reason::Started)?
            }
            // An already published Active has no audio or MM delta. Keep
            // this after the worker and pending ticket checks above.
            mm::Transition::Active if d.active && current == Phase::Active => return Ok(u),
            mm::Transition::Active => {
                b.call_observed(owner, id, Phase::Active, Reason::Accepted)?;
                d.active = true;
                d.preinvite = false;
            }
            mm::Transition::Candidate(reason) => {
                let c = Candidate {
                    binding: owner,
                    id,
                    serial: d.dial.ok_or(Error::Stale)?,
                    reason,
                };
                self.candidate = Some(c);
                self.dialog = None;
                u.candidate = Some(c);
            }
            mm::Transition::Terminated(mm::Finish::Failed)
                if self.retry == Some((owner, id))
                    && d.preinvite
                    && !d.active
                    && current == Phase::Dialing
                    && b.take_back(owner, id).is_ok() =>
            {
                self.retry = None;
                self.dialog = None;
                u.redial = Some(id);
            }
            mm::Transition::Terminated(why) => {
                let reason = match why {
                    mm::Finish::Declined if matches!(current, Phase::Dialing | Phase::Alerting) => {
                        Reason::Declined
                    }
                    mm::Finish::Failed => Reason::Failed,
                    _ => Reason::Ended,
                };
                b.call_observed(owner, id, Phase::Ended, reason)?;
                u.remote_finish = Some((id, why));
                u.cancel_tones = Some(id);
                self.dialog = None;
            }
        }
        u.audio_changed = true;
        Ok(u)
    }

    fn answer_event(&mut self, b: &mut Backend, p: Pending, outcome: Outcome) -> Result<(), Error> {
        let Operation::Single(t) = p.token.operation else {
            return Err(Error::Protocol);
        };
        if !p.answering || t.action() != Action::Answer || b.unresolved() != Some(t) {
            return Err(Error::Stale);
        }
        if !p.uncertain
            && self.now >= t.deadline()
            && b.finish(t, Outcome::Unknown, self.now) != Err(Error::Timeout)
        {
            return Err(Error::Stale);
        }
        let result = if p.uncertain || self.now >= t.deadline() {
            b.reconcile(t, outcome)
        } else {
            b.finish(t, outcome, self.now)
        };
        match result {
            Ok(()) | Err(Error::Rejected) => self.flight = None,
            Err(e) => return Err(e),
        }
        Ok(())
    }
}
