//! Single-writer state for the API frontends. Methods mutate no hardware.
//! Dispatch tickets identify the sole operation awaiting a transport result.
use crate::subscription::{Binding, Choice, Line, LineState, Lines, Selection, Service, Slot};
use crate::{
    sms_submit::{self, Submission},
    Error,
};
use std::collections::BTreeMap;
use std::num::{NonZeroU32, NonZeroU64};

mod emergency;
mod emergency_table;
pub mod screening;
pub mod screening_match;

pub const MAX_OBJECTS: usize = 256;
/// Places which only calls can take. Messages that no client deletes would
/// otherwise keep the user from dialling, also an emergency number.
pub const CALL_ROOM: usize = 64;
/// Uncollected calls which ended without being presented.
pub const MAX_MISSED: usize = 32;

mod second;
pub const MAX_TEXT_BYTES: usize = 4 * sms_submit::MAX_CHARACTERS;
// Keep the pre-codec upper bound on text held across all retained objects.
pub const MAX_RETAINED_TEXT_BYTES: usize = MAX_OBJECTS * 16 * 1024;
const MAX_CHANGES: usize = 2 * MAX_OBJECTS + 16;
const DEADLINE_NS: u64 = 30_000_000_000;
/// A recent CALL_LIST response has at most one inventory read interval
/// to authorize a manual answer while the CS radio is searching.
pub const CS_LIST_NS: u64 = 1_200_000_000;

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
    Held,
    Waiting,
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
            Self::Held => 5,
            Self::Waiting => 6,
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
            Self::Held => "held",
            Self::Waiting => "waiting",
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
    /// MM REFUSED_OR_BUSY from the remote party.
    Declined = 5,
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
    /// Aggregate TP-ST of matched status reports. None means no report:
    /// MM DeliveryState stays unknown (0x100), never "delivered".
    pub delivery_status: Option<u8>,
    /// TS 23.038 message class of a received SMS. None: not stated (MM -1).
    pub sms_class: Option<u8>,
    /// Replace type 1..=7 (PID 0x41..=0x47) of a received SMS: it replaces
    /// the earlier one of the same sender, type and card in the client.
    pub sms_replace: Option<u8>,
    /// A delivery status report published as its own received SMS, the way
    /// ModemManager does: clients may have deleted the submitted object.
    pub sms_report: bool,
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
    Number {
        id: Id,
        owner: Binding,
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

/// Origin of a specific 0202 indication. Generic and IMS incoming objects
/// cannot obtain this capability, even if they later receive a number.
#[derive(Clone, Copy)]
pub struct CsIncoming {
    id: Id,
    owner: Binding,
    sequence: u64,
}

impl CsIncoming {
    pub fn object(self) -> Id {
        self.id
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Ticket {
    id: Id,
    owner: Binding,
    serial: u64,
    action: Action,
    issued_ns: u64,
    deadline_ns: u64,
    cs_answer_until: Option<NonZeroU64>,
    /// A call for help: its line needs no network.
    ahead: bool,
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
    /// Upper bound for the first write only. A written Answer still waits
    /// for the ordinary independent ACTIVE indication or call deadline.
    pub fn cs_answer_until(self) -> Option<u64> {
        self.cs_answer_until.map(NonZeroU64::get)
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

/// One verified SMS-SUBMIT acknowledgement, never a proof of delivery.
/// The clock is the local monotonic clock of the dispatch owner. A modem
/// reference may be zero and may repeat within a single submission.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct SmsAcceptance {
    pub attempt: u64,
    pub number: u8,
    pub total: u8,
    pub reference: u8,
    pub issued_ns: u64,
    pub accepted_ns: u64,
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
    // At most one bounded list of part acknowledgements per live SMS.
    // It holds no recipient, message body or service-centre data.
    acceptances: BTreeMap<Id, Vec<SmsAcceptance>>,
    /// Ids of published reports, kept after deletion to label the removal.
    reports: std::collections::BTreeSet<Id>,
    screening: screening::Screening,
    emergency: emergency::Emergency,
    // Incoming calls that ended without ever being presented to a client.
    // The value is false if the receiving line's rules refuse the caller.
    missed: BTreeMap<Id, bool>,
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
            acceptances: BTreeMap::new(),
            reports: Default::default(),
            screening: screening::Screening::default(),
            emergency: emergency::Emergency::default(),
            missed: BTreeMap::new(),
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

    /// The registration of this line goes over Wi-Fi alone. See
    /// [`crate::subscription::Lines::serve_over_wifi`].
    pub fn serve_over_wifi(&mut self, slot: Slot, on: bool) {
        self.lines.serve_over_wifi(slot, on);
    }

    /// Calls and messages of this line have a way, mobile or over Wi-Fi.
    /// See `Lines::open_help`.
    pub fn open_help(&mut self, owner: Binding) -> Result<(), Error> {
        self.lines.open_help(owner)
    }

    pub fn helps(&self, owner: Binding) -> bool {
        self.lines.helps(owner)
    }

    /// Whether a call can live on this line: its card is unlocked, or it is
    /// open for a call for help.
    pub fn speaks(&self, owner: Binding) -> bool {
        let line = self.line(owner.slot);
        line.owner == owner && (line.state.unlocked() || self.helps(owner))
    }

    pub fn in_service(&self, owner: Binding) -> bool {
        self.lines.require(owner).is_ok()
    }

    /// Preflight a bounded batch before changing the roster. The owner
    /// keeps exclusive access through the batch and drains it afterwards.
    pub fn reserve(&self, count: usize) -> Result<(), Error> {
        if count > MAX_CHANGES.saturating_sub(self.changes.len()) {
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
            self.screening.retire(old.owner);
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
                self.acceptances.remove(id);
                self.screening.forget(*id);
                self.missed.remove(id);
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
        mut number: String,
        mut text: Option<String>,
        sms_options: SmsOptions,
        waiting: bool,
    ) -> Result<Id, Error> {
        self.insert(
            owner,
            direction,
            &mut number,
            text.as_mut(),
            sms_options,
            waiting,
        )
    }

    // Leave the original buffers with the caller until admission succeeds.
    // The durable inbox can then defer a full table without copying a body.
    fn insert(
        &mut self,
        owner: Binding,
        direction: Direction,
        number: &mut String,
        text: Option<&mut String>,
        sms_options: SmsOptions,
        waiting: bool,
    ) -> Result<Id, Error> {
        self.reserve(1)?;
        let sms = text.is_some();
        let room = if sms {
            MAX_OBJECTS - CALL_ROOM
        } else {
            MAX_OBJECTS
        };
        if self.objects.len() >= room {
            return Err(Error::TooMany);
        }
        if direction == Direction::Outgoing {
            let digits = number.strip_prefix('+').unwrap_or(number.as_str());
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
            (false, Direction::Incoming) if waiting => {
                State::Call(CallState::Waiting, Reason::Incoming)
            }
            (false, Direction::Incoming) => State::Call(CallState::Incoming, Reason::Incoming),
            (true, Direction::Outgoing) => State::Sms(SmsState::Draft),
            (true, Direction::Incoming) => State::Sms(SmsState::Received),
        };
        // One voice resource across both adapters and both lines. A new
        // incoming call may supersede a local, unstarted draft only.
        if waiting {
            // Call waiting is explicitly admitted only for an existing,
            // established call on the same subscription.
            let mut active=self.objects().filter(|o|matches!(o.state,State::Call(state,_) if state!=CallState::Ended));
            if sms || direction!=Direction::Incoming || self.unresolved().is_some() ||
              !active.next().is_some_and(|o|o.owner==owner && matches!(o.state,State::Call(CallState::Active|CallState::Held,_))) ||
              active.next().is_some() {
                return Err(Error::InProgress)
            }
        } else if !sms && self.objects().any(|o| matches!(o.state, State::Call(s,_) if s != CallState::Ended
            && !(s == CallState::Draft && direction == Direction::Incoming && self.unresolved().is_none()))) {
            return Err(Error::InProgress);
        }
        self.next = self.next.checked_add(1).ok_or(Error::TooMany)?;
        let id = Id((u64::from(self.incarnation.get()) << 32) | u64::from(self.next));
        if sms && direction == Direction::Incoming {
            self.screening
                .received_sms(id, owner, number, text.as_deref().map(String::as_str));
        }
        self.objects.insert(
            id,
            Object {
                id,
                owner,
                direction,
                number: std::mem::take(number),
                text: text.map(std::mem::take),
                sms_options,
                sms_reference: None,
                delivery_status: None,
                sms_class: None,
                sms_replace: None,
                sms_report: false,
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
            false,
        )
    }

    /// The draft of a call on an unlocked card which has no network at this
    /// moment. Only for an owner which has the network before the Start.
    pub fn create_ahead(&mut self, owner: Binding, number: String) -> Result<Id, Error> {
        self.require_speaker(owner)?;
        self.add(
            owner,
            Direction::Outgoing,
            number,
            None,
            SmsOptions::default(),
            false,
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
        self.draft_sms(owner, number, text, options)
    }

    // Local objects and settings belong to an unlocked card, including while its
    // radio is searching. This never grants permission to use a transport.
    fn require_unlocked_owner(&self, owner: Binding) -> Result<(), Error> {
        let line = self.line(owner.slot);
        if owner.generation == 0 || line.owner != owner {
            return Err(Error::Stale);
        }
        if !line.state.unlocked() {
            return Err(Error::WrongState);
        }
        Ok(())
    }

    fn require_speaker(&self, owner: Binding) -> Result<(), Error> {
        if self.helps(owner) {
            return Ok(());
        }
        self.require_unlocked_owner(owner)
    }

    /// MM has already resolved and witnessed this exact SIM generation.
    /// Keep a local draft only. Send still needs a registered line.
    pub fn draft_sms(
        &mut self,
        owner: Binding,
        number: String,
        text: String,
        options: SmsOptions,
    ) -> Result<Id, Error> {
        self.require_unlocked_owner(owner)?;
        let number = sms_submit::normalize(&number)?;
        if text.is_empty()
            || text.len() > MAX_TEXT_BYTES
            || text.chars().count() > sms_submit::MAX_CHARACTERS
        {
            return Err(Error::InvalidArgs);
        }
        self.add(
            owner,
            Direction::Outgoing,
            number,
            Some(text),
            options,
            false,
        )
    }

    /// Before retiring an unissued call, check that the replacement can
    /// be published on the same inbound CS/IMS stream. The caller retains
    /// exclusive access and separately validates its bearer and line state.
    pub fn reserve_call_replacement(&self, owner: Binding, sequence: u64) -> Result<(), Error> {
        if owner.generation == 0
            || self.line(owner.slot).owner != owner
            || sequence <= self.inbound[owner.slot as usize][0]
        {
            return Err(Error::Stale);
        }
        if self.objects.len() >= MAX_OBJECTS || self.next == u32::MAX {
            return Err(Error::TooMany);
        }
        self.reserve(2)
    }

    /// The transport assigns a monotonically increasing sequence in each
    /// (binding, service) stream. A duplicate cannot be keyed by contact.
    pub fn incoming(
        &mut self,
        owner: Binding,
        sequence: u64,
        mut number: String,
        mut text: Option<String>,
    ) -> Result<Id, Error> {
        self.lines.require(owner)?;
        self.insert_incoming(owner, sequence, &mut number, text.as_mut())
    }

    /// A durable inbox must verify every part against the original owner
    /// before publication. This consumes both strings on success only and
    /// shares the SMS sequence floor with registered inbound observations.
    #[cfg(feature = "sms-store")]
    pub fn publish_stored_sms(
        &mut self,
        owner: Binding,
        sequence: u64,
        sender: &mut String,
        text: &mut String,
    ) -> Result<Id, Error> {
        self.require_unlocked_owner(owner)?;
        self.insert_incoming(owner, sequence, sender, Some(text))
    }

    fn insert_incoming(
        &mut self,
        owner: Binding,
        sequence: u64,
        number: &mut String,
        text: Option<&mut String>,
    ) -> Result<Id, Error> {
        let lane = owner.slot as usize;
        let kind = usize::from(text.is_some());
        if sequence <= self.inbound[lane][kind] {
            return Err(Error::Stale);
        }
        let id = self.insert(
            owner,
            Direction::Incoming,
            number,
            text,
            SmsOptions::default(),
            false,
        )?;
        self.inbound[lane][kind] = sequence;
        Ok(id)
    }

    /// One waiting call is allowed only on the already active line.
    /// It shares the sequence floor with ordinary incoming calls.
    pub fn incoming_waiting(
        &mut self,
        owner: Binding,
        sequence: u64,
        number: String,
    ) -> Result<Id, Error> {
        self.lines.require(owner)?;
        let lane = owner.slot as usize;
        if sequence <= self.inbound[lane][0] {
            return Err(Error::Stale);
        }
        let id = self.add(
            owner,
            Direction::Incoming,
            number,
            None,
            SmsOptions::default(),
            true,
        )?;
        self.inbound[lane][0] = sequence;
        Ok(id)
    }

    /// Record a caller whom this line could not present and who has already
    /// left. The object starts terminated. It never owns the voice resource,
    /// so the conversation on either line and any pending command stay as
    /// they are. The caller of this method supplies each attempt only once.
    pub fn missed_incoming(&mut self, owner: Binding, number: String) -> Result<Id, Error> {
        if owner.generation == 0 || self.line(owner.slot).owner != owner {
            return Err(Error::Stale);
        }
        if number.len() > 256 || number.chars().any(char::is_control) {
            return Err(Error::InvalidArgs);
        }
        self.reserve(1)?;
        // Without a client to collect them these records must not take the
        // room which a ringing call or a message will need.
        if self.missed.len() >= MAX_MISSED || self.objects.len() >= MAX_OBJECTS {
            return Err(Error::TooMany);
        }
        self.next = self.next.checked_add(1).ok_or(Error::TooMany)?;
        let id = Id((u64::from(self.incarnation.get()) << 32) | u64::from(self.next));
        let notify = self.call_rules_paused() || !self.screening.refuses(owner, &number);
        let state = State::Call(CallState::Ended, Reason::Ended);
        self.objects.insert(
            id,
            Object {
                id,
                owner,
                direction: Direction::Incoming,
                number,
                text: None,
                sms_options: SmsOptions::default(),
                sms_reference: None,
                delivery_status: None,
                sms_class: None,
                sms_replace: None,
                sms_report: false,
                state,
            },
        );
        self.missed.insert(id, notify);
        self.changes.push(Change::Added {
            id,
            owner,
            direction: Direction::Incoming,
            state,
        });
        Ok(id)
    }

    /// An ordinary call can end before its first announcement. The publisher
    /// has checked that no client saw it and that nobody answered or refused.
    pub fn end_unseen(&mut self, id: Id) -> bool {
        let Some(o) = self.objects.get(&id) else {
            return false;
        };
        if o.direction != Direction::Incoming
            || o.state != State::Call(CallState::Ended, Reason::Ended)
            || self.missed.len() >= MAX_MISSED
        {
            return false;
        }
        let notify = self.call_rules_paused() || !self.screening.refuses(o.owner, &o.number);
        self.missed.entry(id).or_insert(notify);
        true
    }

    /// None for every call that has been presented. Some(false) belongs in
    /// the history without an alert.
    pub fn missed(&self, id: Id) -> Option<bool> {
        self.missed.get(&id).copied()
    }

    /// SIM2 can switch from LTE to GSM through a short Searching state.
    /// A CS incoming indication establishes ownership, never an answer.
    pub fn incoming_cs(&mut self, owner: Binding, sequence: u64) -> Result<CsIncoming, Error> {
        let line = self.line(owner.slot);
        if line.owner != owner || owner.generation == 0 {
            return Err(Error::Stale);
        }
        let id = if owner.slot == Slot::Two && line.state == LineState::Searching {
            let lane = owner.slot as usize;
            if sequence <= self.inbound[lane][0] {
                return Err(Error::Stale);
            }
            let id = self.add(
                owner,
                Direction::Incoming,
                String::new(),
                None,
                SmsOptions::default(),
                false,
            )?;
            self.inbound[lane][0] = sequence;
            id
        } else {
            self.incoming(owner, sequence, String::new(), None)?
        };
        Ok(CsIncoming {
            id,
            owner,
            sequence,
        })
    }

    /// The caller ID may arrive after the initial incoming indication.
    pub fn call_number(&mut self, owner: Binding, id: Id, number: String) -> Result<(), Error> {
        if self.line(owner.slot).owner != owner {
            return Err(Error::Stale);
        }
        let o = self.object(id)?;
        if o.owner != owner {
            return Err(Error::Stale);
        }
        if !matches!(o.state,State::Call(state,_) if state!=CallState::Ended)
            || o.direction != Direction::Incoming
        {
            return Err(Error::WrongState);
        }
        if number.len() > 256 || number.chars().any(char::is_control) {
            return Err(Error::InvalidArgs);
        }
        if o.number == number {
            return Ok(());
        }
        self.reserve(1)?;
        self.objects.get_mut(&id).ok_or(Error::NotFound)?.number = number;
        self.screening.clear_presentation(id);
        self.changes.push(Change::Number { id, owner });
        Ok(())
    }

    /// Publish an independently established state. A pending transaction
    /// must first be concluded through its own ticket, never by inference.
    pub fn call_observed(
        &mut self,
        owner: Binding,
        id: Id,
        state: CallState,
        reason: Reason,
    ) -> Result<(), Error> {
        use CallState::*;
        if self.line(owner.slot).owner != owner {
            return Err(Error::Stale);
        }
        let o = self.object(id)?;
        if o.owner != owner {
            return Err(Error::Stale);
        }
        let State::Call(old, prior) = o.state else {
            return Err(Error::InvalidArgs);
        };
        if (state, reason) == (old, prior) {
            return Ok(());
        }
        if self.unresolved().is_some_and(|t| t.id == id) {
            return Err(Error::InProgress);
        }
        let legal = matches!(
            (old, state, reason),
            // A complete, independently validated 0206 roster can correct
            // pre-active phases. The narrower 0205 progression below is
            // deliberately unchanged. Never regress an established call.
            (Dialing | Alerting, Ended, Reason::Declined)
                | (Dialing, Alerting, Reason::Started)
                | (Dialing | Alerting, Dialing | Alerting, Reason::None)
                | (Incoming, Waiting, Reason::Incoming)
                | (
                    Dialing | Alerting | Incoming | Waiting | Held,
                    Held,
                    Reason::None
                )
                | (
                    Dialing | Alerting | Incoming | Waiting | Held,
                    Active,
                    Reason::Accepted
                )
                | (Active, Held, Reason::Accepted | Reason::None)
                | (Waiting, Incoming, Reason::Incoming)
        ) || (old != Ended
            && state == Ended
            && matches!(reason, Reason::Ended | Reason::Failed));
        if !legal {
            return Err(Error::WrongState);
        }
        self.change(id, State::Call(state, reason))
    }

    /// Called synchronously by the IMS owner after correlating a remote
    /// refusal with the dialog and worker. Only annotate the event just
    /// committed. A subsequent Delete can retire the object before drain.
    /// The stored call and the legal transitions for CS stay unchanged.
    pub fn record_ims_decline(&mut self, owner: Binding, id: Id) {
        if self.line(owner.slot).owner != owner
            || !self.objects.get(&id).is_some_and(|o| {
                o.owner == owner && o.state == State::Call(CallState::Ended, Reason::Ended)
            })
        {
            return;
        }
        use CallState::{Active, Ended, Held, Incoming, Waiting};
        let Some(Change::State {
            id: call,
            owner: line,
            old: State::Call(Incoming | Active | Held | Waiting, _),
            new: State::Call(Ended, reason),
        }) = self.changes.last_mut()
        else {
            return;
        };
        if (*line, *call, *reason) == (owner, id, Reason::Ended) {
            *reason = Reason::Declined;
        }
    }

    /// One external observation, including optional caller ID. Validate the
    /// entire indication before mutating either property. No command receipt
    /// is inferred from this update.
    pub fn observe_call(
        &mut self,
        owner: Binding,
        id: Id,
        mm: i32,
        reason: Reason,
        number: Option<String>,
    ) -> Result<(), Error> {
        let state = match mm {
            0 => CallState::Draft,
            1 => CallState::Dialing,
            2 => CallState::Alerting,
            3 => CallState::Incoming,
            4 => CallState::Active,
            5 => CallState::Held,
            6 => CallState::Waiting,
            7 => CallState::Ended,
            _ => return Err(Error::InvalidArgs),
        };
        if self.line(owner.slot).owner != owner {
            return Err(Error::Stale);
        }
        let prior = self.object(id)?;
        if prior.owner != owner {
            return Err(Error::Stale);
        }
        let number = number.filter(|v| v != &prior.number);
        if let Some(ref n) = number {
            if prior.direction != Direction::Incoming
                || !matches!(prior.state,State::Call(a,_) if a!=CallState::Ended)
            {
                return Err(Error::WrongState);
            }
            if n.len() > 256 || n.chars().any(char::is_control) {
                return Err(Error::InvalidArgs);
            }
        }
        self.reserve(1 + usize::from(number.is_some()))?;
        self.call_observed(owner, id, state, reason)?;
        if let Some(n) = number {
            self.objects.get_mut(&id).ok_or(Error::NotFound)?.number = n;
            self.screening.clear_presentation(id);
            self.changes.push(Change::Number { id, owner });
        }
        Ok(())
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
        self.acceptances.remove(&id);
        self.screening.forget(id);
        self.missed.remove(&id);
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

    /// Take back a Start ticket which its owner has provably not used: no
    /// byte was handed over. The draft is then what it was before begin. A
    /// ticket with an unknown result, or of a started call, stays a fence.
    pub fn withdraw_start(&mut self, ticket: Ticket) -> Result<(), Error> {
        let object = self.object(ticket.id)?;
        if self.flight != Some(Flight::Pending(ticket))
            || ticket.action != Action::Start
            || object.owner != ticket.owner
            || self.line(ticket.owner.slot).owner != ticket.owner
            || !matches!(object.state, State::Call(CallState::Draft, Reason::None))
        {
            return Err(Error::Stale);
        }
        self.flight = None;
        Ok(())
    }

    /// The network has never heard of this dial, so far as this phone knows:
    /// it is a draft again, for one Start on another way. Nobody is told,
    /// because the call goes on for the user.
    pub fn take_back(&mut self, owner: Binding, id: Id) -> Result<(), Error> {
        self.lines.require(owner)?;
        if self.flight.is_some() {
            return Err(Error::InProgress);
        }
        let object = self.objects.get_mut(&id).ok_or(Error::NotFound)?;
        if object.owner != owner {
            return Err(Error::Stale);
        }
        if object.direction != Direction::Outgoing
            || !matches!(object.state, State::Call(CallState::Dialing, _))
        {
            return Err(Error::WrongState);
        }
        object.state = State::Call(CallState::Draft, Reason::None);
        Ok(())
    }

    /// False means the current outgoing call already started. This method
    /// makes no reservation. The owner rechecks before obtaining the ticket.
    pub fn needs_submission(&self, id: Id, action: Action) -> Result<bool, Error> {
        if action != Action::Hangup {
            self.lines.require(self.object(id)?.owner)?;
        }
        self.unsubmitted(id, action)
    }

    /// The Start of a call for help on a line without a network. Its owner
    /// has checked the number and that no card has one.
    pub fn begin_ahead(&mut self, id: Id, now_ns: u64) -> Result<Start, Error> {
        self.require_speaker(self.object(id)?.owner)?;
        if !self.unsubmitted(id, Action::Start)? {
            return Ok(Start::AlreadyStarted);
        }
        let ticket = Ticket {
            ahead: true,
            ..self.issue(id, Action::Start, now_ns, None)?
        };
        self.flight = Some(Flight::Pending(ticket));
        Ok(Start::Submit(ticket))
    }

    fn unsubmitted(&self, id: Id, action: Action) -> Result<bool, Error> {
        let object = self.object(id)?;
        let owner = object.owner;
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
            (Action::Answer, State::Call(CallState::Incoming | CallState::Waiting, _)) => (),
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

    /// Verify that the exact voice request remains pending before first
    /// dispatch. A retained uncertain ticket can never pass this check.
    pub fn check_voice_submission(&self, ticket: Ticket, now_ns: u64) -> Result<(), Error> {
        self.pending_voice(ticket, now_ns)?;
        if ticket
            .cs_answer_until()
            .is_some_and(|until| now_ns >= until)
        {
            return Err(Error::WrongState);
        }
        Ok(())
    }

    fn pending_voice(&self, ticket: Ticket, now_ns: u64) -> Result<(), Error> {
        if self.flight != Some(Flight::Pending(ticket)) || ticket.action == Action::Send {
            return Err(Error::Stale);
        }
        if now_ns < ticket.issued_ns {
            return Err(Error::Protocol);
        }
        if now_ns >= ticket.deadline_ns {
            return Err(Error::Timeout);
        }
        if self.line(ticket.owner.slot).owner != ticket.owner
            || self.object(ticket.id)?.owner != ticket.owner
        {
            return Err(Error::Stale);
        }
        if ticket.cs_answer_until.is_some() {
            self.require_cs_incoming(ticket.owner, ticket.id)?;
        } else if ticket.ahead {
            self.require_speaker(ticket.owner)?;
        } else if ticket.action != Action::Hangup {
            self.lines.require(ticket.owner)?;
        }
        Ok(())
    }

    fn require_cs_incoming(&self, owner: Binding, id: Id) -> Result<(), Error> {
        let line = self.line(owner.slot);
        if line.owner != owner {
            return Err(Error::Stale);
        }
        let object = self.object(id)?;
        if owner.slot != Slot::Two
            || !line.state.unlocked()
            || object.owner != owner
            || object.direction != Direction::Incoming
            || !matches!(object.state, State::Call(CallState::Incoming, _))
            || self
                .objects()
                .any(|o| o.id != id && matches!(o.state, State::Call(s,_) if s != CallState::Ended))
        {
            return Err(Error::WrongState);
        }
        Ok(())
    }

    /// Only the CS owner can pair a 0202 origin with a validated, newer,
    /// still-current MT roster entry. All ordinary admissions stay unchanged.
    pub fn begin_cs_answer(
        &mut self,
        incoming: CsIncoming,
        sequence: u64,
        observed_ns: u64,
        now_ns: u64,
    ) -> Result<Ticket, Error> {
        let CsIncoming {
            owner,
            id,
            sequence: start,
        } = incoming;
        self.require_cs_incoming(owner, id)?;
        let until = observed_ns
            .checked_add(CS_LIST_NS)
            .and_then(NonZeroU64::new)
            .ok_or(Error::Protocol)?;
        if self.line(owner.slot).state != LineState::Searching
            || self.inbound[owner.slot as usize][0] != start
            || sequence <= start
            || now_ns < observed_ns
            || now_ns >= until.get()
        {
            return Err(Error::WrongState);
        }
        if self.flight.is_some() {
            return Err(Error::InProgress);
        }
        let ticket = self.issue(id, Action::Answer, now_ns, Some(until))?;
        // Consume this 0202 origin even if the transport rejects the write.
        // The next genuine incoming indication has a newer stream sequence.
        self.inbound[owner.slot as usize][0] = sequence;
        Ok(ticket)
    }

    /// A voice driver with a confirmed answer write can replace that pending
    /// ticket with ONE release before the independent ACTIVE indication.
    /// No state transition to ACTIVE is inferred. A missing write receipt,
    /// expired answer or changed generation must never take this path.
    pub fn supersede_answer(&mut self, answer: Ticket, now_ns: u64) -> Result<Ticket, Error> {
        if answer.action != Action::Answer {
            return Err(Error::Stale);
        }
        // The proof bounded the original write. A pending, confirmed write
        // may still be released throughout its ordinary answer deadline.
        self.pending_voice(answer, now_ns)?;
        let object = self.object(answer.id)?;
        if object.direction != Direction::Incoming
            || !matches!(
                object.state,
                State::Call(CallState::Incoming | CallState::Waiting, _)
            )
        {
            return Err(Error::WrongState);
        }
        self.issue(answer.id, Action::Hangup, now_ns, None)
    }

    pub fn begin(&mut self, id: Id, action: Action, now_ns: u64) -> Result<Start, Error> {
        if !self.needs_submission(id, action)? {
            return Ok(Start::AlreadyStarted);
        }
        self.issue(id, action, now_ns, None).map(Start::Submit)
    }

    fn issue(
        &mut self,
        id: Id,
        action: Action,
        now_ns: u64,
        cs_answer_until: Option<NonZeroU64>,
    ) -> Result<Ticket, Error> {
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
            cs_answer_until,
            ahead: false,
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
        Ok(ticket)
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

    /// Publish the class of a received SMS before it is exported.
    pub fn set_sms_class(&mut self, owner: Binding, id: Id, class: u8) -> Result<(), Error> {
        let object = self.objects.get_mut(&id).ok_or(Error::NotFound)?;
        if object.owner != owner
            || object.direction != Direction::Incoming
            || !matches!(object.state, State::Sms(_))
            || class > 3
        {
            return Err(Error::Stale);
        }
        object.sms_class = Some(class);
        Ok(())
    }

    /// Mark a received SMS as replacing an earlier one, before it is exported.
    pub fn set_sms_replace(&mut self, owner: Binding, id: Id, pid: u8) -> Result<(), Error> {
        let object = self.objects.get_mut(&id).ok_or(Error::NotFound)?;
        if object.owner != owner
            || object.direction != Direction::Incoming
            || !matches!(object.state, State::Sms(_))
            || !(0x41..=0x47).contains(&pid)
        {
            return Err(Error::Stale);
        }
        object.sms_replace = Some(pid - 0x40);
        Ok(())
    }

    /// Publish a matched delivery report as a received status-report SMS.
    /// Never screened, counted as an arrival or stored; at most
    /// `MAX_REPORTS` live ones, the oldest goes first.
    pub fn publish_status_report(
        &mut self,
        owner: Binding,
        number: &str,
        reference: u8,
        status: u8,
    ) -> Result<Id, Error> {
        const MAX_REPORTS: usize = 16;
        let line = self.line(owner.slot);
        if line.owner != owner || !line.state.unlocked() {
            return Err(Error::Stale);
        }
        let live: Vec<(Id, Binding)> = self
            .objects
            .values()
            .filter(|o| o.sms_report)
            .map(|o| (o.id, o.owner))
            .collect();
        if live.len() >= MAX_REPORTS {
            let (oldest, holder) = live[0];
            self.delete(holder, oldest)?;
        }
        if self.objects.len() >= MAX_OBJECTS {
            return Err(Error::TooMany);
        }
        self.next = self.next.checked_add(1).ok_or(Error::TooMany)?;
        let id = Id((u64::from(self.incarnation.get()) << 32) | u64::from(self.next));
        let state = State::Sms(SmsState::Received);
        self.objects.insert(
            id,
            Object {
                id,
                owner,
                direction: Direction::Incoming,
                number: number.to_owned(),
                text: None,
                sms_options: SmsOptions::default(),
                sms_reference: Some(reference),
                delivery_status: Some(status),
                sms_class: None,
                sms_replace: None,
                sms_report: true,
                state,
            },
        );
        while self.reports.len() >= 64 {
            self.reports.pop_first();
        }
        self.reports.insert(id);
        self.changes.push(Change::Added {
            id,
            owner,
            direction: Direction::Incoming,
            state,
        });
        Ok(id)
    }

    /// Also true for a report which was already deleted.
    pub fn is_status_report(&self, id: Id) -> bool {
        self.reports.contains(&id)
    }

    /// Record the matched report result on a message the modem already
    /// accepted. Never changes the SMS State and never creates an object.
    /// Announces the change as a same-state transition for the publisher.
    pub fn set_sms_delivery(&mut self, owner: Binding, id: Id, status: u8) -> Result<(), Error> {
        let object = self.objects.get_mut(&id).ok_or(Error::NotFound)?;
        if object.owner != owner || object.direction != Direction::Outgoing {
            return Err(Error::Stale);
        }
        if object.state != State::Sms(SmsState::Sent) {
            return Err(Error::WrongState);
        }
        if object.delivery_status == Some(status) {
            return Ok(());
        }
        object.delivery_status = Some(status);
        let state = object.state;
        self.changes.push(Change::State {
            id,
            owner,
            old: state,
            new: state,
        });
        Ok(())
    }

    /// Return the confirmed parts of a request on the current card. A
    /// failed multipart submission can have a confirmed prefix. Even a
    /// complete list only proves submission, never delivery to the handset.
    pub fn sms_acceptances(&self, owner: Binding, id: Id) -> Result<&[SmsAcceptance], Error> {
        let object = self.object(id)?;
        if object.owner != owner || self.line(owner.slot).owner != owner {
            return Err(Error::Stale);
        }
        if object.direction != Direction::Outgoing || !matches!(object.state, State::Sms(_)) {
            return Err(Error::InvalidArgs);
        }
        Ok(self.acceptances.get(&id).map_or(&[], Vec::as_slice))
    }

    /// Capture the reference at the same transition that advances the
    /// multipart cursor. Keep the existing last-part property for clients.
    pub(crate) fn accept_sms_part(
        &mut self,
        ticket: Ticket,
        number: u8,
        reference: u8,
        issued_ns: u64,
        now_ns: u64,
    ) -> Result<bool, Error> {
        let (_, total) = self.sms_progress(ticket).ok_or(Error::Stale)?;
        if issued_ns < ticket.issued_ns || issued_ns > now_ns {
            return Err(Error::Protocol);
        }
        let object = self.object(ticket.id)?;
        if object.owner != ticket.owner || object.sms_reference.is_some() {
            return Err(Error::Stale);
        }
        let track = object.sms_options.delivery_report_request;
        let last = self.finish_sms_part(ticket, number, Outcome::Confirmed, now_ns)?;
        if last {
            let object = self.objects.get_mut(&ticket.id).ok_or(Error::Stale)?;
            if object.state != State::Sms(SmsState::Sent) {
                return Err(Error::Protocol);
            }
            object.sms_reference = Some(reference);
        }
        if track {
            self.acceptances
                .entry(ticket.id)
                .or_default()
                .push(SmsAcceptance {
                    attempt: ticket.serial(),
                    number,
                    total,
                    reference,
                    issued_ns,
                    accepted_ns: now_ns,
                });
        }
        Ok(last)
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

    /// Give up waiting for the outcome of an uncertain Send. The object stays
    /// Uncertain and can never be sent again; only the writer is freed, so
    /// calls and the other line go on. The caller keeps its own fence against
    /// the late reply on the same lane.
    pub fn abandon_sms(&mut self, ticket: Ticket) -> Result<(), Error> {
        if ticket.action != Action::Send || self.flight != Some(Flight::Uncertain(ticket)) {
            return Err(Error::Stale);
        }
        self.flight = None;
        self.sms = None;
        Ok(())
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
