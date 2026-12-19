//! Single-writer state for the API frontends. Methods mutate no hardware.
//! Dispatch tickets identify the sole operation awaiting a transport result.
use crate::subscription::{Binding, Choice, Line, Lines, Selection, Service, Slot};
use crate::{
    sms_submit::{self, Submission},
    Error,
};
use std::collections::BTreeMap;
use std::num::NonZeroU32;

pub const MAX_OBJECTS: usize = 256;
pub const MAX_TEXT_BYTES: usize = 4 * sms_submit::MAX_CHARACTERS;
// Keep the pre-codec upper bound on text held across all retained objects.
pub const MAX_RETAINED_TEXT_BYTES: usize = MAX_OBJECTS * 16 * 1024;
const MAX_CHANGES: usize = 2 * MAX_OBJECTS + 16;
const DEADLINE_NS: u64 = 30_000_000_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Id(u64);
impl Id {
    pub fn raw(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Direction {
    Incoming,
    Outgoing,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CallState {
    Draft,
    Dialing,
    Alerting,
    Incoming,
    Active,
    Ended,
}

impl CallState {
    pub fn mm(self) -> i32 {
        match self {
            Self::Draft => 0,
            Self::Dialing => 1,
            Self::Alerting => 2,
            Self::Incoming => 3,
            Self::Active => 4,
            Self::Ended => 7,
        }
    }

    pub fn ofono(self) -> Option<&'static str> {
        Some(match self {
            Self::Draft => return None,
            Self::Dialing => "dialing",
            Self::Alerting => "alerting",
            Self::Incoming => "incoming",
            Self::Active => "active",
            Self::Ended => "disconnected",
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum Reason {
    None = 0,
    Started = 1,
    Incoming = 2,
    Accepted = 3,
    Ended = 4,
    Failed = 6,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SmsState {
    Draft,
    Sending,
    Sent,
    Received,
    Failed,
    Uncertain,
}

impl SmsState {
    pub fn mm(self) -> u32 {
        match self {
            // MMSmsState has no FAILED. Failed and uncertain submissions
            // remain outgoing objects and can never be sent a second time.
            Self::Draft | Self::Failed | Self::Uncertain => 0,
            Self::Received => 3,
            Self::Sending => 4,
            Self::Sent => 5,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum State {
    Call(CallState, Reason),
    Sms(SmsState),
}

impl State {
    pub fn service(self) -> Service {
        match self {
            State::Call(_, _) => Service::Voice,
            State::Sms(_) => Service::Messaging,
        }
    }
}

/// Per-message intent. A report request is not a delivery receipt.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Default)]
pub struct SmsOptions {
    relative_minutes: Option<u32>,
    pub delivery_report_request: bool,
}

impl SmsOptions {
    pub fn new(
        relative_minutes: Option<u32>,
        delivery_report_request: bool,
    ) -> Result<Self, Error> {
        if matches!(relative_minutes, Some(0 | 635_041..)) {
            return Err(Error::InvalidArgs);
        }
        Ok(Self {
            relative_minutes,
            delivery_report_request,
        })
    }
    pub fn validity(self) -> Option<u32> {
        self.relative_minutes
    }
}

/// No Debug or serialization of subscriber content. API adapters may read
/// the fields for their own authorized clients. Telemetry gets metadata only.
pub struct Object {
    pub id: Id,
    pub owner: Binding,
    pub direction: Direction,
    pub number: String,
    pub text: Option<String>,
    pub sms_options: SmsOptions,
    pub sms_reference: Option<u8>,
    pub state: State,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Change {
    Line {
        old: Line,
        new: Line,
    },
    Added {
        id: Id,
        owner: Binding,
        direction: Direction,
        state: State,
    },
    State {
        id: Id,
        owner: Binding,
        old: State,
        new: State,
    },
    Removed {
        id: Id,
        owner: Binding,
        state: State,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    Start,
    Answer,
    Hangup,
    Send,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Ticket {
    id: Id,
    owner: Binding,
    serial: u64,
    action: Action,
    issued_ns: u64,
    deadline_ns: u64,
}

impl Ticket {
    pub fn object(self) -> Id {
        self.id
    }
    pub fn owner(self) -> Binding {
        self.owner
    }
    pub fn serial(self) -> u64 {
        self.serial
    }
    pub fn action(self) -> Action {
        self.action
    }
    pub fn deadline(self) -> u64 {
        self.deadline_ns
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Start {
    Submit(Ticket),
    AlreadyStarted,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    Confirmed,
    Rejected,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Flight {
    Pending(Ticket),
    Uncertain(Ticket),
}

/// One TPDU may leave this owner at a time. The borrowed view cannot outlive
/// the current dispatch and carries no Debug or serialization implementation.
pub struct SmsPart<'a> {
    pub number: u8,
    pub total: u8,
    pub bytes: &'a [u8],
}

struct SmsQueue {
    units: Option<Submission>,
    number: u8,
    total: u8,
    issued: bool,
}

pub struct Backend {
    #[cfg(feature = "sms-store")]
    pub(crate) store: Option<Box<crate::sms_store::Store>>,
    #[cfg(feature = "sms-store")]
    pub(crate) writer: Option<Box<crate::sms_store::Writer>>,
    lines: Lines,
    incarnation: NonZeroU32,
    next: u32,
    serial: u32,
    sms_reference: u8,
    sms: Option<SmsQueue>,
    objects: BTreeMap<Id, Object>,
    changes: Vec<Change>,
    flight: Option<Flight>,
    inbound: [[u64; 2]; 2],
}

impl Backend {
    /// The caller must allocate a fresh incarnation per bus ownership period.
    /// No pending request may be reconstructed as an unsent job on restart.
    pub fn new(incarnation: NonZeroU32) -> Self {
        Self {
            #[cfg(feature = "sms-store")]
            store: None,
            #[cfg(feature = "sms-store")]
            writer: None,
            lines: Lines::default(),
            incarnation,
            next: 0,
            serial: 0,
            sms_reference: 0,
            sms: None,
            objects: BTreeMap::new(),
            changes: Vec::new(),
            flight: None,
            inbound: [[0; 2]; 2],
        }
    }

    pub fn line(&self, slot: Slot) -> Line {
        self.lines.get(slot)
    }
    pub fn object(&self, id: Id) -> Result<&Object, Error> {
        self.objects.get(&id).ok_or(Error::NotFound)
    }
    pub fn objects(&self) -> impl Iterator<Item = &Object> {
        self.objects.values()
    }
    pub fn drain(&mut self) -> impl Iterator<Item = Change> + '_ {
        self.changes.drain(..)
    }
    pub fn preferences(&self) -> [Option<Slot>; 3] {
        self.lines.preferences()
    }
    pub fn prefer(&mut self, service: Service, slot: Slot) {
        self.lines.prefer(service, slot);
    }
    pub fn choose(&self, service: Service, sel: Selection) -> Result<Choice, Error> {
        self.lines.choose(service, sel)
    }
    pub fn unresolved(&self) -> Option<Ticket> {
        self.flight.map(|f| match f {
            Flight::Pending(t) | Flight::Uncertain(t) => t,
        })
    }

    fn reserve(&self, count: usize) -> Result<(), Error> {
        if self.changes.len() + count > MAX_CHANGES {
            return Err(Error::TooMany);
        }
        Ok(())
    }

    pub fn update_line(&mut self, line: Line) -> Result<(), Error> {
        let old = self.line(line.owner.slot);
        if old == line {
            return Ok(());
        }
        let replaced = old.owner != line.owner;
        self.reserve(1 + if replaced { self.objects.len() } else { 0 })?;
        self.lines.update(line)?;
        if replaced {
            self.inbound[line.owner.slot as usize] = [0; 2];
            if let Some(ticket) = self.unresolved().filter(|t| t.owner == old.owner) {
                self.flight = Some(Flight::Uncertain(ticket));
                if let Some(queue) = self.sms.as_mut() {
                    queue.units = None;
                }
            }
            // Retire old objects before publishing a different generation.
            // Persistence/history is a separate consumer of these events.
            self.objects.retain(|id, object| {
                if object.owner != old.owner {
                    return true;
                }
                self.changes.push(Change::Removed {
                    id: *id,
                    owner: old.owner,
                    state: object.state,
                });
                false
            });
        }
        self.changes.push(Change::Line { old, new: line });
        Ok(())
    }

    fn add(
        &mut self,
        owner: Binding,
        direction: Direction,
        number: String,
        text: Option<String>,
        sms_options: SmsOptions,
    ) -> Result<Id, Error> {
        self.reserve(1)?;
        if self.objects.len() >= MAX_OBJECTS {
            return Err(Error::TooMany);
        }
        let sms = text.is_some();
        if direction == Direction::Outgoing {
            let digits = number.strip_prefix('+').unwrap_or(&number);
            if digits.is_empty()
                || digits.len() > 80
                || !digits
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (!sms && matches!(c, b'*' | b'#')))
            {
                return Err(Error::InvalidArgs);
            }
        } else if number.len() > 256 || number.chars().any(char::is_control) {
            // Withheld caller IDs and alphanumeric SMS senders are legitimate
            // inbound addresses. They cannot enter the outgoing dial path.
            return Err(Error::InvalidArgs);
        }
        if text
            .as_ref()
            .is_some_and(|s| s.len() > MAX_TEXT_BYTES || s.contains('\0'))
        {
            return Err(Error::InvalidArgs);
        }
        if let Some(body) = &text {
            let retained: usize = self
                .objects()
                .filter_map(|o| o.text.as_ref())
                .map(String::len)
                .sum();
            if body.len() > MAX_RETAINED_TEXT_BYTES.saturating_sub(retained) {
                return Err(Error::TooMany);
            }
        }
        let state = match (sms, direction) {
            (false, Direction::Outgoing) => State::Call(CallState::Draft, Reason::None),
            (false, Direction::Incoming) => State::Call(CallState::Incoming, Reason::Incoming),
            (true, Direction::Outgoing) => State::Sms(SmsState::Draft),
            (true, Direction::Incoming) => State::Sms(SmsState::Received),
        };
        // One voice resource across both adapters and both lines. A new
        // incoming call may supersede a local, unstarted draft only.
        if !sms && self.objects().any(|o| matches!(o.state, State::Call(s,_) if s != CallState::Ended
            && !(s == CallState::Draft && direction == Direction::Incoming && self.unresolved().is_none()))) {
            return Err(Error::InProgress);
        }
        self.next = self.next.checked_add(1).ok_or(Error::TooMany)?;
        let id = Id((u64::from(self.incarnation.get()) << 32) | u64::from(self.next));
        self.objects.insert(
            id,
            Object {
                id,
                owner,
                direction,
                number,
                text,
                sms_options,
                sms_reference: None,
                state,
            },
        );
        self.changes.push(Change::Added {
            id,
            owner,
            direction,
            state,
        });
        Ok(id)
    }

    pub fn create_call(&mut self, selection: Selection, number: String) -> Result<Id, Error> {
        let owner = self.choose(Service::Voice, selection)?.owner;
        self.add(
            owner,
            Direction::Outgoing,
            number,
            None,
            SmsOptions::default(),
        )
    }

    pub fn create_sms(
        &mut self,
        selection: Selection,
        number: String,
        text: String,
    ) -> Result<Id, Error> {
        self.create_sms_with(selection, number, text, SmsOptions::default())
    }

    pub fn create_sms_with(
        &mut self,
        selection: Selection,
        number: String,
        text: String,
        options: SmsOptions,
    ) -> Result<Id, Error> {
        let owner = self.choose(Service::Messaging, selection)?.owner;
        let number = sms_submit::normalize(&number)?;
        if text.is_empty()
            || text.len() > MAX_TEXT_BYTES
            || text.chars().count() > sms_submit::MAX_CHARACTERS
        {
            return Err(Error::InvalidArgs);
        }
        self.add(owner, Direction::Outgoing, number, Some(text), options)
    }

    /// The transport assigns a monotonically increasing sequence in each
    /// (binding, service) stream. A duplicate cannot be keyed by contact.
    pub fn incoming(
        &mut self,
        owner: Binding,
        sequence: u64,
        number: String,
        text: Option<String>,
    ) -> Result<Id, Error> {
        self.lines.require(owner)?;
        let lane = owner.slot as usize;
        let kind = usize::from(text.is_some());
        if sequence <= self.inbound[lane][kind] {
            return Err(Error::Stale);
        }
        let id = self.add(
            owner,
            Direction::Incoming,
            number,
            text,
            SmsOptions::default(),
        )?;
        self.inbound[lane][kind] = sequence;
        Ok(id)
    }

    fn change(&mut self, id: Id, state: State) -> Result<(), Error> {
        self.reserve(1)?;
        let object = self.objects.get_mut(&id).ok_or(Error::NotFound)?;
        let old = object.state;
        if old != state {
            object.state = state;
            self.changes.push(Change::State {
                id,
                owner: object.owner,
                old,
                new: state,
            });
        }
        Ok(())
    }

    /// Only confirmed outgoing network progress can move dialing to active.
    /// Releasing the call is allowed for either direction.
    pub fn call_progress(&mut self, owner: Binding, id: Id, next: CallState) -> Result<(), Error> {
        let object = self.object(id)?;
        if owner != object.owner {
            return Err(Error::Stale);
        }
        if self.unresolved().is_some_and(|t| t.id == id) {
            return Err(Error::InProgress);
        }
        let State::Call(old, _) = object.state else {
            return Err(Error::InvalidArgs);
        };
        let reason = match (old, next) {
            (CallState::Dialing, CallState::Alerting) => Reason::Started,
            (CallState::Dialing | CallState::Alerting, CallState::Active) => Reason::Accepted,
            (_, CallState::Ended) if old != CallState::Ended => Reason::Ended,
            _ => return Err(Error::WrongState),
        };
        self.change(id, State::Call(next, reason))
    }

    pub fn delete(&mut self, owner: Binding, id: Id) -> Result<(), Error> {
        let object = self.object(id)?;
        if object.owner != owner {
            return Err(Error::InvalidArgs);
        }
        if self.unresolved().is_some_and(|t| t.id == id) {
            return Err(Error::InProgress);
        }
        if let State::Call(state, _) = object.state {
            if !matches!(state, CallState::Draft | CallState::Ended) {
                return Err(Error::WrongState);
            }
        }
        self.reserve(1)?;
        let state = object.state;
        self.objects.remove(&id);
        self.changes.push(Change::Removed { id, owner, state });
        Ok(())
    }

    /// A definitive local refusal before a Start ticket exists releases the
    /// voice resource. A failed transfer or a lost reply must never use this.
    pub fn refuse_draft(&mut self, owner: Binding, id: Id) -> Result<(), Error> {
        let object = self.object(id)?;
        if object.owner != owner {
            return Err(Error::Stale);
        }
        if self.unresolved().is_some() {
            return Err(Error::InProgress);
        }
        if object.direction != Direction::Outgoing
            || !matches!(object.state, State::Call(CallState::Draft, Reason::None))
        {
            return Err(Error::WrongState);
        }
        self.change(id, State::Call(CallState::Ended, Reason::Failed))
    }

    /// False means the current outgoing call already started. This method
    /// makes no reservation. The owner rechecks before obtaining the ticket.
    pub fn needs_submission(&self, id: Id, action: Action) -> Result<bool, Error> {
        let object = self.object(id)?;
        let owner = object.owner;
        if action != Action::Hangup {
            self.lines.require(owner)?;
        }
        if self.flight.is_some() {
            return Err(Error::InProgress);
        }
        match (action, object.state) {
            (Action::Start, State::Call(CallState::Dialing | CallState::Alerting, _))
                if object.direction == Direction::Outgoing =>
            {
                return Ok(false)
            }
            (Action::Start, State::Call(CallState::Draft, _)) => {
                if self.objects().any(|o| {
                    o.id != id && matches!(o.state, State::Call(s,_) if s != CallState::Ended)
                }) {
                    return Err(Error::InProgress);
                }
            }
            (Action::Answer, State::Call(CallState::Incoming, _)) => (),
            (Action::Hangup, State::Call(state, _))
                if !matches!(state, CallState::Draft | CallState::Ended) => {}
            (Action::Send, State::Sms(SmsState::Draft)) => {
                if self.objects().any(|o| {
                    o.owner != owner
                        && matches!(o.state,
                    State::Call(s,_) if !matches!(s,CallState::Ended | CallState::Draft))
                }) {
                    return Err(Error::InProgress);
                }
            }
            _ => return Err(Error::WrongState),
        }
        Ok(true)
    }

    pub fn begin(&mut self, id: Id, action: Action, now_ns: u64) -> Result<Start, Error> {
        if !self.needs_submission(id, action)? {
            return Ok(Start::AlreadyStarted);
        }
        let owner = self.object(id)?.owner;
        self.reserve(2)?;
        let deadline_ns = now_ns.checked_add(DEADLINE_NS).ok_or(Error::Protocol)?;
        let serial = self.serial.checked_add(1).ok_or(Error::TooMany)?;
        let ticket = Ticket {
            id,
            owner,
            serial: (u64::from(self.incarnation.get()) << 32) | u64::from(serial),
            action,
            issued_ns: now_ns,
            deadline_ns,
        };
        if action == Action::Send {
            let object = self.object(id)?;
            let reference = self.sms_reference.wrapping_add(1);
            let units = sms_submit::encode(
                &object.number,
                object.text.as_deref().ok_or(Error::Protocol)?,
                reference,
                object.sms_options,
            )?;
            self.change(id, State::Sms(SmsState::Sending))?;
            self.sms_reference = reference;
            self.sms = Some(SmsQueue {
                number: 1,
                total: units.units().len() as u8,
                issued: false,
                units: Some(units),
            });
        }
        self.serial = serial;
        self.flight = Some(Flight::Pending(ticket));
        Ok(Start::Submit(ticket))
    }

    pub(crate) fn check_sms_submission(&self, ticket: Ticket, now_ns: u64) -> Result<(), Error> {
        if self.flight != Some(Flight::Pending(ticket)) || ticket.action != Action::Send {
            return Err(Error::Stale);
        }
        if now_ns < ticket.issued_ns {
            return Err(Error::Protocol);
        }
        if now_ns >= ticket.deadline_ns {
            return Err(Error::Timeout);
        }
        self.lines.require(ticket.owner)
    }

    /// An SMSC lookup or a gap after a confirmed part has no unresolved
    /// submit receipt. Never use this to clear an issued part.
    pub(crate) fn abort_unissued(&mut self, ticket: Ticket) -> Result<(), Error> {
        if self.unresolved() != Some(ticket) || !self.sms.as_ref().is_some_and(|q| !q.issued) {
            return Err(Error::Stale);
        }
        match self.resolve(ticket, Outcome::Rejected) {
            Err(Error::Rejected | Error::Stale) => Ok(()),
            other => other,
        }
    }

    pub(crate) fn set_sms_reference(&mut self, ticket: Ticket, reference: u8) -> Result<(), Error> {
        let object = self.objects.get_mut(&ticket.id).ok_or(Error::Stale)?;
        if object.owner != ticket.owner
            || object.state != State::Sms(SmsState::Sent)
            || object.sms_reference.is_some()
        {
            return Err(Error::Protocol);
        }
        object.sms_reference = Some(reference);
        Ok(())
    }

    pub fn sms_progress(&self, ticket: Ticket) -> Option<(u8, u8)> {
        if self.unresolved() != Some(ticket) {
            return None;
        }
        self.sms.as_ref().map(|q| (q.number, q.total))
    }

    /// The caller must durably record the ticket before requesting a part.
    /// A duplicate take is never interpreted as permission to transmit again.
    pub fn take_sms_part(&mut self, ticket: Ticket, now_ns: u64) -> Result<SmsPart<'_>, Error> {
        self.check_sms_submission(ticket, now_ns)?;
        let q = self.sms.as_mut().ok_or(Error::Protocol)?;
        if q.issued {
            return Err(Error::InProgress);
        }
        let bytes = q
            .units
            .as_ref()
            .and_then(|u| u.units().get(usize::from(q.number) - 1))
            .ok_or(Error::Protocol)?;
        q.issued = true;
        Ok(SmsPart {
            number: q.number,
            total: q.total,
            bytes,
        })
    }

    /// Returns false only when another part remains eligible for dispatch.
    /// One deadline covers the entire request, including all its parts.
    pub fn finish_sms_part(
        &mut self,
        ticket: Ticket,
        number: u8,
        outcome: Outcome,
        now_ns: u64,
    ) -> Result<bool, Error> {
        if self.flight != Some(Flight::Pending(ticket)) || ticket.action != Action::Send {
            return Err(Error::Stale);
        }
        if now_ns < ticket.issued_ns {
            return Err(Error::Protocol);
        }
        let q = self.sms.as_mut().ok_or(Error::Protocol)?;
        if q.number != number || !q.issued {
            return Err(Error::Stale);
        }
        if outcome == Outcome::Confirmed && number < q.total && now_ns < ticket.deadline_ns {
            q.number += 1;
            q.issued = false;
            return Ok(false);
        }
        self.finish_inner(ticket, outcome, now_ns).map(|()| true)
    }

    /// A timeout is never a negative acknowledgement. Keep the ticket
    /// unresolved until the owner obtains evidence for that exact transaction.
    pub fn finish(&mut self, ticket: Ticket, outcome: Outcome, now_ns: u64) -> Result<(), Error> {
        if outcome == Outcome::Confirmed && matches!(self.sms_progress(ticket), Some((_, 2..))) {
            return Err(Error::Protocol);
        }
        self.finish_inner(ticket, outcome, now_ns)
    }

    fn finish_inner(&mut self, ticket: Ticket, outcome: Outcome, now_ns: u64) -> Result<(), Error> {
        if self.flight != Some(Flight::Pending(ticket)) {
            return Err(Error::Stale);
        }
        if now_ns < ticket.issued_ns {
            return Err(Error::Protocol);
        }
        if now_ns >= ticket.deadline_ns || outcome == Outcome::Unknown {
            if ticket.action == Action::Send {
                self.change(ticket.id, State::Sms(SmsState::Uncertain))?;
                if let Some(queue) = self.sms.as_mut() {
                    queue.units = None;
                }
            }
            self.flight = Some(Flight::Uncertain(ticket));
            return Err(Error::Timeout);
        }
        self.resolve(ticket, outcome)
    }

    pub fn reconcile(&mut self, ticket: Ticket, outcome: Outcome) -> Result<(), Error> {
        if matches!(self.sms_progress(ticket), Some((_, 2..))) {
            return Err(Error::Protocol);
        }
        self.reconcile_inner(ticket, outcome)
    }

    pub fn reconcile_sms_part(
        &mut self,
        ticket: Ticket,
        number: u8,
        outcome: Outcome,
    ) -> Result<(), Error> {
        if self.sms_progress(ticket).map(|p| p.0) != Some(number) {
            return Err(Error::Stale);
        }
        self.reconcile_inner(ticket, outcome)
    }

    fn reconcile_inner(&mut self, ticket: Ticket, outcome: Outcome) -> Result<(), Error> {
        if self.flight != Some(Flight::Uncertain(ticket)) {
            return Err(Error::Stale);
        }
        if outcome == Outcome::Unknown {
            return Err(Error::Timeout);
        }
        // A late positive result for an earlier part cannot establish that
        // the unsent tail reached the network. Nothing is resumed here.
        let partial = self
            .sms
            .as_ref()
            .is_some_and(|q| q.total > 1 && (q.number != q.total || !q.issued));
        self.resolve(ticket, if partial { Outcome::Rejected } else { outcome })
    }

    fn resolve(&mut self, ticket: Ticket, outcome: Outcome) -> Result<(), Error> {
        if self.line(ticket.owner.slot).owner != ticket.owner {
            // The receipt resolves the fence but cannot touch a new card.
            self.flight = None;
            self.sms = None;
            return Err(Error::Stale);
        }
        let confirmed = outcome == Outcome::Confirmed;
        let state = match (ticket.action, confirmed) {
            (Action::Start, true) => State::Call(CallState::Dialing, Reason::Started),
            (Action::Start, false) => State::Call(CallState::Ended, Reason::Failed),
            (Action::Answer, true) => State::Call(CallState::Active, Reason::Accepted),
            (Action::Hangup, true) => State::Call(CallState::Ended, Reason::Ended),
            (Action::Answer | Action::Hangup, false) => self.object(ticket.id)?.state,
            (Action::Send, true) => State::Sms(SmsState::Sent),
            (Action::Send, false) => State::Sms(SmsState::Failed),
        };
        self.change(ticket.id, state)?;
        self.flight = None;
        self.sms = None;
        if confirmed {
            Ok(())
        } else {
            Err(Error::Rejected)
        }
    }
}
