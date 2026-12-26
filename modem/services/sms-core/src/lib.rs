//! Single-owner outgoing SMS operations. No transport, I/O or automatic retries.
//!
//! Use one state with the same native Backend for an entire ownership period.
//! The adapter provides CLOCK_BOOTTIME nanoseconds and a fresh sequence boundary
//! before each request. It must route all Send, Delete and SMS state reads through
//! this queue, including drafts waiting for the native single-flight ticket.
#![forbid(unsafe_code)]

pub use a22x_telephony::sms_status::{Event, Phase, Request, Step};
use a22x_telephony::{
    backend::{
        Action, Backend, CallState, Direction, Id, Outcome, SmsState, Start, State as ObjectState,
        Ticket, MAX_OBJECTS,
    },
    sms_status::Protocol,
    sms_submit,
    subscription::{Binding, Slot},
    Error,
};
use std::collections::{BTreeSet, VecDeque};

/// TS 24.011 TR1M, the longest wait for a submission report, is 45 s. The
/// margin covers the modem's own retransmissions.
pub const QUARANTINE_NS: u64 = 300_000_000_000;
pub const TIMEOUT_NS: u64 = 30_000_000_000;

/// Take a passive snapshot just before issuing a request. The caller must
/// select the reader bound to this lane. No call cursor is advanced and a
/// missing reader never authorizes a fallback to the other lane.
pub fn sms_floor(
    cursor: Option<u32>,
    snapshot: impl FnOnce(u32) -> Result<u32, Error>,
) -> Result<u32, Error> {
    let seen = cursor.ok_or(Error::WrongState)?;
    Ok(seen.max(snapshot(seen)?))
}

/// Per-reader progress, scoped to the binding that supplied the initial
/// cursor. A zero cursor is valid and distinct from a missing reader.
#[derive(Default)]
pub struct Cursors([Option<(Binding, u32)>; 2]);

impl Cursors {
    /// Called only after the transport has bound this exact generation.
    pub fn bind(&mut self, owner: Binding, cursor: u32) {
        self.0[owner.slot as usize] = Some((owner, cursor));
    }

    pub fn cursor(&self, owner: Binding) -> Option<u32> {
        self.0[owner.slot as usize]
            .filter(|(binding, _)| *binding == owner)
            .map(|(_, cursor)| cursor)
    }

    pub fn interrupt(&mut self, owner: Binding) {
        if self.cursor(owner).is_some() {
            self.0[owner.slot as usize] = None;
        }
    }

    /// A delayed event from a former owner can never advance its successor.
    pub fn advance(&mut self, owner: Binding, sequence: u32) -> bool {
        if self.cursor(owner).is_none_or(|seen| sequence <= seen) {
            return false;
        }
        self.bind(owner, sequence);
        true
    }
}

/// The caller retains its invocation under this unique serial. This handle is
/// metadata only and grants no permission to transmit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Intent {
    pub owner: Binding,
    pub serial: u64,
    pub id: Id,
    pub deadline_ns: u64,
}

/// Identity for a possible asynchronous write failure. A lookup and every
/// part of the same ticket have distinct identities, even on one binding.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Issued {
    pub ticket: Ticket,
    pub serial: u64,
    pub phase: Phase,
    pub part: u8,
}

/// Exactly one completion per accepted intent. Ok carries the final modem
/// acceptance reference, including zero. It never indicates handset delivery.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Completion {
    pub intent: Intent,
    pub result: Result<u8, Error>,
    /// An issued part lacked an attributable receipt. Never resubmit it.
    pub uncertain: bool,
}

impl Completion {
    pub fn state(self) -> SmsState {
        match self.result {
            Ok(_) => SmsState::Sent,
            Err(_) if self.uncertain => SmsState::Uncertain,
            Err(_) => SmsState::Failed,
        }
    }

    pub fn message(self) -> Option<&'static str> {
        self.result.err().map(failure_message)
    }
}

/// The public asynchronous Send diagnostic never includes message content.
pub fn failure_message(error: Error) -> &'static str {
    match error {
        Error::Timeout | Error::Aborted => "SMS result is unknown. Do not retry automatically.",
        _ => "SMS submission did not succeed",
    }
}

// Keep Backend::needs_submission(Action::Send) in force after admission.
fn opposite_call(core: &Backend, owner: Binding) -> bool {
    core.objects().any(|o| {
        o.owner != owner
            && matches!(o.state, ObjectState::Call(s, _) if !matches!(s, CallState::Draft | CallState::Ended))
    })
}

/// Waiting entries hold routing metadata only. The native backend owns the
/// drafts, card generations, multipart cursor and unresolved ticket. At most
/// one active submission may need an adjusted D18 concatenation reference.
#[derive(Default)]
pub struct State {
    protocol: Protocol,
    queue: VecDeque<Intent>,
    completed: VecDeque<Completion>,
    // Unissued followers aborted before Backend::begin remain native Draft
    // objects. Keep them terminal until their object is removed.
    retired: BTreeSet<Id>,
    active: Option<Ticket>,
    // prepare() acquires a purely local ticket. Once returned by next(),
    // it may already have a durable reservation. Keep this fact between
    // the lookup and Submit, and between multipart acknowledgements.
    handed_off: bool,
    // D18 allocates an 8-bit concatenation reference on accepting Send.
    // Backend allocates it on begin. Skipping a follower before begin
    // consumes a reference only in D18, even for single-part messages.
    finished_references: u8,
    skipped_references: u8,
    adjusted: Option<sms_submit::Submission>,
    uncertain: [Option<Ticket>; 2],
    // Until when a lane with a lost reply takes no further Send.
    fenced_until: [Option<u64>; 2],
    last_ns: u64,
    last_serial: u64,
}

impl State {
    fn clock(&mut self, now_ns: u64) -> Result<(), Error> {
        if now_ns < self.last_ns {
            return Err(Error::Protocol);
        }
        self.last_ns = now_ns;
        Ok(())
    }

    pub fn head(&self) -> Option<Intent> {
        self.queue.front().copied()
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        self.head().map(|request| request.deadline_ns)
    }

    pub fn phase(&self) -> Option<Phase> {
        self.protocol.phase()
    }

    /// Drop the withdrawn generation's reader cache without resolving an
    /// invocation or changing its ticket, deadline or uncertainty fence.
    pub fn retire_reader(&mut self, owner: Binding) {
        self.protocol.retire_reader(owner);
    }

    pub fn pending(&self, id: Id) -> bool {
        self.queue.iter().any(|entry| entry.id == id)
    }

    pub fn busy(&self, slot: Slot) -> bool {
        self.queue.iter().any(|entry| entry.owner.slot == slot)
    }

    pub fn uncertain(&self, slot: Slot) -> bool {
        self.uncertain_ticket(slot).is_some()
    }

    pub fn uncertain_ticket(&self, slot: Slot) -> Option<Ticket> {
        self.uncertain[slot as usize]
    }

    /// Public Send admission must distinguish an unresolved previous
    /// submission from transient transport contention. The affected SIM
    /// alone owns the ticket, but the same writer serves both SIMs.
    pub fn require_resolved(&self) -> Result<(), Error> {
        if self.uncertain.iter().any(Option::is_some) {
            Err(Error::WrongState)
        } else {
            Ok(())
        }
    }

    /// The lane alone: the other SIM has its own replies.
    pub fn require_lane(&self, slot: Slot) -> Result<(), Error> {
        if self.uncertain(slot) {
            Err(Error::WrongState)
        } else {
            Ok(())
        }
    }

    /// Call on a healthy transport only. The unknown result stays with its
    /// own request: the backend is freed at once, and the lane which lost the
    /// reply takes no Send until no reply to it can still be outstanding, so
    /// a late one cannot be matched to a later request.
    pub fn release_uncertain(&mut self, core: &mut Backend, now_ns: u64) -> Result<(), Error> {
        for slot in Slot::ALL {
            let lane = slot as usize;
            let Some(ticket) = self.uncertain[lane] else {
                self.fenced_until[lane] = None;
                continue;
            };
            if core.unresolved() == Some(ticket) {
                core.abandon_sms(ticket)?;
            }
            match self.fenced_until[lane] {
                None => self.fenced_until[lane] = Some(now_ns.saturating_add(QUARANTINE_NS)),
                Some(until) if now_ns >= until => {
                    self.uncertain[lane] = None;
                    self.fenced_until[lane] = None;
                }
                Some(_) => (),
            }
        }
        Ok(())
    }

    /// Take one callback. A partial iteration cannot discard the others.
    pub fn pop_completion(&mut self) -> Option<Completion> {
        self.completed.pop_front()
    }

    /// Drain ready replies in order. Stopping early leaves later replies queued.
    pub fn drain(&mut self) -> impl Iterator<Item = Completion> + '_ {
        std::iter::from_fn(|| self.pop_completion())
    }

    /// The invocation remains pending until its callback even when a line
    /// update has removed the old native object. Export only live objects
    /// from Backend::objects. Never publish an old ID on a replacement SIM.
    pub fn state(&self, core: &Backend, id: Id) -> Result<SmsState, Error> {
        if self.pending(id) {
            return Ok(SmsState::Sending);
        }
        let ObjectState::Sms(state) = core.object(id)?.state else {
            return Err(Error::WrongState);
        };
        Ok(if self.retired.contains(&id) {
            SmsState::Failed
        } else {
            state
        })
    }

    pub fn delete(&mut self, core: &mut Backend, owner: Binding, id: Id) -> Result<(), Error> {
        if core.object(id)?.owner != owner {
            return Err(Error::InvalidArgs);
        }
        if self.state(core, id)? == SmsState::Sending {
            return Err(Error::InProgress);
        }
        core.delete(owner, id)?;
        self.retired.remove(&id);
        Ok(())
    }

    /// After validating bus ownership and radio availability, enqueue an
    /// outgoing draft against its original binding. Use an increasing nonzero
    /// owner serial independent of client-provided message serials.
    pub fn prepare(
        &mut self,
        core: &mut Backend,
        owner: Binding,
        serial: u64,
        now_ns: u64,
        id: Id,
    ) -> Result<Intent, Error> {
        self.clock(now_ns)?;
        let object = core.object(id)?;
        if object.owner != owner || core.line(owner.slot).owner != owner {
            return Err(Error::Stale);
        }
        let state = self.state(core, id)?;
        if state == SmsState::Sending {
            return Err(Error::InProgress);
        }
        if object.direction != Direction::Outgoing
            || state != SmsState::Draft
            || !core.line(owner.slot).state.registered()
            || self.uncertain(owner.slot)
        {
            return Err(Error::WrongState);
        }
        if serial <= self.last_serial {
            return Err(Error::Stale);
        }
        if self.queue.len() + self.completed.len() >= MAX_OBJECTS {
            return Err(Error::TooMany);
        }
        let deadline_ns = now_ns.checked_add(TIMEOUT_NS).ok_or(Error::Protocol)?;
        // Validate queued text immediately. Do not retain a second payload or
        // consume an actual concatenation reference until Backend::begin.
        if self.queue.is_empty() {
            let Start::Submit(ticket) = core.begin(id, Action::Send, now_ns)? else {
                return Err(Error::Protocol);
            };
            self.active = Some(ticket);
        } else {
            sms_submit::encode(
                &object.number,
                object.text.as_deref().ok_or(Error::WrongState)?,
                0,
                object.sms_options,
            )?;
        }
        self.retired.retain(|id| core.object(*id).is_ok());
        let intent = Intent {
            owner,
            serial,
            id,
            deadline_ns,
        };
        self.last_serial = serial;
        self.queue.push_back(intent);
        Ok(intent)
    }

    fn finish(&mut self, result: Result<u8, Error>, uncertain: bool) {
        if let Some(intent) = self.queue.pop_front() {
            self.handed_off = false;
            self.finished_references = self.finished_references.wrapping_add(1);
            self.adjusted = None;
            if let Some(ticket) = self.active.take() {
                if uncertain {
                    self.uncertain[intent.owner.slot as usize] = Some(ticket);
                }
            } else {
                self.skipped_references = self.skipped_references.wrapping_add(1);
                self.retired.insert(intent.id);
            }
            self.completed.push_back(Completion {
                intent,
                result,
                uncertain,
            });
        }
    }

    fn abort_all(&mut self, reason: Error, uncertain: bool) {
        self.finish(Err(reason), uncertain);
        while !self.queue.is_empty() {
            self.finish(Err(reason), false);
        }
    }

    fn handle(&mut self, step: Step, phase: Option<Phase>) {
        match step {
            Step::Confirmed { reference } => self.finish(Ok(reference), false),
            Step::Rejected => self.finish(Err(Error::Rejected), false),
            Step::Aborted => self.abort_all(Error::Aborted, phase == Some(Phase::Submit)),
            Step::Timeout => self.abort_all(Error::Timeout, phase == Some(Phase::Submit)),
            Step::Ignored | Step::Ready | Step::Foreign => (),
        }
    }

    /// Check time and ownership independently of event arrival, including
    /// gaps before the first request and after a confirmed multipart prefix.
    pub fn expire(&mut self, core: &mut Backend, now_ns: u64) -> Result<Step, Error> {
        self.clock(now_ns)?;
        let phase = self.phase();
        let Some(head) = self.head() else {
            return Ok(Step::Ignored);
        };
        if let Some(ticket) = self.active {
            let line = core.line(head.owner.slot);
            let expired = now_ns >= head.deadline_ns;
            let lost = line.owner != head.owner || !line.state.unlocked();
            if !expired && !lost {
                return Ok(Step::Ignored);
            }
            if phase.is_some() {
                let step = self.protocol.expire(core, now_ns)?;
                self.handle(step, phase);
                return Ok(step);
            }
            self.protocol.cursor_failed(core, ticket)?;
            let step = if expired {
                Step::Timeout
            } else {
                Step::Aborted
            };
            self.handle(step, None);
            return Ok(step);
        }
        Ok(self.expire_queued(now_ns))
    }

    /// D18 has no pending command before submission or between acknowledged
    /// parts. Only the scheduler holding the unissued reservation can prove
    /// this boundary. Other owners must use expire(), which keeps the full
    /// queue fence after a handoff. The scheduler must settle that reservation
    /// before allowing another command.
    pub fn expire_unissued(
        &mut self,
        core: &mut Backend,
        now_ns: u64,
        marker: Option<(Binding, u64)>,
    ) -> Result<Step, Error> {
        let head = self.head().ok_or(Error::Stale)?;
        if self.phase().is_some() {
            return Err(Error::InProgress);
        }
        if marker != self.handed_off.then_some((head.owner, head.serial)) {
            return Err(Error::Stale);
        }
        let line = core.line(head.owner.slot);
        if line.owner != head.owner || !line.state.unlocked() {
            return self.expire(core, now_ns);
        }
        self.clock(now_ns)?;
        if now_ns < head.deadline_ns {
            return Ok(Step::Ignored);
        }
        if let Some(ticket) = self.active {
            // The backend independently refuses to retire an issued part.
            self.protocol.cursor_failed(core, ticket)?;
        }
        Ok(self.expire_queued(now_ns))
    }

    // Admission times are monotonic and every intent has the same budget.
    // Keep the first non-expired follower's original deadline and order.
    fn expire_queued(&mut self, now_ns: u64) -> Step {
        let mut step = Step::Ignored;
        while self
            .deadline_ns()
            .is_some_and(|deadline| now_ns >= deadline)
        {
            self.finish(Err(Error::Timeout), false);
            step = Step::Timeout;
        }
        step
    }

    /// An incoming call can arrive after Backend::begin. Retire only a
    /// genuinely unissued request. An in-flight submit still needs its own
    /// attributable response or an uncertainty fence.
    pub fn check_pending(&mut self, core: &mut Backend, now_ns: u64) -> Result<Step, Error> {
        let step = self.expire(core, now_ns)?;
        if step == Step::Ignored && self.phase().is_none() {
            if let Some(ticket) = self.active {
                if opposite_call(core, ticket.owner()) {
                    return self.refuse(core, ticket, now_ns);
                }
            }
        }
        Ok(step)
    }

    fn waiting_for_voice(&self, core: &Backend) -> bool {
        match core.unresolved() {
            Some(ticket) => ticket.action() != Action::Send,
            None => self
                .head()
                .is_some_and(|job| opposite_call(core, job.owner)),
        }
    }

    /// Obtain the single ticket to journal before requesting any bytes. Every
    /// subsequent part of the same message uses this ticket and its deadline.
    pub fn next(&mut self, core: &mut Backend, now_ns: u64) -> Result<Option<Ticket>, Error> {
        if self.check_pending(core, now_ns)? == Step::Rejected || self.phase().is_some() {
            return Ok(None);
        }
        if let Some(ticket) = self.active {
            // A temporary loss of registration leaves the original
            // invocation live, including an acknowledged multipart prefix.
            // Do not hand out a new reservation until service returns.
            if !core.line(ticket.owner().slot).state.registered() {
                return Ok(None);
            }
            self.handed_off = true;
            return Ok(Some(ticket));
        }
        while let Some(head) = self.head() {
            let line = core.line(head.owner.slot);
            if line.owner != head.owner || !line.state.unlocked() || self.uncertain(head.owner.slot)
            {
                self.finish(Err(Error::WrongState), false);
                continue;
            }
            if !line.state.registered() {
                return Ok(None);
            }
            let admitted = head.deadline_ns - TIMEOUT_NS;
            match core.begin(head.id, Action::Send, admitted) {
                Ok(Start::Submit(ticket)) => {
                    self.active = Some(ticket);
                    self.handed_off = true;
                    return Ok(Some(ticket));
                }
                Ok(Start::AlreadyStarted) => return Err(Error::Protocol),
                Err(Error::NotFound | Error::WrongState | Error::Stale) => {
                    self.finish(Err(Error::WrongState), false);
                }
                // A follower can reach the head just as the other SIM rings.
                // No ticket, marker or bytes were handed out. Leave its
                // original deadline intact and publish any earlier callbacks.
                Err(Error::InProgress) if self.waiting_for_voice(core) => return Ok(None),
                Err(error) => return Err(error),
            }
        }
        Ok(None)
    }

    /// The caller must persist the active ticket first. A returned Submit
    /// consumes the part exactly once, even if the caller loses its receipt.
    pub fn request<'a>(
        &'a mut self,
        core: &'a mut Backend,
        ticket: Ticket,
        floor: u64,
        now_ns: u64,
    ) -> Result<Request<'a>, Error> {
        if self.active != Some(ticket) {
            return Err(Error::Stale);
        }
        match self.check_pending(core, now_ns)? {
            Step::Timeout => return Err(Error::Timeout),
            Step::Aborted => return Err(Error::Aborted),
            Step::Rejected => return Err(Error::Rejected),
            _ => (),
        }
        let (number, total) = core.sms_progress(ticket).ok_or(Error::Stale)?;
        if number == 0 || number > total {
            return Err(Error::Protocol);
        }
        // Preserve the D18 UDH reference without writing into a borrowed
        // TPDU. Only a displaced, active multipart message needs another
        // encoding. Validate its part count before issuing anything.
        if self.skipped_references != 0 && total > 1 && self.adjusted.is_none() {
            let object = core.object(ticket.object())?;
            let units = sms_submit::encode(
                &object.number,
                object.text.as_deref().ok_or(Error::Protocol)?,
                self.finished_references.wrapping_add(1),
                object.sms_options,
            )?;
            if units.units().len() != usize::from(total) {
                return Err(Error::Protocol);
            }
            self.adjusted = Some(units);
        }
        let adjusted = self
            .adjusted
            .as_ref()
            .map(|units| {
                units
                    .units()
                    .get(usize::from(number) - 1)
                    .ok_or(Error::Protocol)
            })
            .transpose()?;
        self.handed_off = true;
        let mut request = self.protocol.request(core, ticket, floor, now_ns)?;
        if let (Request::Submit { part, .. }, Some(bytes)) = (&mut request, adjusted) {
            part.bytes = bytes;
        }
        Ok(request)
    }

    /// Capture after releasing the borrowed request, before processing another
    /// event. None means there is no outstanding lookup or submit.
    pub fn issued(&self, core: &Backend) -> Option<Issued> {
        let ticket = self.active?;
        Some(Issued {
            ticket,
            serial: self.head()?.serial,
            phase: self.phase()?,
            part: core.sms_progress(ticket)?.0,
        })
    }

    /// A delayed write failure can only abort its own request. In particular,
    /// an old callback cannot cancel a later part or another send on this SIM.
    pub fn write_failed(
        &mut self,
        core: &mut Backend,
        issued: Issued,
        now_ns: u64,
    ) -> Result<Step, Error> {
        if self.issued(core) != Some(issued) {
            return Err(Error::Stale);
        }
        self.interrupt(core, issued.ticket.owner(), now_ns)
    }

    /// The network's word about a part which did not go through the modem.
    /// Some carries the reference of the accepted part, None a refusal.
    pub fn settle(
        &mut self,
        core: &mut Backend,
        issued: Issued,
        accepted: Option<u8>,
        now_ns: u64,
    ) -> Result<Step, Error> {
        if self.issued(core) != Some(issued) {
            return Err(Error::Stale);
        }
        self.clock(now_ns)?;
        let phase = self.phase();
        let step = self
            .protocol
            .settle(core, issued.ticket, accepted, now_ns)?;
        self.handle(step, phase);
        Ok(step)
    }

    /// The unknown part of this lane was never given to the modem. No late
    /// reply can be matched to a later request, so the lane needs no pause.
    /// Its own result stays unknown.
    pub fn no_late_reply(&mut self, slot: Slot) {
        if self.uncertain(slot) {
            self.fenced_until[slot as usize] = Some(0);
        }
    }

    /// Match only the original card generation. Other commands are left for
    /// the owner's remaining event consumers.
    pub fn observe(
        &mut self,
        core: &mut Backend,
        owner: Binding,
        now_ns: u64,
        event: Event<'_>,
    ) -> Result<Step, Error> {
        if owner.slot != event.slot || core.line(owner.slot).owner != owner {
            return Err(Error::Stale);
        }
        self.clock(now_ns)?;
        let phase = self.phase();
        let step = self.protocol.observe(core, event, now_ns)?;
        self.handle(step, phase);
        Ok(step)
    }

    /// Synchronous, definite local refusal *before* issuing the next request.
    /// No part is outstanding. The draft stays attempted and cannot be reused.
    /// Use write_failed instead after a write may have happened.
    pub fn refuse(
        &mut self,
        core: &mut Backend,
        ticket: Ticket,
        now_ns: u64,
    ) -> Result<Step, Error> {
        if self.active != Some(ticket) {
            return Err(Error::Stale);
        }
        if self.phase().is_some() {
            return Err(Error::InProgress);
        }
        self.clock(now_ns)?;
        self.protocol.cursor_failed(core, ticket)?;
        self.finish(Err(Error::Rejected), false);
        Ok(Step::Rejected)
    }

    /// The owner may supply independently verified evidence for the exact
    /// fenced ticket and part. Ordinary late events never reach this path.
    /// No invocation is completed twice, and an unsent tail stays unsent.
    /// The native result may be Rejected (including a confirmed prefix) or
    /// Stale (old card removed) even when the fence has been resolved.
    pub fn reconcile(
        &mut self,
        core: &mut Backend,
        ticket: Ticket,
        part: u8,
        outcome: Outcome,
    ) -> Result<(), Error> {
        let slot = ticket.owner().slot;
        if self.uncertain_ticket(slot) != Some(ticket) || core.unresolved() != Some(ticket) {
            return Err(Error::Stale);
        }
        let result = core.reconcile_sms_part(ticket, part, outcome);
        if core.unresolved().is_none() {
            self.uncertain[slot as usize] = None;
        }
        result
    }

    /// Withdraw one known card generation with a healthy shared transport.
    /// MM calls this before replacing the backend line. Only a purely local
    /// head can be skipped. All issued or reserved work follows interrupt(),
    /// including the gap after an accepted part. No new request is issued.
    pub fn withdraw(
        &mut self,
        core: &mut Backend,
        owner: Binding,
        now_ns: u64,
    ) -> Result<Step, Error> {
        let head = self
            .head()
            .filter(|h| h.owner == owner)
            .ok_or(Error::Stale)?;
        if self.handed_off || self.phase().is_some() || now_ns >= head.deadline_ns {
            return self.interrupt(core, owner, now_ns);
        }
        self.clock(now_ns)?;
        if let Some(ticket) = self.active {
            self.protocol.cursor_failed(core, ticket)?;
        }
        self.finish(Err(Error::WrongState), false);
        Ok(Step::Rejected)
    }

    /// For radio or bus loss, or a failed boundary read affecting the current
    /// queue head. A pending Submit is fenced. A lookup never fences its slot.
    /// For other SIMs, update the native Line. The next head is always checked
    /// against its original binding before it may acquire a ticket.
    pub fn interrupt(
        &mut self,
        core: &mut Backend,
        owner: Binding,
        now_ns: u64,
    ) -> Result<Step, Error> {
        if self.head().map(|head| head.owner) != Some(owner) {
            return Err(Error::Stale);
        }
        self.clock(now_ns)?;
        let phase = self.phase();
        if let Some(ticket) = self.active {
            if phase.is_some() {
                self.protocol.write_failed(core, ticket, now_ns)?;
            } else {
                self.protocol.cursor_failed(core, ticket)?;
            }
        }
        self.handle(Step::Aborted, phase);
        Ok(Step::Aborted)
    }
}
