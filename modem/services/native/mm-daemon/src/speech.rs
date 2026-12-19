//! Single dispatch site for direct MM calls and the guarded owner envelope.
//! A CS ticket, the caller serial and the transport reservation are separate.
use super::*;
use a22x_ims_runtime as rt;
use a22x_telephony::backend::{CallState, State};
use calls::ims::{client::CallEvent, EventKind, NoticeKind};
use voice::Request as V;

#[path = "speech_volte.rs"]
mod volte;

#[cfg(all(test, not(feature = "service")))]
#[path = "speech_ims_tests.rs"]
mod tests;

// Written is the worker's local pipe receipt. Keep the durable reservations
// through Answer -> Hangup, even if a local DeleteCall removed the MM object.
#[derive(Clone, Copy)]
struct ImsSession {
    owner: Binding,
    epoch: u64,
    id: Option<Id>,
    dial: Option<u64>,
    opening: Option<Attempt>,
    closing: Option<Attempt>,
}

impl ImsSession {
    fn admits_tones(self, owner: Binding, epoch: Option<u64>, call: Id) -> bool {
        self.owner == owner
            && self.epoch != 0
            && Some(self.epoch) == epoch
            && self.id == Some(call)
            && self.opening.is_some_and(|a| a.owner == owner && a.tag != 0)
            && self.closing.is_none()
    }
}

#[derive(Default)]
pub(super) struct ImsJournal(
    [Option<ImsSession>; 2],
    pub(super) management::GroupJournal,
    #[cfg(all(feature = "service", not(feature = "guest")))] Option<volte::Start>,
);

impl ImsJournal {
    #[cfg(not(feature = "guest"))]
    pub(super) fn idle(&self) -> bool {
        self.0.iter().all(Option::is_none) && self.1.idle()
    }

    pub(super) fn holds(&self, owner: Binding) -> bool {
        self.0[owner.slot as usize].is_some_and(|s| s.owner == owner) || self.1.holds(owner)
    }

    fn prepare(&self, token: calls::Token, epoch: u64) -> Result<(ImsSession, rt::Kind)> {
        let owner = token.binding;
        if owner.generation == 0 || epoch == 0 || token.serial == 0 {
            return Err(Error::Stale);
        }
        let (id, kind) = match token.operation {
            calls::Operation::Single(t) if t.owner() == owner => {
                let kind = match t.action() {
                    Action::Start => rt::Kind::Dial,
                    Action::Answer => rt::Kind::Answer,
                    Action::Hangup => rt::Kind::Hangup,
                    Action::Send => return Err(Error::Protocol),
                };
                (Some(t.object()), kind)
            }
            calls::Operation::Automatic(calls::Automatic::Busy) => (None, rt::Kind::Busy),
            _ => return Err(Error::Unsupported),
        };
        let session = match self.0[owner.slot as usize] {
            Some(s) if (s.owner, s.epoch, s.id) != (owner, epoch, id) => return Err(Error::Stale),
            Some(s) if kind == rt::Kind::Hangup && s.closing.is_none() => {
                s.volte_hangup(token.serial)?;
                s
            }
            Some(_) => return Err(Error::InProgress),
            None => ImsSession {
                owner,
                epoch,
                id,
                dial: (kind == rt::Kind::Dial).then_some(token.serial),
                opening: None,
                closing: None,
            },
        };
        Ok((session, kind))
    }
}

#[path = "current_calls.rs"]
mod current_calls;

impl Work {
    /// The backend may already have removed the old object when its result
    /// reaches the scheduler. Only retained journal entries can fence a
    /// replacement, never an unsolicited event naming a stale generation.
    pub(super) fn check_outgoing_generation(&mut self, b: &Backend) -> Result<()> {
        let changed = |owner: Binding| b.line(owner.slot).owner != owner;
        if self
            .ims_voice
            .0
            .iter()
            .flatten()
            .any(|s| s.dial.is_some() && s.opening.is_some() && changed(s.owner))
            || self.call.is_some_and(|(a, t)| {
                t.action() == Action::Start && (a.owner != t.owner() || changed(a.owner))
            })
            || self.active.is_some_and(|(a, _)| changed(a.owner))
        {
            self.authority_changed = true;
            if let Some(io) = self.io.as_mut() {
                io.unknown();
            }
            return Err(Error::Aborted);
        }
        Ok(())
    }

    fn check_ims_tone(&self, b: &Backend, owner: Binding, call: Id) -> Result<()> {
        if !cfg!(all(feature = "service", not(feature = "guest"))) {
            return Err(Error::Unsupported);
        }
        if self.voice.active(b) != Some((owner, call))
            || self.voice.voice_lane(b, call)? != owner
            || !self.voice.current_calls(b, owner)?.is_ims_call(call)
        {
            return Err(Error::WrongState);
        }
        if self.ims_voice.1.holds(owner)
            || self.ims.uncertain(owner.slot).is_some()
            || !self.ims.readiness(owner).worker
        {
            return Err(Error::InProgress);
        }
        let session = self.ims_voice.0[owner.slot as usize].ok_or(Error::Stale)?;
        if !session.admits_tones(owner, self.ims.worker_epoch(owner), call) {
            return Err(Error::Stale);
        }
        Ok(())
    }

    // A worker loss or disputed receipt can precede a visible roster change.
    // Recheck the journal before advancing the interdigit timer as well.
    pub(super) fn fence_ims_tones(&mut self, b: &Backend) -> Result<()> {
        if let Some((owner, call)) = self.audio.as_ref().and_then(|a| a.ims_path()) {
            if self.check_ims_tone(b, owner, call).is_err() {
                self.cancel_tones(Some(call))?;
            }
        }
        Ok(())
    }

    fn cancel_tones(&mut self, call: Option<Id>) -> Result<()> {
        if let (Some(audio), Some(id)) = (self.audio.as_mut(), call) {
            audio.cancel_tones(id)?;
        }
        Ok(())
    }

    #[cfg(not(feature = "guest"))]
    pub fn enable_multi(&mut self) -> Result<()> {
        if self.serial != 0 || !self.enabled() || self.cs_multi {
            return Err(Error::WrongState);
        }
        self.voice = calls::Service::new(true, false);
        self.cs_multi = true;
        Ok(())
    }

    pub(super) fn send_tones(
        &mut self,
        b: &mut Backend,
        owner: Binding,
        serial: u64,
        call: Id,
        tones: &str,
        fixture: bool,
    ) -> Result<Admission> {
        self.fence_ims_tones(b)?;
        self.gate(b, owner);
        if self.switch.is_some() || self.call.is_some() {
            return Err(Error::InProgress);
        }
        let update = self.voice.prepare(
            b,
            owner,
            serial,
            boottime()?,
            calls::Request::SendDtmf { call, tones },
        )?;
        let Some(
            intent @ calls::Intent::Tone {
                binding,
                serial: tag,
                call: id,
                ..
            },
        ) = update.intent
        else {
            return Err(Error::Protocol);
        };
        if binding != owner || id != call || tag != serial || update.reply.is_some() {
            return Err(Error::Protocol);
        }
        if !fixture && self.voice.current_calls(b, owner)?.is_ims_call(call) {
            self.check_ims_tone(b, owner, call)?;
        }
        let io = self.io.as_mut().ok_or(Error::Unsupported)?;
        if fixture {
            #[cfg(feature = "service")]
            return Err(Error::Unsupported);
            #[cfg(not(feature = "service"))]
            self.voice_fixture
                .as_mut()
                .ok_or(Error::Unsupported)?
                .tones(io, b, &mut self.voice, intent)?;
        } else {
            self.audio
                .as_mut()
                .ok_or(Error::Unsupported)?
                .tones(io, b, &mut self.voice, intent)?;
        }
        Ok(Admission::Done(Response::Empty))
    }

    pub(super) fn request_call(
        &mut self,
        b: &mut Backend,
        owner: Binding,
        serial: u64,
        op: &Op,
        cs: bool,
        wrapped: bool,
    ) -> Result<Admission> {
        if matches!(op, Op::Start(_) | Op::CreateCall(_)) {
            self.check_outgoing_generation(b)?;
        }
        if !self.voice_ready {
            return Err(Error::Unsupported);
        }
        if matches!(op, Op::CreateCall(_) | Op::Start(_) | Op::Answer(_))
            && self.audio.as_ref().is_some_and(|a| a.blocked(owner))
        {
            return Err(Error::InProgress);
        }
        let needs_cut = current_calls::needs_cs_cut(&self.voice, b, owner, op, wrapped)?;
        if self.switch.is_some() {
            return Err(Error::InProgress);
        }
        let reserved = self.ims_voice.0.iter().any(Option::is_some);
        let mut start = None;
        let request = match op {
            Op::CreateCall(_) if reserved => return Err(Error::InProgress),
            Op::CreateCall(s) => V::Create(s),
            Op::Start(id) => {
                let object = b.object(*id)?;
                if object.owner != owner {
                    return Err(Error::WrongState);
                }
                if matches!(object.state, State::Call(CallState::Draft, _)) {
                    if reserved || self.call_pending(owner, *id) {
                        return Err(Error::InProgress);
                    }
                    start = Some(*id);
                }
                V::Start(*id)
            }
            Op::Answer(id) => V::Answer(*id),
            Op::Hangup(id) => V::Hangup(*id),
            Op::HangupAll => V::HangupAll,
            Op::DeleteCall(id) => V::Delete(*id),
            Op::SetHeld(id, held) if self.group_allowed() => V::SetHeld(*id, *held),
            Op::Manage { release: true } if self.group_allowed() => V::HangupAndAccept,
            Op::Manage { release: false } if self.group_allowed() => V::HoldAndAccept,
            _ => return Err(Error::Unsupported),
        };
        let worker = super::worker_gate::Evidence::read(&self.ims, owner);
        // A private readiness edge alone must not issue either a dial or a
        // speculative CS substitute while the public registration is pending.
        let private_voice = worker.voice_available();
        worker.apply(
            &mut self.voice,
            owner,
            cs && !(private_voice && matches!(op, Op::Start(_))),
        )?;
        if let Some(id) = start {
            let io = self.io.as_ref().ok_or(Error::Unsupported)?;
            crate::api::per_sim::start_call(b, &self.voice, owner, id, private_voice, |number| {
                io.check_dial(number)
            })?;
            #[cfg(all(feature = "service", not(feature = "guest")))]
            if private_voice {
                self.volte_start(owner, cs, b.object(id)?, boottime()?)?;
            }
        }
        let time = boottime()?;
        let cut = if self.cs_multi && needs_cut {
            Some(self.io()?.voice_cut(owner)?)
        } else {
            None
        };
        self.gate_at(b, owner, cut);
        let update = self.voice.prepare(b, owner, serial, time, request)?;
        self.cancel_tones(update.cancel_tones)?;
        if let Some(reply) = update.reply {
            if reply.serial != serial || reply.binding != owner || update.intent.is_some() {
                return Err(Error::Protocol);
            }
            reply.result?;
            let response = match update.created {
                Some(id) if self.voice.visible(b, owner, id) => {
                    if update.announce != [Some(id), None] {
                        return Err(Error::Protocol);
                    }
                    self.announce.push(id);
                    Response::Path(crate::api::child(id, b.object(id)?.state))
                }
                Some(_) => return Err(Error::Stale),
                None => Response::Empty,
            };
            return Ok(Admission::Done(response));
        }
        match update.intent {
            Some(calls::Intent::Cs(voice::Intent::Submit {
                ticket,
                binding,
                serial: tag,
            })) if binding == owner && ticket.owner() == owner && tag == serial => {
                self.issue_call(b, ticket, serial, None)?;
            }
            Some(calls::Intent::Cs(voice::Intent::Manage(change)))
                if change.binding == owner && change.serial == serial && self.cs_multi =>
            {
                self.manage(b, change, op, cut.ok_or(Error::Protocol)?, time, wrapped)?;
            }
            Some(calls::Intent::Ims(token)) if token.binding == owner && token.serial == serial => {
                self.issue_ims_voice(b, token)?;
            }
            _ => return Err(Error::Protocol),
        }
        Ok(Admission::Await(serial))
    }

    fn issue_ims_voice(&mut self, b: &mut Backend, token: calls::Token) -> Result<()> {
        let owner = token.binding;
        let now = boottime()?;
        // Keep pre-write errors inside the callback so the service receives
        // the one definitive refusal and retires only this token.
        let group = self.ims_group_plan(token);
        let io = self.io.as_mut().ok_or(Error::Unsupported)?;
        let ims = &mut self.ims;
        let mut reserved = None;
        let mut delivered = None;
        let result =
            self.voice
                .dispatch_ims_timed(b, token, now, boottime, |line, serial, command| {
                    if line != owner || serial != token.serial {
                        return Err(Error::Stale);
                    }
                    let epoch = ims.worker_epoch(owner).ok_or(Error::Stale)?;
                    let (mut session, kind) = match group? {
                        Some(plan) => (None, plan.kind),
                        None => {
                            let (session, kind) = self.ims_voice.prepare(token, epoch)?;
                            (Some(session), kind)
                        }
                    };
                    #[cfg(all(feature = "service", not(feature = "guest")))]
                    let dial = if kind == rt::Kind::Dial {
                        Some(volte::Start::take(
                            &mut self.ims_voice.2,
                            owner,
                            epoch,
                            ims.registration_epoch(owner),
                            now,
                        )?)
                    } else {
                        None
                    };
                    let mut receipt = ims.submit(owner, serial, command, |a| {
                        if (a.binding, a.serial, a.kind) != (owner, serial, kind) {
                            return Err(Error::Stale);
                        }
                        let attempt =
                            io.reserve_op(owner, serial, 0, crate::transport::OpKind::ImsVoice)?;
                        reserved = Some(attempt);
                        if let Some(session) = session.as_mut() {
                            if matches!(kind, rt::Kind::Dial | rt::Kind::Answer) {
                                session.opening = Some(attempt);
                            } else {
                                session.closing = Some(attempt);
                            }
                        }
                        // Only the private unit test supplies an in-memory line.
                        #[cfg(all(test, not(feature = "service")))]
                        let synthetic = io.private_datagram();
                        #[cfg(any(not(test), feature = "service"))]
                        let synthetic = false;
                        if !synthetic {
                            io.confirm_line(owner)?;
                        }
                        let at = boottime()?;
                        #[cfg(all(feature = "service", not(feature = "guest")))]
                        if let Some(start) = dial {
                            start.live(at)?;
                        }
                        if at >= token.deadline_ns {
                            return Err(Error::Timeout);
                        }
                        Ok(())
                    })?;
                    // After submit, even invalid local accounting is ambiguous. Never
                    // translate it into a pre-write refusal or generate a CS retry.
                    let expected = ims_adapter::Completion {
                        worker_epoch: epoch,
                        operation: rt::Operation::Pipe(receipt.key),
                        serial: Some(serial),
                        result: ims_adapter::ResultOf::Pipe(receipt.delivery),
                    };
                    if !ims.local(owner, serial, receipt).is_ok_and(|u| {
                        u.events.is_empty()
                            && u.completed == [expected]
                            && !u.uncertain.iter().any(|d| d.key.binding == owner)
                    }) || reserved.is_none()
                    {
                        receipt.delivery = rt::Delivery::Unknown;
                    }
                    delivered = Some((session, receipt.delivery));
                    Ok(receipt)
                });
        if let Some((session, delivery)) = delivered {
            match (session, group, reserved) {
                (Some(single), Ok(None), Some(_)) => {
                    self.ims_voice.0[owner.slot as usize] = Some(single);
                }
                (None, Ok(Some(plan)), Some(marker)) => {
                    if let Err(e) = self.ims_voice.1.record(plan, marker) {
                        io.unknown();
                        return Err(e);
                    }
                }
                _ => {
                    io.unknown();
                    return Err(Error::Protocol);
                }
            }
            if delivery == rt::Delivery::Unknown
                || self.voice.uncertain() == Some(token)
                || result.is_err()
            {
                io.unknown();
            }
        } else if let Some(attempt) = reserved {
            // The admission callback refused before entering the pipe.
            io.settle(attempt)?;
        }
        let mut update = match result {
            Err(error) if delivered.is_none() => {
                let _ = self.voice.observe(
                    b,
                    owner,
                    now,
                    calls::Event::Handoff {
                        token,
                        outcome: Outcome::Rejected,
                    },
                )?;
                return Err(error);
            }
            result => result?,
        };
        let reply = update.reply.as_ref().ok_or(Error::Protocol)?;
        if (reply.binding, reply.serial) != (owner, token.serial) {
            io.unknown();
            return Err(Error::Protocol);
        }
        if matches!(token.operation, calls::Operation::Automatic(_)) {
            update.reply.take().ok_or(Error::Protocol)?.result?;
        }
        self.authority_changed = true;
        self.voice_update(update)
    }

    // The scheduler attributes each notification before yielding to a caller.
    // No test or worker configuration is installed by these consumers.
    #[allow(dead_code)]
    pub(crate) fn ims_voice_target(&self, event: &ims_adapter::Event) -> Result<Option<Id>> {
        use ims_adapter::Route;
        let n = &event.notice;
        let owner = n.binding;
        if self.ims.worker_epoch(owner) != Some(event.worker_epoch) {
            return Err(Error::Stale);
        }
        match (event.route, &n.kind) {
            (Route::Voice, NoticeKind::Publish(_)) | (Route::Withdraw, NoticeKind::Withdraw(_)) => {
                Ok(None)
            }
            (Route::Voice, NoticeKind::Voice(EventKind::Outgoing { dial, .. })) => {
                let s = self.ims_voice.0[owner.slot as usize].ok_or(Error::Stale)?;
                s.outgoing(owner, event.worker_epoch, *dial).map(Some)
            }
            (
                Route::Voice,
                NoticeKind::Voice(EventKind::Incoming(_) | EventKind::Active | EventKind::Ended(_)),
            ) => self.voice.incoming_target(owner, event.worker_epoch, n),
            (Route::Voice, NoticeKind::Voice(EventKind::Leg { .. } | EventKind::MultiDone)) => {
                self.voice.group_target(owner, event.worker_epoch, n)
            }
            _ => Err(Error::Unsupported),
        }
    }

    #[allow(dead_code)]
    pub(crate) fn ims_voice_event(
        &mut self,
        b: &mut Backend,
        event: &ims_adapter::Event,
        target: Option<Id>,
        cs: bool,
    ) -> Result<()> {
        let n = &event.notice;
        let owner = n.binding;
        let index = owner.slot as usize;
        if matches!(n.kind, NoticeKind::Voice(EventKind::Outgoing { .. })) {
            self.check_outgoing_generation(b)?;
        }
        if b.line(owner.slot).owner != owner || self.ims_voice_target(event)? != target {
            return Err(Error::Stale);
        }
        event.check_arrival(
            target.is_some(),
            self.ims.registration_epoch(owner),
            self.ims.readiness(owner),
        )?;
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if matches!(n.kind, NoticeKind::Withdraw(_)) {
            self.volte_clear();
        }
        let lost = matches!(
            n.kind,
            NoticeKind::Withdraw(EventKind::Fault(_) | EventKind::Exited { .. })
        );
        let group = matches!(
            n.kind,
            NoticeKind::Publish(EventKind::MultiReady)
                | NoticeKind::Voice(EventKind::Leg { .. } | EventKind::MultiDone)
        );
        if group {
            self.ims_group_validate(event, target)?;
        }
        // A grouped call still owns the original dial or answer reservation.
        // Individual leg endings cannot release that reservation, including
        // when the original leg ends before the waiting one.
        let group_done = matches!(n.kind, NoticeKind::Voice(EventKind::MultiDone));
        if group_done && target.is_none() {
            return Err(Error::Stale);
        }
        let terminal = group_done
            || matches!(
                n.kind,
                NoticeKind::Voice(
                    EventKind::Ended(_)
                        | EventKind::Outgoing {
                            event: CallEvent::Ended(_) | CallEvent::Fallback(_),
                            ..
                        }
                )
            );
        let mark = self.ims_voice.0[index];
        if terminal
            && mark.is_some_and(|s| {
                (s.owner, s.epoch, s.id) != (owner, event.worker_epoch, target)
                    || (!group_done
                        && s.dial.is_some()
                            != matches!(n.kind, NoticeKind::Voice(EventKind::Outgoing { .. })))
            })
        {
            return Err(Error::Stale);
        }
        if lost && self.ims_voice.holds(owner) {
            self.io()?.unknown();
        }
        self.gate(b, owner);
        let mut update =
            self.voice
                .observe_worker(b, owner, boottime()?, event.worker_epoch, target, n)?;
        if update.announce.iter().any(Option::is_some) {
            let id = self
                .voice
                .take_worker_announcement(b, owner, event.worker_epoch, &mut update)?
                .ok_or(Error::Protocol)?;
            self.announce.push(id);
        }
        let candidate = update.candidate;
        let automatic = update.automatic;
        self.voice_update(update)?;
        if group {
            // The observed transition remains authoritative even if the
            // journal cannot be settled. Keep that marker and stop before
            // issuing any new operation on an uncertain transport.
            self.ims_group_observed(b, event, target)?;
        }
        if let Some(candidate) = candidate {
            // This profile has no automatic CS authority.
            self.volte_fallback(b, candidate, event.worker_epoch, cs, None)?;
        }
        if terminal {
            if let Some(session) = mark {
                let io = self.io()?;
                io.ready()?;
                if self.voice.uncertain().is_some() || self.ims.uncertain(owner.slot).is_some() {
                    return Err(Error::InProgress);
                }
                for attempt in [session.closing, session.opening].into_iter().flatten() {
                    self.io()?.settle(attempt)?;
                }
                self.ims_voice.0[index] = None;
            }
        }
        if !lost && self.ims.readiness(owner).worker {
            super::worker_gate::Evidence::read(&self.ims, owner).apply(
                &mut self.voice,
                owner,
                cs,
            )?;
        }
        if let Some(op) = automatic {
            let serial = self.next_serial()?;
            let busy =
                self.voice
                    .prepare(b, owner, serial, boottime()?, calls::Request::Automatic(op))?;
            let Some(calls::Intent::Ims(token)) = busy.intent else {
                return Err(Error::Protocol);
            };
            self.issue_ims_voice(b, token)?;
        }
        Ok(())
    }

    pub(super) fn issue_call(
        &mut self,
        b: &mut Backend,
        ticket: Ticket,
        serial: u64,
        cut: Option<crate::transport::VoiceCut>,
    ) -> Result<()> {
        let owner = ticket.owner();
        let op_kind = match ticket.action() {
            Action::Start => crate::transport::OpKind::CsDial,
            Action::Answer => crate::transport::OpKind::CsAnswer,
            Action::Hangup => crate::transport::OpKind::CsHangup,
            Action::Send => crate::transport::OpKind::Generic,
        };
        let attempt = match self.io()?.reserve_op(owner, serial, 0, op_kind) {
            Ok(a) => a,
            Err(e) => {
                let u = self.voice.observe(
                    b,
                    owner,
                    boottime()?,
                    calls::Event::Cs(voice::Event::Receipt {
                        ticket,
                        outcome: Outcome::Rejected,
                    }),
                )?;
                self.voice_update(u)?;
                if cut.is_some() {
                    return self.survivor_result(ticket, Outcome::Rejected);
                }
                return Err(e);
            }
        };
        self.gate(b, owner);
        let intent = voice::Intent::Submit {
            binding: owner,
            serial,
            ticket,
        };
        self.call = Some((attempt, ticket));
        self.authority_changed = true;
        let result = (|| {
            self.voice.check_cs(b, boottime()?, &intent)?;
            let op = match ticket.action() {
                Action::Start => Output::Dial(&b.object(ticket.object())?.number),
                Action::Answer => Output::Answer(
                    ticket
                        .cs_answer_until()
                        .map(|_| self.io()?.voice_cut(owner))
                        .transpose()?,
                ),
                Action::Hangup => Output::Hangup(cut),
                Action::Send => return Err(Error::Protocol),
            };
            let deadline = ticket.cs_answer_until().unwrap_or(ticket.deadline());
            self.io()?.write(attempt, op, deadline)
        })();
        match result {
            Ok(Delivery::Written) => Ok(()),
            Ok(Delivery::Unknown) => self.call_receipt(b, attempt, ticket, Outcome::Unknown),
            Err(_) => self.call_receipt(b, attempt, ticket, Outcome::Rejected),
        }
    }

    pub(super) fn voice_update(&mut self, u: calls::Update<'_>) -> Result<()> {
        self.voice_result(u, None)
    }

    pub(super) fn voice_result(
        &mut self,
        u: calls::Update<'_>,
        inventory: Option<u32>,
    ) -> Result<()> {
        // Consume every active-leg loss, including a hold and resume within
        // one poll batch whose final public roster would look unchanged.
        self.cancel_tones(u.cancel_tones)?;
        // A terminal frame or a new caller may invalidate an inventory
        // request queued earlier in this same input batch.
        if self
            .inventory
            .as_ref()
            .is_some_and(|read| self.voice.cs().read_deadline(read).is_none())
        {
            self.inventory = None;
        }
        if let Some(reply) = u.reply {
            self.voice_reply(reply)
        }
        match u.intent {
            Some(calls::Intent::Cs(voice::Intent::Read(read))) => {
                if self.voice.cs().read_deadline(&read).is_some() {
                    self.inventory = Some(read);
                }
            }
            Some(calls::Intent::Cs(voice::Intent::Submit {
                binding,
                serial,
                ticket,
            })) if ticket.owner() == binding
                && ticket.action() == Action::Hangup
                && self.expects_survivor(binding, serial, ticket.object())
                && self.survivor.is_none() =>
            {
                self.survivor = Some((serial, ticket, inventory.ok_or(Error::Protocol)?));
            }
            None => (),
            _ => return Err(Error::Protocol),
        }
        self.announce.extend(u.announce.into_iter().flatten());
        if u.cs_transitions.iter().any(Option::is_some) || u.audio_changed {
            self.authority_changed = true
        }
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn worker_deadline_belongs_to_the_operation_even_without_a_call_path() {
    use crate::voice_fixture::{token, Rig, E, N, ONE, TWO};
    use calls::{Automatic, Request};
    for (peer, owner) in [(ONE, TWO), (TWO, ONE)] {
        for older in [false, true] {
            let mut r = Rig::new(peer, true);
            let draft = older.then(|| r.draft());
            r.owner = owner;
            let ready = r.notice(N::Publish(E::Ready), None).unwrap();
            assert_eq!(ready.automatic, Some(Automatic::EnableMulti));
            let t = token(r.req(Request::Automatic(Automatic::EnableMulti)).unwrap());
            let mut work = Work::new(None);
            work.voice = r.s;
            assert!(work.voice.list(&r.b, owner).unwrap().is_empty());
            let at = t.deadline_ns;
            assert_eq!(work.operation_deadline(), Some(at));
            work.voice_timer(&mut r.b, at - 1).unwrap();
            assert!(work.completed.is_empty());
            work.voice_timer(&mut r.b, at).unwrap();
            work.voice_timer(&mut r.b, at + 1).unwrap();
            assert_eq!(work.completed.len(), 1);
            let reply = &work.completed[0];
            assert_eq!((reply.owner, reply.serial), (owner, t.serial));
            assert!(matches!(reply.result, Err(Error::Timeout)));
            assert_eq!(work.voice.deadline(), None);
            assert!(work.voice.uncertain().is_none());
            if let Some(id) = draft {
                assert!(matches!(
                    r.b.object(id).unwrap().state,
                    State::Call(CallState::Draft, _)
                ));
            }
        }
    }
}

#[cfg(test)]
mod tone_tests {
    use super::*;
    use a22x_telephony::subscription::{Line, LineState, Selection, Slot};
    use std::num::NonZeroU32;

    #[test]
    fn ims_digits_require_the_same_opening_call_generation_and_worker() {
        for slot in Slot::ALL {
            let owner = Binding {
                slot,
                generation: 7,
            };
            let peer = Binding {
                slot: if slot == Slot::One {
                    Slot::Two
                } else {
                    Slot::One
                },
                generation: 7,
            };
            let mut b = Backend::new(NonZeroU32::MIN);
            b.update_line(Line {
                owner,
                state: LineState::Home,
            })
            .unwrap();
            let first = b
                .create_call(Selection::Explicit(slot), "0".into())
                .unwrap();
            b.delete(owner, first).unwrap();
            let id = b
                .create_call(Selection::Explicit(slot), "0".into())
                .unwrap();
            for dial in [None, Some(99)] {
                let open = ImsSession {
                    owner,
                    epoch: 11,
                    id: Some(id),
                    dial,
                    opening: Some(Attempt::fixture(8, owner, 99, 0)),
                    closing: None,
                };
                assert!(open.admits_tones(owner, Some(11), id));
                assert!(!open.admits_tones(owner, Some(11), first));
                assert!(!open.admits_tones(owner, Some(12), id));
                assert!(!open.admits_tones(owner, None, id));
                assert!(!open.admits_tones(peer, Some(11), id));
                assert!(!open.admits_tones(
                    Binding {
                        generation: 8,
                        ..owner
                    },
                    Some(11),
                    id
                ));
                for stale in [
                    ImsSession {
                        opening: None,
                        ..open
                    },
                    ImsSession {
                        opening: Some(Attempt::fixture(8, peer, 99, 0)),
                        ..open
                    },
                    ImsSession {
                        closing: Some(Attempt::fixture(9, owner, 100, 0)),
                        ..open
                    },
                ] {
                    assert!(!stale.admits_tones(owner, Some(11), id));
                }
            }
        }
    }
}
