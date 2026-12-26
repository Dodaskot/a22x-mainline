use crate::{
    bearer_config, data_grant, path, select_family, Binding, Config, Dns64, Error, Family, Options,
    Outcome, Registration, Roaming, Session, Slot, Target, MMS_BEARER,
};

const SECOND: u64 = 1_000_000_000;
pub const SETTLE_NS: u64 = 2 * SECOND;
pub const PEER_WAIT_NS: u64 = 8 * SECOND;
pub const PREPARE_NS: u64 = 100 * SECOND;
pub const SETUP_NS: u64 = 30 * SECOND;

/// A coherent observation for one binding, with a global lane decision.
/// Defaults deny publication. Supply a fresh observation before each Connect.
/// For single-SIM mode the selected slot is sufficient without a lane owner.
#[derive(Clone, Copy, Default)]
pub struct Snapshot {
    pub selected: Option<Slot>,
    pub owner: Option<Slot>,
    pub mobile_enabled: bool,
    pub radio_on: bool,
    pub visible: bool,
    pub present: bool,
    pub peer_idle: bool,
    pub held: bool,
    pub registration: Option<Registration>,
    /// None means no live PDN or netdev. Some(empty) lacks usable addresses.
    pub session: Option<Session>,
    pub dns64: Dns64,
    /// True only for a verified current NM caller with a live name watch.
    pub nm_caller: bool,
    pub mms_present: bool,
    pub reconnect_pending: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Request {
    SimpleConnect(Options),
    BearerConnect,
    SimpleDisconnect(Target),
    BearerDisconnect,
    CreateBearer,
    DeleteBearer(Target),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Check {
    Initial,
    Confirm,
}

#[derive(Clone, Copy)]
pub enum Event {
    Snapshot(Snapshot),
    /// A confirmed lane switch *from* this binding. No speculative switch.
    Switched,
    /// `activation` is a validated, nonzero, stable NM link identity.
    Prepared {
        serial: u64,
        check: Check,
        activation: Option<u64>,
    },
    /// A fresh observation after link setup is mandatory. A held activation
    /// must still have the same validated NM identity at this point.
    Completed {
        serial: u64,
        outcome: Outcome,
        activation: Option<u64>,
        snapshot: Snapshot,
    },
    /// NM vanished or the pending invocation was abandoned.
    Cancel {
        serial: u64,
    },
    /// Independent reconciliation clears an uncertain setup, never replays it.
    Reconciled {
        serial: u64,
        outcome: Outcome,
    },
    /// Advance deadlines only. Fresh evidence is required for new actions.
    Tick,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    Check {
        binding: Binding,
        serial: u64,
        check: Check,
        roaming: Roaming,
    },
    Setup {
        binding: Binding,
        serial: u64,
        activation: Option<u64>,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Success {
    Empty,
    Path(&'static str),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Reply {
    pub binding: Binding,
    pub serial: u64,
    pub result: Result<Success, Error>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reconnect {
    Cancel,
    Schedule { slot: Slot, delay_ns: u64 },
}

/// Consume each action once. An immediate Disconnect may additionally
/// terminate the held Connect with WrongState (`cancelled`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[must_use]
pub struct Update {
    pub action: Option<Action>,
    pub reply: Option<Reply>,
    pub cancelled: Option<Reply>,
    pub resample: Option<Slot>,
    pub published: Option<Slot>,
    pub withdrawn: Option<Slot>,
    pub peer_disconnect: Option<Slot>,
    pub reconnect: Option<Reconnect>,
    pub forget_primary: bool,
    pub reset_mms: bool,
    pub primary_down: bool,
}

pub type Intent = Update;

#[derive(Clone, Copy)]
struct Active {
    binding: Binding,
    original_registration: Option<Registration>,
    same_primary_ps: bool,
    grant: Roaming,
    session: Session,
    config: Config,
}

#[derive(Clone, Copy)]
enum Phase {
    Checking,
    Waiting(u64),
    Confirming(u64, Session),
    Setup {
        activation: Option<u64>,
        session: Session,
        family: Family,
        grant: Roaming,
    },
}

#[derive(Clone, Copy)]
struct Pending {
    binding: Binding,
    serial: u64,
    options: Options,
    simple: bool,
    deadline: u64,
    phase: Phase,
}

fn refused(_slot: Slot, _why: &str) {
    #[cfg(not(test))]
    eprintln!(
        "a22x-modemd: data connect SIM{} refused ({_why})",
        _slot.number()
    );
}

/// Why this registration opens no data for this request. On 25.12.2026 all of
/// it was called roaming, also at home without any packet registration.
fn not_admitted(binding: Binding, registration: Option<Registration>) -> &'static str {
    match registration.filter(|r| r.binding == binding) {
        None => "no packet registration",
        Some(r) if r.packet == 6 => "roaming is not allowed",
        Some(_) => "not at home, which is all this profile allows",
    }
}

impl Pending {
    fn check(&self, check: Check) -> Action {
        Action::Check {
            binding: self.binding,
            serial: self.serial,
            check,
            roaming: self.options.roaming,
        }
    }
}

// An address pair can survive a new establishment, or a switch away and
// back between two reads. Only compare counters from the same clock domain.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Context {
    stamps_ms: [Option<u64>; 5],
    switches: Option<u64>,
}

#[derive(Default)]
struct Line {
    generation: u64,
    live: bool,
    sample: Option<Snapshot>,
    context: Option<Context>,
    settled_at: u64,
    mms_present: bool,
}

/// A single owner for the shared physical session. The last observation is
/// scoped to its exact binding. A different line cannot reuse it to connect.
pub struct State {
    dual: bool,
    lines: [Line; 2],
    now: u64,
    serial: u64,
    active: Option<Active>,
    pending: Option<Pending>,
    uncertain: Option<(Binding, u64)>,
    peer_check: Option<(Binding, u64)>,
    first_activation: bool,
    rejoin: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            dual: true,
            lines: Default::default(),
            now: 0,
            serial: 0,
            active: None,
            pending: None,
            uncertain: None,
            peer_check: None,
            first_activation: true,
            rejoin: false,
        }
    }
}

fn other(slot: Slot) -> Slot {
    match slot {
        Slot::One => Slot::Two,
        Slot::Two => Slot::One,
    }
}

impl State {
    pub fn single() -> Self {
        Self {
            dual: false,
            ..Self::default()
        }
    }

    pub fn connected(&self, slot: Slot) -> bool {
        self.active.is_some_and(|p| p.binding.slot == slot)
    }

    pub fn config(&self, slot: Slot) -> Config {
        self.active
            .filter(|p| p.binding.slot == slot)
            .map(|p| p.config)
            .unwrap_or_default()
    }

    pub fn list_bearers(&self, slot: Slot) -> impl Iterator<Item = &'static str> {
        let up = self.connected(slot);
        let mms = up && slot == Slot::One && self.lines[slot as usize].mms_present;
        [up.then_some(path(slot)), mms.then_some(MMS_BEARER)]
            .into_iter()
            .flatten()
    }

    pub fn unresolved(&self) -> Option<(Binding, u64)> {
        self.uncertain
    }

    pub fn pending(&self) -> Option<(Binding, u64)> {
        self.pending.map(|p| (p.binding, p.serial))
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        let wait = self.pending.and_then(|p| {
            let at = self.lines[other(p.binding.slot) as usize].settled_at;
            (matches!(p.phase, Phase::Waiting(_)) && self.now < at).then_some(at)
        });
        [
            self.pending.map(|p| p.deadline),
            self.peer_check
                .map(|(_, at)| at)
                .filter(|at| *at > self.now),
            wait,
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn require(&self, binding: Binding, now_ns: u64) -> Result<(), Error> {
        let line = &self.lines[binding.slot as usize];
        if !line.live || line.generation != binding.generation || now_ns < self.now {
            return Err(Error::Stale);
        }
        Ok(())
    }

    fn sample(&self, binding: Binding) -> Result<Snapshot, Error> {
        self.require(binding, self.now)?;
        self.lines[binding.slot as usize]
            .sample
            .ok_or(Error::WrongState)
    }

    fn record(&mut self, slot: Slot, sample: Snapshot, context: Option<Context>) -> bool {
        let line = &mut self.lines[slot as usize];
        let changed = line.context != context;
        line.context = context;
        line.sample = Some(sample);
        line.mms_present = slot == Slot::One && sample.mms_present;
        // A peer observation can invalidate stale permission. It must never
        // supply the other line with a new permission, registration or PDN.
        let peer = &mut self.lines[other(slot) as usize];
        if let Some(previous) = &mut peer.sample {
            if previous.selected != sample.selected || !sample.mobile_enabled || !sample.radio_on {
                previous.owner = None;
                previous.selected = None;
                previous.nm_caller = false;
            } else if previous.owner != sample.owner {
                // Allow the original SIM2 PREPARE to survive a lane switch.
                // Publication still needs a fresh sample on the intended line.
                previous.owner = None;
            }
        }
        changed
    }

    pub fn visible(&self, slot: Slot) -> bool {
        self.lines[slot as usize].sample.is_some_and(|s| s.visible)
    }

    /// Whether a direct, unrestricted Connect can start on this observation.
    /// The special first SIM2 PREPARE can also be held while unavailable.
    pub fn available(&self, slot: Slot) -> bool {
        let line = &self.lines[slot as usize];
        let binding = Binding {
            slot,
            generation: line.generation,
        };
        self.pending.is_none()
            && self.uncertain.is_none()
            && line
                .sample
                .is_some_and(|s| self.validate(binding, Options::default(), s).is_ok())
    }

    fn selected(&self, slot: Slot, s: Snapshot) -> bool {
        s.mobile_enabled
            && s.radio_on
            && s.selected == Some(slot)
            && (!self.dual || s.owner == Some(slot))
    }

    /// Earliest time to sample a latched NM target. A later Connect
    /// still needs its own fresh, directed proof of peer idleness.
    pub fn inspection_at(&self, binding: Binding) -> Option<u64> {
        (self.dual
            && self.require(binding, self.now).is_ok()
            && self.active.is_none()
            && self.pending.is_none()
            && self.uncertain.is_none())
        .then_some(self.lines[other(binding.slot) as usize].settled_at)
    }

    pub fn can_inspect_target(&self, binding: Binding) -> bool {
        self.inspection_at(binding).is_some_and(|at| self.now >= at)
    }

    fn settled(&self, slot: Slot) -> bool {
        self.now >= self.lines[other(slot) as usize].settled_at
    }

    fn live_prepare(&self, s: Snapshot) -> bool {
        self.dual
            && s.visible
            && s.mobile_enabled
            && s.radio_on
            && s.selected == Some(Slot::Two)
            && self.active.is_none()
    }

    fn ready(&self, s: Snapshot) -> bool {
        self.selected(Slot::Two, s) && s.session.is_some() && self.settled(Slot::Two)
    }

    fn validate(
        &self,
        binding: Binding,
        opts: Options,
        s: Snapshot,
    ) -> Result<(Session, Family, Roaming), Error> {
        let slot = binding.slot;
        if !s.visible
            || !s.present
            || !self.selected(slot, s)
            || (slot == Slot::One && s.held)
            || (self.dual && (!s.peer_idle || !self.settled(slot)))
            || self.active.is_some_and(|a| a.binding != binding)
        {
            #[cfg(not(test))]
            eprintln!(
                "a22x-modemd: data connect SIM{} refused (visible={} present={} selected={} held={} peer_idle={} settled={} session={})",
                slot.number(),
                s.visible,
                s.present,
                self.selected(slot, s),
                s.held,
                s.peer_idle,
                self.settled(slot),
                s.session.is_some()
            );
            return Err(Error::WrongState);
        }
        let previous = self.active.map(|a| a.grant).unwrap_or_default();
        let grant = data_grant(binding, opts.roaming, previous, s.registration)
            .inspect_err(|_| refused(slot, not_admitted(binding, s.registration)))?;
        let session = s.session.ok_or(Error::WrongState).inspect_err(|_| {
            refused(slot, "no address yet");
        })?;
        let family = select_family(session, opts.family, self.config(slot).family)?;
        Ok((session, family, grant))
    }

    fn setup(
        &mut self,
        mut p: Pending,
        activation: Option<u64>,
        s: Snapshot,
        out: &mut Update,
    ) -> Result<(), Error> {
        let (session, family, grant) = self.validate(p.binding, p.options, s)?;
        p.phase = Phase::Setup {
            activation,
            session,
            family,
            grant,
        };
        p.deadline = p.deadline.min(self.now.saturating_add(SETUP_NS));
        out.action = Some(Action::Setup {
            binding: p.binding,
            serial: p.serial,
            activation,
        });
        out.forget_primary = p.binding.slot == Slot::One;
        self.pending = Some(p);
        Ok(())
    }

    pub fn prepare(
        &mut self,
        binding: Binding,
        serial: u64,
        now_ns: u64,
        request: Request,
    ) -> Result<Intent, Error> {
        self.require(binding, now_ns)?;
        let slot = binding.slot;
        let line = &mut self.lines[slot as usize];
        if serial <= self.serial {
            return Err(Error::Stale);
        }
        self.serial = serial;
        self.now = now_ns;
        let mut out = Update::default();
        let options = match request {
            Request::CreateBearer => return Err(Error::Unsupported),
            Request::DeleteBearer(target) => {
                target.check(slot, false, line.mms_present)?;
                return Err(Error::Unsupported);
            }
            Request::SimpleDisconnect(_) | Request::BearerDisconnect => {
                if let Request::SimpleDisconnect(target) = request {
                    target.check(slot, true, line.mms_present)?;
                }
                if self.connected(slot) || self.pending.is_some_and(|p| p.binding == binding) {
                    out.reconnect = Some(Reconnect::Cancel);
                }
                if slot == Slot::Two {
                    self.rejoin = false;
                }
                if self.pending.is_some_and(|p| p.binding == binding) {
                    self.cancel(&mut out, Error::WrongState);
                    out.cancelled = out.reply.take();
                }
                self.withdraw(slot, &mut out, "disconnect");
                if slot == Slot::One && self.sample(binding).is_ok_and(|s| !s.held) {
                    out.reset_mms = true;
                    self.lines[0].mms_present = false;
                }
                out.reply = Some(Reply {
                    binding,
                    serial,
                    result: Ok(Success::Empty),
                });
                return Ok(out);
            }
            Request::SimpleConnect(opts) => opts,
            Request::BearerConnect => Options::default(),
        };
        if self.pending.is_some() || self.uncertain.is_some() {
            return Err(Error::WrongState);
        }
        let s = self.sample(binding)?;
        if let Some(current) = &mut self.lines[slot as usize].sample {
            current.nm_caller = false;
        }
        let simple = matches!(request, Request::SimpleConnect(_));
        let p = Pending {
            binding,
            serial,
            options,
            simple,
            deadline: now_ns.saturating_add(PREPARE_NS),
            phase: Phase::Checking,
        };
        if simple
            && slot == Slot::Two
            && self.first_activation
            && s.nm_caller
            && self.live_prepare(s)
            && !self.ready(s)
        {
            self.pending = Some(p);
            out.action = Some(p.check(Check::Initial));
        } else {
            self.setup(p, None, s, &mut out)?;
        }
        Ok(out)
    }

    fn withdraw(&mut self, slot: Slot, out: &mut Update, _reason: &'static str) {
        if self.connected(slot) {
            // Fixed labels only. No addresses, settings or card data.
            #[cfg(not(test))]
            eprintln!(
                "a22x-modemd: data SIM{} withdrawn ({_reason})",
                slot.number()
            );
            self.active = None;
            self.lines[slot as usize].settled_at = self.now.saturating_add(SETTLE_NS);
            out.withdrawn = Some(slot);
        }
    }

    fn cancel(&mut self, out: &mut Update, error: Error) {
        if let Some(p) = self.pending.take() {
            if matches!(p.phase, Phase::Setup { .. }) {
                // An in-flight setup has no result. Never infer that it failed.
                self.uncertain = Some((p.binding, p.serial));
            }
            if !matches!(p.phase, Phase::Checking) {
                out.reconnect = Some(Reconnect::Cancel);
            }
            out.reply = Some(Reply {
                binding: p.binding,
                serial: p.serial,
                result: Err(error),
            });
        }
    }

    fn retire(&mut self, binding: Binding, out: &mut Update) {
        // The switch belongs to the original pair. Replacing either end
        // must not disconnect a device for a newly bound subscription.
        self.peer_check = None;
        if self.pending.is_some_and(|p| p.binding == binding) {
            self.cancel(out, Error::WrongState);
        }
        let slot = binding.slot;
        if self.connected(slot) {
            self.withdraw(slot, out, "retired");
            out.reconnect = Some(Reconnect::Cancel);
            out.forget_primary = slot == Slot::One;
        }
        if slot == Slot::Two {
            self.rejoin = false;
        }
        let line = &mut self.lines[slot as usize];
        line.sample = None;
        line.context = None;
        line.live = false;
        line.mms_present = false;
    }

    /// Retire a generation. Reopening it later is forbidden.
    pub fn interrupt(&mut self, binding: Binding) -> Result<Update, Error> {
        self.interrupt_at(binding, self.now)
    }

    pub fn interrupt_at(&mut self, binding: Binding, now_ns: u64) -> Result<Update, Error> {
        self.require(binding, now_ns)?;
        self.now = now_ns;
        let mut out = Update::default();
        self.retire(binding, &mut out);
        Ok(out)
    }

    /// The MM owner replaces this on *every* radio publication, including
    /// absent evidence. It belongs to this active session only. It never
    /// enters the samples used by validate(), setup() or a later activation.
    pub fn set_primary_watch(&mut self, proof: Option<(Binding, u8)>) -> bool {
        let Some(active) = self.active.as_mut().filter(|a| a.binding.slot == Slot::One) else {
            return false;
        };
        let same = active.grant != Roaming::Any
            && proof.is_some_and(|(binding, code)| {
                binding == active.binding
                    && active
                        .original_registration
                        .is_some_and(|r| r.packet == i32::from(code))
            });
        let changed = same != active.same_primary_ps;
        active.same_primary_ps = same;
        changed
    }

    fn watch_active(&mut self, binding: Binding, s: Snapshot, changed: bool, out: &mut Update) {
        let Some(active) = self.active else { return };
        let slot = active.binding.slot;
        if !self.selected(slot, s) {
            self.withdraw(
                slot,
                out,
                match () {
                    _ if !s.mobile_enabled => "data-disabled",
                    _ if !s.radio_on => "radio-off",
                    _ if s.selected != Some(slot) => "selection",
                    _ => "owner",
                },
            );
            out.forget_primary = slot == Slot::One;
            return;
        }
        if active.binding != binding {
            return;
        }
        // A live report always wins. Only keep the grant that was actually
        // checked at establishment. Never derive a public roaming status.
        let registration = s.registration.or(active
            .original_registration
            .filter(|_| active.same_primary_ps));
        if data_grant(binding, active.grant, active.grant, registration).is_err() {
            self.withdraw(
                slot,
                out,
                if registration.is_some() {
                    "registration-mismatch"
                } else {
                    "registration-missing"
                },
            );
            out.forget_primary = slot == Slot::One;
            out.reconnect = Some(Reconnect::Cancel);
        } else if !s.visible || !s.present || s.session.is_none() || (slot == Slot::One && s.held) {
            self.withdraw(
                slot,
                out,
                match () {
                    _ if !s.visible => "hidden",
                    _ if !s.present => "absent",
                    _ if s.session.is_none() => "session-missing",
                    _ => "held",
                },
            );
            self.rejoin = slot == Slot::Two && !s.visible;
            out.primary_down = slot == Slot::One && s.session.is_none();
        } else if changed && s.session == Some(active.session) {
            // Same addresses, different establishment. An old handoff
            // cannot authorize publication or recovery on this context.
            self.withdraw(slot, out, "establishment-changed");
            self.rejoin = false;
            out.forget_primary = slot == Slot::One;
            out.reconnect = Some(Reconnect::Cancel);
        } else if s.session != Some(active.session) {
            self.withdraw(slot, out, "addresses-changed");
            if slot == Slot::Two {
                self.rejoin = true;
            } else {
                out.reconnect = Some(Reconnect::Schedule {
                    slot,
                    delay_ns: 4 * SECOND,
                });
            }
        }
    }

    fn watch_pending(&mut self, binding: Binding, s: Snapshot, changed: bool, out: &mut Update) {
        let Some(mut pending) = self.pending else {
            return;
        };
        if !s.mobile_enabled
            || !s.radio_on
            || s.selected != Some(pending.binding.slot)
            || (matches!(pending.phase, Phase::Confirming(..) | Phase::Setup { .. })
                && !self.selected(pending.binding.slot, s))
        {
            self.cancel(out, Error::WrongState);
            return;
        }
        if binding != pending.binding {
            return;
        }
        match pending.phase {
            Phase::Setup { session, grant, .. } => {
                let opts = Options {
                    roaming: grant,
                    ..pending.options
                };
                if changed || s.session != Some(session) || self.validate(binding, opts, s).is_err()
                {
                    self.cancel(out, Error::WrongState);
                }
            }
            _ if !self.live_prepare(s) => self.cancel(out, Error::WrongState),
            // Waiting can span a lane switch. Once we ask for the second
            // proof, the address pair and establishment must stay fixed.
            Phase::Confirming(_, session)
                if changed || !s.present || !self.ready(s) || s.session != Some(session) =>
            {
                self.cancel(out, Error::WrongState);
            }
            Phase::Waiting(link) if self.ready(s) && s.present => {
                let Some(session) = s.session else { return };
                pending.phase = Phase::Confirming(link, session);
                self.pending = Some(pending);
                out.action = Some(pending.check(Check::Confirm));
            }
            _ => {}
        }
    }

    fn watch_switch(&mut self, slot: Slot, s: Snapshot, out: &mut Update) {
        if self.rejoin && !self.selected(Slot::Two, s) {
            self.rejoin = false;
        }
        if let Some((old, due)) = self.peer_check {
            if self.now >= due && slot == other(old.slot) {
                self.peer_check = None;
                if self.uncertain.is_none()
                    && self.active.is_none()
                    && self.selected(slot, s)
                    && !s.peer_idle
                {
                    out.peer_disconnect = Some(old.slot);
                    out.reconnect = Some(Reconnect::Schedule {
                        slot,
                        delay_ns: 3 * SECOND,
                    });
                }
            }
        }
        if slot == Slot::Two
            && self.rejoin
            && self.selected(slot, s)
            && s.visible
            && s.present
            && s.session.is_some()
            && self.active.is_none()
            && self.pending.is_none()
            && self.uncertain.is_none()
            && !s.reconnect_pending
        {
            self.rejoin = false;
            out.reconnect = Some(Reconnect::Schedule {
                slot,
                delay_ns: 3 * SECOND,
            });
        }
    }

    fn prepared(
        &mut self,
        p: Pending,
        check: Check,
        activation: Option<u64>,
        out: &mut Update,
    ) -> Result<(), Error> {
        if !matches!(
            (p.phase, check),
            (Phase::Checking, Check::Initial) | (Phase::Confirming(..), Check::Confirm)
        ) {
            return Err(Error::Stale);
        }
        let Some(link) = activation.filter(|id| *id != 0) else {
            self.cancel(out, Error::WrongState);
            return Ok(());
        };
        let s = self.sample(p.binding)?;
        if !self.live_prepare(s) {
            self.cancel(out, Error::WrongState);
        } else if check == Check::Initial {
            self.pending = Some(Pending {
                phase: Phase::Waiting(link),
                ..p
            });
            out.reconnect = Some(Reconnect::Cancel);
            self.watch_pending(p.binding, s, false, out);
        } else if !matches!(p.phase, Phase::Confirming(id, _) if link == id)
            || self.setup(p, Some(link), s, out).is_err()
        {
            self.cancel(out, Error::WrongState);
        }
        Ok(())
    }

    fn complete(
        &mut self,
        p: Pending,
        outcome: Outcome,
        link: Option<u64>,
        s: Snapshot,
        context: Option<Context>,
        out: &mut Update,
    ) -> Result<(), Error> {
        let Phase::Setup {
            activation,
            session,
            family,
            grant,
        } = p.phase
        else {
            return Err(Error::Stale);
        };
        let binding = p.binding;
        let slot = binding.slot;
        self.pending = None;
        let changed = self.record(
            slot,
            Snapshot {
                nm_caller: false,
                ..s
            },
            context,
        );
        self.watch_active(binding, s, changed, out);
        let result = if outcome == Outcome::Unknown {
            self.uncertain = Some((binding, p.serial));
            self.rejoin = false;
            out.reconnect = Some(Reconnect::Cancel);
            Err(Error::Aborted)
        } else if outcome == Outcome::Rejected {
            Err(Error::Rejected)
        } else if changed
            || self.now >= p.deadline
            || link != activation
            || s.session != Some(session)
        {
            Err(Error::WrongState)
        } else {
            let options = Options {
                family: Some(family),
                roaming: grant,
            };
            self.validate(binding, options, s).and_then(|_| {
                let config = bearer_config(session, s.dns64, family)?;
                if self.config(slot) != config {
                    out.published = Some(slot);
                }
                self.active = Some(Active {
                    binding,
                    original_registration: s.registration,
                    same_primary_ps: false,
                    grant,
                    session,
                    config,
                });
                if slot == Slot::Two {
                    self.first_activation = false;
                    self.rejoin = false;
                }
                if activation.is_some() {
                    out.reconnect = Some(Reconnect::Cancel);
                }
                Ok(if p.simple {
                    Success::Path(path(slot))
                } else {
                    Success::Empty
                })
            })
        };
        out.reply = Some(Reply {
            binding: p.binding,
            serial: p.serial,
            result,
        });
        Ok(())
    }

    /// The selection change already detached the live peer. If the owner
    /// witnessed that exact withdrawal, count its elapsed time once. A
    /// separate switch or a missing peer still starts the entire interval.
    /// This does not satisfy the NM peer check or grant a bearer.
    pub fn switched_after_withdrawal(
        &mut self,
        from: Binding,
        to: Binding,
        withdrawn_ns: u64,
        now_ns: u64,
    ) -> Result<Update, Error> {
        let end = self.lines[from.slot as usize].settled_at;
        let same = self.dual
            && self.active.is_none()
            && self.pending.is_none()
            && self.uncertain.is_none()
            && from.slot != to.slot
            && self.peer_check.is_none_or(|(old, _)| old != from)
            && self.require(to, now_ns).is_ok()
            && withdrawn_ns < now_ns
            && now_ns < end
            && withdrawn_ns.checked_add(SETTLE_NS) == Some(end)
            && [from, to].iter().all(|&b| {
                self.sample(b).is_ok_and(|s| {
                    s.mobile_enabled
                        && s.radio_on
                        && s.selected == Some(to.slot)
                        && s.owner.is_none()
                        && s.present
                        && s.visible
                        && !s.held
                })
            });
        let update = self.observe(from, now_ns, Event::Switched)?;
        if same {
            self.lines[from.slot as usize].settled_at = end;
            #[cfg(not(test))]
            eprintln!(
                "a22x-modemd: data SIM{} prior withdrawal elapsed_ms={}",
                from.slot.number(),
                (now_ns - withdrawn_ns) / 1_000_000
            );
        }
        Ok(update)
    }

    pub fn observe(
        &mut self,
        binding: Binding,
        now_ns: u64,
        event: Event,
    ) -> Result<Update, Error> {
        self.observe_inner(binding, now_ns, event, None)
    }

    /// Supply the establishment stamps and lane switch count from the
    /// same observation as the alias. Use for both Snapshot and Completed.
    /// A missing counter differs from zero. Never compare BOOTTIME with
    /// the MONOTONIC stamps, or registration counters with session identity.
    pub fn observe_pdn(
        &mut self,
        binding: Binding,
        now_ns: u64,
        event: Event,
        stamps_ms: [Option<u64>; 5],
        switches: Option<u64>,
    ) -> Result<Update, Error> {
        if !matches!(event, Event::Snapshot(_) | Event::Completed { .. }) {
            return Err(Error::InvalidArgs);
        }
        self.observe_inner(
            binding,
            now_ns,
            event,
            Some(Context {
                stamps_ms,
                switches,
            }),
        )
    }

    fn observe_inner(
        &mut self,
        binding: Binding,
        now_ns: u64,
        event: Event,
        context: Option<Context>,
    ) -> Result<Update, Error> {
        let slot = binding.slot;
        if now_ns < self.now || binding.generation == 0 || (!self.dual && slot == Slot::Two) {
            return Err(Error::Stale);
        }
        let mut out = Update::default();
        if let Event::Reconciled { serial, outcome } = event {
            if self.uncertain != Some((binding, serial)) || outcome == Outcome::Unknown {
                return Err(Error::Stale);
            }
            self.now = now_ns;
            self.uncertain = None;
            return Ok(out);
        }
        let line = &self.lines[slot as usize];
        if matches!(event, Event::Snapshot(_)) && binding.generation > line.generation {
            self.now = now_ns;
            if line.live {
                self.retire(
                    Binding {
                        slot,
                        generation: line.generation,
                    },
                    &mut out,
                );
            }
            let line = &mut self.lines[slot as usize];
            line.generation = binding.generation;
            line.live = true;
        } else {
            self.require(binding, now_ns)?;
            self.now = now_ns;
        }
        if let Event::Completed {
            serial,
            outcome,
            activation,
            snapshot,
        } = event
        {
            let p = self
                .pending
                .filter(|p| p.binding == binding && p.serial == serial)
                .ok_or(Error::Stale)?;
            self.complete(p, outcome, activation, snapshot, context, &mut out)?;
            return Ok(out);
        }
        if self.pending.is_some_and(|p| {
            now_ns >= p.deadline
                && (p.binding == binding || matches!(event, Event::Snapshot(_) | Event::Tick))
        }) {
            self.cancel(&mut out, Error::WrongState);
            if matches!(event, Event::Prepared { .. } | Event::Cancel { .. }) {
                return Ok(out);
            }
        }
        match event {
            Event::Snapshot(s) => {
                let changed = self.record(slot, s, context);
                self.watch_active(binding, s, changed, &mut out);
                self.watch_pending(binding, s, changed, &mut out);
                self.watch_switch(slot, s, &mut out);
            }
            Event::Switched => {
                if !self.dual {
                    return Err(Error::Unsupported);
                }
                self.withdraw(slot, &mut out, "switched");
                if self.pending.is_some_and(|p| p.binding == binding) {
                    self.cancel(&mut out, Error::WrongState);
                }
                out.forget_primary = slot == Slot::One;
                self.lines[slot as usize].settled_at = now_ns.saturating_add(SETTLE_NS);
                self.peer_check = Some((binding, now_ns.saturating_add(PEER_WAIT_NS)));
                for line in &mut self.lines {
                    if let Some(s) = &mut line.sample {
                        s.owner = None;
                        s.nm_caller = false;
                    }
                }
            }
            Event::Prepared {
                serial,
                check,
                activation,
            } => {
                let p = self
                    .pending
                    .filter(|p| p.binding == binding && p.serial == serial)
                    .ok_or(Error::Stale)?;
                self.prepared(p, check, activation, &mut out)?;
            }
            Event::Cancel { serial } => {
                if self.pending() != Some((binding, serial)) {
                    return Err(Error::Stale);
                }
                self.cancel(&mut out, Error::WrongState);
            }
            Event::Tick => {
                if let Some((old, due)) = self.peer_check {
                    if now_ns >= due {
                        out.resample = Some(other(old.slot));
                    }
                }
                if let Some(p) = self.pending {
                    if matches!(p.phase, Phase::Waiting(_)) && self.settled(p.binding.slot) {
                        out.resample = Some(p.binding.slot);
                    }
                }
            }
            Event::Completed { .. } | Event::Reconciled { .. } => unreachable!(),
        }
        if self.uncertain.is_some() {
            self.rejoin = false;
            if matches!(out.reconnect, Some(Reconnect::Schedule { .. })) {
                out.reconnect = Some(Reconnect::Cancel);
            }
        }
        Ok(out)
    }
}
