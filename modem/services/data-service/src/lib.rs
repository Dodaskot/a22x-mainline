//! One MM owner for the shared physical data lane.
//!
//! The caller owns every descriptor and connection. Drive the service in
//! arrival order on a single thread and process each Update exactly once.
#![forbid(unsafe_code)]

pub use a22x_bearer_core as bearer;
pub use a22x_network_core as net;
pub use a22x_nm_client as nm;
pub use bearer::{Binding, Error, Outcome, Reply, Request, Slot};
use dbus::{blocking::Connection, Message};
pub use net::Operation;

mod api;
mod calls;
mod manager;
pub mod mm;
mod policy;
mod wwan;
pub use api::*;
pub use wwan::WwanChange;

const INTERNAL: u64 = 1 << 63;
const SEC: u64 = 1_000_000_000;
/// Between two series of activations of a SIM which was refused before.
const REFUSED_PAUSE_NS: u64 = 60 * SEC;

fn peer(slot: Slot) -> Slot {
    match slot {
        Slot::One => Slot::Two,
        Slot::Two => Slot::One,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SetupPhase {
    Queued,
    External,
    // Settings changed after link-io started. Only the exact receipt
    // remains due. Never publish or recheck this activation.
    Retiring,
    Confirmed,
    // The final NM identity was confirmed, but the file read preceding
    // that confirmation is insufficient for publication.
    Rechecked(u64),
}

#[derive(Default)]
struct ConnectTime {
    start: u64,
    peer: Option<u64>,
    setup: Option<u64>,
    done: Option<u64>,
}

struct Call {
    timing: ConnectTime,
    op: Operation,
    request: Request,
    sender: Box<str>,
    deadline: u64,
    peer_idle: bool,
    setup: SetupPhase,
    pin: Option<nm::Pin>,
    next: Option<Work>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Work {
    Start,
    Prepare(bearer::Check),
    CheckPeer,
    Recheck,
    Choice,
    OldPeer,
    Disconnect,
    Reconnect,
    Wwan,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Task {
    op: Operation,
    work: Work,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Queue(Task),
    Read(Task),
    Offer(Task),
    Apply(Task),
    Setup(Option<u64>),
    Switch,
    Store(Slot),
}

#[derive(Clone, Copy)]
struct Flight {
    op: Operation,
    stage: Stage,
    deadline: u64,
}

/// Both subscriptions share this object, its clock and one outstanding
/// external action. A retained SIM2 request may wait for a lane switch.
#[derive(Default)]
pub struct Service {
    choice_time: Option<manager::ChoiceTime>,
    release: Option<policy::Release>,
    target_time: Option<manager::TargetTime>,
    #[cfg(test)]
    last_timing: Option<String>,
    // MM holds the effect until a later turn. Direct users hand it off
    // immediately and must continue to fence an unacknowledged operation.
    staged_links: bool,
    cards: [Option<Binding>; 2],
    retired: [u64; 2],
    sampled: [bool; 2],
    now: u64,
    // Independent of BOOTTIME and of snapshots invalidated by either slot.
    monotonic_ms: u64,
    last_serial: u64,
    core_order: u64,
    // At most one asynchronous call can cross an immediate request.
    // Keep its translation until any uncertain setup is reconciled.
    translated: Option<(Operation, u64)>,
    internal: u64,
    current: Option<Snapshot>,
    bearer: bearer::State,
    primary: net::Primary,
    primary_session: bool,
    network: net::State,
    dwell_broken: bool,
    secondary_since_ms: Option<((net::PacketRat, u32), u64)>,
    settings: Option<net::Settings>,
    // Connection and earliest settings walk after NM owner lookup failed.
    choice_delay: Option<(Box<str>, u64)>,
    preparation: net::Preparation,
    nm: nm::Client,
    call: Option<Call>,
    flight: Option<Flight>,
    old_peer: Option<Binding>,
    old_link: Option<nm::PeerLink>,
    reconnect: Option<Binding>,
    /// Connects which the MM owner holds while the data moves, per SIM.
    held: [bool; 2],
    /// Our answer to the last Connect of this SIM was SimWrong. It keeps
    /// NetworkManager from asking again, also after the SIM is chosen.
    refused: [bool; 2],
    /// See `connect_failed`.
    late: [bool; 2],
    /// The earliest next activation of a SIM which was refused before.
    refused_next: u64,
    wwan: Option<bool>,
    monitor: wwan::Monitor,
}

impl Service {
    /// Opt in before admitting a Connect. Only a queued Setup can be
    /// cancelled without an external receipt. The choice is fixed for
    /// each invocation and cannot reclassify an outstanding operation.
    pub fn with_staged_links(mut self) -> Self {
        self.staged_links = true;
        self
    }

    /// Whether NetworkManager has mobile broadband switched on. None: it has
    /// not said so yet.
    pub fn mobile_broadband(&self) -> Option<bool> {
        self.wwan
    }

    /// Capture when Update.wwan_enabled is present. If the owner needs to
    /// defer handling, compare the token again immediately before use.
    /// Name loss, replacement, reset and newer events revoke old tokens.
    pub fn wwan_event(&self) -> Option<nm::WwanEvent> {
        self.nm.wwan_event()
    }

    pub fn reply_serial(&self) -> Option<u32> {
        self.nm.reply_serial()
    }

    pub fn bearer(&self) -> &bearer::State {
        &self.bearer
    }
    /// Replace the radio proof for the current primary bearer, independent
    /// of the regular packet registration required for any new action.
    pub fn set_primary_watch(&mut self, proof: Option<(Binding, u8)>) -> bool {
        self.bearer.set_primary_watch(proof)
    }

    pub fn selected(&self) -> Option<Slot> {
        self.current.as_ref()?.files.selected
    }
    /// The line is there, and its packet registration is not known (yet).
    pub fn unregistered(&self, slot: Slot) -> bool {
        self.current
            .as_ref()
            .and_then(|s| s.lines[slot as usize].as_ref())
            .is_some_and(|line| line.registration.is_none())
    }
    /// This SIM is registered for packet data: the data can move to it now.
    pub fn attached(&self, slot: Slot) -> bool {
        self.current
            .as_ref()
            .and_then(|s| s.lines[slot as usize].as_ref()?.registration)
            .is_some_and(|r| matches!(r.packet, 2 | 6))
    }

    /// What the user chose, whether or not that card is in the phone.
    pub fn stored_choice(&self) -> Option<Slot> {
        net::data_choice(self.current.as_ref()?.files.setting())
    }
    pub fn owner(&self) -> Option<Slot> {
        self.current.as_ref()?.files.owner
    }

    /// Current primary removal hold. Reading this never consumes evidence.
    pub fn primary_removed_ms(&self) -> Option<u64> {
        self.primary.removed_ms()
    }

    /// Local half of the SIM1 recovery interlock. A quiet NM request slot
    /// alone does not exclude a queued reconnect, old-peer action, retained
    /// activation, user withdrawal or a hold on the primary Internet bearer.
    /// The caller still verifies the committed MM view, physical files, HOME
    /// and both directed NM snapshots for this specific session.
    pub fn recovery_idle(&self, owner: Binding, session: bool) -> bool {
        let Some(current) = &self.current else {
            return false;
        };
        // SIM2 may be missing. If it is there, it has to be at rest as well.
        let [Some(one), two] = &current.lines else {
            return false;
        };
        let files = current.files;
        owner.slot == Slot::One
            && owner.generation != 0
            && one.binding == owner
            && self.cards == [Some(owner), two.as_ref().map(|l| l.binding)]
            && [Some(one), two.as_ref()].into_iter().flatten().all(|l| {
                l.ready && l.present && l.visible && l.unlock_required == 1 && !l.mms_present
            })
            && !one.held
            && !one.managed
            && self.primary_removed_ms().is_none()
            && self.primary_session == session
            && files.explicit == Some(Slot::One)
            && files.selected == files.explicit
            && files.owner == files.explicit
            && files.mobile_enabled
            && files.radio_on
            && self.wwan != Some(false)
            && !self.checking_wwan()
            // A cached value or an early acquisition signal alone cannot
            // rearm recovery on behalf of a replacement NetworkManager.
            && (!self.monitor.active
                || self.wwan == Some(true)
                    && self.nm.owner().is_some()
                    && self.nm.wwan_event().is_some_and(|e| e.enabled()))
            && self
                .settings
                .as_ref()
                .is_none_or(|s| s.enabled()[0] != Some(false))
            && !self.bearer.connected(Slot::Two)
            && self.old_peer.is_none()
            && self.old_link.is_none()
            && self.reconnect.is_none()
            && self.retained().is_none()
            && self.pending().is_none()
            && self.reply_serial().is_none()
            && self.bearer.pending().is_none()
            && self.uncertain().is_none()
    }

    pub fn primary_state(&self) -> i32 {
        let Some(s) = &self.current else { return 0 };
        let Some(line) = &s.lines[0] else { return 0 };
        net::primary_state(
            !s.files.mobile_enabled || self.wwan == Some(false),
            line.registration
                .is_some_and(|r| matches!(r.advertised, 1 | 5 | 9 | 10))
                || line.state == 8,
            self.bearer.connected(Slot::One),
            true,
        )
    }

    /// Observation only. A Connect still needs its own directed peer check.
    /// No held peer, settling delay, absent PDN or implicit choice qualifies.
    pub fn secondary_sa_packet(&self, binding: Binding, sampled_ns: u64) -> Option<u32> {
        let current = self.current.as_ref()?;
        let f = current.files;
        let view = current.view(Slot::Two, self.wwan == Some(true));
        let line = view.secondary?;
        let radio = current.lines[1].as_ref()?;
        (self.staged_links
            && self.monitor.active
            && self.nm.owner().is_some()
            && self.nm.wwan_event().is_some_and(|e| e.enabled())
            && self
                .settings
                .as_ref()
                .is_some_and(|s| s.enabled()[1] == Some(true) && s.derived() == Some(Slot::Two))
            && !self.checking_wwan()
            && !self.choice_unsettled()
            && self.uncertain().is_none()
            && self.pending().is_none()
            && self.reply_serial().is_none()
            && self.old_peer.is_none()
            && self.old_link.is_none()
            && !self.held[0]
            && self.cards[0].is_some()
            && self.cards[1] == Some(binding)
            && line.card == binding
            && line.eligible()
            && line.rat == net::PacketRat::Standalone
            && line.profile == net::ProfileWork::Resolved(binding)
            && !radio.held
            && radio.state == 8
            && radio.unlock_required == 1
            && view.present
            && !view.blocked
            && f.now_ns == sampled_ns
            && f.explicit == Some(Slot::Two)
            && f.owner == f.explicit
            && f.lane?.fail == 0
            && f.status.pdn == Some(5)
            && f.status.faults == [Some(0); 4]
            && f.session?.family().is_some()
            && self.bearer.can_inspect_target(binding))
        .then_some(line.packet_state)
    }

    pub fn secondary_state(&self) -> i32 {
        self.current
            .as_ref()
            .and_then(|s| s.lines[1].as_ref())
            .map_or(0, |l| {
                bearer::secondary_state(
                    l.state,
                    l.unlock_required,
                    self.bearer.connected(Slot::Two),
                )
            })
    }

    pub fn uncertain(&self) -> Option<Operation> {
        self.bearer
            .unresolved()
            .map(|(binding, serial)| self.public_op(binding, serial))
            .or_else(|| self.network.uncertain())
            .or_else(|| self.settings.as_ref()?.uncertain().map(|s| s.op))
            .or_else(|| self.nm.uncertain())
    }

    pub fn pending(&self) -> Option<Operation> {
        self.flight
            .map(|f| f.op)
            .or_else(|| self.call.as_ref().map(|c| c.op))
    }

    /// The one outstanding MM Connect, never an internal survey, a
    /// superseded activation, or a request waiting on a different lane.
    pub fn connecting(&self) -> Option<Operation> {
        let call = self.call.as_ref()?;
        let op = call.op;
        (self.pending() == Some(op)
            && self.now < call.deadline
            && call.setup != SetupPhase::Retiring
            && self.selected() == Some(op.binding.slot)
            && self.owner() == self.selected()
            && !self.choice_unsettled()
            && self.uncertain().is_none())
        .then_some(op)
    }

    pub fn in_flight(&self) -> bool {
        self.flight.is_some()
    }

    /// The MM owner holds a Connect of these SIMs. The activation which
    /// follows a data move waits for it instead of competing with it.
    pub fn set_held(&mut self, held: [bool; 2]) {
        if held != [false; 2] {
            self.release = None;
        }
        self.held = held;
    }

    /// The MM owner refused a Connect of this SIM with SimWrong, because
    /// the other one has the data. NetworkManager then latches its device.
    pub fn connect_refused(&mut self, slot: Slot) {
        self.refused[slot as usize] = true;
    }

    /// A Connect of this SIM was refused for the moment. After four of them
    /// NetworkManager asks again in five minutes only, so the data comes back
    /// from here once the line is at home, see `lift_refusal`.
    pub fn connect_failed(&mut self, slot: Slot) {
        self.late[slot as usize] = true;
    }

    /// The data choice in the settings may be on its way: profiles changed
    /// and not yet read, read now, or the new choice is being stored.
    pub fn choice_unsettled(&self) -> bool {
        self.settings.as_ref().is_some_and(|s| {
            s.unsettled()
                // Stored, but the next sample does not show it yet.
                || s.derived().is_some_and(|d| Some(d) != self.stored_choice())
        }) || matches!(
            self.flight,
            Some(Flight {
                stage: Stage::Store(_),
                ..
            })
        )
    }

    /// The data switch of each SIM in its profile, as last read.
    pub fn profiles_enabled(&self) -> [Option<bool>; 2] {
        self.settings
            .as_ref()
            .map_or([None; 2], net::Settings::enabled)
    }

    /// Neither the radio nor mobile data as a whole is off.
    pub fn mobile_data_on(&self) -> bool {
        self.wwan != Some(false)
            && self
                .current
                .as_ref()
                .is_some_and(|c| c.files.radio_on && c.files.mobile_enabled)
    }

    /// The SIM which carries mobile data now: its bearer is up, or else the
    /// data lane is on it. This is what the modem does, not the choice.
    pub fn carrier(&self) -> Option<Slot> {
        [Slot::One, Slot::Two]
            .into_iter()
            .find(|&s| self.bearer.connected(s))
            .or_else(|| self.current.as_ref()?.files.lane.map(|l| l.slot))
    }

    /// The SIM which mobile data is moving to right now: the user's new
    /// choice is being stored, or the switch of the lane to it is under way.
    /// A choice which the lane does not follow is no move: nothing would
    /// end the wait of a request for it.
    pub fn moving_to(&self) -> Option<Slot> {
        match self.flight {
            Some(Flight {
                stage: Stage::Store(slot),
                ..
            }) => Some(slot),
            Some(Flight {
                stage: Stage::Switch,
                op,
                ..
            }) => Some(op.binding.slot),
            _ => None,
        }
    }

    fn clock(&mut self, now: u64) -> Result<(), Error> {
        if now < self.now {
            return Err(Error::Stale);
        }
        self.now = now;
        self.monitor.expire(now);
        Ok(())
    }

    fn require(&self, b: Binding) -> Result<(), Error> {
        if self.cards[b.slot as usize] == Some(b) {
            Ok(())
        } else {
            Err(Error::Stale)
        }
    }

    fn serial(&mut self) -> Result<u64, Error> {
        self.internal = self
            .internal
            .checked_add(1)
            .filter(|n| *n < INTERNAL)
            .ok_or(Error::TooMany)?;
        Ok(self.internal | INTERNAL)
    }

    pub fn bind(&mut self, binding: Binding) -> Result<Update, Error> {
        let slot = binding.slot as usize;
        if binding.generation <= self.retired[slot] {
            return Err(Error::Stale);
        }
        let mut out = match self.cards[slot] {
            Some(b) if b == binding => return Ok(Update::default()),
            Some(b) if binding.generation < b.generation => return Err(Error::Stale),
            Some(b) => self.interrupt(b)?,
            None => Update::default(),
        };
        if self.current.is_some() {
            self.abort_flight(&mut out)?;
            self.cancel_call(&mut out)?;
        }
        self.cards[slot] = Some(binding);
        self.monitor.rebind();
        self.release = None;
        self.current = None;
        out.resample = true;
        Ok(out)
    }

    /// Legacy callers have only the last snapshot. Owners observing removal
    /// directly should use interrupt_at even if the peer has just unbound.
    pub fn interrupt(&mut self, binding: Binding) -> Result<Update, Error> {
        self.interrupt_inner(binding, self.current.as_ref().map(|s| s.files.monotonic_ms))
    }

    /// Record the event's CLOCK_MONOTONIC milliseconds, not a prior PDN
    /// sample's time. Only a primary interruption can establish a hold.
    pub fn interrupt_at(&mut self, binding: Binding, monotonic_ms: u64) -> Result<Update, Error> {
        self.interrupt_inner(binding, Some(monotonic_ms))
    }

    fn interrupt_inner(&mut self, binding: Binding, at: Option<u64>) -> Result<Update, Error> {
        self.require(binding)?;
        if at.is_some_and(|ms| ms < self.monotonic_ms) {
            return Err(Error::Stale);
        }
        let mut out = Update::default();
        self.abort_flight(&mut out)?;
        self.cancel_call(&mut out)?;
        let i = binding.slot as usize;
        if self.sampled[i] {
            let update = self.bearer.interrupt_at(binding, self.now)?;
            self.absorb(update, &mut out)?;
        }
        self.sampled[i] = false;
        self.release = None;
        self.cards[i] = None;
        self.monitor.rebind();
        self.retired[i] = binding.generation;
        self.preparation.interrupt(binding);
        self.network.interrupt(binding);
        self.dwell_broken = true;
        self.cancel_reconnect();
        self.old_peer = None;
        self.old_link = None;
        if let Some(settings) = &mut self.settings {
            settings.interrupt(binding);
            // Profile paths are meaningful only for the card generation
            // whose complete settings list supplied them.
            settings.owner_changed();
        }
        let _ = self.nm.interrupt(binding);
        if let Some(ms) = at {
            self.monotonic_ms = ms;
            if binding.slot == Slot::One {
                self.primary.removed(ms);
            }
        }
        if binding.slot == Slot::One {
            self.primary_session = false;
        }
        self.current = None;
        out.changed = true;
        out.resample = true;
        Ok(out)
    }

    /// The caller has independently reconciled the exact original operation.
    /// No client reply or automatic replay is generated.
    pub fn reconciled(
        &mut self,
        op: Operation,
        now_ns: u64,
        outcome: Outcome,
        snapshot: Snapshot,
    ) -> Result<Update, Error> {
        if self.uncertain() != Some(op) || outcome == Outcome::Unknown {
            return Err(Error::Stale);
        }
        snapshot.validate(self.cards, now_ns)?;
        self.clock(now_ns)?;
        if let Some(settings) = &mut self.settings {
            if settings.uncertain().is_some() {
                settings.reconciled(op, snapshot.files.setting())?;
            }
        }
        if let Some((_, serial)) = self.bearer.unresolved() {
            let _ = self.bearer.observe(
                op.binding,
                now_ns,
                bearer::Event::Reconciled { serial, outcome },
            )?;
            self.translated = None;
        }
        if self.network.uncertain().is_some() {
            self.network.reconciled(op, outcome)?;
        }
        if self.nm.uncertain().is_some() {
            self.nm.reconciled(op, outcome)?;
        }
        self.cancel_reconnect();
        self.release = None;
        self.current = None;
        Ok(Update {
            resample: true,
            ..Default::default()
        })
    }

    /// Scheduling only, immediately after dispatching a watched edit.
    /// A due pair still needs the entire fresh NM walk before any Store.
    pub fn paired_choice_deadline_ns(&self) -> Option<u64> {
        let at = self.settings.as_ref()?.paired_deadline_ns()?;
        let files = self.current.as_ref()?.files;
        (self.now == at
            && self.monitor.active
            && self.nm.owner().is_some()
            && self.cards.iter().all(Option::is_some)
            && self.wwan == Some(true)
            && files.mobile_enabled
            && files.radio_on
            && self.pending().is_none()
            && self.uncertain().is_none()
            && self.old_peer.is_none()
            && self.held == [false; 2]
            && !self.checking_wwan()
            && self.choice_deadline() == Some(at))
        .then_some(at)
    }

    fn choice_deadline(&self) -> Option<u64> {
        let due = self.settings.as_ref()?.deadline_ns()?;
        Some(
            self.choice_delay
                .as_ref()
                .map_or(due, |(_, until)| due.max(*until)),
        )
    }

    /// A dormant MM normally waits until the three-second reconnect.
    /// If the peer drain ends first, ask for a new local sample at that
    /// boundary. Expire this hint only on a fresh cut, not a clock tick.
    fn inspection_deadline(&self) -> Option<u64> {
        let binding = self.reconnect?;
        let fallback = self.network.deadline_ns()?;
        let at = self.bearer.inspection_at(binding)?;
        let f = self.current.as_ref()?.files;
        (self.flight.is_none()
            && self.uncertain().is_none()
            && !self.wwan_pending()
            && f.now_ns < at
            && at < fallback
            && self.cards[binding.slot as usize] == Some(binding)
            && self.held == [false; 2]
            && self.call.is_none()
            && self.wwan != Some(false)
            && f.mobile_enabled
            && f.radio_on
            && f.explicit == Some(binding.slot)
            && f.selected == f.explicit
            && self.settings.as_ref()?.derived() == f.selected)
            .then_some(at)
    }

    /// BOOTTIME scheduling hint only. The watched owner may align its next
    /// publication with this existing timer, never authorize a target from it.
    pub fn target_sample_deadline_ns(&self) -> Option<u64> {
        let at = self.inspection_deadline()?;
        (self.staged_links
            && self.monitor.active
            && self.nm.owner().is_some()
            && self.wwan == Some(true)
            && !self.choice_unsettled())
        .then_some(at)
    }

    /// The last resample came from one of these timers, not from an event.
    pub fn sample_due(&self) -> bool {
        [
            self.network.deadline_ns(),
            self.primary.deadline_ns(),
            self.inspection_deadline(),
        ]
        .into_iter()
        .flatten()
        .any(|d| d <= self.now)
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        let idle = self.flight.is_none()
            && self.uncertain().is_none()
            && self.current.is_some()
            && !self.wwan_pending();
        let queued = idle
            && (self.call.as_ref().is_some_and(|c| c.next.is_some())
                || self.old_peer.is_some()
                || self.monitor.requested() && self.call.is_none());
        [
            self.monitor.deadline(),
            self.nm.deadline_ns(),
            self.bearer.deadline_ns(),
            self.preparation.deadline_ns(),
            self.primary.deadline_ns(),
            self.call.as_ref().map(|c| c.deadline),
            self.flight.map(|f| {
                if matches!(f.stage, Stage::Queue(_)) {
                    self.now
                } else {
                    f.deadline
                }
            }),
            queued.then_some(self.now),
            self.inspection_deadline(),
            idle.then(|| self.network.deadline_ns()).flatten(),
            idle.then(|| self.choice_deadline()).flatten(),
        ]
        .into_iter()
        .flatten()
        .min()
    }
}

#[cfg(test)]
mod internet_tests;
#[cfg(test)]
mod recovery_tests;

/// Opaque position in a directed, read-only NM survey. No bus authority,
/// activation, permission or result is conveyed by a position.
#[derive(Clone, Copy)]
pub struct ReadPoint {
    task: Task,
    deadline: u64,
    serial: u32,
}

impl ReadPoint {
    /// Only nm-client can advance to a new serial on the same read. A
    /// rejected frame, completion, queued effect or replacement cannot.
    pub fn continued(self, reply: Option<u32>, next: Option<Self>) -> bool {
        reply == Some(self.serial)
            && next.is_some_and(|p| {
                self.task == p.task && self.deadline == p.deadline && self.serial != p.serial
            })
    }
}

impl Service {
    /// An interior NM reply on this exact service read. This cannot be
    /// used as a receipt or a reason to run a task. Always dispatch the
    /// message, then check continued() again before keeping the old turn.
    pub fn walk_reply(&self, conn: &Connection, now: u64, message: &Message) -> Option<ReadPoint> {
        let point = self.read_point()?;
        (self.now <= now
            && now < point.deadline
            && self.nm.walk_reply(conn, now, message) == Some(point.task.op))
        .then_some(point)
    }

    pub fn read_point(&self) -> Option<ReadPoint> {
        if self.uncertain().is_some() {
            return None;
        }
        self.flight?.read_point(self.now, self.nm.reply_serial()?)
    }
}

impl Flight {
    fn read_point(self, now: u64, serial: u32) -> Option<ReadPoint> {
        let Stage::Read(task) = self.stage else {
            return None;
        };
        (serial != 0
            && self.op == task.op
            && now < self.deadline
            && !matches!(task.work, Work::Wwan))
        .then_some(ReadPoint {
            task,
            deadline: self.deadline,
            serial,
        })
    }
}

#[test]
fn read_point_recognizes_only_the_next_reply_of_the_same_survey() {
    let point = ReadPoint {
        task: Task {
            op: Operation {
                binding: Binding {
                    slot: Slot::One,
                    generation: 1,
                },
                serial: 4,
            },
            work: Work::Choice,
        },
        deadline: 9 * SEC,
        serial: 7,
    };
    let next = ReadPoint {
        serial: 12,
        ..point
    };
    assert!(point.continued(Some(7), Some(next)));
    assert!(!point.continued(Some(7), None));
    assert!(!point.continued(Some(7), Some(point)));
    assert!(!point.continued(Some(8), Some(next)));
    assert!(!point.continued(None, Some(next)));
    for changed in 0..5 {
        let mut other = next;
        match changed {
            0 => other.task.op.binding.generation += 1,
            1 => other.task.op.binding.slot = Slot::Two,
            2 => other.task.op.serial += 1,
            3 => other.task.work = Work::Recheck,
            _ => other.deadline -= 1,
        }
        assert!(!point.continued(Some(7), Some(other)));
    }
}

#[test]
fn no_read_point_can_bridge_a_write_a_queue_or_a_deadline() {
    let op = Operation {
        binding: Binding {
            slot: Slot::Two,
            generation: 1,
        },
        serial: 3,
    };
    for work in [
        Work::Choice,
        Work::Start,
        Work::CheckPeer,
        Work::Recheck,
        Work::Reconnect,
        Work::Disconnect,
        Work::Prepare(bearer::Check::Initial),
        Work::OldPeer,
    ] {
        let task = Task { op, work };
        let f = Flight {
            op,
            stage: Stage::Read(task),
            deadline: SEC,
        };
        let cursor = f.read_point(1, 7).unwrap();
        assert!(cursor.continued(Some(7), f.read_point(SEC - 1, 8)));
        assert!(f.read_point(SEC, 8).is_none());
        assert!(f.read_point(1, 0).is_none());
        for stage in [
            Stage::Apply(task),
            Stage::Offer(task),
            Stage::Queue(task),
            Stage::Setup(None),
            Stage::Switch,
            Stage::Store(op.binding.slot),
            Stage::Read(Task {
                work: Work::Wwan,
                ..task
            }),
        ] {
            let other = Flight { stage, ..f };
            assert!(other.read_point(1, 8).is_none());
        }
    }
}
