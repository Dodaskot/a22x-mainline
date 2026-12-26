//! A single MM-side owner for the bounded IMS action queue. Only the
//! enclosing scheduler can consume the typed action and provide a result.
use super::{
    ims_adapter::{Completion, Event, ResultOf, Route},
    ims_journal::Journal,
    ims_pump::{self, Action, Stamp},
    Backend, Binding, Error, Result, Work,
};
use a22x_ims_runtime::{
    self as rt, service::dispatch::cp, Input, Key, Notice, NoticeKind, Operation, Output, Slot,
};
use std::collections::VecDeque;

// Dispatcher admits at most 32 concurrent requests per line. A CP plan
// retains its individual steps until ControlReceipt retires the whole plan.
const MAX_PER_SLOT: usize = 48;
const MAX_RECORDS: usize = 256;

/// The only outgoing handoff. No Clone or Debug of signaling payloads.
#[must_use]
pub(crate) struct Dispatch {
    pub(crate) action: Action,
    pub(crate) notice: Notice,
}

/// The scheduler drains these in order, even after an unsuccessful turn.
/// A refusal describes an unissued action. Unknown is never a retry token.
#[must_use]
pub(crate) enum Record {
    Notice(Event),
    Rejected(Stamp, Error),
    Complete(Completion),
    Unknown(Action),
}

fn key(operation: Operation) -> Key {
    match operation {
        Operation::Pipe(k) | Operation::Dispatch(k) | Operation::Cp { key: k, .. } => k,
    }
}

impl Record {
    pub(crate) fn slot(&self) -> Slot {
        match self {
            Self::Notice(e) => e.notice.binding.slot,
            Self::Rejected(stamp, _) => stamp.binding.slot,
            Self::Complete(c) => key(c.operation).binding.slot,
            Self::Unknown(a) => a.stamp.binding.slot,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Begin,
    Protected,
    Send,
    Control(cp::Wait),
}

impl Kind {
    fn check(action: Action, notice: &Notice) -> Result<Self> {
        use rt::service::dispatch::Transmission;
        let s = action.stamp;
        if s.binding != notice.binding
            || s.serial != notice.serial
            || s.operation != notice.operation
        {
            return Err(Error::Stale);
        }
        let NoticeKind::Action(output) = &notice.kind else {
            return Err(Error::Protocol);
        };
        let (kind, operation, limit) = match output {
            Output::Prepare {
                key,
                ticket,
                deadline_ns,
                ..
            } if ticket.owner == s.binding => {
                (Self::Begin, Operation::Dispatch(*key), Some(*deadline_ns))
            }
            Output::Protected {
                key,
                ticket,
                deadline_ns,
            } if ticket.owner == s.binding => (
                Self::Protected,
                Operation::Dispatch(*key),
                Some(*deadline_ns),
            ),
            Output::Send {
                key,
                transmission,
                deadline_ns,
                ..
            } => {
                match transmission {
                    Transmission::Packet { epoch, .. } if s.registration_epoch == Some(*epoch) => {}
                    Transmission::Registration { ticket, .. } if ticket.owner == s.binding => (),
                    _ => return Err(Error::Stale),
                }
                (Self::Send, Operation::Dispatch(*key), Some(*deadline_ns))
            }
            Output::Cp(i) => (
                Self::Control(i.wait),
                Operation::Cp {
                    key: Key {
                        binding: i.binding,
                        serial: i.token.serial,
                    },
                    step: i.token.step,
                },
                None,
            ),
            _ => return Err(Error::Protocol),
        };
        if s.operation != Some(operation) || action.deadline_ns != limit {
            return Err(Error::Stale);
        }
        Ok(kind)
    }
}

enum State {
    Reserved,
    Queued(Kind, Box<Notice>),
    Issued(Kind),
    Awaiting { records: bool },
    Unknown,
}

struct Pending {
    action: Action,
    state: State,
    /// The first turn which found it queued.
    seen: Option<u64>,
}

/// A control step has no deadline of its own here, but its driver gives the
/// owner five seconds (SEND_TIMEOUT_NS) to answer. One still in this queue
/// after this long is refused, so that the driver hears a known "not sent"
/// in time instead of taking the silence for an unknown write.
pub(crate) const CONTROL_HOLD_NS: u64 = 3_000_000_000;
/// A transmission still in this queue this close to its own deadline is
/// refused, before the dispatcher's timer makes its absence a doubt.
pub(crate) const SEND_MARGIN_NS: u64 = 1_000_000_000;

/// One action refused by `expire`, for the journal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Expired {
    pub(crate) control: bool,
    pub(crate) waited_ns: u64,
}

impl Pending {
    fn slot(&self) -> Slot {
        self.action.stamp.binding.slot
    }
    fn matches(&self, c: Completion) -> bool {
        self.action.stamp.worker_epoch == c.worker_epoch
            && self.action.stamp.operation == Some(c.operation)
            && c.serial.is_none()
            && matches!(
                (c.operation, c.result),
                (
                    Operation::Dispatch(_),
                    ResultOf::Prepared
                        | ResultOf::Delivery(_)
                        | ResultOf::Failed(_)
                        | ResultOf::Unknown
                ) | (
                    Operation::Cp { .. },
                    ResultOf::Control(_) | ResultOf::Unknown
                )
            )
    }
}

/// Preserve monotonic operation identifiers after records have been drained.
/// Delayed CP steps can have a lower serial than a newer dispatch operation.
#[derive(Clone, Copy, Default)]
struct Floor {
    generation: u64,
    worker: u64,
    dispatch: u64,
    control: (u64, u8),
}

impl Floor {
    fn advance(&mut self, a: Action, busy: bool) -> Result<()> {
        let s = a.stamp;
        if s.route != Route::Execute
            || s.binding.generation == 0
            || s.worker_epoch == 0
            || s.registration_epoch == Some(0)
            || s.serial
                .is_some_and(|n| n <= s.worker_epoch || n >= a.mm_serial)
            || a.mm_serial <= s.worker_epoch
            || a.mm_serial > i64::MAX as u64
        {
            return Err(Error::Stale);
        }
        let op = s.operation.ok_or(Error::Protocol)?;
        let k = key(op);
        if k.binding != s.binding || k.serial == 0 {
            return Err(Error::Stale);
        }
        let mut next = *self;
        if s.binding.generation != self.generation || s.worker_epoch != self.worker {
            if s.binding.generation < self.generation || s.worker_epoch <= self.worker {
                return Err(Error::Stale);
            }
            if busy {
                return Err(Error::InProgress);
            }
            next = Self {
                generation: s.binding.generation,
                worker: s.worker_epoch,
                ..Self::default()
            };
        }
        match op {
            Operation::Dispatch(_) if matches!(a.deadline_ns, Some(1..)) => {
                if k.serial <= next.dispatch {
                    return Err(Error::Stale);
                }
                next.dispatch = k.serial;
            }
            Operation::Cp { step, .. } if a.deadline_ns.is_none() => {
                if (k.serial, step) <= next.control {
                    return Err(Error::Stale);
                }
                next.control = (k.serial, step);
            }
            _ => return Err(Error::Protocol),
        }
        *self = next;
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct Queue {
    entries: VecDeque<Pending>,
    records: VecDeque<Record>,
    floors: [Floor; 2],
    doubts: [bool; 2],
    pipe_unknown: [bool; 2],
    mm_serial: u64,
    turn: u64,
    now_ns: u64,
    fault: bool,
    /// See `take_checked`.
    occupied: [bool; 2],
}

impl Queue {
    pub(crate) fn fault(&self) -> bool {
        self.fault
    }

    /// Handoff can report Unknown one turn before the controller receives
    /// that input. An in-flight action awaiting a verdict is not a doubt.
    pub(crate) fn uncertain(&self) -> bool {
        self.doubts.contains(&true)
            || self.pipe_unknown.contains(&true)
            || self
                .entries
                .iter()
                .any(|entry| matches!(entry.state, State::Unknown))
    }
    /// The doubt of one line alone.
    pub(crate) fn doubtful(&self, slot: Slot) -> bool {
        !self.fault && self.frozen(slot)
    }

    /// The worker of this line has ended. None of its actions can be answered
    /// or repeated any more.
    pub(crate) fn release(&mut self, slot: Slot) {
        self.entries.retain(|e| e.slot() != slot);
        self.doubts[slot as usize] = false;
        self.pipe_unknown[slot as usize] = false;
    }

    pub(crate) fn idle(&self) -> bool {
        !self.fault
            && self.entries.is_empty()
            && self.records.is_empty()
            && !self.doubts.contains(&true)
            && !self.pipe_unknown.contains(&true)
    }
    pub(crate) fn holds(&self, b: Binding) -> bool {
        self.fault
            || self.doubts[b.slot as usize]
            || self.pipe_unknown[b.slot as usize]
            || self.entries.iter().any(|e| e.slot() == b.slot)
            || self.records.iter().any(|r| r.slot() == b.slot)
    }
    pub(crate) fn pop(&mut self) -> Option<Record> {
        self.records.pop_front()
    }
    /// Ready work is due on the next nonblocking turn. Issued requests
    /// retain Controller's original deadline, never a new timeout here.
    pub(crate) fn deadline_ns(&self) -> Option<u64> {
        (!self.fault
            && (!self.records.is_empty()
                || self
                    .entries
                    .iter()
                    .any(|e| matches!(e.state, State::Queued(..)))))
        .then_some(self.now_ns)
    }

    fn frozen(&self, slot: Slot) -> bool {
        self.fault
            || self.doubts[slot as usize]
            || self.pipe_unknown[slot as usize]
            || self
                .entries
                .iter()
                .any(|e| e.slot() == slot && matches!(e.state, State::Unknown))
    }

    fn record(&mut self, value: Record) {
        if self.records.len() >= MAX_RECORDS {
            // The caller failed to drain its records. Lose no previously
            // queued evidence and authorize no more work in this owner.
            self.fault = true;
        } else {
            self.records.push_back(value);
        }
    }

    fn reserve(&mut self, a: Action) -> Result<()> {
        let slot = a.stamp.binding.slot;
        if self.fault
            || self
                .entries
                .iter()
                .any(|e| matches!(e.state, State::Reserved))
        {
            return Err(Error::InProgress);
        }
        if a.mm_serial <= self.mm_serial {
            return Err(Error::Stale);
        }
        let used = self.entries.iter().filter(|e| e.slot() == slot).count();
        self.floors[slot as usize].advance(a, used != 0)?;
        self.mm_serial = a.mm_serial;
        if self.frozen(slot) {
            return Err(Error::InProgress);
        }
        if used == MAX_PER_SLOT {
            return Err(Error::TooMany);
        }
        self.entries.push_back(Pending {
            action: a,
            state: State::Reserved,
            seen: None,
        });
        Ok(())
    }

    fn reject(&mut self, stamp: Stamp, error: Error) {
        // Only a failed final Controller::take_action consumes a pending
        // reservation. A duplicate refusal cannot cancel an issued command.
        if self
            .entries
            .back()
            .is_some_and(|e| matches!(e.state, State::Reserved) && e.action.stamp == stamp)
        {
            self.entries.pop_back();
        }
        self.record(Record::Rejected(stamp, error));
    }

    fn enqueue(&mut self, action: Action, notice: Notice) {
        let entry = self
            .entries
            .back_mut()
            .filter(|e| e.action == action && matches!(e.state, State::Reserved));
        match (entry, Kind::check(action, &notice)) {
            (Some(e), Ok(kind)) => e.state = State::Queued(kind, Box::new(notice)),
            _ => {
                self.fault = true;
                self.reject(action.stamp, Error::Protocol);
            }
        }
    }

    /// The lines which can take no packet in this turn.
    pub(crate) fn occupy(&mut self, lines: [bool; 2]) {
        self.occupied = lines;
    }

    /// The caller increments turn once per scheduler iteration, independently
    /// of the number of IMS inputs it feeds. A refused head also uses the turn.
    pub(crate) fn take(
        &mut self,
        turn: u64,
        work: &Work,
        backend: &Backend,
        now_ns: u64,
    ) -> Result<Option<Dispatch>> {
        self.take_checked(turn, now_ns, |s| {
            let b = s.binding;
            if backend.line(b.slot).owner != b
                || work.ims.binding(b.slot) != Some(b)
                || work.ims.worker_epoch(b) != Some(s.worker_epoch)
                || work.ims.registration_epoch(b) != s.registration_epoch
            {
                return Err(Error::Stale);
            }
            if work.ims.uncertain(b.slot).is_some() || work.ims_journal.holds(b) {
                return Err(Error::InProgress);
            }
            // Same-generation interrupt retains its worker key while the
            // Controller drains. That key is no longer an authorization.
            if !work.ims.readiness(b).worker {
                return Err(Error::WrongState);
            }
            Ok(())
        })
    }

    fn take_checked(
        &mut self,
        turn: u64,
        now_ns: u64,
        check: impl FnOnce(Stamp) -> Result<()>,
    ) -> Result<Option<Dispatch>> {
        if turn == 0 || turn < self.turn || now_ns < self.now_ns {
            return Err(Error::Stale);
        }
        if self.fault {
            return Err(Error::InProgress);
        }
        self.now_ns = now_ns;
        if self.turn == turn {
            return Ok(None);
        }
        self.turn = turn;
        // A packet waits here while its line still hands over a request of its
        // registration, and what is behind it on this line waits with it.
        // Its deadline stays. Refused for that, an INVITE was the end of a
        // call and of the registration.
        let mut waits = [false; 2];
        let Some(at) = self.entries.iter().position(|e| {
            let State::Queued(kind, _) = &e.state else {
                return false;
            };
            let i = e.slot() as usize;
            let in_time = e.action.deadline_ns.is_none_or(|n| now_ns < n);
            waits[i] |= self.occupied[i] && in_time && *kind == Kind::Send;
            !waits[i]
        }) else {
            return Ok(None);
        };
        let a = self.entries[at].action;
        if self.frozen(a.stamp.binding.slot) {
            // The line itself is on its way out. That is no error of the
            // turn, which may be the one of the other line.
            self.entries.remove(at);
            self.reject(a.stamp, Error::InProgress);
            return Ok(None);
        }
        let gate = if a.deadline_ns.is_some_and(|n| now_ns >= n) {
            Err(Error::Timeout)
        } else {
            check(a.stamp)
        };
        if let Err(error) = gate {
            self.entries.remove(at);
            self.reject(a.stamp, error);
            return Err(error);
        }
        let state = &mut self.entries[at].state;
        let State::Queued(kind, _) = state else {
            return Err(Error::Protocol);
        };
        let issued = State::Issued(*kind);
        let State::Queued(_, notice) = std::mem::replace(state, issued) else {
            return Err(Error::Protocol);
        };
        Ok(Some(Dispatch {
            action: a,
            notice: *notice,
        }))
    }
}

impl Queue {
    /// Refuse what no turn could hand over in time. Such an action never
    /// left this queue, so its refusal is a known "not sent". Run at the
    /// start of every scheduler turn, also when the rest of the turn ends
    /// early: a held turn (or a phone that slept) must not turn the
    /// dispatcher's deadline into an unknown write and end the service.
    pub(crate) fn expire(&mut self, now_ns: u64) -> Vec<Expired> {
        let mut expired = Vec::new();
        let mut at = 0;
        while at < self.entries.len() {
            let entry = &mut self.entries[at];
            let State::Queued(kind, _) = &entry.state else {
                at += 1;
                continue;
            };
            let seen = *entry.seen.get_or_insert(now_ns);
            let control = matches!(kind, Kind::Control(_));
            let late = if control {
                now_ns.saturating_sub(seen) >= CONTROL_HOLD_NS
            } else {
                entry
                    .action
                    .deadline_ns
                    .is_some_and(|d| now_ns.saturating_add(SEND_MARGIN_NS) >= d)
            };
            if !late {
                at += 1;
                continue;
            }
            let stamp = entry.action.stamp;
            self.entries.remove(at);
            self.record(Record::Rejected(stamp, Error::Timeout));
            expired.push(Expired {
                control,
                waited_ns: now_ns.saturating_sub(seen),
            });
        }
        expired
    }

    /// Mark loss of an authoritative disposition without replaying an
    /// operation. An empty Runtime snapshot is not independent proof.
    pub(crate) fn unknown(&mut self, action: Action) -> Result<()> {
        let pending = self
            .entries
            .iter_mut()
            .find(|e| e.action == action)
            .ok_or(Error::Stale)?;
        if !matches!(pending.state, State::Issued(_) | State::Awaiting { .. }) {
            return Err(Error::WrongState);
        }
        pending.state = State::Unknown;
        self.record(Record::Unknown(action));
        Ok(())
    }

    /// Check once, before giving the input to Work::ims_input. A rejected
    /// input there must not be reissued. A CP Record is a distinct observed
    /// line validated by the CP owner, not a second submission receipt.
    pub(crate) fn result<'i>(&mut self, action: Action, input: Input<'i>) -> Result<Input<'i>> {
        let pending = self
            .entries
            .iter_mut()
            .find(|e| e.action == action)
            .ok_or(Error::Stale)?;
        let op = action.stamp.operation.ok_or(Error::Protocol)?;
        let mut records = false;
        let mut uncertain = false;
        match (&pending.state, &input) {
            (State::Issued(Kind::Begin), Input::Begin { key, .. })
            | (State::Issued(Kind::Protected), Input::Protected { key, .. })
                if op == Operation::Dispatch(*key) => {}
            (State::Issued(kind), Input::Delivery { key, outcome })
                if op == Operation::Dispatch(*key) =>
            {
                if *kind != Kind::Send && *outcome == rt::Outcome::Confirmed {
                    return Err(Error::WrongState);
                }
                uncertain = *outcome == rt::Outcome::Unknown;
            }
            (state, Input::Cp(event)) => {
                let Operation::Cp { key, step } = op else {
                    return Err(Error::Stale);
                };
                let expected = cp::Token {
                    serial: key.serial,
                    step,
                };
                match (state, event) {
                    (State::Issued(Kind::Control(wait)), cp::Event::Sent { token, .. })
                        if *token == expected =>
                    {
                        records = matches!(wait, cp::Wait::Verdict { .. });
                    }
                    (State::Issued(Kind::Control(_)), cp::Event::SendFailed(t))
                        if *t == expected => {}
                    (State::Issued(Kind::Control(_)), cp::Event::SendUnknown(t))
                        if *t == expected =>
                    {
                        uncertain = true
                    }
                    (State::Awaiting { records: true }, cp::Event::Record { token, .. })
                        if *token == expected =>
                    {
                        return Ok(input)
                    }
                    _ => return Err(Error::Stale),
                }
            }
            _ => return Err(Error::Stale),
        }
        if uncertain {
            self.unknown(action)?;
        } else {
            pending.state = State::Awaiting { records };
        }
        Ok(input)
    }

    fn complete(&mut self, c: Completion) {
        // A pipe write can become uncertain after a previously authorized
        // action was queued. The detached handoff must see that fence too.
        if let (Operation::Pipe(k), ResultOf::Pipe(rt::Delivery::Unknown)) = (c.operation, c.result)
        {
            self.pipe_unknown[k.binding.slot as usize] = true;
        }
        if let Some(at) = self.entries.iter().position(|e| e.matches(c)) {
            let item = &self.entries[at];
            // Retain an issued command if its physical disposition was
            // lost. A stale completion cannot retire another worker's step.
            let ambiguous = matches!(
                c.result,
                ResultOf::Unknown
                    | ResultOf::Delivery(rt::Outcome::Unknown)
                    | ResultOf::Control(
                        cp::Verdict::SendUnknown | cp::Verdict::Timeout | cp::Verdict::Interrupted
                    )
            );
            if ambiguous && !matches!(item.state, State::Unknown) {
                let action = item.action;
                self.entries[at].state = State::Unknown;
                self.record(Record::Unknown(action));
            } else if !matches!(item.state, State::Unknown) {
                self.entries.remove(at);
            }
        }
        self.record(Record::Complete(c));
    }
}

/// One short borrow per Work turn. The CS map contains the currently
/// circuit-registered binding for each slot, never just a slot number.
/// Keep this external admission journal independent of Work's borrowed
/// dialogue journal, which the consumers may use during the same turn.
pub(crate) struct Owner<'a, P> {
    ports: &'a mut P,
    journal: &'a mut Journal,
    queue: &'a mut Queue,
    circuit: [Option<Binding>; 2],
}

impl<'a, P: rt::Ports> Owner<'a, P> {
    pub(super) fn retain_doubts(&mut self, values: &[rt::Doubt]) {
        self.journal.retain_doubts(values);
        for value in values {
            self.queue.doubts[value.key.binding.slot as usize] = true;
        }
    }

    pub(crate) fn new(
        ports: &'a mut P,
        journal: &'a mut Journal,
        queue: &'a mut Queue,
        circuit: [Option<Binding>; 2],
    ) -> Self {
        Self {
            ports,
            journal,
            queue,
            circuit,
        }
    }
}

impl<P: rt::Ports> ims_pump::Journal for Owner<'_, P> {
    fn admit(&mut self, attempt: rt::Attempt) -> Result<()> {
        if self.queue.frozen(attempt.binding.slot) {
            return Err(Error::InProgress);
        }
        self.journal.admit(attempt)
    }

    fn finish(&mut self, attempt: rt::Attempt, result: Result<Option<rt::Receipt>>) {
        self.journal.finish(attempt, result);
    }

    fn complete(&mut self, value: Completion) {
        self.journal.complete(value);
        self.queue.complete(value);
    }

    fn doubts(&mut self, values: &[rt::Doubt]) {
        self.journal.doubts(values);
        for slot in Slot::ALL {
            self.queue.doubts[slot as usize] = values.iter().any(|d| d.key.binding.slot == slot);
        }
    }
}

impl<P: rt::Ports> ims_pump::Owner for Owner<'_, P> {
    type Io = P;
    fn ports(&mut self) -> Result<&mut P> {
        if self.queue.fault {
            return Err(Error::InProgress);
        }
        Ok(self.ports)
    }

    fn circuit(&self, owner: Binding) -> bool {
        owner.generation != 0 && self.circuit[owner.slot as usize] == Some(owner)
    }

    fn reserve(&mut self, action: Action) -> Result<()> {
        if self.journal.holds(action.stamp.binding) {
            return Err(Error::InProgress);
        }
        self.queue.reserve(action)
    }

    fn enqueue(&mut self, action: Action, notice: Notice) {
        self.queue.enqueue(action, notice);
    }

    fn reject(&mut self, stamp: Stamp, error: Error) {
        self.queue.reject(stamp, error);
    }

    fn notice(&mut self, event: Event) -> Result<()> {
        if event.route != Route::Owner || event.worker_epoch == 0 {
            return Err(Error::Stale);
        }
        self.queue.record(Record::Notice(event));
        if self.queue.fault {
            Err(Error::TooMany)
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::ims_pump::{Journal as _, Owner as _};
    use super::*;
    use a22x_telephony::subscription::{Line, LineState};
    use rt::service::dispatch::{Source, Transmission};
    use std::num::NonZeroU32;

    fn binding(slot: Slot) -> Binding {
        Binding {
            slot,
            generation: 1,
        }
    }
    fn request(slot: Slot, serial: u64, mm_serial: u64, step: Option<u8>) -> (Action, Notice) {
        let binding = binding(slot);
        let key = Key { binding, serial };
        let (op, out, deadline_ns) = if let Some(step) = step {
            (
                Operation::Cp { key, step },
                Output::Cp(cp::Intent {
                    outgoing_start: None,
                    closes: false,
                    sound: None,
                    binding,
                    command: cp::Command::Status,
                    token: cp::Token { serial, step },
                    wait: cp::Wait::Verdict { quick: true },
                    data: vec![],
                }),
                None,
            )
        } else {
            (
                Operation::Dispatch(key),
                Output::Send {
                    key,
                    source: Source::Idle,
                    deadline_ns: 150,
                    transmission: Transmission::Packet {
                        epoch: 5,
                        answer: true,
                        text: String::new(),
                    },
                },
                Some(150),
            )
        };
        let stamp = Stamp {
            binding,
            worker_epoch: 7,
            registration_epoch: Some(5),
            serial: None,
            operation: Some(op),
            route: Route::Execute,
        };
        (
            Action {
                stamp,
                mm_serial,
                deadline_ns,
            },
            Notice {
                binding,
                serial: None,
                operation: Some(op),
                kind: NoticeKind::Action(out),
            },
        )
    }

    fn enqueue(q: &mut Queue, item: (Action, Notice)) -> Action {
        let (a, n) = item;
        let mut j = Journal::default();
        let mut io = ();
        let mut o = Owner::new(&mut io, &mut j, q, [None; 2]);
        o.reserve(a).unwrap();
        o.enqueue(a, n);
        assert!(!q.fault());
        a
    }
    fn issued(q: &mut Queue, turn: u64) -> Action {
        let out = q.take_checked(turn, 100, |_| Ok(())).unwrap().unwrap();
        assert_eq!(out.notice.operation, out.action.stamp.operation);
        out.action
    }
    fn completion(a: Action, result: ResultOf) -> Completion {
        Completion {
            worker_epoch: a.stamp.worker_epoch,
            operation: a.stamp.operation.unwrap(),
            serial: None,
            result,
        }
    }
    fn delivery(a: Action, outcome: rt::Outcome) -> Input<'static> {
        Input::Delivery {
            key: key(a.stamp.operation.unwrap()),
            outcome,
        }
    }

    #[test]
    fn an_empty_work_turn_neither_creates_a_reader_nor_submits_an_action() {
        use super::super::Id;
        struct Empty;
        impl ims_pump::Consumers for Empty {
            fn voice_target(&mut self, _: &Work, _: &Event) -> Result<Option<Id>> {
                panic!("unexpected voice target")
            }
            fn voice_event(
                &mut self,
                _: &mut Work,
                _: &mut Backend,
                _: &Event,
                _: Option<Id>,
                _: bool,
            ) -> Result<()> {
                panic!("unexpected voice event")
            }
            fn ussd_event(&mut self, _: &mut Work, _: &mut Backend, _: &Event) -> Result<()> {
                panic!("unexpected USSI event")
            }
            fn ussd_refresh(&mut self, _: &mut Work, _: &Backend, _: Binding) -> Result<()> {
                panic!("unexpected USSI refresh")
            }
        }
        let (mut q, mut j, mut io) = (Queue::default(), Journal::default(), ());
        let mut w = Work::new(None);
        let mut b = Backend::new(NonZeroU32::new(1).unwrap());
        for slot in Slot::ALL {
            b.update_line(Line {
                owner: binding(slot),
                state: LineState::Home,
            })
            .unwrap();
        }
        let mut o = Owner::new(&mut io, &mut j, &mut q, [None; 2]);
        w.ims_step(&mut b, &mut o, &mut Empty).unwrap();
        assert!(q.take(1, &w, &b, 10).unwrap().is_none());
        assert!(w.ims_drained() && q.idle() && j.idle());
        assert_eq!(w.ims_poll_fds(), [-1; 4]);
    }

    #[test]
    fn fifo_is_one_issue_per_outer_turn_in_both_sim_orders() {
        for [one, two] in [Slot::ALL, [Slot::Two, Slot::One]] {
            let mut q = Queue::default();
            let a = enqueue(&mut q, request(one, 9, 10, None));
            let b = enqueue(&mut q, request(two, 9, 11, None));
            assert_eq!(q.deadline_ns(), Some(0));
            assert_eq!(issued(&mut q, 1), a);
            assert!(q.take_checked(1, 100, |_| panic!()).unwrap().is_none());
            assert!(matches!(
                q.take_checked(2, 99, |_| panic!()),
                Err(Error::Stale)
            ));
            assert_eq!(issued(&mut q, 2), b);
            assert_eq!(q.deadline_ns(), None);
            assert!(matches!(
                q.take_checked(1, 100, |_| panic!()),
                Err(Error::Stale)
            ));
            for item in [b, a] {
                assert!(q
                    .result(item, delivery(item, rt::Outcome::Confirmed))
                    .is_ok());
                assert!(q
                    .result(item, delivery(item, rt::Outcome::Rejected))
                    .is_err());
                q.complete(completion(item, ResultOf::Delivery(rt::Outcome::Confirmed)));
                assert!(
                    matches!(q.pop(), Some(Record::Complete(c)) if c.operation == item.stamp.operation.unwrap())
                );
            }
            assert!(q.idle());
            assert_eq!(q.reserve(request(one, 9, 12, None).0), Err(Error::Stale));
        }
    }

    #[test]
    fn expired_and_unowned_offers_are_terminal_even_with_more_actions_ready() {
        let mut w = Work::new(None);
        let mut b = Backend::new(NonZeroU32::new(1).unwrap());
        let mut q = Queue::default();
        for slot in Slot::ALL {
            b.update_line(Line {
                owner: binding(slot),
                state: LineState::Home,
            })
            .unwrap();
            let a = enqueue(&mut q, request(slot, 3, 10 + slot as u64, None));
            assert!(matches!(
                q.take(1 + slot as u64, &w, &b, 100),
                Err(Error::Stale)
            ));
            assert!(matches!(q.pop(), Some(Record::Rejected(s, Error::Stale)) if s == a.stamp));
            assert!(q.idle());
        }
        let a = enqueue(&mut q, request(Slot::Two, 4, 12, None));
        let b2 = enqueue(&mut q, request(Slot::One, 4, 13, Some(0)));
        assert!(matches!(
            q.take_checked(3, 150, |_| panic!()),
            Err(Error::Timeout)
        ));
        assert!(matches!(q.pop(), Some(Record::Rejected(s, Error::Timeout)) if s == a.stamp));
        assert!(q.take_checked(3, 150, |_| panic!()).unwrap().is_none());
        assert_eq!(
            q.take_checked(4, 150, |_| Ok(())).unwrap().unwrap().action,
            b2
        );
        w.ims_shutdown().unwrap();
        assert!(w.ims_drained());
    }

    #[test]
    fn a_failed_drain_can_only_add_fences_across_both_slot_orders() {
        for slots in [Slot::ALL, [Slot::Two, Slot::One]] {
            let (mut q, mut j, mut io) = (Queue::default(), Journal::default(), ());
            let [first, second] = slots.map(|slot| rt::Doubt {
                key: Key {
                    binding: binding(slot),
                    serial: 3,
                },
                space: rt::Space::Dispatch,
                serial: None,
            });
            let mut owner = Owner::new(&mut io, &mut j, &mut q, [None; 2]);
            owner.doubts(&[first]);
            assert!(!owner.queue.holds(second.key.binding));
            assert!(!owner.journal.holds(second.key.binding));
            owner.retain_doubts(&[second]);
            owner.retain_doubts(&[]);
            owner.retain_doubts(&[second]);
            assert!(owner.queue.uncertain() && !owner.queue.fault());
            for slot in slots {
                assert!(owner.queue.holds(binding(slot)));
                assert!(owner.journal.holds(binding(slot)));
                assert_eq!(
                    owner.reserve(request(slot, 3, 10, None).0),
                    Err(Error::InProgress)
                );
            }
        }
    }

    #[test]
    fn unknown_stays_fenced_despite_late_success_and_empty_snapshot() {
        for [one, two] in [Slot::ALL, [Slot::Two, Slot::One]] {
            let mut q = Queue::default();
            let a = enqueue(&mut q, request(one, 3, 10, None));
            enqueue(&mut q, request(one, 4, 11, None));
            let b = enqueue(&mut q, request(two, 3, 12, None));
            assert!(!q.uncertain());
            assert!(q.unknown(a).is_err());
            assert_eq!(issued(&mut q, 1), a);
            assert!(!q.uncertain());
            assert!(q.result(a, delivery(a, rt::Outcome::Unknown)).is_ok());
            assert!(q.uncertain());
            assert!(matches!(q.pop(), Some(Record::Unknown(item)) if item == a));
            assert!(q.unknown(a).is_err());
            assert!(q.result(a, delivery(a, rt::Outcome::Confirmed)).is_err());
            let mut j = Journal::default();
            let mut io = ();
            let mut o = Owner::new(&mut io, &mut j, &mut q, [None; 2]);
            o.complete(completion(a, ResultOf::Delivery(rt::Outcome::Confirmed)));
            o.doubts(&[]);
            assert!(q.uncertain());
            assert!(matches!(q.pop(), Some(Record::Complete(_))));
            assert!(q.holds(binding(one)));
            // Refused, on record, and no error for the turn of the other line.
            assert!(matches!(q.take_checked(2, 100, |_| panic!()), Ok(None)));
            assert!(matches!(
                q.pop(),
                Some(Record::Rejected(_, Error::InProgress))
            ));
            assert!(q.uncertain() && q.holds(binding(one)));
            assert_eq!(issued(&mut q, 3), b);
            assert_eq!(
                q.reserve(request(one, 5, 13, None).0),
                Err(Error::InProgress)
            );
            assert!(!q.fault());
        }
    }

    #[test]
    fn two_control_steps_keep_separate_verdicts_and_exact_tokens() {
        for slot in Slot::ALL {
            let mut q = Queue::default();
            let a = enqueue(&mut q, request(slot, 12, 14, Some(0)));
            assert_eq!(issued(&mut q, 1), a);
            let first = cp::Token {
                serial: 12,
                step: 0,
            };
            let next = cp::Token {
                serial: 12,
                step: 1,
            };
            assert!(q.result(a, Input::Cp(cp::Event::SendFailed(next))).is_err());
            assert!(q
                .result(
                    a,
                    Input::Cp(cp::Event::Record {
                        token: first,
                        line: ""
                    })
                )
                .is_err());
            assert!(q
                .result(
                    a,
                    Input::Cp(cp::Event::Sent {
                        token: first,
                        before_seq: 42
                    })
                )
                .is_ok());
            assert!(!q.uncertain());
            assert!(q
                .result(a, Input::Cp(cp::Event::SendFailed(first)))
                .is_err());
            assert!(q
                .result(
                    a,
                    Input::Cp(cp::Event::Record {
                        token: first,
                        line: ""
                    })
                )
                .is_ok());
            let b = enqueue(&mut q, request(slot, 12, 15, Some(1)));
            assert_eq!(issued(&mut q, 2), b);
            q.complete(completion(a, ResultOf::Control(cp::Verdict::Accepted)));
            assert!(q
                .result(
                    a,
                    Input::Cp(cp::Event::Record {
                        token: first,
                        line: ""
                    })
                )
                .is_err());
            assert!(q.result(b, Input::Cp(cp::Event::SendUnknown(next))).is_ok());
            assert!(q.uncertain());
            q.complete(completion(b, ResultOf::Unknown));
            assert!(
                matches!(q.pop(), Some(Record::Complete(c)) if c.operation == a.stamp.operation.unwrap())
            );
            assert!(matches!(q.pop(), Some(Record::Unknown(item)) if item == b));
            assert!(
                matches!(q.pop(), Some(Record::Complete(c)) if c.operation == b.stamp.operation.unwrap())
            );
            assert!(q.pop().is_none());
            assert!(q.holds(binding(slot)));
        }
    }

    #[test]
    fn registration_legs_are_distinct_and_consume_only_matching_inputs() {
        for slot in Slot::ALL {
            let mut q = Queue::default();
            for protected in [false, true] {
                let offset = u64::from(protected);
                let (action, mut n) = request(slot, offset + 1, offset + 11, None);
                let key = key(action.stamp.operation.unwrap());
                let ticket = rt::client::Ticket {
                    owner: binding(slot),
                    serial: 1,
                    kind: rt::client::Kind::Initial,
                };
                let output = if protected {
                    Output::Protected {
                        key,
                        ticket,
                        deadline_ns: 150,
                    }
                } else {
                    let session = rt::client::Session::new(
                        "2001:db8::1".parse().unwrap(),
                        "2001:db8::2".parse().unwrap(),
                        None,
                    )
                    .unwrap();
                    Output::Prepare {
                        key,
                        ticket,
                        session,
                        requested: 60,
                        deadline_ns: 150,
                    }
                };
                n.kind = NoticeKind::Action(output);
                enqueue(&mut q, (action, n));
                assert_eq!(issued(&mut q, offset + 1), action);
                let begin = || Input::Begin {
                    key,
                    paths: &[1],
                    metadata: "",
                };
                let next = || Input::Protected {
                    key,
                    path: 2,
                    metadata: "",
                };
                assert!(q
                    .result(action, if protected { begin() } else { next() })
                    .is_err());
                assert!(q
                    .result(action, delivery(action, rt::Outcome::Confirmed))
                    .is_err());
                assert!(q
                    .result(action, if protected { next() } else { begin() })
                    .is_ok());
                assert!(q
                    .result(action, delivery(action, rt::Outcome::Rejected))
                    .is_err());
                q.complete(completion(action, ResultOf::Prepared));
                assert!(matches!(q.pop(), Some(Record::Complete(_))));
                assert!(q.idle());
            }
        }
    }

    #[test]
    fn mismatched_notice_and_full_records_both_close_admission() {
        let mut q = Queue::default();
        let (a, mut n) = request(Slot::One, 1, 15, None);
        n.binding = binding(Slot::Two);
        q.reserve(a).unwrap();
        q.enqueue(a, n);
        assert!(q.fault());
        assert!(matches!(q.pop(), Some(Record::Rejected(s, Error::Protocol)) if s == a.stamp));
        assert!(q.take_checked(1, 100, |_| panic!()).is_err());
        let mut q = Queue::default();
        for _ in 0..MAX_RECORDS {
            q.reject(a.stamp, Error::Stale);
        }
        assert!(!q.fault());
        q.reject(a.stamp, Error::Protocol);
        assert!(q.fault());
        assert!(q.reserve(a).is_err());
        for _ in 0..MAX_RECORDS {
            assert!(matches!(q.pop(), Some(Record::Rejected(_, Error::Stale))));
        }
        assert!(q.pop().is_none() && !q.idle());
    }

    #[test]
    fn a_failed_reservation_and_a_stale_receipt_do_not_release_an_issued_action() {
        let (mut q, mut j, mut io) = (Queue::default(), Journal::default(), ());
        let original = request(Slot::Two, 4, 10, None).0;
        let mut o = Owner::new(&mut io, &mut j, &mut q, [None; 2]);
        o.reserve(original).unwrap();
        o.reject(original.stamp, Error::Timeout);
        assert!(
            matches!(o.queue.pop(), Some(Record::Rejected(s, Error::Timeout)) if s == original.stamp)
        );
        assert!(o.queue.idle());
        assert_eq!(
            o.reserve(Action {
                mm_serial: 11,
                ..original
            }),
            Err(Error::Stale)
        );
        let item = enqueue(&mut q, request(Slot::Two, 5, 12, None));
        let _ = issued(&mut q, 1);
        let mut late = completion(item, ResultOf::Delivery(rt::Outcome::Confirmed));
        late.worker_epoch -= 1;
        q.complete(late);
        assert!(matches!(q.pop(), Some(Record::Complete(c)) if c == late));
        assert!(q.holds(binding(Slot::Two)));
        q.unknown(item).unwrap();
        assert!(matches!(q.pop(), Some(Record::Unknown(a)) if a == item));
        assert!(q.unknown(item).is_err());
        assert!(q.take_checked(2, 101, |_| panic!()).unwrap().is_none());
    }

    #[test]
    fn slot_pressure_does_not_consume_the_other_slots_capacity() {
        let mut q = Queue::default();
        for seq in 1..=MAX_PER_SLOT as u64 {
            enqueue(&mut q, request(Slot::One, seq, seq + 10, None));
        }
        assert_eq!(
            q.reserve(request(Slot::One, 70, 90, None).0),
            Err(Error::TooMany)
        );
        enqueue(&mut q, request(Slot::Two, 1, 91, None));
        assert!(!q.fault());
    }

    #[test]
    fn owner_notice_record_preserves_the_original_binding_and_epoch() {
        let (mut q, mut j, mut io) = (Queue::default(), Journal::default(), ());
        let mut o = Owner::new(&mut io, &mut j, &mut q, [None; 2]);
        for slot in Slot::ALL {
            let e = Event {
                worker_epoch: 7,
                registration_epoch: None,
                route: Route::Owner,
                notice: Notice {
                    binding: binding(slot),
                    serial: None,
                    operation: None,
                    kind: NoticeKind::Publish(rt::EventKind::AlarmUnavailable),
                },
            };
            o.notice(e).unwrap();
        }
        for slot in Slot::ALL {
            assert!(matches!(q.pop(), Some(Record::Notice(e))
                if e.worker_epoch == 7 && e.notice.binding == binding(slot)));
        }
        assert!(q.idle());
    }

    #[test]
    fn real_journal_requires_exact_authority_and_exact_cs_generation() {
        for slot in Slot::ALL {
            let b = binding(slot);
            let a = rt::Attempt {
                binding: b,
                serial: 11,
                kind: rt::Kind::Ussi,
            };
            let marker = crate::transport::Attempt::fixture(0x1_0000_000b, b, 11, 0);
            let (mut q, mut j, mut io) = (Queue::default(), Journal::default(), ());
            let mut cs = [None; 2];
            cs[slot as usize] = Some(b);
            let mut o = Owner::new(&mut io, &mut j, &mut q, cs);
            let queued = request(slot, 3, 10, None);
            o.reserve(queued.0).unwrap();
            o.enqueue(queued.0, queued.1);
            assert!(o.circuit(b));
            assert!(!o.circuit(Binding { generation: 2, ..b }));
            assert!(o.admit(a).is_err());
            o.journal.expect(a, marker).unwrap();
            o.admit(a).unwrap();
            let receipt = rt::Receipt {
                key: Key {
                    binding: b,
                    serial: 3,
                },
                serial: Some(11),
                delivery: rt::Delivery::Unknown,
            };
            o.finish(a, Ok(Some(receipt)));
            o.complete(Completion {
                worker_epoch: 7,
                serial: receipt.serial,
                operation: Operation::Pipe(receipt.key),
                result: ResultOf::Pipe(rt::Delivery::Unknown),
            });
            o.doubts(&[]);
            assert!(o.journal.holds(b));
            assert!(matches!(o.queue.pop(), Some(Record::Complete(_))));
            assert!(o.queue.holds(b) && !o.queue.idle());
            assert_eq!(
                o.reserve(request(slot, 1, 12, None).0),
                Err(Error::InProgress)
            );
            assert!(o.journal.cancel_unissued(a.serial, marker).is_err());
            assert!(matches!(q.take_checked(1, 100, |_| panic!()), Ok(None)));
            assert!(
                matches!(q.pop(), Some(Record::Rejected(s, Error::InProgress)) if s == queued.0.stamp)
            );
            assert!(q.holds(b));
        }
    }
}
