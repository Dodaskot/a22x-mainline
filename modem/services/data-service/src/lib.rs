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
    Confirmed,
    // The final NM identity was confirmed, but the file read preceding
    // that confirmation is insufficient for publication.
    Rechecked(u64),
}

struct Call {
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
    secondary_since_ms: Option<(bool, u64)>,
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
    pub fn selected(&self) -> Option<Slot> {
        self.current.as_ref()?.files.selected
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
        let [Some(one), Some(two)] = &current.lines else {
            return false;
        };
        let files = current.files;
        owner.slot == Slot::One
            && owner.generation != 0
            && one.binding == owner
            && self.cards == [Some(owner), Some(two.binding)]
            && [one, two].into_iter().all(|l| {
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

    pub fn in_flight(&self) -> bool {
        self.flight.is_some()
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
        self.current = None;
        Ok(Update {
            resample: true,
            ..Default::default()
        })
    }

    fn choice_deadline(&self) -> Option<u64> {
        let due = self.settings.as_ref()?.deadline_ns()?;
        Some(
            self.choice_delay
                .as_ref()
                .map_or(due, |(_, until)| due.max(*until)),
        )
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
