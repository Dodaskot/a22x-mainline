//! SIM1 recovery is subordinate to data::Controller. Install nm::MATCH_RULES
//! on the existing MM connection. Bind and interrupt both slots. Only call
//! observe/step while the main service and profile client are idle. Stop
//! advancing those clients during pending(), or call foreground() first.
//! Forward all signals, including between polls and during a saved watch.
//!
//! ready() requires another sample for confirm(). For Some(intent), verify,
//! reserve the shared journal entry, verify both bindings again, resample
//! and call apply(). Call foreground() on any refusal or lost evidence.
//! Settle only a matching take_update() with a known outcome. On uncertain()
//! leave the marker and stop the transport. No callback starts another poll.
use super::{bearer, files, service::nm, Binding, Error, Lines, Operation, Outcome, Slot, View};
use crate::{bus, source::Witness};
use a22x_network_core::{self as net, Mode};
use a22x_telephony::{backend::Backend, subscription::LineState};
use dbus::{blocking::Connection, Message};

type Result<T> = std::result::Result<T, Error>;

// The private WATCH fixture is a separate adapter and cannot instantiate
// the service path. Guests have neither authority nor recovery transport.
#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "recovery_r1.rs"]
mod r1;

/// The first, complete SIM1 row including LF comes from the same successful
/// source sample as Lines. It must not be reconstructed from the event count.
pub(crate) struct Gates<'a> {
    pub revision: u64,
    pub run_ns: u64,
    pub cards: &'a str,
    pub owns_name: bool,
    /// Explicit MM admission and current service-confirmed primary session.
    pub allowed: bool,
    pub session: bool,
    pub internet_held: bool,
    pub mms_busy: bool,
    /// The main data service, profile client and effect journal are free.
    pub idle: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Scope {
    run_ns: u64,
    bindings: [Option<Binding>; 2],
    cards: [Option<Witness>; 2],
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Cut {
    scope: Scope,
    revision: u64,
    files: files::Snapshot,
    primary: View,
    peer: Option<View>,
}

pub(crate) struct Evidence<'a> {
    cut: Cut,
    gates: Gates<'a>,
    lines: Lines,
}

/// Only the daemon's per-SIM plane is supported. A missing lane cannot
/// implicitly select the legacy single-device path. Use committed MM views.
pub(crate) fn evidence<'a>(
    files: files::Snapshot,
    lines: Lines,
    backend: &Backend,
    views: [Option<View>; 2],
    gates: Gates<'a>,
) -> Result<Evidence<'a>> {
    let stale = Error::Stale;
    let radio = lines[0].ok_or(stale)?;
    let Witness::Primary(event) = radio.owner else {
        return Err(stale);
    };
    let primary = views[0].ok_or(stale)?;
    let lane = files.lane.ok_or(stale)?;
    if !gates.idle
        || !gates.allowed
        || gates.session != (files.session.is_some() && files.status.pdn == Some(5))
        || !gates.owns_name
        || gates.internet_held
        || gates.mms_busy
        || !files.mobile_enabled
        || !files.radio_on
        || !radio.status.unlocked()
        || radio.unlock != 1
        || event == 0
        || gates.run_ns == 0
        || gates.revision == 0
        || files.status.stamps_ms[0] != Some(u64::from((gates.run_ns / 1_000_000) as u32))
        || files.selected != Some(Slot::One)
        || !files.stand_in && net::data_choice(files.setting()) != files.selected
        || files.owner != net::data_owner(files.lane, files.selected)
        || lane.slot != Slot::One
        || lane.want != 0
        || lane.step != 0
        || lane.fail != 0
        || gates
            .cards
            .split_once('\n')
            .is_none_or(|(_, rest)| !rest.is_empty())
        || gates
            .cards
            .split(' ')
            .nth(2)
            .and_then(|v| v.strip_prefix("events="))
            .and_then(|s| s.parse::<u32>().ok())
            != Some(event)
    {
        return Err(stale);
    }
    for slot in Slot::ALL {
        let i = slot as usize;
        let line = backend.line(slot);
        if line.state != lines[i].map_or(LineState::Absent, |r| r.status)
            || views[i].map(|v| v.owner) != line.state.unlocked().then_some(line.owner)
        {
            return Err(stale);
        }
    }
    if let Some(other) = lines[1] {
        let Witness::Secondary(g) = other.owner else {
            return Err(stale);
        };
        if g.card.run_ns != gates.run_ns
            || g.card.epoch == 0
            || g.card.card_event == 0
            || g.serial == 0
            || views[1].is_some_and(|v| v.config.connected())
        {
            return Err(stale);
        }
    }
    if let Some(family) = primary.config.family {
        let session = files.session.ok_or(stale)?;
        if primary.config != bearer::bearer_config(session, files.dns64, family)?
            || primary.state != 11
        {
            return Err(stale);
        }
    } else if primary.config != bearer::Config::default() || primary.state == 11 {
        return Err(stale);
    }
    let scope = Scope {
        run_ns: gates.run_ns,
        bindings: views.map(|v| v.map(|v| v.owner)),
        cards: lines.map(|r| r.map(|r| r.owner)),
    };
    Ok(Evidence {
        cut: Cut {
            scope,
            revision: gates.revision,
            files,
            primary,
            peer: views[1],
        },
        gates,
        lines,
    })
}

fn field<'a, T: 'static>(props: &'a bus::Props, key: &str) -> Result<&'a T> {
    dbus::arg::prop_cast(props, key).ok_or(Error::Stale)
}

fn paths<'a>(props: &'a bus::Props, key: &str) -> Result<Vec<&'a str>> {
    Ok(field::<Vec<bus::ObjectPath>>(props, key)?
        .iter()
        .map(|p| &**p)
        .collect())
}

impl Evidence<'_> {
    fn project<T>(&self, f: impl FnOnce(net::Evidence<'_>) -> Result<T>) -> Result<T> {
        let Cut {
            files,
            primary,
            peer,
            revision,
            ..
        } = self.cut;
        let slot = Slot::One;
        // Use the same typed MM projection the daemon publishes. In
        // particular, never infer an empty identifier from a missing field.
        let radio = self.lines[0].ok_or(Error::Stale)?;
        let mut device = bus::device(slot, radio);
        primary.modem(&mut device);
        let card = bus::card(slot);
        let sim = card.get(bus::SIM).ok_or(Error::Stale)?;
        let modem = device.get(bus::MODEM).ok_or(Error::Stale)?;
        let reg = device.get(bus::REG).ok_or(Error::Stale)?;
        // An absent address is distinct from a present address. Session
        // rejects unspecified addresses. Preserve order and every DNS slot.
        let mut token = [0u8; 32];
        let mut addresses = &[][..];
        if let Some(s) = files.session.filter(|s| s.family().is_some()) {
            bearer::select_family(s, None, None)?;
            if let Some(v6) = s.ipv6 {
                token[..16].copy_from_slice(&v6.octets());
            }
            for (dst, v4) in token[16..]
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip([s.ipv4].into_iter().chain(s.dns4))
            {
                if let Some(ip) = v4 {
                    dst.copy_from_slice(&ip.octets());
                }
            }
            addresses = &token;
        }
        let peer_device = peer.zip(self.lines[1]).map(|(v, r)| {
            let mut device = bus::device(Slot::Two, r);
            v.modem(&mut device);
            device
        });
        let other = if let Some(device) = &peer_device {
            let modem = device.get(bus::MODEM).ok_or(Error::Stale)?;
            Some(net::OtherModem {
                port: field::<String>(modem, "PrimaryPort")?,
                has_bearers: !paths(modem, "Bearers")?.is_empty(),
                simple: device.contains_key(bus::SIMPLE),
            })
        } else {
            None
        };
        let lane = files.lane.ok_or(Error::Stale)?;
        f(net::Evidence {
            revision,
            owns_name: self.gates.owns_name,
            present: radio.status.visible(),
            internet_held: self.gates.internet_held,
            ready: radio.status.unlocked(),
            data_off: !files.mobile_enabled,
            radio_off: !files.radio_on,
            session: self.gates.session,
            connected: primary.config.connected(),
            other,
            plane: Some(net::Plane {
                lane,
                selected: files.selected,
                connected: peer.is_some_and(|v| v.config.connected()),
            }),
            modem: net::nm::Modem {
                device_id: field::<String>(modem, "DeviceIdentifier")?,
                sim_id: field::<String>(sim, "SimIdentifier")?,
                sim_operator: field::<String>(sim, "OperatorIdentifier")?,
                network: field::<String>(reg, "OperatorCode")?,
            },
            sim: field::<bus::ObjectPath>(modem, "Sim")?,
            sim_slots: &paths(modem, "SimSlots")?,
            primary_slot: *field(modem, "PrimarySimSlot")?,
            primary_port: field::<String>(modem, "PrimaryPort")?,
            unlocked: *field::<u32>(modem, "UnlockRequired")? == 1,
            active_sim: *field(sim, "Active")?,
            bearer_interface: primary.config.interface,
            bearers: &paths(modem, "Bearers")?,
            mms_busy: self.gates.mms_busy,
            cards: self.gates.cards,
            status: files.status,
            alias_exists: files.session.is_some(),
            addresses,
        })
    }

    fn current(&self, bindings: [Option<Binding>; 2], now: u64) -> bool {
        self.cut.scope.bindings == bindings
            && now
                .checked_sub(self.cut.files.now_ns)
                .is_some_and(|age| age <= super::SAMPLE)
    }
}

/// Evidence for one owner and one pinned profile. Retain the path and
/// public version only. APN fields are borrowed during local checks.
#[derive(PartialEq, Eq)]
struct ProfileProof {
    owner: Box<str>,
    path: Box<str>,
    version: u64,
}

impl ProfileProof {
    fn choice(snapshot: &nm::Snapshot) -> Result<Self> {
        snapshot.with_choice(|choice| {
            let (path, version) = choice.unique_high().ok_or(Error::WrongState)?;
            if choice.selected() != Some(Slot::One) || choice.enabled()[0] != Some(true) {
                return Err(Error::WrongState);
            }
            Ok(Self {
                owner: snapshot.owner().into(),
                path: path.into(),
                version,
            })
        })
    }

    fn matches(&self, snapshot: &nm::Snapshot, active: bool) -> bool {
        snapshot.owner() == self.owner.as_ref()
            && snapshot.single_recovery_profile() == Some((&self.path, self.version, active))
    }
}

/// A successful watch only qualifies a subsequent *involuntary* withdrawal.
/// The data service must independently report primary_down. User requests,
/// changes of owner or card, and policy changes invalidate the grant.
struct Grant {
    proof: ProfileProof,
    revision: u64,
    cards: Box<str>,
    expires: u64,
    lost: bool,
}

enum Stage {
    Inspect,
    Choosing,
    Queue,
    Reading,
    Ready(nm::Snapshot),
    Offered,
    Applying,
}

struct Flight {
    op: Operation,
    mode: Mode,
    cut: Cut,
    cards: Box<str>,
    proof: Option<ProfileProof>,
    stage: Stage,
}

impl Flight {
    fn recheck_files(&mut self, files: files::Snapshot, since: u64) -> Result<()> {
        let mut previous = self.cut.files;
        if files.now_ns <= previous.now_ns
            || files.now_ns < since
            || files.monotonic_ms < previous.monotonic_ms
        {
            return Err(Error::Stale);
        }
        previous.now_ns = files.now_ns;
        previous.monotonic_ms = files.monotonic_ms;
        if files != previous {
            return Err(Error::Stale);
        }
        self.cut.files = files;
        Ok(())
    }

    fn recheck(&mut self, fresh: &Evidence<'_>, since: u64) -> Result<()> {
        self.recheck_files(fresh.cut.files, since)?;
        if fresh.cut != self.cut || fresh.gates.cards != self.cards.as_ref() {
            return Err(Error::Stale);
        }
        Ok(())
    }
}

/// Service owns a private client with no recovery query. This idle-only
/// client borrows the same registered connection and never owns a bus name.
#[derive(Default)]
pub(crate) struct Controller {
    #[cfg(all(feature = "service", not(feature = "guest")))]
    r1: r1::Flow,
    policy: net::Recovery,
    nm: nm::Client,
    bindings: [Option<Binding>; 2],
    retired: [u64; 2],
    saved: Option<(Scope, Box<str>)>,
    flight: Option<Flight>,
    update: Option<net::RecoveryUpdate>,
    grant: Option<Grant>,
    revision: u64,
    published: Option<View>,
    pub(super) attempt: Option<(Operation, crate::transport::Attempt)>,
    now: u64,
}

impl Controller {
    pub(crate) fn bind(&mut self, b: Binding) -> Result<()> {
        let i = b.slot as usize;
        if b.generation <= self.retired[i] || self.bindings[i].is_some() {
            return Err(Error::Stale);
        }
        self.foreground();
        self.bindings[i] = Some(b);
        Ok(())
    }

    pub(crate) fn interrupt(&mut self, b: Binding) {
        let i = b.slot as usize;
        if self.bindings[i] == Some(b) {
            self.foreground();
            self.policy.interrupt(b);
            self.nm.interrupt(b);
            self.bindings[i] = None;
            self.retired[i] = b.generation;
        }
    }

    pub(crate) fn pending(&self) -> Option<Operation> {
        self.flight.as_ref().map(|f| f.op)
    }

    /// Settings enumeration can outlive a file sample. The next read
    /// keeps the original card, HOME, publication and absolute deadline.
    pub(super) fn needs_files(&self) -> bool {
        self.flight
            .as_ref()
            .is_some_and(|f| matches!(f.stage, Stage::Queue) && f.proof.is_some())
    }

    pub(super) fn refresh_files(
        &mut self,
        files: files::Snapshot,
        views: [Option<View>; 2],
    ) -> Result<()> {
        let f = self.flight.as_mut().ok_or(Error::Stale)?;
        if !matches!(f.stage, Stage::Queue)
            || f.proof.is_none()
            || views != [Some(f.cut.primary), f.cut.peer]
        {
            return Err(Error::Stale);
        }
        f.recheck_files(files, self.now)
    }

    pub(crate) fn ready(&self) -> Option<Operation> {
        self.flight
            .as_ref()
            .filter(|f| matches!(f.stage, Stage::Ready(_)))
            .map(|f| f.op)
    }

    pub(crate) fn uncertain(&self) -> Option<Operation> {
        self.nm.uncertain().or_else(|| self.policy.uncertain())
    }

    pub(crate) fn take_update(&mut self) -> Option<net::RecoveryUpdate> {
        self.update.take()
    }

    pub(crate) fn awaiting(&self, m: &Message) -> bool {
        self.nm
            .reply_serial()
            .is_some_and(|s| m.get_reply_serial() == Some(s))
    }

    pub(crate) fn deadline_ns(&self) -> Option<u64> {
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if self.r1.parked.is_some() {
            return Some(self.now);
        }
        if self
            .flight
            .as_ref()
            .is_some_and(|f| matches!(f.stage, Stage::Inspect | Stage::Queue | Stage::Ready(_)))
        {
            return Some(self.now);
        }
        self.nm
            .deadline_ns()
            .into_iter()
            .chain(self.policy.deadline_ns())
            .min()
    }

    fn clock(&mut self, now: u64) -> Result<()> {
        if now < self.now {
            self.foreground();
            return Err(Error::Stale);
        }
        self.now = now;
        Ok(())
    }

    /// Called by the owner after publication. Only actual changes of the
    /// committed primary view can advance the revision used by Recovery.
    pub(super) fn publication(&mut self, view: Option<View>) -> Result<u64> {
        if view != self.published {
            self.revision = self.revision.checked_add(1).ok_or(Error::TooMany)?;
            self.published = view;
        }
        Ok(self.revision)
    }

    pub(super) fn primary_down(&mut self) {
        if let Some(grant) = &mut self.grant {
            if !grant.lost {
                grant.lost = true;
                return;
            }
        }
        self.foreground();
    }

    pub(super) fn resumable(&self, now: u64) -> bool {
        #[cfg(all(feature = "service", not(feature = "guest")))]
        return self.r1.restored(self.revision, now);
        #[cfg(any(not(feature = "service"), feature = "guest"))]
        self.grant.as_ref().is_some_and(|grant| {
            grant.lost
                && grant.revision.checked_add(1) == Some(self.revision)
                && now < grant.expires
        })
    }

    /// The caller checks HOME and writer eligibility locally. This starts
    /// only read operations. One use consumes the earlier permission before
    /// even attempting to read NM settings again.
    pub(super) fn automatic(
        &mut self,
        op: Operation,
        now: u64,
        mode: Mode,
        evidence: Evidence<'_>,
    ) -> Result<()> {
        let expected = match mode {
            Mode::Watch => {
                self.grant = None;
                None
            }
            #[cfg(all(feature = "service", not(feature = "guest")))]
            Mode::Down if self.r1.may_release(self.revision, now) => {
                let expected = self.r1.start_release(op, &evidence, now)?;
                if self.saved.as_ref().is_none_or(|(scope, path)| {
                    *scope != evidence.cut.scope || path != &expected.path
                }) {
                    return Err(Error::Stale);
                }
                Some(expected)
            }
            Mode::Up if self.resumable(now) => {
                #[cfg(all(feature = "service", not(feature = "guest")))]
                let expected = self.r1.consume_restored(&evidence, now)?;
                #[cfg(any(not(feature = "service"), feature = "guest"))]
                let expected = {
                    let grant = self.grant.take().ok_or(Error::Stale)?;
                    if evidence.gates.cards != grant.cards.as_ref() {
                        return Err(Error::Stale);
                    }
                    grant.proof
                };
                Some(expected)
            }
            _ => return Err(Error::WrongState),
        };
        if evidence.cut.revision != self.revision || Some(evidence.cut.primary) != self.published {
            return Err(Error::Stale);
        }
        self.observe(op, now, mode, evidence)?;
        let f = self.flight.as_mut().ok_or(Error::Stale)?;
        f.stage = Stage::Inspect;
        f.proof = expected;
        Ok(())
    }

    pub(crate) fn observe(
        &mut self,
        op: Operation,
        now_ns: u64,
        mode: Mode,
        evidence: Evidence<'_>,
    ) -> Result<()> {
        self.clock(now_ns)?;
        if self.pending().is_some() || self.uncertain().is_some() || self.update.is_some() {
            return Err(Error::InProgress);
        }
        if Some(op.binding) != self.bindings[0] || !evidence.current(self.bindings, now_ns) {
            return Err(Error::Stale);
        }
        let scope = evidence.cut.scope;
        if self.saved.as_ref().is_some_and(|(key, _)| *key != scope) {
            self.foreground();
            return Err(Error::Stale);
        }
        if mode != Mode::Watch && self.saved.is_none() {
            return Err(Error::WrongState);
        }
        evidence.project(|v| self.policy.prepare(op.binding, op.serial, now_ns, mode, v))?;
        self.flight = Some(Flight {
            op,
            mode,
            cut: evidence.cut,
            cards: evidence.gates.cards.into(),
            proof: None,
            stage: Stage::Queue,
        });
        Ok(())
    }

    fn failed(&mut self, op: Operation, error: Error) -> Result<()> {
        self.policy.failed(op, error)?;
        self.flight = None;
        if matches!(error, Error::Rejected | Error::Aborted) {
            self.saved = None;
        }
        Ok(())
    }

    pub(crate) fn step(&mut self, bus: &Connection, mm_owner: &str, now_ns: u64) -> Result<()> {
        self.clock(now_ns)?;
        if let Some(notice) = self.nm.poll(now_ns) {
            return self.notice(notice);
        }
        let Some(f) = self.flight.as_ref() else {
            return Ok(());
        };
        let deadline = self.policy.deadline_ns().ok_or(Error::Stale)?;
        if now_ns >= deadline {
            self.foreground();
            return Err(Error::Timeout);
        }
        if !matches!(f.stage, Stage::Inspect | Stage::Queue) {
            return Ok(());
        }
        let op = f.op;
        let previous_profile = match f.mode {
            // An inactive device has no implicit profile. R1's Choice
            // already pinned one exact path for the read-only survey.
            #[cfg(all(feature = "service", not(feature = "guest")))]
            Mode::Watch => f.proof.as_ref().map(|p| p.path.as_ref()),
            #[cfg(any(not(feature = "service"), feature = "guest"))]
            Mode::Watch => None,
            _ => self.saved.as_ref().map(|(_, p)| p.as_ref()),
        };
        let inspect = matches!(f.stage, Stage::Inspect);
        let query = if inspect {
            nm::Query::Choice
        } else {
            nm::Query::Recovery {
                per_sim: true,
                previous_profile,
            }
        };
        if mm_owner != &*bus.unique_name()
            || now_ns.saturating_sub(f.cut.files.now_ns) > super::SAMPLE
        {
            return self.failed(op, Error::Stale);
        }
        match self.nm.snapshot(bus, mm_owner, op, now_ns, deadline, query) {
            Ok(()) => {
                self.flight.as_mut().ok_or(Error::Stale)?.stage = if inspect {
                    Stage::Choosing
                } else {
                    Stage::Reading
                };
                Ok(())
            }
            Err(e) => self.failed(op, e),
        }
    }

    pub(crate) fn dispatch(&mut self, bus: &Connection, now_ns: u64, msg: &Message) -> Result<()> {
        self.clock(now_ns)?;
        if let Some(notice) = self.nm.dispatch(bus, now_ns, msg) {
            self.notice(notice)?;
        }
        Ok(())
    }

    fn notice(&mut self, notice: nm::Notice) -> Result<()> {
        match notice {
            nm::Notice::Complete(completion) => self.complete(completion),
            nm::Notice::WwanEnabled { enabled: true, .. } => Ok(()),
            nm::Notice::OwnerChanged { cancelled, .. }
            | nm::Notice::WwanEnabled { cancelled, .. }
            | nm::Notice::SettingsChanged { cancelled } => {
                if let Some(c) = cancelled {
                    self.complete(c)?;
                }
                self.foreground();
                Ok(())
            }
        }
    }

    fn complete(&mut self, completion: nm::Completion) -> Result<()> {
        let op = completion.operation();
        let f = self
            .flight
            .as_mut()
            .filter(|f| f.op == op)
            .ok_or(Error::Stale)?;
        match (&f.stage, completion) {
            (Stage::Choosing, nm::Completion::Read(sample)) => {
                let Ok(proof) = ProfileProof::choice(&sample) else {
                    return self.failed(op, Error::Rejected);
                };
                if f.proof.as_ref().is_some_and(|prior| prior != &proof) {
                    return self.failed(op, Error::Rejected);
                }
                f.proof = Some(proof);
                f.stage = Stage::Queue;
                Ok(())
            }
            (Stage::Reading, nm::Completion::Read(sample)) => {
                #[cfg(all(feature = "service", not(feature = "guest")))]
                if f.mode == Mode::Watch
                    && f.proof.as_ref().is_some_and(|p| p.matches(&sample, false))
                    && self.r1.defer_watch(f, self.now)
                {
                    return self.failed(op, Error::InProgress);
                }
                #[cfg(all(feature = "service", not(feature = "guest")))]
                if f.mode == Mode::Down
                    && f.proof.as_ref().is_some_and(|p| p.matches(&sample, false))
                {
                    self.r1.retire_release(f, false);
                    return self.failed(op, Error::InProgress);
                }
                if f.proof
                    .as_ref()
                    .is_some_and(|p| !p.matches(&sample, f.mode != Mode::Up))
                {
                    return self.failed(op, Error::Rejected);
                }
                f.stage = Stage::Ready(sample);
                Ok(())
            }
            (Stage::Choosing | Stage::Reading, nm::Completion::Failed { error, .. }) => {
                self.failed(op, error)
            }
            (Stage::Applying, nm::Completion::Applied { outcome, .. }) => {
                let event = net::Event {
                    serial: op.serial,
                    outcome,
                };
                let update = self.policy.observe(op.binding, self.now, event)?;
                #[cfg(all(feature = "service", not(feature = "guest")))]
                if f.mode == Mode::Down && update.outcome == Outcome::Confirmed {
                    self.r1.retire_release(f, true);
                }
                // A successful Up without a follow-up delay spent the
                // activation lease. Only a release can retain its path.
                if update.outcome != Outcome::Confirmed
                    || f.mode == Mode::Up && update.poll_after_ns.is_none()
                {
                    self.saved = None;
                }
                self.update = Some(update);
                self.flight = None;
                Ok(())
            }
            _ => Err(Error::Stale),
        }
    }

    /// The caller refreshes local evidence after both ordered NM reads.
    pub(crate) fn confirm(
        &mut self,
        now_ns: u64,
        evidence: Evidence<'_>,
    ) -> Result<Option<nm::Intent>> {
        let since = self.now;
        self.clock(now_ns)?;
        let f = self
            .flight
            .as_mut()
            .filter(|f| matches!(f.stage, Stage::Ready(_)))
            .ok_or(Error::WrongState)?;
        if !evidence.current(self.bindings, now_ns) || f.recheck(&evidence, since).is_err() {
            self.foreground();
            return Err(Error::Stale);
        }
        let Stage::Ready(snapshot) = std::mem::replace(&mut f.stage, Stage::Reading) else {
            unreachable!()
        };
        let path = snapshot.profile_path().map(Box::<str>::from);
        match evidence.project(|v| snapshot.recovery(&mut self.policy, now_ns, v)) {
            Ok(None) if f.mode == Mode::Watch && path.is_some() => {
                self.saved = path.map(|p| (f.cut.scope, p));
                self.grant = f.proof.take().map(|proof| Grant {
                    proof,
                    revision: f.cut.revision,
                    cards: std::mem::take(&mut f.cards),
                    expires: now_ns.saturating_add(60_000_000_000),
                    lost: false,
                });
                self.flight = None;
                Ok(None)
            }
            Ok(Some(intent)) if f.mode != Mode::Watch && intent.operation() == f.op => {
                f.stage = Stage::Offered;
                Ok(Some(intent))
            }
            Err(e) => {
                // A failed policy check already calls Recovery::failed. A
                // decoding failure can precede that check, so finish either.
                let _ = self.policy.failed(f.op, e);
                self.flight = None;
                if matches!(e, Error::Rejected | Error::Aborted) {
                    self.saved = None;
                }
                Err(e)
            }
            _ => {
                self.foreground();
                Err(Error::Protocol)
            }
        }
    }

    /// The owner has reserved the exact operation. Check the post-reserve
    /// cut and ask nm-client to revalidate both bus names before dispatch.
    pub(crate) fn apply(
        &mut self,
        bus: &Connection,
        mm_owner: &str,
        now_ns: u64,
        evidence: Evidence<'_>,
        intent: nm::Intent,
    ) -> Result<()> {
        let since = self.now;
        self.clock(now_ns)?;
        let op = intent.operation();
        let f = self
            .flight
            .as_mut()
            .filter(|f| f.op == op && matches!(f.stage, Stage::Offered))
            .ok_or(Error::Stale)?;
        if mm_owner != &*bus.unique_name()
            || !evidence.current(self.bindings, now_ns)
            || f.recheck(&evidence, since).is_err()
        {
            self.foreground();
            return Err(Error::Stale);
        }
        let deadline = intent.deadline_ns();
        if let Err(e) = self.nm.apply(bus, mm_owner, op, now_ns, deadline, intent) {
            self.foreground();
            return Err(e);
        }
        f.stage = Stage::Applying;
        Ok(())
    }

    /// Only NM's exact acknowledgement of this DeactivateConnection can
    /// keep the saved link across a foreground close.
    pub(crate) fn note_close(&mut self, close: net::Close<'_>) -> bool {
        if self
            .flight
            .as_ref()
            .is_none_or(|f| matches!(f.stage, Stage::Applying))
            && self.policy.note_close(close)
        {
            return true;
        }
        self.foreground();
        false
    }

    /// Stop on a competing request, lost owner, invalidated permission or
    /// failed recheck. Client::reset distinguishes a write that may already
    /// have reached NM from a cancellation during owner preflight.
    pub(crate) fn foreground(&mut self) {
        #[cfg(all(feature = "service", not(feature = "guest")))]
        self.r1.revoke();
        self.grant = None;
        let cancelled = self.nm.reset();
        self.policy.forget();
        self.saved = None;
        let Some(f) = self.flight.take() else { return };
        let outcome = match f.stage {
            Stage::Offered => Outcome::Rejected, // No call to apply.
            Stage::Applying => {
                let outcome = match cancelled {
                    Some(nm::Completion::Applied { op, outcome }) if op == f.op => outcome,
                    _ => Outcome::Unknown,
                };
                self.update = Some(net::RecoveryUpdate {
                    op: f.op,
                    outcome,
                    poll_after_ns: None,
                });
                outcome
            }
            _ => return,
        };
        // Recovery::forget also runs on an unrelated Simple.Disconnect.
        // Only reconcile a proven pre-dispatch cancellation. Once the write
        // has left the owner, Client::reset always reports Unknown.
        if outcome == Outcome::Rejected && self.nm.uncertain().is_none() {
            let _ = self.policy.reconciled(f.op, outcome);
        }
    }
}
