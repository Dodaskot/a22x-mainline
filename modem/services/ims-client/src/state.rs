//! Pure state and a single synchronous write boundary. No raw lines provided
//! by callers can turn into transport or control actions.
use super::*;
use protocol::{Batch, Parsed};
use std::io;

#[path = "terminal.rs"]
mod terminal;
pub(crate) use terminal::Finals;

#[derive(Clone, Copy)]
struct Call {
    dial: Option<u64>,
    active: bool,
    attempted: bool,
    control: Option<(u64, bool)>, // true if local termination is pending
}
impl Call {
    fn ending(self) -> bool {
        self.control.is_some_and(|(_, ending)| ending)
    }
}
/// The one group command that still waits for its answer.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Request {
    Leg(LegKey, MultiAction),
    DropAll,
    Join,
    Dial,
}
impl Request {
    pub(crate) fn key(self) -> Option<LegKey> {
        match self {
            Self::Leg(key, _) => Some(key),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DialogState {
    Active,
    Waiting,
    Cancelling,
    // MM has received an unusable payload. It can still close the worker
    // dialogue once, but may neither reply to it nor complete it again.
    Invalid,
}
#[derive(Clone, Copy)]
struct Dialog {
    token: u64,
    serial: u64,
    state: DialogState,
}
#[derive(Clone, Copy)]
struct Tx {
    ticket: Ticket,
    responded: bool,
    deadline: u64,
    session: Option<Session>,
}

// The backend may submit multiple valid reports before the legacy pipe
// becomes readable. Track its own direction independently of MM publication.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reporting {
    Closed,
    Outgoing,
    Invited,
    Unannounced,
    Incoming,
    Active,
    Multi,
}
impl Reporting {
    fn after(self, report: &Report<'_>, multi: bool) -> Result<Self, Error> {
        use Reporting::*;
        match (self, report) {
            (Unannounced, Report::Incoming(_)) => Ok(Incoming),
            (Invited, Report::Progress | Report::Ringing) => Ok(Invited),
            (Incoming | Invited, Report::Active) => Ok(Active),
            (Outgoing, Report::Fallback(_)) => Ok(Closed),
            (
                Active,
                Report::Leg {
                    state: LegState::Active,
                    ..
                },
            ) if multi => Ok(Multi),
            (Multi, Report::Leg { .. } | Report::MultiRefused(_)) => Ok(Multi),
            (Multi, Report::MultiDone) => Ok(Closed),
            (Outgoing | Invited | Incoming | Unannounced | Active, Report::Ended(_)) => Ok(Closed),
            _ => Err(Error::WrongState),
        }
    }
}

pub struct State {
    owner: Binding,
    now: u64,
    last_serial: u64,
    ready: bool,
    stopped: bool,
    registered: bool,
    epoch: u64,
    tx: Option<Tx>,
    last_ticket: u64,
    confirm_serial: Option<u64>,
    incoming: Option<u64>,
    dialog: Option<u64>,
    last_dialog: u64,
    failure_epoch: Option<u64>,
    reporting: Reporting,
    inviting: Option<(u64, u64)>,
    call: Option<Call>,
    // Public status lines are FIFO but carry no incoming dialog ID. Count
    // written announcements still unread and, at each private admission,
    // the older calls whose terminal status must not close that admission.
    queued_incoming: u64,
    prior_calls: u64,
    enable: Option<u64>,
    multi_ready: bool,
    legs: [Option<LegKey>; 3],
    group: bool,
    last_leg: u64,
    multi_request: Option<(u64, Request)>,
    cookie: Option<u64>,
    ussi: Option<Dialog>,
    batch: Option<Batch>,
    uncertain: Vec<u64>,
    broken: bool,
    queued_ussi: std::collections::VecDeque<(u64, u64)>,
    pub(crate) retiring: Finals,
}
impl State {
    pub fn new(owner: Binding, now_ns: u64) -> Result<Self, Error> {
        Self::after_ticket(owner, now_ns, 0)
    }

    pub(crate) fn after_ticket(owner: Binding, now_ns: u64, floor: u64) -> Result<Self, Error> {
        if owner.generation == 0 || floor > a22x_ims_worker::registration::MAX_TICKET_FLOOR {
            return Err(Error::InvalidArgs);
        }
        Ok(Self {
            owner,
            now: now_ns,
            last_serial: 0,
            ready: false,
            stopped: false,
            registered: false,
            epoch: 0,
            tx: None,
            last_ticket: floor,
            confirm_serial: None,
            incoming: None,
            dialog: None,
            last_dialog: 0,
            failure_epoch: None,
            reporting: Reporting::Closed,
            inviting: None,
            call: None,
            queued_incoming: 0,
            prior_calls: 0,
            enable: None,
            multi_ready: false,
            legs: [None; 3],
            group: false,
            last_leg: 0,
            multi_request: None,
            cookie: None,
            ussi: None,
            batch: None,
            uncertain: Vec::new(),
            broken: false,
            queued_ussi: Default::default(),
            retiring: Finals::default(),
        })
    }
    pub fn owner(&self) -> Binding {
        self.owner
    }
    pub fn ready(&self) -> bool {
        self.ready && !self.stopped
    }
    pub fn registered(&self) -> bool {
        self.ready() && self.registered && self.failure_epoch != Some(self.epoch)
    }
    pub(crate) fn last_ticket(&self) -> u64 {
        self.last_ticket
    }
    pub fn epoch(&self) -> Option<u64> {
        (self.epoch != 0).then_some(self.epoch)
    }
    pub fn owns_voice(&self) -> bool {
        self.call.is_some()
            || self.group
            || self.dialog.is_some()
            || self.incoming.is_some()
            || self.queued_incoming != 0
    }
    pub fn multi_ready(&self) -> bool {
        self.ready() && self.multi_ready
    }
    pub fn uncertain(&self) -> Option<(Binding, u64)> {
        self.uncertain.first().map(|n| (self.owner, *n))
    }
    pub fn uncertain_all(&self) -> impl Iterator<Item = (Binding, u64)> + '_ {
        self.uncertain.iter().map(|n| (self.owner, *n))
    }
    pub fn reconcile(
        &mut self,
        owner: Binding,
        serial: u64,
        outcome: Outcome,
    ) -> Result<(), Error> {
        if owner != self.owner {
            return Err(Error::Stale);
        }
        if outcome == Outcome::Unknown {
            return Err(Error::InvalidArgs);
        }
        let pos = self
            .uncertain
            .iter()
            .position(|v| *v == serial)
            .ok_or(Error::Stale)?;
        self.uncertain.remove(pos);
        Ok(())
    }
    fn fence(&mut self, serial: u64) {
        if !self.uncertain.contains(&serial) {
            self.uncertain.push(serial)
        }
    }
    pub fn interrupt(&mut self, owner: Binding) -> Result<(), Error> {
        if self.owner != owner {
            return Err(Error::Stale);
        }
        if self.stopped {
            return Ok(());
        }
        self.stopped = true;
        self.registered = false;
        self.reporting = Reporting::Closed;
        if let Some(n) = self.enable.take() {
            self.fence(n)
        }
        if let Some(n) = self.incoming.take() {
            self.fence(n)
        }
        if let Some(call) = self.call.take() {
            if let Some(dial) = call.dial.filter(|_| !call.active) {
                self.fence(dial)
            }
            if let Some((serial, _)) = call.control {
                self.fence(serial)
            }
        }
        if let Some((serial, _)) = self.multi_request.take() {
            self.fence(serial)
        }
        if let Some(dialog) = self
            .ussi
            .take()
            .filter(|d| matches!(d.state, DialogState::Active | DialogState::Cancelling))
        {
            self.fence(dialog.serial)
        }
        if let Some((_, serial)) = self.inviting.take() {
            self.fence(serial)
        }
        for (_, serial) in std::mem::take(&mut self.queued_ussi) {
            self.fence(serial);
        }
        self.cookie = None;
        self.dialog = None;
        self.incoming = None;
        self.queued_incoming = 0;
        self.prior_calls = 0;
        self.legs = [None; 3];
        self.group = false;
        Ok(())
    }
    pub(crate) fn check(&mut self, owner: Binding, now_ns: u64) -> Result<(), Error> {
        if owner != self.owner || now_ns < self.now {
            return Err(Error::Stale);
        }
        self.now = now_ns;
        Ok(())
    }
    fn submit(
        &mut self,
        serial: u64,
        line: String,
        write: impl FnOnce(&[u8]) -> io::Result<usize>,
    ) -> Result<Delivery, Error> {
        if serial == 0 || serial <= self.last_serial {
            return Err(Error::Stale);
        }
        // A failed pipe may already contain an incomplete frame. No later
        // acknowledgement can repair that stream, even after reconciliation.
        if self.broken {
            return Err(Error::InProgress);
        }
        self.last_serial = serial;
        // Never use write_all or retry EINTR, EAGAIN or a partial write.
        if matches!(write(line.as_bytes()),Ok(n) if n==line.len()) {
            return Ok(Delivery::Written);
        }
        self.broken = true;
        self.fence(serial);
        self.interrupt(self.owner)?;
        Ok(Delivery::Unknown)
    }

    /// The closure must perform exactly one nonblocking write to stdin.
    pub fn send(
        &mut self,
        owner: Binding,
        serial: u64,
        now_ns: u64,
        cmd: Command<'_>,
        write: impl FnOnce(&[u8]) -> io::Result<usize>,
    ) -> Result<Delivery, Error> {
        self.check(owner, now_ns)?;
        if !self.ready() {
            return Err(Error::WrongState);
        }
        // These commands have no dialog ID on stdin. After a private
        // terminal report they could land on a newly admitted call.
        if (self.prior_calls != 0 || (self.dialog.is_some() && self.reporting == Reporting::Closed))
            && matches!(
                cmd,
                Command::Answer
                    | Command::Busy
                    | Command::Hangup
                    | Command::Multi { .. }
                    | Command::DialLeg(_)
                    | Command::Join(_)
                    | Command::DropAll
            )
        {
            return Err(Error::WrongState);
        }
        match &cmd {
            Command::Dial(_) if self.registered() && !self.owns_voice() => {}
            Command::Answer | Command::Busy
                if self
                    .call
                    .is_some_and(|c| c.dial.is_none() && !c.active && c.control.is_none()) => {}
            // One local termination supersedes a written incoming Answer
            // even before Active. Busy and Hangup are already terminal.
            Command::Hangup if self.call.is_some_and(|c| !c.ending()) && !self.group => {}
            Command::EnableMulti
                if !self.multi_ready && self.enable.is_none() && !self.owns_voice() => {}
            Command::Multi { action, key }
                if self.multi_ready()
                    && self.group
                    && self.legs.contains(&Some(*key))
                    && self.multi_request.is_none()
                    && (*action == MultiAction::Drop || self.registered()) => {}
            Command::DialLeg(_)
                if self.multi_ready()
                    && self.registered()
                    && self.group
                    && self.multi_request.is_none()
                    && self.legs.iter().flatten().count() == 1 => {}
            Command::Join(_)
                if self.multi_ready()
                    && self.registered()
                    && self.group
                    && self.multi_request.is_none()
                    && matches!(self.legs, [Some(_), Some(_), None]) => {}
            Command::DropAll
                if self.multi_ready() && self.group && self.multi_request.is_none() => {}
            Command::Ussi(value) if self.registered() => {
                let valid = match value {
                    UssiCommand::Start { cookie, .. } => {
                        Some(*cookie) == self.cookie
                            && self.ussi.is_none_or(|d| d.state == DialogState::Invalid)
                            && !self.owns_voice()
                    }
                    UssiCommand::Reply { cookie, token, .. } => {
                        Some(*cookie) == self.cookie
                            && self.ussi.is_some_and(|d| {
                                d.token == *token && d.state == DialogState::Waiting
                            })
                    }
                    UssiCommand::Cancel { cookie, token } => {
                        Some(*cookie) == self.cookie
                            && self.ussi.is_some_and(|d| {
                                d.token == *token && d.state != DialogState::Cancelling
                            })
                    }
                };
                if !valid {
                    return Err(Error::WrongState);
                }
            }
            _ => return Err(Error::WrongState),
        }
        let line = protocol::command(&cmd, serial, now_ns)?;
        let delivery = self.submit(serial, line, write)?;
        if delivery == Delivery::Written {
            match cmd {
                Command::Dial(_) => {
                    self.call = Some(Call {
                        dial: Some(serial),
                        active: false,
                        attempted: false,
                        control: None,
                    })
                }
                Command::Answer | Command::Busy | Command::Hangup => {
                    if let Some(call) = &mut self.call {
                        call.control = Some((serial, !matches!(cmd, Command::Answer)));
                    }
                }
                Command::EnableMulti => self.enable = Some(serial),
                Command::Multi { key, action } => {
                    self.multi_request = Some((serial, Request::Leg(key, action)))
                }
                Command::DropAll => self.multi_request = Some((serial, Request::DropAll)),
                Command::DialLeg(_) => self.multi_request = Some((serial, Request::Dial)),
                Command::Join(_) => self.multi_request = Some((serial, Request::Join)),
                Command::Ussi(value) => {
                    let token = match value {
                        UssiCommand::Start { token, .. }
                        | UssiCommand::Reply { token, .. }
                        | UssiCommand::Cancel { token, .. } => token,
                    };
                    self.queued_ussi.push_back((token, serial));
                    self.ussi = Some(Dialog {
                        serial,
                        token,
                        state: if matches!(value, UssiCommand::Cancel { .. }) {
                            DialogState::Cancelling
                        } else {
                            DialogState::Active
                        },
                    });
                }
            }
        }
        Ok(delivery)
    }

    /// The closure writes to the distinct observation descriptor. During
    /// orderly shutdown only the old owner's withdrawal receipt is admissible.
    pub fn observe(
        &mut self,
        owner: Binding,
        serial: u64,
        now_ns: u64,
        event: Observation<'_>,
        write: impl FnOnce(&[u8]) -> io::Result<usize>,
    ) -> Result<Delivery, Error> {
        self.check(owner, now_ns)?;
        if !self.ready {
            return Err(Error::WrongState);
        }
        if self.stopped
            && !matches!(
                event,
                Observation::Complete {
                    ticket: Ticket {
                        kind: Kind::Withdraw,
                        ..
                    },
                    ..
                }
            )
        {
            return Err(Error::WrongState);
        }
        let mut reporting = self.reporting;
        match &event {
            Observation::Network(_) => {}
            Observation::Complete { ticket, result } => {
                let tx = self
                    .tx
                    .filter(|t| t.ticket == *ticket && !t.responded)
                    .ok_or(Error::Stale)?;
                if let ResultOf::Granted(g) = result {
                    if !tx.session.is_some_and(|s| s.contains(g.peer)) {
                        return Err(Error::InvalidArgs);
                    }
                }
                if now_ns >= tx.deadline {
                    return Err(Error::Timeout);
                }
            }
            Observation::Incoming { epoch }
                if self.epoch() == Some(*epoch) && self.incoming.is_none() => {}
            Observation::Removed { epoch, .. } | Observation::Error { epoch }
                if self.epoch() == Some(*epoch) => {}
            Observation::Failure { epoch, dialog, .. }
                if self.epoch() == Some(*epoch)
                    && self.registered()
                    && self.dialog == *dialog
                    && !self.group
                    && match dialog {
                        Some(_) => !matches!(self.reporting, Reporting::Closed | Reporting::Multi),
                        None => self.call.is_none() && self.incoming.is_none(),
                    } =>
            {
                reporting = Reporting::Closed;
            }
            Observation::Ussi { epoch, .. }
                if self.epoch() == Some(*epoch) && self.registered() => {}
            Observation::Inviting { dialog }
                if self.dialog == Some(*dialog)
                    && self.reporting == Reporting::Outgoing
                    && self.inviting.is_none()
                    && self
                        .call
                        .is_some_and(|c| c.dial.is_some() && !c.attempted && !c.ending()) => {}
            Observation::Unannounced { dialog }
                if self.dialog == Some(*dialog) && self.reporting == Reporting::Unannounced =>
            {
                reporting = Reporting::Closed;
            }
            Observation::Voice { dialog, report } if self.dialog == Some(*dialog) => {
                if matches!(report, Report::Fallback(_))
                    && (!self
                        .call
                        .is_some_and(|c| c.dial.is_some() && !c.attempted && !c.ending())
                        || self.inviting.is_some())
                {
                    return Err(Error::WrongState);
                }
                reporting = self.reporting.after(report, self.multi_ready)?;
            }
            _ => return Err(Error::Stale),
        }
        let line = protocol::observation(self.owner, &event)?;
        let delivery = self.submit(serial, line, write)?;
        if delivery == Delivery::Written {
            self.reporting = reporting;
            match event {
                Observation::Complete { ticket, result } => {
                    if let Some(tx) = &mut self.tx {
                        tx.responded = true
                    }
                    if ticket.kind == Kind::Confirm && matches!(result, ResultOf::Confirmed) {
                        self.confirm_serial = Some(serial)
                    }
                }
                Observation::Incoming { .. } => self.incoming = Some(serial),
                // At most one written announcement per increasing dialog ID.
                Observation::Voice {
                    report: Report::Incoming(_),
                    ..
                } => self.queued_incoming += 1,
                // Fence new work immediately. The worker's separate final
                // lines still own publication and cleanup of the old call.
                Observation::Failure { epoch, .. } => self.failure_epoch = Some(epoch),
                Observation::Inviting { dialog } => self.inviting = Some((dialog, serial)),
                Observation::Unannounced { .. } => self.dialog = None,
                _ => {}
            }
        }
        Ok(delivery)
    }
    fn event(&self, serial: Option<u64>, kind: EventKind) -> Event {
        Event {
            binding: self.owner,
            serial,
            kind,
        }
    }

    fn assemble(&mut self, parsed: Parsed) -> Result<Option<EventKind>, Error> {
        if let Some(batch) = self.batch.as_mut() {
            let Parsed::Command { epoch, line } = parsed else {
                return Err(Error::Protocol);
            };
            if epoch != batch.epoch {
                return Err(Error::Stale);
            }
            batch.commands.push(line);
            if batch.commands.len() != batch.expected {
                return Ok(None);
            }
            let batch = self.batch.take().ok_or(Error::Protocol)?;
            if self.stopped {
                return Ok(None);
            }
            let mut serials = Vec::with_capacity(batch.expected);
            for command in &batch.commands {
                let (token, serial) = self.queued_ussi.pop_front().ok_or(Error::Stale)?;
                if a22x_ims_ussi::wire::token(command) != Some(token) {
                    return Err(Error::Stale);
                }
                serials.push(serial);
            }
            return Ok(Some(EventKind::UssiBatch {
                serials,
                epoch,
                usable: batch.usable,
                voice: batch.voice,
                commands: batch.commands,
            }));
        }
        match parsed {
            Parsed::Event(kind) => Ok(Some(kind)),
            Parsed::Batch(batch) => {
                if self.epoch() != Some(batch.epoch) {
                    return Err(Error::Stale);
                }
                self.batch = Some(batch);
                Ok(None)
            }
            Parsed::Command { .. } => Err(Error::Protocol),
            Parsed::Cancel(id) => {
                let ticket = self
                    .tx
                    .filter(|t| t.ticket.serial == id)
                    .ok_or(Error::Stale)?
                    .ticket;
                self.tx = None;
                Ok(Some(EventKind::Registration(Action::CancelExchange {
                    ticket,
                })))
            }
        }
    }

    pub fn action(
        &mut self,
        owner: Binding,
        now_ns: u64,
        line: &str,
    ) -> Result<Option<Event>, Error> {
        self.check(owner, now_ns)?;
        let parsed = protocol::action(owner, line)?;
        let Some(kind) = self.assemble(parsed)? else {
            return Ok(None);
        };
        if !self.ready && !matches!(kind, EventKind::Ready) {
            return Err(Error::Protocol);
        }
        let mut serial = None;
        match &kind {
            EventKind::Ready if !self.ready => self.ready = true,
            EventKind::Ready => return Err(Error::Protocol),
            EventKind::Registration(a) => match a {
                Action::Exchange {
                    ticket,
                    deadline_ns,
                    ..
                }
                | Action::Confirm {
                    ticket,
                    deadline_ns,
                } => {
                    if ticket.serial <= self.last_ticket || self.tx.is_some_and(|t| !t.responded) {
                        return Err(Error::Stale);
                    }
                    self.last_ticket = ticket.serial;
                    self.tx = Some(Tx {
                        ticket: *ticket,
                        responded: false,
                        deadline: *deadline_ns,
                        session: match a {
                            Action::Exchange { session, .. } => Some(*session),
                            _ => None,
                        },
                    });
                    if ticket.kind == Kind::Initial {
                        self.epoch = ticket.serial;
                        self.confirm_serial = None;
                    }
                    if self.stopped && ticket.kind != Kind::Withdraw {
                        return Ok(None);
                    }
                    if *deadline_ns <= now_ns {
                        return Ok(None);
                    }
                }
                Action::Registered { epoch }
                | Action::Subscribe { epoch }
                | Action::Unregistered { epoch, .. }
                | Action::Close { epoch, .. } => {
                    if self.epoch != *epoch {
                        return Err(Error::Stale);
                    }
                    if matches!(a, Action::Close { .. } | Action::Unregistered { .. }) {
                        self.registered = false;
                        if self.ussi.is_some_and(|d| d.state == DialogState::Invalid) {
                            self.ussi = None;
                        }
                    }
                    if matches!(a, Action::Close { .. }) {
                        self.tx = None;
                        self.epoch = 0;
                        self.dialog = None;
                        self.inviting = None;
                        self.incoming = None;
                    }
                    if matches!(a, Action::Registered { .. }) {
                        serial = self.confirm_serial
                    }
                }
                _ => {}
            },
            EventKind::Voice { dialog, action } => {
                if self.stopped && !matches!(action, Voice::Quit | Voice::SessionLost) {
                    return Ok(None);
                }
                match action {
                    Voice::Dial { .. } | Voice::Incoming { .. } => {
                        if *dialog <= self.last_dialog {
                            return Err(Error::Stale);
                        }
                        self.last_dialog = *dialog;
                        self.dialog = Some(*dialog);
                        self.reporting = if matches!(action, Voice::Incoming { .. }) {
                            // An older call may already be visible or both of
                            // its public lines may still be waiting on stdout.
                            self.prior_calls =
                                self.queued_incoming + u64::from(self.call.is_some());
                            Reporting::Unannounced
                        } else {
                            Reporting::Outgoing
                        };
                        serial = if matches!(action, Voice::Incoming { .. }) {
                            self.incoming.take()
                        } else {
                            self.call.and_then(|c| c.dial)
                        };
                    }
                    _ if self.dialog != Some(*dialog) && !self.stopped => return Err(Error::Stale),
                    Voice::Control(_) | Voice::Multi(_)
                        if self.prior_calls != 0 || self.call.is_none() =>
                    {
                        // A queued control for a superseded public call cannot
                        // be attributed to this freshly admitted private one.
                        return Ok(None);
                    }
                    Voice::Control(a22x_ims_worker::wire::Control::Answer)
                        if self.call.is_some_and(Call::ending) =>
                    {
                        // A queued Answer cannot inherit the release serial.
                        return Ok(None);
                    }
                    Voice::Control(_) => serial = self.call.and_then(|c| c.control.map(|v| v.0)),
                    Voice::Multi(_) => serial = self.multi_request.map(|v| v.0),
                    Voice::Quit | Voice::SessionLost => self.reporting = Reporting::Closed,
                    _ => {}
                }
            }
            EventKind::Permit { .. } | EventKind::Deny { .. } if self.stopped => return Ok(None),
            EventKind::Permit { dialog } | EventKind::Deny { dialog } => {
                let (_, n) = self
                    .inviting
                    .filter(|(d, _)| d == dialog)
                    .ok_or(Error::Stale)?;
                self.inviting = None;
                serial = Some(n);
                if matches!(kind, EventKind::Permit { .. }) {
                    let call = self.call.as_mut().ok_or(Error::Stale)?;
                    if call.ending() || self.stopped {
                        return Ok(None);
                    }
                    call.attempted = true;
                    self.reporting = Reporting::Invited;
                }
            }
            EventKind::Decline { epoch, .. } => {
                if self.epoch != *epoch {
                    return Err(Error::Stale);
                }
                serial = self.incoming.take();
            }
            EventKind::UssiBatch { serials, .. } => serial = serials.last().copied(),
            _ => {}
        }
        if self.stopped && !kind.cleanup() {
            return Ok(None);
        }
        Ok(Some(self.event(serial, kind)))
    }

    fn finish_call(&mut self) {
        if self.prior_calls == 0 {
            self.reporting = Reporting::Closed;
            self.dialog = None;
        } else {
            self.prior_calls -= 1;
        }
        self.call = None;
        self.inviting = None;
        self.legs = [None; 3];
        self.group = false;
        self.multi_request = None;
    }

    pub fn legacy(
        &mut self,
        owner: Binding,
        now_ns: u64,
        line: &str,
    ) -> Result<Option<Event>, Error> {
        self.check(owner, now_ns)?;
        let kind = protocol::legacy(line)?;
        if self.stopped {
            match kind {
                EventKind::Unregistered(_) => self.retiring.unregister(),
                EventKind::Fault(_) => self.retiring = Finals::default(),
                _ => {
                    let Some(serial) = self.retiring.take(&kind) else {
                        return Ok(None);
                    };
                    return Ok(Some(self.event(serial, kind)));
                }
            }
        }
        let mut serial = None;
        match &kind {
            EventKind::Registered => {
                if !self.ready || self.confirm_serial.is_none() || self.registered {
                    return Err(Error::Protocol);
                }
                self.registered = true;
                self.cookie = None;
                serial = self.confirm_serial;
            }
            EventKind::Unregistered(_) => {
                self.registered = false;
                self.cookie = None;
                self.ussi = None;
                self.queued_ussi.clear();
            }
            EventKind::MultiReady => {
                let Some(n) = self.enable.take() else {
                    return Ok(None);
                };
                self.multi_ready = true;
                serial = Some(n);
            }
            EventKind::MultiRefused(_) => {
                let Some((n, Request::Dial | Request::Join)) = self.multi_request else {
                    return Ok(None);
                };
                self.multi_request = None;
                serial = Some(n);
            }
            EventKind::MultiDone => {
                if !self.group {
                    return Ok(None);
                }
                serial = self.multi_request.map(|v| v.0);
                self.finish_call();
            }
            EventKind::Leg { key, state, .. } => {
                if !self.multi_ready {
                    return Ok(None);
                }
                let index = usize::from(key.position - 1);
                if self.legs[index] != Some(*key) {
                    if key.serial <= self.last_leg || self.legs[index].is_some() {
                        return Ok(None);
                    }
                    let primary = *state == LegState::Active
                        && !self.group
                        && self.call.is_some_and(|c| c.active);
                    let waiting = *state == LegState::Waiting
                        && self.group
                        && self.registered
                        && self.legs.iter().flatten().count() == 1;
                    // The current call can end while its successor is being
                    // reserved, so an empty roster is no contradiction.
                    let dialing = match self.multi_request {
                        Some((n, Request::Dial)) if self.group && key.position != 3 => {
                            (*state == LegState::Dialing).then_some(n)
                        }
                        Some((n, Request::Join)) if self.group && key.position == 3 => {
                            (*state == LegState::Dialing).then_some(n)
                        }
                        _ => None,
                    };
                    if key.position == 3 && dialing.is_none()
                        || !primary && !waiting && dialing.is_none()
                    {
                        return Ok(None);
                    }
                    if dialing.is_some() {
                        serial = dialing;
                        self.multi_request = None;
                    }
                    self.group = true;
                    self.legs[index] = Some(*key);
                    self.last_leg = key.serial;
                }
                if let Some((n, Request::Leg(target, request))) = self.multi_request {
                    let matched = match state {
                        LegState::Active => {
                            matches!(request, MultiAction::Accept | MultiAction::Replace)
                        }
                        LegState::Held => request == MultiAction::Hold,
                        LegState::Failed | LegState::Ended => true,
                        LegState::Waiting
                        | LegState::Dialing
                        | LegState::Alerting
                        | LegState::Joined => false,
                    };
                    if target == *key && matched {
                        serial = Some(n);
                        self.multi_request = None;
                    }
                }
                if *state == LegState::Ended {
                    self.legs[index] = None
                }
            }
            EventKind::Incoming(_) => {
                if self.call.is_some() || self.group {
                    return Ok(None);
                }
                self.queued_incoming = self.queued_incoming.saturating_sub(1);
                self.call = Some(Call {
                    dial: None,
                    active: false,
                    attempted: false,
                    control: None,
                });
            }
            EventKind::Active | EventKind::Ended(_) => {
                let Some(call) = self
                    .call
                    .as_mut()
                    .filter(|c| c.dial.is_none() && !self.group)
                else {
                    return Ok(None);
                };
                serial = call.control.map(|v| v.0);
                if matches!(kind, EventKind::Active) {
                    call.active = true;
                    if call.ending() {
                        // Keep ownership through the final Ended event.
                        return Ok(None);
                    }
                    call.control = None;
                } else {
                    self.finish_call()
                }
            }
            EventKind::Outgoing { dial, event } => {
                let Some(call) = self
                    .call
                    .as_mut()
                    .filter(|c| c.dial == Some(*dial) && !self.group)
                else {
                    return Ok(None);
                };
                serial = Some(*dial);
                match event {
                    CallEvent::Progress | CallEvent::Ringing => call.attempted = true,
                    CallEvent::Active => {
                        call.active = true;
                        call.attempted = true;
                    }
                    CallEvent::Ended(_) => {
                        serial = call.control.map(|v| v.0).or(serial);
                        self.finish_call();
                    }
                    CallEvent::Fallback(reason) => {
                        if call.attempted || self.inviting.is_some() {
                            return Err(Error::Protocol);
                        }
                        if let Some((release, true)) = call.control {
                            // The worker can decline a queued Dial directly,
                            // without admitting a private outgoing dialog.
                            // Its stdout can reach MM after a written Hangup.
                            // Retire that dial only. Never offer CS or touch
                            // a newer incoming dialog on the private stream.
                            if !matches!(
                                reason,
                                Fallback::NotRegistered | Fallback::IncomingCollision
                            ) || (self.dialog.is_some() && self.prior_calls == 0)
                            {
                                return Err(Error::Protocol);
                            }
                            self.finish_call();
                            return Ok(Some(self.event(
                                Some(release),
                                EventKind::Outgoing {
                                    dial: *dial,
                                    event: CallEvent::Ended("local".into()),
                                },
                            )));
                        }
                        self.finish_call();
                    }
                }
            }
            EventKind::Ussi(UssiEvent::Ready { cookie, .. }) => {
                if !self.registered || self.cookie.is_some() {
                    return Ok(None);
                }
                self.cookie = Some(*cookie);
            }
            EventKind::Ussi(event) => {
                let token = match event {
                    UssiEvent::Need { token, .. }
                    | UssiEvent::Result { token, .. }
                    | UssiEvent::Error { token, .. }
                    | UssiEvent::Invalid { token } => *token,
                    _ => return Err(Error::Protocol),
                };
                let Some(dialog) = self.ussi.as_mut().filter(|u| u.token == token) else {
                    return Ok(None);
                };
                if dialog.state == DialogState::Invalid {
                    if matches!(event, UssiEvent::Result { .. } | UssiEvent::Error { .. }) {
                        self.ussi = None;
                    }
                    return Ok(None);
                }
                serial = Some(dialog.serial);
                if matches!(event, UssiEvent::Need { .. }) {
                    if dialog.state != DialogState::Active {
                        return Ok(None);
                    }
                    dialog.state = DialogState::Waiting;
                } else if matches!(event, UssiEvent::Invalid { .. })
                    && dialog.state != DialogState::Cancelling
                {
                    dialog.state = DialogState::Invalid;
                    self.queued_ussi.clear();
                } else {
                    self.ussi = None;
                    self.queued_ussi.clear();
                    if matches!(
                        event,
                        UssiEvent::Error {
                            reason: a22x_ussd_core::Reason::Unsupported,
                            ..
                        }
                    ) {
                        self.cookie = None;
                    }
                }
            }
            EventKind::Fault(_) => {
                self.interrupt(owner)?;
            }
            _ => return Err(Error::Protocol),
        }
        Ok(Some(self.event(serial, kind)))
    }
    pub(crate) fn now_ns(&self) -> u64 {
        self.now
    }
    pub(crate) fn partial_batch(&self) -> bool {
        self.batch.is_some()
    }
}

#[cfg(test)]
mod replacement {
    use super::*;
    use a22x_ims_worker::registration::MAX_TICKET_FLOOR;

    #[test]
    fn a_reaped_child_cannot_reopen_an_earlier_ticket() {
        for slot in [Slot::One, Slot::Two] {
            let b = Binding {
                slot,
                generation: 7,
            };
            let s = slot.number();
            for floor in [2, u32::MAX as u64, MAX_TICKET_FLOOR] {
                let mut state = State::after_ticket(b, 0, floor).unwrap();
                assert_eq!(state.last_ticket(), floor);
                assert_eq!(state.epoch(), None);
                state.action(b, 0, &format!("{s} 7 ready 1")).unwrap();
                let offer =
                    |n| format!("{s} 7 exchange {n} initial 7200 42 2001:db8::1 2001:db8::2 -");
                for n in [1, floor - 1, floor] {
                    assert!(matches!(state.action(b, 1, &offer(n)), Err(Error::Stale)));
                    assert_eq!(state.epoch(), None);
                }
                assert!(state.action(b, 1, &offer(floor + 1)).unwrap().is_some());
                assert_eq!(state.last_ticket(), floor + 1);
                assert_eq!(state.epoch(), Some(floor + 1));
                assert!(!state.registered());
            }
            assert!(matches!(
                State::after_ticket(b, 0, MAX_TICKET_FLOOR + 1),
                Err(Error::InvalidArgs)
            ));
        }
    }
}
