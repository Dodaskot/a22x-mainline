//! The MM owner supplies a registered connection and drives asynchronous
//! NM replies and deadlines. Only the opt-in final marker check waits for
//! a bounded GetNameOwner from the bus. No connection is opened.
#![forbid(unsafe_code)]
pub use a22x_network_core as policy;
pub use policy::{Binding, Error, Operation, Outcome, Slot};
mod codec;
#[cfg(test)]
mod families_tests;
#[cfg(test)]
mod recovery_tests;
mod walk;
mod watch;
pub use watch::{network_appeared, Watch, WwanEvent};

pub const NM: &str = "org.freedesktop.NetworkManager";
pub const MM: &str = "org.freedesktop.ModemManager1";
const DBUS: &str = "org.freedesktop.DBus";
const BUS_PATH: &str = "/org/freedesktop/DBus";
const PROPS: &str = "org.freedesktop.DBus.Properties";
const SETTINGS: &str = "org.freedesktop.NetworkManager.Settings";
const SETTINGS_PATH: &str = "/org/freedesktop/NetworkManager/Settings";
const CONNECTION: &str = "org.freedesktop.NetworkManager.Settings.Connection";
const DEVICE: &str = "org.freedesktop.NetworkManager.Device";
const MODEM: &str = "org.freedesktop.NetworkManager.Device.Modem";
const ACTIVE: &str = "org.freedesktop.NetworkManager.Connection.Active";

fn need(ok: bool) -> Result<(), Error> {
    ok.then_some(()).ok_or(Error::Protocol)
}

mod api;
use api::{Action, Goal, Grant, Scope};
pub use api::{Completion, Intent, Manager, Notice, PeerLink, Pin, Query, Snapshot};
use codec::Text;
use dbus::{blocking::Connection, channel::Sender, strings::BusName, Message, MessageType, Path};
use policy::{CALL_BUDGET_NS, READ_BUDGET_NS};
use std::sync::Arc;
use walk::{Step, Work};

/// The owner installs these on the supplied connection before the first
/// snapshot and forwards messages in arrival order to dispatch().
pub const MATCH_RULES:[&str;5] = [
    "type='signal',sender='org.freedesktop.DBus',path='/org/freedesktop/DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged',arg0='org.freedesktop.NetworkManager'",
    "type='signal',sender='org.freedesktop.DBus',path='/org/freedesktop/DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged',arg0='org.freedesktop.ModemManager1'",
    "type='signal',sender='org.freedesktop.NetworkManager',interface='org.freedesktop.NetworkManager.Settings'",
    "type='signal',sender='org.freedesktop.NetworkManager',interface='org.freedesktop.NetworkManager.Settings.Connection'",
    "type='signal',sender='org.freedesktop.NetworkManager',path='/org/freedesktop/NetworkManager',interface='org.freedesktop.DBus.Properties',member='PropertiesChanged',arg0='org.freedesktop.NetworkManager'",
];

fn unique(name: &str) -> bool {
    name.starts_with(':') && !name.contains('\0') && BusName::new(name).is_ok()
}

fn call(
    owner: &str,
    path: &str,
    interface: &'static str,
    method: &'static str,
) -> Result<Message, Error> {
    let owner = BusName::new(owner).map_err(|_| Error::InvalidArgs)?;
    let path = Path::new(path).map_err(|_| Error::InvalidArgs)?;
    let mut msg =
        Message::new_method_call(owner, path, interface, method).map_err(|_| Error::Protocol)?;
    msg.set_auto_start(false);
    Ok(msg)
}

fn owner_call(name: &'static str) -> Result<Message, Error> {
    Ok(call(DBUS, BUS_PATH, DBUS, "GetNameOwner")?.append1(name))
}

fn read_owner(m: &Message) -> Result<&str, Error> {
    codec::exact(m, "s")?;
    let owner: &str = m.get1().ok_or(Error::Protocol)?;
    need(unique(owner))?;
    Ok(owner)
}

impl Action {
    fn message(&self, owner: &str) -> Result<Message, Error> {
        let path = |s: &str| Path::new(s).map_err(|_| Error::Protocol);
        match self {
            Self::Activate {
                path: profile,
                device,
            } => Ok(
                call(owner, policy::nm::ROOT, NM, "ActivateConnection")?.append3(
                    path(profile)?,
                    path(device)?,
                    path("/")?,
                ),
            ),
            Self::Deactivate(link) => {
                Ok(call(owner, policy::nm::ROOT, NM, "DeactivateConnection")?
                    .append1(path(&link.path)?))
            }
            Self::Disconnect { device } => call(owner, device, DEVICE, "Disconnect"),
        }
    }

    fn check(&self, m: &Message) -> Result<(), Error> {
        if matches!(self, Self::Activate { .. }) {
            codec::exact(m, "o")?;
            let active: Path<'_> = m.get1().ok_or(Error::Protocol)?;
            need(codec::valid_path(&active, "ActiveConnection"))
        } else {
            codec::exact(m, "")
        }
    }
}

enum Job {
    Read(Box<Work>),
    Write(Action),
}

enum Phase {
    FirstMm,
    FirstNm,
    Read(Step),
    ConfirmRelease,
    Write,
    LastMm,
    LastNm,
}

struct Flight {
    scope: Scope,
    job: Job,
    serial: u32,
    phase: Phase,
    sent_at: u64,
    due: u64,
    dispatched: bool,
}

impl Flight {
    fn send(&mut self, conn: &Connection, now: u64, phase: Phase) -> Result<(), Error> {
        if now >= self.scope.deadline {
            return Err(Error::Timeout);
        }
        let msg = match (&self.job, &phase) {
            (_, Phase::FirstMm | Phase::LastMm) => owner_call(MM)?,
            (_, Phase::FirstNm | Phase::LastNm) => owner_call(NM)?,
            (Job::Read(work), Phase::Read(step)) => work.message(&self.scope.owner, step)?,
            (Job::Write(Action::Deactivate(link)), Phase::ConfirmRelease) => {
                call(&self.scope.owner, &link.path, PROPS, "GetAll")?.append1(ACTIVE)
            }
            (Job::Write(action), Phase::Write) => action.message(&self.scope.owner)?,
            _ => return Err(Error::WrongState),
        };
        if matches!(phase, Phase::Write) {
            self.dispatched = true;
        }
        self.serial = conn.send(msg).map_err(|_| Error::Aborted)?;
        self.sent_at = now;
        self.due = self.scope.deadline.min(now.saturating_add(CALL_BUDGET_NS));
        self.phase = phase;
        Ok(())
    }

    fn sender(&self) -> &str {
        match self.phase {
            Phase::Read(_) | Phase::ConfirmRelease | Phase::Write => &self.scope.owner,
            _ => DBUS,
        }
    }

    fn advance(&mut self, conn: &Connection, now: u64, m: &Message) -> Result<bool, Error> {
        let phase = std::mem::replace(&mut self.phase, Phase::FirstMm);
        let next = match phase {
            Phase::FirstMm | Phase::LastMm => {
                if read_owner(m)? != self.scope.mm.as_ref() {
                    return Err(Error::Stale);
                }
                if matches!(phase, Phase::FirstMm) {
                    Phase::FirstNm
                } else {
                    Phase::LastNm
                }
            }
            Phase::FirstNm => {
                let owner = read_owner(m)?;
                if !self.scope.owner.is_empty() && self.scope.owner.as_ref() != owner {
                    return Err(Error::Stale);
                }
                self.scope.owner = owner.into();
                match &self.job {
                    Job::Read(work) => work.start().map_or(Phase::LastMm, Phase::Read),
                    Job::Write(Action::Deactivate(_)) => Phase::ConfirmRelease,
                    Job::Write(_) => Phase::Write,
                }
            }
            Phase::Read(step) => {
                let Job::Read(work) = &mut self.job else {
                    return Err(Error::WrongState);
                };
                work.accept(step, m)?.map_or(Phase::LastMm, Phase::Read)
            }
            Phase::ConfirmRelease => {
                let Job::Write(Action::Deactivate(link)) = &self.job else {
                    return Err(Error::WrongState);
                };
                link.check(&codec::Props::from(m, codec::ACTIVE)?)?;
                Phase::Write
            }
            Phase::Write => {
                let Job::Write(action) = &self.job else {
                    return Err(Error::WrongState);
                };
                action.check(m)?;
                Phase::LastMm
            }
            Phase::LastNm => {
                if read_owner(m)? != self.scope.owner.as_ref() {
                    return Err(Error::Stale);
                }
                return Ok(true);
            }
        };
        self.send(conn, now, next)?;
        Ok(false)
    }
}

// A unique name is only unique on its own bus. dbus 0.9.12 returns a
// borrowed view of the registration held by libdbus. Match that live
// allocation as well as the name, even if the Rust connection is moved.
// Never dereference or publish its identity. The caller must still reset
// before dropping a channel, since allocation identities can be reused.
struct Registration {
    name: Text,
    identity: usize,
}

impl From<&str> for Registration {
    fn from(name: &str) -> Self {
        Self {
            name: name.into(),
            identity: name.as_ptr().addr(),
        }
    }
}

impl Registration {
    fn matches(&self, name: &str) -> bool {
        self.identity == name.as_ptr().addr() && self.name.as_ref() == name
    }
}

#[derive(Clone, Copy)]
enum Observation<'a> {
    Owner(Manager, &'a str, &'a str),
    Settings,
    Wwan(bool),
    Invalidated,
}

/// Exactly one outstanding message. There is no implicit bus connection,
/// worker thread, callback registry, command queue, or automatic retry.
#[derive(Default)]
pub struct Client {
    flight: Option<Flight>,
    bus: Option<Registration>,
    mm: Option<Text>,
    owner: Option<Text>,
    // A bus-observed acquisition suffices for signals only. Reads and
    // writes still require their own directed GetNameOwner checks.
    signaller: Option<Text>,
    wwan_event: Option<WwanEvent>,
    epoch: Arc<()>,
    recovery: Option<Arc<()>>,
    sequence: u64,
    last_action: u64,
    retired: [u64; 2],
    uncertain: Option<Operation>,
}

impl Client {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn owner(&self) -> Option<&str> {
        self.owner.as_deref()
    }
    pub fn wwan_event(&self) -> Option<WwanEvent> {
        self.wwan_event.clone()
    }

    /// Only the registered connection may wake reads or confirm a deferred
    /// marker change. The caller must still reset on transport replacement.
    pub fn observing(&self, conn: &Connection) -> bool {
        conn.channel().is_connected()
            && conn
                .channel()
                .unique_name()
                .is_some_and(|name| self.bus.as_ref().is_some_and(|bus| bus.matches(name)))
    }

    /// An owner observed by the bus can wake a read, not authorize a write.
    pub fn network_present(&self) -> bool {
        self.network_sender().is_some()
    }

    fn network_sender(&self) -> Option<&str> {
        self.owner().or(self.signaller.as_deref())
    }

    /// One final, bounded owner check before a local data marker change.
    /// A signal can arrive before the first normal settings walk, in which
    /// case only a bus-proven acquisition identifies the expected sender.
    pub fn confirms_wwan(&self, conn: &Connection, event: &WwanEvent) -> bool {
        use dbus::blocking::BlockingSender;
        if self.wwan_event.as_ref() != Some(event) || !self.observing(conn) {
            return false;
        }
        let Some(expected) = self.network_sender() else {
            return false;
        };
        let Ok(call) = owner_call(NM) else {
            return false;
        };
        conn.send_with_reply_and_block(call, std::time::Duration::from_millis(100))
            .is_ok_and(|m| {
                m.msg_type() == MessageType::MethodReturn
                    && m.sender().as_deref() == Some(DBUS)
                    && m.destination().as_deref() == self.bus.as_ref().map(|b| b.name.as_ref())
                    && read_owner(&m) == Ok(expected)
            })
    }
    pub fn deadline_ns(&self) -> Option<u64> {
        self.flight.as_ref().map(|f| f.due)
    }
    pub fn reply_serial(&self) -> Option<u32> {
        self.flight.as_ref().map(|f| f.serial)
    }
    /// Scheduling hint only. The caller must dispatch this exact message in
    /// order. A Read step can ask another question (including LastMm) or
    /// fail. Only LastNm can return a successful snapshot.
    pub fn walk_reply(&self, conn: &Connection, now: u64, m: &Message) -> Option<Operation> {
        let f = self.flight.as_ref()?;
        let (Job::Read(work), Phase::Read(_)) = (&f.job, &f.phase) else {
            return None;
        };
        (matches!(
            work.goal,
            Goal::Choice | Goal::Peer(_) | Goal::Preparing | Goal::Recheck(_) | Goal::Target { .. }
        ) && !f.dispatched
            && self.uncertain.is_none()
            && Arc::ptr_eq(&self.epoch, &f.scope.epoch)
            && self.sequence == f.scope.sequence
            && self.mm.as_ref() == Some(&f.scope.mm)
            && self.owner.as_ref() == Some(&f.scope.owner)
            && !f.scope.owner.is_empty()
            && (f.sent_at..f.due).contains(&now)
            && self.observing(conn)
            && m.msg_type() == MessageType::MethodReturn
            && m.get_reply_serial() == Some(f.serial)
            && m.destination().as_deref() == conn.channel().unique_name()
            && m.sender().as_deref() == Some(f.sender()))
        .then_some(f.scope.op)
    }

    /// Only a live, directed activation survey before processing the
    /// first NM property reply. No later walk or final owner check qualifies.
    /// This is not a ticket for an action or a way to accept a reply.
    pub fn unread_target(&self, op: Operation, now: u64) -> bool {
        let Some(f) = &self.flight else { return false };
        let Job::Read(work) = &f.job else {
            return false;
        };
        matches!(work.goal, Goal::Target { slot, path: Some(_), disconnect: false, .. }
            if slot == op.binding.slot)
            && matches!(
                f.phase,
                Phase::FirstMm | Phase::FirstNm | Phase::Read(Step::Root)
            )
            && work.second.is_none()
            && !f.dispatched
            && f.scope.op == op
            && f.scope.recovery.is_none()
            && self.uncertain.is_none()
            && Arc::ptr_eq(&self.epoch, &f.scope.epoch)
            && self.sequence == f.scope.sequence
            && self.mm.as_ref() == Some(&f.scope.mm)
            && self.owner.as_ref() == Some(&f.scope.owner)
            && !f.scope.owner.is_empty()
            && (f.sent_at..f.due).contains(&now)
    }

    /// Only a dispatched release can explain a matching Simple.Disconnect.
    /// Owner and active-connection checks are still read-only preflight.
    pub fn release_dispatched(&self, op: Operation) -> bool {
        self.flight.as_ref().is_some_and(|f| {
            f.scope.op == op && f.dispatched && matches!(f.job, Job::Write(Action::Deactivate(_)))
        })
    }

    pub fn uncertain(&self) -> Option<Operation> {
        self.uncertain
    }

    fn guard(
        &self,
        conn: &Connection,
        mm_owner: &str,
        op: Operation,
        now: u64,
        deadline: u64,
    ) -> Result<(), Error> {
        if self.flight.is_some() {
            return Err(Error::InProgress);
        }
        if now >= deadline {
            return Err(Error::Timeout);
        }
        let name = conn.channel().unique_name().ok_or(Error::Aborted)?;
        if !unique(mm_owner) || op.serial == 0 {
            return Err(Error::InvalidArgs);
        }
        if op.binding.generation <= self.retired[op.binding.slot as usize]
            || self.bus.as_ref().is_some_and(|v| !v.matches(name))
            || self.mm.as_deref().is_some_and(|v| v != mm_owner)
        {
            return Err(Error::Stale);
        }
        Ok(())
    }

    fn begin(&mut self, conn: &Connection, scope: Scope, job: Job, now: u64) -> Result<(), Error> {
        let mut f = Flight {
            scope,
            job,
            serial: 0,
            phase: Phase::FirstMm,
            sent_at: now,
            due: now,
            dispatched: false,
        };
        f.send(conn, now, Phase::FirstMm)?;
        let b = f.scope.op.binding;
        self.retired[b.slot as usize] = b.generation - 1;
        self.bus = Some(conn.channel().unique_name().ok_or(Error::Aborted)?.into());
        self.mm = Some(f.scope.mm.clone());
        self.flight = Some(f);
        Ok(())
    }

    pub fn snapshot(
        &mut self,
        conn: &Connection,
        mm_owner: &str,
        op: Operation,
        now_ns: u64,
        deadline_ns: u64,
        query: Query<'_>,
    ) -> Result<(), Error> {
        self.guard(conn, mm_owner, op, now_ns, deadline_ns)?;
        let goal = query.goal(op, &self.epoch)?;
        if self.uncertain.is_some() && matches!(goal, Goal::Recovery { .. }) {
            return Err(Error::InProgress);
        }
        let budget = match &goal {
            Goal::Recheck(p) => {
                if self.owner() != Some(&p.owner) {
                    return Err(Error::Stale);
                }
                CALL_BUDGET_NS
            }
            Goal::Recovery { .. } => 2_000_000_000,
            _ => READ_BUDGET_NS,
        };
        self.sequence = self.sequence.checked_add(1).ok_or(Error::TooMany)?;
        self.recovery = matches!(goal, Goal::Recovery { .. }).then(|| Arc::new(()));
        let scope = Scope {
            op,
            mm: mm_owner.into(),
            owner: self.owner.clone().unwrap_or_default(),
            epoch: self.epoch.clone(),
            recovery: self.recovery.as_ref().map(Arc::downgrade),
            sequence: self.sequence,
            deadline: deadline_ns.min(now_ns.saturating_add(budget)),
        };
        self.begin(conn, scope, Job::Read(Box::new(Work::new(goal))), now_ns)
    }

    /// The capability comes only from Snapshot::recovery or Snapshot::target.
    /// A new read or a relevant change signal supersedes the old capability.
    pub fn apply(
        &mut self,
        conn: &Connection,
        mm_owner: &str,
        op: Operation,
        now_ns: u64,
        deadline_ns: u64,
        intent: Intent,
    ) -> Result<(), Error> {
        self.guard(conn, mm_owner, op, now_ns, deadline_ns)?;
        if self.uncertain.is_some() {
            return Err(Error::InProgress);
        }
        let Intent { mut scope, action } = intent;
        if scope.op != op
            || scope.mm.as_ref() != mm_owner
            || self.owner() != Some(&scope.owner)
            || !Arc::ptr_eq(&scope.epoch, &self.epoch)
            || scope.recovery.is_some() && !scope.current_recovery()
            || self.sequence != scope.sequence
            || op.serial <= self.last_action
        {
            return Err(Error::Stale);
        }
        scope.deadline = scope.deadline.min(deadline_ns);
        self.last_action = op.serial;
        self.begin(conn, scope, Job::Write(action), now_ns)
    }

    fn failed(&mut self, f: Flight, error: Error, explicit_rejection: bool) -> Completion {
        let op = f.scope.op;
        match f.job {
            Job::Read(_) => Completion::Failed { op, error },
            Job::Write(_) => {
                let outcome = if f.dispatched && !explicit_rejection {
                    self.uncertain = Some(op);
                    Outcome::Unknown
                } else {
                    Outcome::Rejected
                };
                Completion::Applied { op, outcome }
            }
        }
    }

    fn cancel(&mut self, error: Error) -> Option<Completion> {
        self.flight.take().map(|f| self.failed(f, error, false))
    }

    fn owner_changed(&mut self, manager: Manager) -> Notice {
        self.recovery = None;
        self.owner = None;
        self.signaller = None;
        self.wwan_event = None;
        self.mm = None;
        self.epoch = Arc::new(());
        Notice::OwnerChanged {
            manager,
            cancelled: self.cancel(Error::Stale),
        }
    }

    fn invalidate_settings(&mut self) -> Option<Completion> {
        self.recovery = None;
        self.sequence = self.sequence.saturating_add(1);
        self.cancel(Error::Stale)
    }

    /// A profile was edited. Every read and every action not yet sent is
    /// void, but a directed action already sent ends with its own reply or
    /// its deadline: calling it unknown here ended the service when the
    /// user edited a profile in the moment this service activated another
    /// one after a data move.
    fn settings_edited(&mut self) -> Option<Completion> {
        if self
            .flight
            .as_ref()
            .is_some_and(|f| f.dispatched && matches!(f.job, Job::Write(_)))
        {
            self.recovery = None;
            self.sequence = self.sequence.saturating_add(1);
            return None;
        }
        self.invalidate_settings()
    }

    fn supersede_wwan(&mut self) -> Option<Completion> {
        if matches!(self.flight.as_ref().map(|f| &f.job),
            Some(Job::Read(work)) if matches!(work.goal, Goal::Wwan))
        {
            self.cancel(Error::Stale)
        } else {
            None
        }
    }

    fn observation<'a>(&self, bus: &str, m: &'a Message) -> Option<Observation<'a>> {
        if m.msg_type() != MessageType::Signal
            || self.bus.as_ref().is_some_and(|known| !known.matches(bus))
        {
            return None;
        }
        // A release can arrive before the first read or after cancelling
        // one. Other clients on this MM connection may still have grants.
        if let Some((name, old, new)) = watch::transition(m) {
            let manager = match name {
                // A late acquisition cannot displace the sender of a
                // newer WWAN event. A real release retires it below, even
                // when the same unique name will be acquired again.
                NM if old.is_empty() && self.network_present() => return None,
                NM => Manager::Network,
                MM => Manager::Modem,
                _ => return None,
            };
            return Some(Observation::Owner(manager, old, new));
        }
        let sender = m.sender()?;
        if self.network_sender() != Some(&*sender) {
            return None;
        }
        let path = m.path()?;
        let iface = m.interface()?;
        let member = m.member()?;
        match &*iface {
            SETTINGS if &*path == SETTINGS_PATH => Some(Observation::Settings),
            CONNECTION if codec::valid_path(&path, "Settings") => Some(Observation::Settings),
            PROPS if &*path == policy::nm::ROOT && &*member == "PropertiesChanged" => {
                match codec::changed(m) {
                    Ok(Some(value)) => Some(Observation::Wwan(value)),
                    Err(Error::Stale) => Some(Observation::Invalidated),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Scheduling only. An already dequeued owner or data-policy edge must
    /// reach dispatch before a due timer can spend the previous permission.
    /// No grant, reply matching or state change happens during this check.
    pub fn before_poll(&self, conn: &Connection, m: &Message) -> bool {
        let Some(bus) = conn.channel().unique_name() else {
            return false;
        };
        conn.channel().is_connected() && self.precedes_poll(bus, m)
    }

    fn precedes_poll(&self, bus: &str, m: &Message) -> bool {
        match self.observation(bus, m) {
            Some(Observation::Owner(..) | Observation::Wwan(_) | Observation::Invalidated) => true,
            Some(Observation::Settings) => {
                match (m.interface().as_deref(), m.member().as_deref()) {
                    (Some(CONNECTION), Some("Updated" | "Removed")) => codec::exact(m, "").is_ok(),
                    (Some(SETTINGS), Some("NewConnection" | "ConnectionRemoved")) => {
                        codec::exact(m, "o").is_ok()
                            && m.get1::<Path<'_>>()
                                .is_some_and(|p| codec::valid_path(&p, "Settings"))
                    }
                    _ => false,
                }
            }
            None => false,
        }
    }

    fn signal(&mut self, bus: &str, m: &Message) -> Option<Notice> {
        match self.observation(bus, m)? {
            Observation::Owner(manager, old, new) => {
                self.bus.get_or_insert_with(|| bus.into());
                // A discontinuity must still retire every grant, but it
                // cannot nominate an unrelated sender for notifications.
                let follows = self.network_sender().is_none_or(|v| v == old);
                let lost = (!old.is_empty()).then(|| self.owner_changed(manager));
                if manager == Manager::Network && follows && !new.is_empty() {
                    self.signaller = Some(new.into());
                }
                lost
            }
            Observation::Settings => Some(Notice::SettingsChanged {
                cancelled: self.settings_edited(),
            }),
            Observation::Invalidated => {
                self.wwan_event = None;
                // With no replacement value even an earlier, verified
                // activation must not advance into its directed write.
                self.invalidate_settings().map(Notice::Complete)
            }
            Observation::Wwan(enabled) => {
                self.wwan_event = Some(WwanEvent::new(enabled));
                let cancelled = if enabled {
                    self.supersede_wwan()
                } else {
                    self.invalidate_settings()
                };
                Some(Notice::WwanEnabled { enabled, cancelled })
            }
        }
    }

    /// The caller forwards ordered method returns, errors and signals. A
    /// wrong sender or serial never consumes the expected reply.
    pub fn dispatch(&mut self, conn: &Connection, now_ns: u64, m: &Message) -> Option<Notice> {
        let current = conn.channel().unique_name()?;
        if m.msg_type() == MessageType::Signal {
            return self.signal(current, m);
        }
        if !self.bus.as_ref()?.matches(current) {
            return None;
        }
        if !matches!(m.msg_type(), MessageType::MethodReturn | MessageType::Error)
            || m.destination().as_deref() != Some(current)
        {
            return None;
        }
        let f = self.flight.as_ref()?;
        if m.get_reply_serial() != Some(f.serial) {
            return None;
        }
        let sender = m.sender()?;
        let is_error = m.msg_type() == MessageType::Error;
        if &*sender != f.sender() && !(is_error && &*sender == DBUS) {
            return None;
        }
        if now_ns >= f.due {
            return self.poll(now_ns);
        }
        let mut f = self.flight.take()?;
        let manager = match f.phase {
            Phase::FirstMm | Phase::LastMm => Some(Manager::Modem),
            Phase::FirstNm | Phase::LastNm => Some(Manager::Network),
            _ => None,
        };
        if now_ns < f.sent_at {
            return Some(Notice::Complete(self.failed(f, Error::Stale, false)));
        }
        if is_error {
            if let Some(manager) = manager {
                self.flight = Some(f);
                return Some(self.owner_changed(manager));
            }
            let refused = matches!(f.phase, Phase::Write) && &*sender == f.scope.owner.as_ref();
            return Some(Notice::Complete(self.failed(f, Error::Rejected, refused)));
        }
        // A signal can precede the very first directed NM reply. Never
        // attribute its WWAN event to a different owner selected by a read.
        if matches!(f.phase, Phase::FirstNm) && f.scope.owner.is_empty() {
            f.scope.owner = self.signaller.clone().unwrap_or_default();
        }
        match f.advance(conn, now_ns, m) {
            Ok(false) => {
                if !f.scope.owner.is_empty() && self.owner.is_none() {
                    self.owner = Some(f.scope.owner.clone());
                }
                self.flight = Some(f);
                None
            }
            Ok(true) => {
                let completion = match f.job {
                    Job::Read(work) => {
                        // LastNm matched this exact directed read. A newer
                        // property signal would already have retired it.
                        if matches!(work.goal, Goal::Wwan) {
                            self.wwan_event =
                                work.first.root.flag("WwanEnabled").ok().map(WwanEvent::new);
                        }
                        Completion::Read(Snapshot {
                            scope: f.scope,
                            work,
                        })
                    }
                    Job::Write(_) => Completion::Applied {
                        op: f.scope.op,
                        outcome: Outcome::Confirmed,
                    },
                };
                Some(Notice::Complete(completion))
            }
            Err(error) => {
                if let (Error::Stale, Some(manager)) = (error, manager) {
                    self.flight = Some(f);
                    return Some(self.owner_changed(manager));
                }
                Some(Notice::Complete(self.failed(f, error, false)))
            }
        }
    }

    pub fn poll(&mut self, now_ns: u64) -> Option<Notice> {
        if now_ns < self.deadline_ns()? {
            return None;
        }
        self.cancel(Error::Timeout).map(Notice::Complete)
    }

    /// Cancel an obsolete lane observation or directed device action on
    /// the same connection. Keep its owner watch and current WWAN signal.
    /// This cannot cancel profile preparation or a primary recovery survey.
    pub fn revoke_target(&mut self, op: Operation) -> Result<Completion, Error> {
        let f = self.flight.as_ref().ok_or(Error::Stale)?;
        let target = match &f.job {
            Job::Read(read) => match read.goal {
                Goal::Target { slot, .. } | Goal::Peer(slot) => slot == op.binding.slot,
                _ => false,
            },
            Job::Write(Action::Disconnect { .. } | Action::Activate { .. }) => true,
            Job::Write(Action::Deactivate(_)) => false,
        };
        if !target || f.scope.op != op || f.scope.recovery.is_some() {
            return Err(Error::Stale);
        }
        self.invalidate_settings().ok_or(Error::Stale)
    }

    pub fn interrupt(&mut self, binding: Binding) -> Option<Completion> {
        let retired = &mut self.retired[binding.slot as usize];
        if binding.generation <= *retired {
            return None;
        }
        *retired = binding.generation;
        // The recovery survey includes both devices. A peer retirement
        // also revokes a result already handed off to the MM owner.
        self.recovery = None;
        if self.flight.as_ref().is_some_and(|f| {
            // Choice spans both slots. A peer query also depends on the
            // peer generation, even when the requesting binding remains live.
            let shared = matches!(&f.job, Job::Read(read) if
                matches!(read.goal,Goal::Choice)
                    || matches!(read.goal,Goal::Peer(peer) if peer == binding.slot));
            shared
                || f.scope.recovery.is_some()
                || f.scope.op.binding.slot == binding.slot
                    && f.scope.op.binding.generation <= *retired
        }) {
            self.cancel(Error::Stale)
        } else {
            None
        }
    }

    /// Mandatory on transport replacement, even if the new bus assigned
    /// the very same unique names. Unknown writes remain fenced.
    pub fn reset(&mut self) -> Option<Completion> {
        self.recovery = None;
        self.bus = None;
        self.mm = None;
        self.owner = None;
        self.signaller = None;
        self.wwan_event = None;
        self.epoch = Arc::new(());
        self.cancel(Error::Aborted)
    }

    pub fn reconciled(&mut self, op: Operation, outcome: Outcome) -> Result<(), Error> {
        if self.uncertain != Some(op) || outcome == Outcome::Unknown {
            return Err(Error::Stale);
        }
        // A reconciliation read cannot itself authorize a new action.
        self.recovery = None;
        self.sequence = self.sequence.checked_add(1).ok_or(Error::TooMany)?;
        self.uncertain = None;
        Ok(())
    }
}
