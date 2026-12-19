//! SIM2 IMS interface ownership. The enclosing MM owns current radio proof,
//! Work serials, durable claims, and settlement. Neither time nor process
//! exit alone can authorize re-entry. No address or alias is logged.
use super::{rt, Binding, Error, Result};
use crate::{admission::service::Profile, transport::Attempt};
#[path = "ims_iface_journal.rs"]
mod journal;
#[path = "ims_iface_primary.rs"]
pub(crate) mod primary;
use rt::{
    client::Session,
    iface::{self, Action, Generation, Intent, Plan},
    Outcome, Slot,
};
use std::{
    fs::{File, OpenOptions},
    io::{ErrorKind, Read},
    net::Ipv6Addr,
    os::{
        fd::AsRawFd,
        unix::{
            fs::{MetadataExt, OpenOptionsExt},
            process::CommandExt,
        },
    },
    path::Path,
    process::{Child, Command, Stdio},
};

const MAX_INET6: usize = 64 * 1024;
// /proc/net/if_inet6 prints inet6_ifaddr::scope (IPV6_ADDR_*).
// RT_SCOPE_LINK belongs to rtnetlink's ifaddrmsg and is a different value.
const INET6_LINK_LOCAL: u32 = 0x20;
const MAX_ALIAS: usize = 256;
const POLL_NS: u64 = 100_000_000;
const LIMIT_NS: u64 = 20_000_000_000;

fn name(slot: Slot) -> &'static str {
    match slot {
        Slot::One => "a22x1",
        Slot::Two => "a22x2",
    }
}

fn unicast(ip: Ipv6Addr) -> bool {
    let first = ip.segments()[0];
    first & 0xe000 == 0x2000 || first & 0xfe00 == 0xfc00
}

#[derive(Clone, PartialEq, Eq)]
struct Alias {
    bytes: Box<[u8]>,
    local: Ipv6Addr,
    peers: [Option<Ipv6Addr>; 2],
}
impl Alias {
    fn parse(raw: &[u8]) -> Result<Option<Self>> {
        if raw.is_empty() || raw == b"\n" {
            return Ok(None);
        }
        if raw.len() > MAX_ALIAS {
            return Err(Error::Protocol);
        }
        let text = std::str::from_utf8(raw)
            .map_err(|_| Error::Protocol)?
            .strip_suffix('\n')
            .ok_or(Error::Protocol)?;
        let mut words = text.split(' ');
        let mut next = || {
            let word = words.next().ok_or(Error::Protocol)?;
            if word.is_empty() || !word.bytes().all(|c| c.is_ascii_hexdigit() || c == b':') {
                return Err(Error::Protocol);
            }
            word.parse::<Ipv6Addr>().map_err(|_| Error::Protocol)
        };
        let local = next()?;
        let slots = [next()?, next()?];
        if !local.is_unicast_link_local() || words.next().is_some() {
            return Err(Error::Protocol);
        }
        let mut peers = [None, None];
        for peer in slots {
            if peer.is_unspecified() {
                continue;
            }
            if !unicast(peer) {
                return Err(Error::Protocol);
            }
            if peers[0] != Some(peer) {
                peers[usize::from(peers[0].is_some())] = Some(peer)
            }
        }
        if peers[0].is_none() {
            return Err(Error::Protocol);
        }
        Ok(Some(Self {
            bytes: raw.into(),
            local,
            peers,
        }))
    }
}

fn read_bound(path: &Path, max: usize) -> Result<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|_| Error::Protocol)?;
    let md = file.metadata().map_err(|_| Error::Protocol)?;
    if !md.is_file() || md.uid() != 0 || md.mode() & 0o022 != 0 {
        return Err(Error::Protocol);
    }
    let mut bytes = Vec::new();
    file.take((max + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Protocol)?;
    if bytes.len() > max {
        return Err(Error::TooMany);
    }
    Ok(bytes)
}
fn dir_id(dir: &File) -> Result<(u64, u64)> {
    let md = dir.metadata().map_err(|_| Error::Protocol)?;
    if !md.is_dir() || md.uid() != 0 || md.mode() & 0o022 != 0 {
        return Err(Error::Protocol);
    }
    Ok((md.dev(), md.ino()))
}

fn hex(field: &str, range: std::ops::RangeInclusive<usize>) -> Result<u32> {
    if !range.contains(&field.len()) || !field.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(Error::Protocol);
    }
    u32::from_str_radix(field, 16).map_err(|_| Error::Protocol)
}
fn index(bytes: &[u8]) -> Result<u32> {
    let s = std::str::from_utf8(bytes)
        .map_err(|_| Error::Protocol)?
        .strip_suffix('\n')
        .ok_or(Error::Protocol)?;
    if s.starts_with('0') || !s.bytes().all(|c| c.is_ascii_digit()) {
        return Err(Error::Protocol);
    }
    s.parse::<u32>()
        .ok()
        .filter(|v| *v > 0 && *v <= i32::MAX as u32)
        .ok_or(Error::Protocol)
}

/// Keep only the selected lane. Neither this type nor its observations
/// implement Debug. The original proc dump is dropped before returning.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Link {
    slot: Slot,
    dir: (u64, u64),
    index: u32,
    alias: Option<Alias>,
    session: Option<Session>,
}
impl Link {
    pub(crate) fn has_alias(&self) -> bool {
        self.alias.is_some()
    }

    pub(crate) fn slot(&self) -> Slot {
        self.slot
    }
    pub(crate) fn session(&self) -> Option<Session> {
        self.session
    }
    pub(crate) fn same_owner(&self, other: &Self) -> bool {
        self.slot == other.slot
            && self.dir == other.dir
            && self.index == other.index
            && self.alias == other.alias
    }
    #[cfg(test)]
    pub(crate) fn fixture(slot: Slot, idx: &[u8], alias: &[u8], inet6: &[u8]) -> Result<Self> {
        let link = Self::header(slot, (1, 1), idx, alias)?;
        link.clone().sample(inet6, &link)
    }
    fn header(slot: Slot, dir: (u64, u64), idx: &[u8], alias: &[u8]) -> Result<Self> {
        Ok(Self {
            slot,
            dir,
            index: index(idx)?,
            alias: Alias::parse(alias)?,
            session: None,
        })
    }
    fn from_dir(slot: Slot, dir: &File) -> Result<Self> {
        let id = dir_id(dir)?;
        // Fixed files relative to the already pinned directory, even if the
        // class symlink is concurrently replaced.
        let root = format!("/proc/self/fd/{}", dir.as_raw_fd());
        let root = Path::new(&root);
        Self::header(
            slot,
            id,
            &read_bound(&root.join("ifindex"), 12)?,
            &read_bound(&root.join("ifalias"), MAX_ALIAS)?,
        )
    }
    pub(crate) fn read(slot: Slot) -> Result<Option<Self>> {
        let root = Path::new("/sys/class/net");
        let parent = File::open(root).map_err(|_| Error::Protocol)?;
        let before = dir_id(&parent)?;
        let path = root.join(name(slot));
        let present = match path.symlink_metadata() {
            Ok(_) => true,
            Err(e) if e.kind() == ErrorKind::NotFound => false,
            _ => return Err(Error::Protocol),
        };
        let link = if present {
            let directory = File::open(&path).map_err(|_| Error::Stale)?;
            let first = Self::from_dir(slot, &directory)?;
            let bytes = read_bound(Path::new("/proc/net/if_inet6"), MAX_INET6)?;
            let current = File::open(&path).map_err(|_| Error::Stale)?;
            let second = Self::from_dir(slot, &current)?;
            Some(first.sample(&bytes, &second)?)
        } else {
            // A missing child alone is an absence. An inaccessible proc
            // file, malformed alias or disappearing directory is an error.
            if !matches!(path.symlink_metadata(),Err(e) if e.kind()==ErrorKind::NotFound) {
                return Err(Error::Stale);
            }
            None
        };
        if before != dir_id(&File::open(root).map_err(|_| Error::Stale)?)? {
            return Err(Error::Stale);
        }
        Ok(link)
    }
    fn sample(mut self, raw: &[u8], after: &Self) -> Result<Self> {
        if !self.same_owner(after) {
            return Err(Error::Stale);
        }
        if raw.len() > MAX_INET6 {
            return Err(Error::TooMany);
        }
        if !raw.is_ascii() || raw.contains(&0) || !raw.is_empty() && !raw.ends_with(b"\n") {
            return Err(Error::Protocol);
        }
        let text = std::str::from_utf8(raw).map_err(|_| Error::Protocol)?;
        let mut links = [None; 2];
        let mut global = None;
        for row in text.lines() {
            if row.len() > 128 {
                return Err(Error::Protocol);
            }
            let mut fields = row.split_ascii_whitespace();
            let [Some(ip), Some(ifindex), Some(plen), Some(scope), Some(flags), Some(iface)] =
                std::array::from_fn(|_| fields.next())
            else {
                return Err(Error::Protocol);
            };
            if fields.next().is_some() {
                return Err(Error::Protocol);
            }
            if iface != name(self.slot) {
                continue;
            }
            if hex(ifindex, 2..=8)? != self.index {
                return Err(Error::Stale);
            }
            let prefix = hex(plen, 2..=2)?;
            let scope = hex(scope, 2..=2)?;
            let flags = hex(flags, 2..=8)?;
            if prefix > 128 || ip.len() != 32 || !ip.bytes().all(|c| c.is_ascii_hexdigit()) {
                return Err(Error::Protocol);
            }
            let address =
                Ipv6Addr::from(u128::from_str_radix(ip, 16).map_err(|_| Error::Protocol)?);
            if flags
                & (libc::IFA_F_TENTATIVE
                    | libc::IFA_F_DADFAILED
                    | libc::IFA_F_OPTIMISTIC
                    | libc::IFA_F_DEPRECATED
                    | libc::IFA_F_TEMPORARY)
                != 0
            {
                continue;
            }
            let Some(alias) = self.alias.as_ref() else {
                if scope == 0 {
                    return Err(Error::Stale);
                }
                continue;
            };
            // The kernel forms its own identifier for a raw IP device, the
            // network's one in the alias cannot be set. The public address
            // has to share the identifier of a link-local one here.
            if scope == INET6_LINK_LOCAL {
                let id = Some(identifier(address));
                if links.contains(&id) {
                    return Err(Error::Protocol);
                }
                *links
                    .iter_mut()
                    .find(|slot| slot.is_none())
                    .ok_or(Error::Protocol)? = id;
            }
            if scope != 0 || prefix != 64 || flags & libc::IFA_F_PERMANENT != 0 || !unicast(address)
            {
                continue;
            }
            if alias.peers.contains(&Some(address)) || global.replace(address).is_some() {
                return Err(Error::Protocol);
            }
        }
        let global = global.filter(|address| links.contains(&Some(identifier(*address))));
        self.session = match (global, self.alias.as_ref()) {
            (Some(address), Some(alias)) => Some(
                Session::new(
                    address,
                    alias.peers[0].ok_or(Error::Protocol)?,
                    alias.peers[1],
                )
                .ok_or(Error::Protocol)?,
            ),
            _ => None,
        };
        Ok(self)
    }
}

fn identifier(address: Ipv6Addr) -> u64 {
    u128::from(address) as u64
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Observation {
    pub(crate) binding: Binding,
    pub(crate) generation: Generation,
    pub(crate) sim_ready: bool,
    pub(crate) ps_act: u8,
    pub(crate) ps: u8,
    pub(crate) link: Option<Link>,
}
impl Observation {
    fn sample(&self) -> Result<iface::Sample> {
        let g = self.generation;
        if self.binding.slot != Slot::Two
            || self.link.as_ref().is_some_and(|l| l.slot() != Slot::Two)
            || [self.binding.generation, g.run_ns, g.epoch, g.card_event]
                .into_iter()
                .any(|v| v == 0 || v == u64::MAX)
        {
            return Err(Error::Stale);
        }
        let link = match self.link.as_ref() {
            Some(l) if l.session().is_some() => iface::Link::Ready,
            Some(l) if l.alias.is_some() => iface::Link::Alias,
            _ => iface::Link::Missing,
        };
        Ok(iface::Sample {
            generation: g,
            sim_ready: self.sim_ready,
            ps_act: self.ps_act,
            ps: self.ps,
            helper_running: false,
            link,
        })
    }
    pub(crate) fn continues(&self, observed: &Self, action: Action) -> bool {
        if self.sample().is_err()
            || !self.sim_ready
            || self.ps_act != 33
            || !matches!(self.ps, 2 | 6)
            || self.binding != observed.binding
            || self.generation != observed.generation
        {
            return false;
        }
        match action {
            Action::Configure => self
                .link
                .as_ref()
                .zip(observed.link.as_ref())
                .is_some_and(|(a, b)| a.same_owner(b)),
            Action::Define => self.link == observed.link,
            // A separate, explicitly authorized activation can create the
            // alias. Only the matching outer verdict confirms this action.
            Action::Activate => observed.link.as_ref().is_none_or(|old| {
                self.link
                    .as_ref()
                    .is_some_and(|new| new.index == old.index && new.dir == old.dir)
            }),
        }
    }
}

/// Short-lived adapter for the current MM turn. Work keeps the exact
/// reservation across changes of Guard, including until an explicit
/// reconciliation after an uncertain result.
pub(crate) struct Guard<'a, F> {
    work: &'a mut crate::engine::Work,
    backend: &'a a22x_telephony::backend::Backend,
    pdn: Option<&'a Profile>,
    check: F,
    issued: Option<u64>,
}

/// Exclusive MM journal boundary. These three callbacks are mandatory.
/// A successful claim must recheck the identical observation, current MM
/// owner and idle durable journal, then reserve (binding, serial, 0). A
/// competing owner or worker must be refused before reservation. If a
/// reservation can have escaped on error, fence the real transport there
/// and return Aborted. InProgress, Rejected and Stale mean proven refusal
/// before reservation.
///
/// On finish, compare the original observation with fresh current ownership
/// and the exact durable marker before settling. Require a usable session
/// and the route proof for successful configuration. Unknown never settles
/// a marker. A failed finish must fence the real transport itself.
pub(crate) trait Journal {
    fn serial(&mut self) -> Result<u64>;
    fn claim(&mut self, intent: Intent, observed: &Observation) -> Result<Attempt>;
    fn finish(
        &mut self,
        intent: Intent,
        attempt: Attempt,
        observed: &Observation,
        outcome: Outcome,
    ) -> Result<()>;

    /// No implicit PDN ABI. Both commands need separate explicit admission
    /// and a separate matching completion from the existing MM owner.
    fn allow_pdn(&self, _action: Action, _observed: &Observation) -> bool {
        false
    }
    /// Whether the transport would take the command now. Asked before the
    /// one claim of this action is spent: a busy moment is no failure.
    fn ready_pdn(&mut self, _observed: &Observation) -> Result<()> {
        Ok(())
    }
    fn submit_pdn(
        &mut self,
        pending: &mut Pending,
        machine: &mut iface::Interface,
        now: u64,
    ) -> Result<()>;
    fn poll_pdn(
        &mut self,
        pending: &Pending,
        machine: &mut iface::Interface,
        now: u64,
        current: &Observation,
    ) -> Result<Option<Outcome>>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Step {
    Idle,
    Ready,
    Blocked,
    Submitted,
    Pending,
    Finished(Outcome),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Exit {
    Success,
    Usage,
    Unavailable,
    Busy,
    Uncertain,
    Unexpected,
}
impl Exit {
    fn from_code(code: Option<i32>) -> Self {
        match code {
            Some(0) => Self::Success,
            Some(64) => Self::Usage,
            Some(69) => Self::Unavailable,
            Some(73) => Self::Busy,
            Some(75) => Self::Uncertain,
            _ => Self::Unexpected,
        }
    }
    fn outcome(self) -> Outcome {
        match self {
            Self::Success => Outcome::Confirmed,
            Self::Usage | Self::Unavailable | Self::Busy => Outcome::Rejected,
            Self::Uncertain | Self::Unexpected => Outcome::Unknown,
        }
    }
}

trait Job {
    fn poll(&mut self) -> Result<Option<Exit>>;
    fn cancel(&mut self);
}
trait Launch {
    type Program;
    type Process: Job;
    fn open(&self) -> Result<Self::Program>;
    fn submit(&self, file: Self::Program) -> Result<Self::Process>;
}
impl Job for Child {
    fn poll(&mut self) -> Result<Option<Exit>> {
        self.try_wait()
            .map(|status| status.map(|v| Exit::from_code(v.code())))
            .map_err(|_| Error::Aborted)
    }
    fn cancel(&mut self) {
        // Once only. Neither cancellation nor a later exit settles uncertainty.
        let _ = self.kill();
    }
}

struct Program {
    file: File,
    stamp: (u64, u64, u64, i64, i64),
}
impl Program {
    fn stamp(file: &File) -> Result<(u64, u64, u64, i64, i64)> {
        let md = file.metadata().map_err(|_| Error::Protocol)?;
        if file.as_raw_fd() < 3
            || !md.is_file()
            || md.nlink() != 1
            || md.uid() != 0
            || md.gid() != 0
            || md.mode() & 0o7777 != 0o755
            || !(64..=4 << 20).contains(&md.len())
        {
            return Err(Error::Rejected);
        }
        Ok((md.dev(), md.ino(), md.len(), md.ctime(), md.ctime_nsec()))
    }
}
impl Launch for Profile {
    type Program = Program;
    type Process = Child;
    fn open(&self) -> Result<Program> {
        if self.root != Path::new("/") {
            return Err(Error::Rejected);
        }
        let file = self.ims_net_for(Slot::Two).map_err(|why| match why {
            crate::admission::Fail::Conflict | crate::admission::Fail::Reconcile => {
                Error::InProgress
            }
            _ => Error::Rejected,
        })?;
        let stamp = Program::stamp(&file)?;
        Ok(Program { file, stamp })
    }
    fn submit(&self, image: Program) -> Result<Child> {
        if Program::stamp(&image.file)? != image.stamp {
            return Err(Error::Stale);
        }
        // The descriptor remains live through exec. Never reopen by pathname.
        // Work supplies the selected profile, with all unrelated FDs CLOEXEC.
        Command::new(format!("/proc/self/fd/{}", image.file.as_raw_fd()))
            .arg0("/run/a22x/libexec/a22x-ims-net")
            .arg("--sim2-once")
            .env_clear()
            .env("A22X_RUNTIME", "/run/a22x")
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| Error::Aborted)
    }
}

pub(crate) struct Pending {
    intent: Intent,
    marker: Attempt,
    key: Option<iface::pdn::Reservation>,
    before: Observation,
    expires: u64,
}

struct Lane {
    machine: iface::Interface,
    binding: Binding,
    generation: Generation,
    used: [bool; 3],
    approved: Option<Link>,
    interrupted: bool,
    /// What the modem last showed of this card, and since when.
    seen: Option<(iface::Sample, u64)>,
}

/// A registration which has just come up still moves between its states,
/// and the two commands of the IMS line are tied to one exact state: the
/// second is refused for good when the state changed after the first
/// (2026-12-18, a start with the radio switched on by this service). So the
/// first one waits until the modem has shown the same state for a while.
const STEADY_NS: u64 = if cfg!(test) { 0 } else { 4_000_000_000 };

/// When the state will have been the same for long enough, if not yet.
fn steady(
    seen: &mut Option<(iface::Sample, u64)>,
    sample: iface::Sample,
    now_ns: u64,
    need: u64,
) -> Option<u64> {
    let since = match *seen {
        Some((old, since)) if old == sample => since,
        _ => now_ns,
    };
    *seen = Some((sample, since));
    let at = since.saturating_add(need);
    (at > now_ns).then_some(at)
}
fn offset(action: Action) -> usize {
    match action {
        Action::Define => 0,
        Action::Activate => 1,
        Action::Configure => 2,
    }
}
fn newer(next: Generation, old: Generation) -> bool {
    next.run_ns > old.run_ns
        || next.run_ns == old.run_ns
            && (next.epoch > old.epoch
                || next.epoch == old.epoch && next.card_event > old.card_event)
}

struct State<C> {
    lane: Option<Lane>,
    pending: Option<Pending>,
    process: Option<C>,
    fault: bool,
    now_ns: u64,
    wake: Option<u64>,
    last_exit: Option<Exit>,
    last_action: Option<Action>,
    refused: Option<Error>,
    /// The claimed command waits for a free port.
    unsent: bool,
    serial: u64,
    tag: u64,
}

impl<C> Default for State<C> {
    fn default() -> Self {
        Self {
            lane: None,
            pending: None,
            process: None,
            fault: false,
            now_ns: 0,
            wake: None,
            last_exit: None,
            last_action: None,
            refused: None,
            unsent: false,
            serial: 0,
            tag: 0,
        }
    }
}
impl<C: Job> State<C> {
    fn idle(&self) -> bool {
        // A fault forbids every later step, but occupies nothing.
        self.pending.is_none() && self.process.is_none()
    }

    fn revoke(&mut self) -> Result<()> {
        if let Some(lane) = self.lane.as_mut().filter(|l| !l.interrupted) {
            // A missing or malformed intermediate observation must also
            // revoke the follow-up that the pure policy reserved on Define.
            lane.machine.plan(lane.binding, self.now_ns, None)?;
            lane.approved = None;
        }
        Ok(())
    }

    fn bind(&mut self, obs: &Observation) -> Result<&mut Lane> {
        let mut used = [false; 3];
        let mut approved = None;
        if let Some(old) = self.lane.as_ref() {
            if old.binding == obs.binding {
                if old.generation != obs.generation {
                    return Err(Error::Stale);
                }
                return self.lane.as_mut().ok_or(Error::WrongState);
            }
            if obs.binding.generation <= old.binding.generation {
                return Err(Error::Stale);
            }
            if obs.generation == old.generation {
                // A new public binding alone is no new physical generation.
                used = old.used;
                approved = old.approved.clone();
            } else if !newer(obs.generation, old.generation) {
                return Err(Error::Stale);
            }
        }
        Ok(self.lane.insert(Lane {
            machine: iface::Interface::new(obs.binding)?,
            binding: obs.binding,
            generation: obs.generation,
            used,
            approved,
            interrupted: false,
            seen: None,
        }))
    }

    fn finish(&mut self, journal: &mut impl Journal, outcome: Outcome) -> Result<Step> {
        let pending = self.pending.take().ok_or(Error::WrongState)?;
        self.unsent = false;
        self.wake = None;
        self.fault = true;
        if let Some(child) = self.process.as_mut() {
            child.cancel();
            self.wake = Some(self.now_ns.saturating_add(POLL_NS));
        }
        // Consume once before entering the callback, including on failure.
        let settled = journal.finish(pending.intent, pending.marker, &pending.before, outcome);
        // Setting the address up has no effect outside this device. A closed
        // step without a confirmed result may be done again.
        let again = pending.intent.action == Action::Configure
            && self.process.is_none()
            && match settled {
                Ok(()) => outcome == Outcome::Rejected,
                Err(error) => error == Error::Stale,
            };
        let final_outcome = if again {
            Outcome::Rejected
        } else if settled.is_ok() {
            outcome
        } else {
            Outcome::Unknown
        };
        let lane = self.lane.as_mut().ok_or(Error::WrongState)?;
        lane.machine.complete(pending.intent, final_outcome)?;
        if again {
            lane.used[offset(Action::Configure)] = false;
            lane.approved = None;
        } else {
            settled?;
        }
        self.fault = final_outcome == Outcome::Unknown;
        Ok(Step::Finished(final_outcome))
    }

    fn interrupt(&mut self, journal: &mut impl Journal) -> Result<()> {
        if self.pending.is_some() {
            self.finish(journal, Outcome::Unknown)?;
        }
        if let Some(lane) = self.lane.as_mut() {
            if !lane.interrupted {
                lane.interrupted = true;
                lane.machine.interrupt(lane.binding)?;
            }
        }
        Ok(())
    }

    fn reap(&mut self) -> Result<Step> {
        // The only allowed work after a lost result is nonblocking reap.
        // Never feed this exit to the journal a second time.
        if self.wake.is_some_and(|t| self.now_ns >= t) {
            self.wake = None;
            if let Some(child) = self.process.as_mut() {
                if child.poll()?.is_some() {
                    self.process = None;
                } else {
                    self.wake = Some(self.now_ns.saturating_add(POLL_NS))
                }
            }
        }
        Ok(Step::Blocked)
    }

    /// Hand a claimed command over. The data session can hold the port in
    /// that very moment. Nothing has left then, and the claim stays ours.
    fn hand_over(&mut self, journal: &mut impl Journal) -> Result<Step> {
        let pending = self.pending.as_mut().ok_or(Error::WrongState)?;
        let lane = self.lane.as_mut().ok_or(Error::WrongState)?;
        let action = pending.intent.action;
        let again = self.unsent;
        self.unsent = false;
        match journal.submit_pdn(pending, &mut lane.machine, self.now_ns) {
            Ok(()) => Ok(if again {
                Step::Pending
            } else {
                Step::Submitted
            }),
            Err(Error::InProgress) if pending.key.is_none() => {
                self.unsent = true;
                self.wake = Some(self.now_ns.saturating_add(POLL_NS).min(pending.expires));
                Ok(Step::Pending)
            }
            Err(_error) => {
                #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
                eprintln!("a22x-modemd: SIM2 IMS {action:?} not submitted ({_error:?})");
                let _ = action;
                self.finish(journal, Outcome::Unknown)
            }
        }
    }

    fn poll(&mut self, current: Option<&Observation>, journal: &mut impl Journal) -> Result<Step> {
        let pending = self.pending.as_ref().ok_or(Error::WrongState)?;
        let action = pending.intent.action;
        let Some(now) = current
            .filter(|v| v.continues(&pending.before, action) && self.now_ns < pending.expires)
        else {
            // A torn sample, or the packet domain of the same card between
            // two technologies. Only the deadline or another card decides.
            // While an address is set up, the interface stays the same too.
            let same = current.is_none_or(|v| {
                v.binding == pending.before.binding
                    && v.generation == pending.before.generation
                    && (action != Action::Configure
                        || v.link
                            .as_ref()
                            .zip(pending.before.link.as_ref())
                            .is_some_and(|(now, old)| now.same_owner(old)))
            });
            if same && self.now_ns < pending.expires {
                self.wake = Some(self.now_ns.saturating_add(POLL_NS).min(pending.expires));
                return Ok(Step::Pending);
            }
            return self.finish(journal, Outcome::Unknown);
        };
        if self.wake.is_some_and(|t| t > self.now_ns) {
            return Ok(Step::Pending);
        }
        if self.unsent {
            return self.hand_over(journal);
        }
        let result = if action == Action::Configure {
            match self.process.as_mut().ok_or(Error::WrongState)?.poll() {
                Ok(Some(exit)) => {
                    self.process = None;
                    self.last_exit = Some(exit);
                    let ready = now.link.as_ref().and_then(Link::session).is_some();
                    Some(if exit == Exit::Success && !ready {
                        // Its address has gone again. Ask for it once more.
                        Outcome::Rejected
                    } else {
                        exit.outcome()
                    })
                }
                Ok(None) => None,
                Err(_) => Some(Outcome::Unknown),
            }
        } else {
            journal
                .poll_pdn(
                    pending,
                    &mut self.lane.as_mut().ok_or(Error::WrongState)?.machine,
                    self.now_ns,
                    now,
                )
                .unwrap_or_else(|error| {
                    #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
                    eprintln!("a22x-modemd: SIM2 IMS {action:?} receipt {error:?}");
                    match error {
                        Error::Stale | Error::InProgress => None,
                        _ => Some(Outcome::Unknown),
                    }
                })
        };
        if let Some(outcome) = result {
            if action == Action::Configure && outcome == Outcome::Confirmed {
                self.lane.as_mut().ok_or(Error::WrongState)?.approved = now.link.clone();
            }
            return self.finish(journal, outcome);
        }
        self.wake = Some(self.now_ns.saturating_add(POLL_NS).min(pending.expires));
        Ok(Step::Pending)
    }

    fn turn<L: Launch<Process = C>>(
        &mut self,
        now_ns: u64,
        current: Option<Observation>,
        launch: &L,
        journal: &mut impl Journal,
    ) -> Result<Step> {
        if now_ns < self.now_ns || now_ns > u64::MAX - LIMIT_NS {
            if self.pending.is_some() {
                self.finish(journal, Outcome::Unknown)?;
            } else if !self.fault {
                self.revoke()?;
            }
            return Err(Error::Stale);
        }
        self.now_ns = now_ns;
        if self.fault {
            return self.reap();
        }
        if self.pending.is_some() {
            return self.poll(current.as_ref(), journal);
        }
        let Some(obs) = current else {
            self.revoke()?;
            return Ok(Step::Idle);
        };
        let sample = match obs.sample() {
            Ok(sample) => sample,
            Err(error) => {
                self.revoke()?;
                return Err(error);
            }
        };
        let lane = match self.bind(&obs) {
            Ok(lane) => lane,
            Err(error) => {
                self.revoke()?;
                return Err(error);
            }
        };
        if lane.interrupted {
            return Ok(Step::Blocked);
        }
        if lane.approved != obs.link {
            lane.approved = None;
        }
        let unsteady = steady(&mut lane.seen, sample, now_ns, STEADY_NS);
        let action = match lane.machine.plan(obs.binding, now_ns, Some(sample))? {
            Plan::Ready if lane.used[offset(Action::Configure)] && lane.approved != obs.link => {
                return Ok(Step::Blocked)
            }
            Plan::Ready => return Ok(Step::Ready),
            Plan::Idle => return Ok(Step::Idle),
            Plan::Until(_) | Plan::Blocked => return Ok(Step::Blocked),
            Plan::Request(action) => action,
        };
        if lane.used[offset(action)] {
            return Ok(Step::Blocked);
        }
        if let Some(at) = unsteady.filter(|_| action == Action::Define) {
            self.wake = Some(at);
            return Ok(Step::Blocked);
        }
        let image = match action {
            Action::Configure => Some(launch.open()?),
            _ if journal.allow_pdn(action, &obs) => {
                if let Err(error) = journal.ready_pdn(&obs) {
                    #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
                    if self.refused != Some(error) {
                        eprintln!("a22x-modemd: SIM2 IMS {action:?} waits ({error:?})");
                    }
                    self.refused = Some(error);
                    return Ok(Step::Blocked);
                }
                None
            }
            _ => return Ok(Step::Blocked),
        };
        let serial = journal.serial()?;
        if serial <= self.serial || serial > i64::MAX as u64 {
            return Err(Error::Stale);
        }
        self.serial = serial;
        let intent = Intent {
            binding: obs.binding,
            generation: obs.generation,
            serial,
            action,
        };
        let marker = journal.claim(intent, &obs).inspect_err(|err| {
            self.fault = !matches!(err, Error::InProgress | Error::Rejected | Error::Stale)
        })?;
        // Fail closed on any mismatch between the actual Work reservation
        // and this exact intent, including tag reuse across public rebinds.
        let lane = self.lane.as_mut().ok_or(Error::WrongState)?;
        lane.used[offset(action)] = true;
        let issued = lane
            .machine
            .issue(obs.binding, serial, now_ns, sample, action);
        if issued != Ok(intent)
            || marker.owner != obs.binding
            || marker.tag <= self.tag
            || !marker.matches_serial(serial)
        {
            self.fault = true;
            journal.finish(intent, marker, &obs, Outcome::Unknown)?;
            return Err(Error::Stale);
        }
        self.tag = marker.tag;
        self.last_exit = None;
        self.last_action = Some(action);
        self.pending = Some(Pending {
            intent,
            marker,
            key: None,
            before: obs,
            expires: now_ns + LIMIT_NS,
        });
        self.wake = Some(now_ns + POLL_NS);
        let submitted = match image {
            Some(file) => launch.submit(file).map(|child| self.process = Some(child)),
            None => return self.hand_over(journal),
        };
        if let Err(_error) = submitted {
            #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
            eprintln!("a22x-modemd: SIM2 IMS {action:?} not submitted ({_error:?})");
            return self.finish(journal, Outcome::Unknown);
        }
        Ok(Step::Submitted)
    }
}

/// Keep this owner for the entire MM lifetime, including SIM2 rebinds.
/// While holds() is true do not admit a competing worker or new action.
/// Feed fresh coherent observations even on pending turns. On observation
/// errors call interrupt before returning control to the scheduler.
#[derive(Default)]
pub(crate) struct Interface(State<Child>);
impl Interface {
    pub(crate) fn turn(
        &mut self,
        now_ns: u64,
        current: Option<Observation>,
        profile: &Profile,
        journal: &mut impl Journal,
    ) -> Result<Step> {
        self.0.turn(now_ns, current, profile, journal)
    }
    pub(crate) fn idle(&self) -> bool {
        self.0.idle()
    }
    pub(crate) fn fault(&self) -> bool {
        self.0.fault
    }
    pub(crate) fn deadline_ns(&self) -> Option<u64> {
        self.0.wake
    }
    pub(crate) fn holds(&self, binding: Binding) -> bool {
        binding.slot == Slot::Two && !self.idle()
    }
    pub(crate) fn last_exit(&self) -> Option<Exit> {
        self.0.last_exit
    }
    #[cfg(all(feature = "service", not(test)))]
    pub(crate) fn last_action(&self) -> Option<Action> {
        self.0.last_action
    }
    pub(crate) fn interrupt(&mut self, journal: &mut impl Journal) -> Result<()> {
        self.0.interrupt(journal)
    }
}

#[cfg(test)]
mod tests {
    //! All inputs are generated in memory. No real files, network resources,
    //! programs, services, clocks, interfaces, PDN submissions or bus.
    use super::*;

    #[test]
    fn the_first_command_waits_for_a_steady_registration() {
        let state = |ps| iface::Sample {
            generation: Generation {
                run_ns: 1,
                epoch: 1,
                card_event: 1,
            },
            sim_ready: true,
            ps_act: 33,
            ps,
            helper_running: false,
            link: iface::Link::Missing,
        };
        let mut seen = None;
        // First sight: the whole wait is ahead.
        assert_eq!(steady(&mut seen, state(2), 10, 4), Some(14));
        assert_eq!(steady(&mut seen, state(2), 13, 4), Some(14));
        // A changed state starts it again.
        assert_eq!(steady(&mut seen, state(6), 13, 4), Some(17));
        assert_eq!(steady(&mut seen, state(6), 17, 4), None);
        // No wait asked: never unsteady.
        assert_eq!(steady(&mut None, state(6), 17, 0), None);
    }
    use std::{cell::RefCell, collections::VecDeque, rc::Rc};

    fn ip(iid: u16) -> Ipv6Addr {
        Ipv6Addr::new(0x2001, 0xdb8, 0, 1, 0, 0, 0, iid)
    }
    fn local(iid: u16) -> Ipv6Addr {
        Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, iid)
    }
    fn row(slot: Slot, address: Ipv6Addr, scope: u8, flags: u8) -> String {
        format!(
            "{:032x} {:02x} 40 {scope:02x} {flags:02x}    {}\n",
            u128::from(address),
            slot.number(),
            name(slot)
        )
    }
    fn header(slot: Slot) -> Link {
        let id = u16::from(slot.number());
        let alias = format!("{} {} {}\n", local(id), ip(id + 4), ip(id + 8));
        Link::header(slot, (1, 2), format!("{id}\n").as_bytes(), alias.as_bytes()).unwrap()
    }
    fn rows(slot: Slot) -> String {
        let id = u16::from(slot.number());
        row(slot, local(id), 0x20, 128) + &row(slot, ip(id), 0, 0)
    }
    fn observe(ready: bool) -> Observation {
        let base = header(Slot::Two);
        let link = if ready {
            base.clone()
                .sample(rows(Slot::Two).as_bytes(), &base)
                .unwrap()
        } else {
            base
        };
        Observation {
            binding: Binding {
                slot: Slot::Two,
                generation: 1,
            },
            generation: Generation {
                run_ns: 1,
                epoch: 1,
                card_event: 1,
            },
            sim_ready: true,
            ps: 2,
            ps_act: 33,
            link: Some(link),
        }
    }

    #[test]
    fn sessions_require_selected_interface_and_matching_link_local() {
        let text = rows(Slot::Two) + &rows(Slot::One);
        for slot in Slot::ALL {
            let h = header(slot);
            let parse = |s: &str| h.clone().sample(s.as_bytes(), &h);
            let id = u16::from(slot.number());
            let session = parse(&text).unwrap().session().unwrap();
            assert!(
                session.local() == ip(id)
                    && session.primary() == ip(id + 4)
                    && session.backup() == Some(ip(id + 8))
            );
            let other = if slot == Slot::Two {
                Slot::One
            } else {
                Slot::Two
            };
            assert!(parse(&rows(other)).unwrap().session().is_none());
            assert!(parse(&row(slot, ip(id), 0, 0)).unwrap().session().is_none());
            let other_scope = row(slot, local(id), libc::RT_SCOPE_LINK, 128);
            assert!(parse(&(other_scope + &row(slot, ip(id), 0, 0)))
                .unwrap()
                .session()
                .is_none());
            let link = row(slot, local(id), 0x20, 128);
            for flag in [0x01, 0x04, 0x08, 0x20, 0x40, 0x80] {
                assert!(parse(&(link.clone() + &row(slot, ip(id), 0, flag)))
                    .unwrap()
                    .session()
                    .is_none())
            }
            assert!(parse(&(link + &row(slot, ip(id + 1), 0, 0)))
                .unwrap()
                .session()
                .is_none());
            assert!(parse(&(text.clone() + &row(slot, ip(id), 0, 0))).is_err());
        }
    }

    #[test]
    fn reject_changed_alias_ifindex_inode_and_truncated_snapshot() {
        let base = header(Slot::Two);
        let raw = rows(Slot::Two);
        for field in 0..5 {
            let mut other = base.clone();
            match field {
                0 => other.index += 1,
                1 => other.dir.0 += 1,
                2 => other.dir.1 += 1,
                3 => other.alias = None,
                _ => other.alias.as_mut().unwrap().bytes[0] ^= 1,
            }
            assert!(!base.same_owner(&other));
            assert!(matches!(
                base.clone().sample(raw.as_bytes(), &other),
                Err(Error::Stale)
            ));
        }
        let parse = |data: &[u8]| base.clone().sample(data, &base);
        assert!(parse(&raw.as_bytes()[..raw.len() - 1]).is_err());
        assert!(parse(&vec![0; MAX_INET6 + 1]).is_err());
        assert!(parse(raw.replace(" 02 ", " 03 ").as_bytes()).is_err());
        assert!(parse(b"\xff\n").is_err());
        for v in [
            b"01\n".as_slice(),
            b"0\n",
            b"1",
            b"9\n\n",
            b"-1\n",
            b"2147483648\n",
        ] {
            assert!(index(v).is_err())
        }
        for v in [
            b"\xff\n".as_slice(),
            b"bad alias row\n",
            b"one\n",
            b"one two three four\n",
        ] {
            assert!(Alias::parse(v).is_err())
        }
        assert!(Alias::parse(&vec![1; MAX_ALIAS + 1]).is_err());
        assert!(Alias::parse(b"").unwrap().is_none());
    }

    #[derive(Debug, Clone, Copy, Eq, PartialEq)]
    enum Event {
        Open,
        Serial,
        Claim(Action),
        Submit,
        Poll,
        Cancel,
        Pdn(Action),
        Verdict,
        Finish(Outcome),
    }
    type Log = Rc<RefCell<Vec<Event>>>;
    struct JobStub {
        log: Log,
        results: VecDeque<Result<Option<Exit>>>,
    }
    impl Job for JobStub {
        fn poll(&mut self) -> Result<Option<Exit>> {
            self.log.borrow_mut().push(Event::Poll);
            self.results.pop_front().unwrap_or(Ok(None))
        }
        fn cancel(&mut self) {
            self.log.borrow_mut().push(Event::Cancel)
        }
    }
    struct Launcher {
        log: Log,
        results: VecDeque<Result<Option<Exit>>>,
        open_error: Option<Error>,
        submit_error: bool,
    }
    impl Launch for Launcher {
        type Program = usize;
        type Process = JobStub;
        fn open(&self) -> Result<usize> {
            self.log.borrow_mut().push(Event::Open);
            self.open_error.map_or(Ok(7), Err)
        }
        fn submit(&self, file: usize) -> Result<JobStub> {
            assert_eq!(file, 7);
            self.log.borrow_mut().push(Event::Submit);
            if self.submit_error {
                return Err(Error::Aborted);
            }
            Ok(JobStub {
                log: self.log.clone(),
                results: self.results.clone(),
            })
        }
    }
    #[derive(Default)]
    struct Gate {
        log: Log,
        serial: u64,
        tag: u64,
        reserved: Option<Attempt>,
        bad_marker: u8,
        refusal: Option<Error>,
        settle_error: bool,
        pdn: bool,
        port_busy: usize,
        verdict: Option<Outcome>,
    }
    impl Journal for Gate {
        fn serial(&mut self) -> Result<u64> {
            self.log.borrow_mut().push(Event::Serial);
            self.serial += 1;
            Ok(self.serial)
        }
        fn claim(&mut self, intent: Intent, obs: &Observation) -> Result<Attempt> {
            assert!(obs.binding == intent.binding && obs.generation == intent.generation);
            self.log.borrow_mut().push(Event::Claim(intent.action));
            if let Some(err) = self.refusal {
                return Err(err);
            }
            if self.reserved.is_some() {
                return Err(Error::InProgress);
            }
            self.tag += 1;
            let mut b = intent.binding;
            let mut serial = intent.serial;
            let mut tag = self.tag;
            let mut part = 0;
            match self.bad_marker {
                1 => b.slot = Slot::One,
                2 => b.generation += 1,
                3 => serial += 1,
                4 => part = 1,
                5 => tag = 0,
                6 => tag -= 1,
                _ => (),
            }
            let marker = Attempt::fixture(tag, b, serial, part);
            self.reserved = Some(marker);
            Ok(marker)
        }
        fn finish(
            &mut self,
            intent: Intent,
            marker: Attempt,
            obs: &Observation,
            outcome: Outcome,
        ) -> Result<()> {
            assert!(self.reserved == Some(marker) && obs.binding == intent.binding);
            self.log.borrow_mut().push(Event::Finish(outcome));
            if self.settle_error {
                return Err(Error::Aborted);
            }
            if outcome != Outcome::Unknown {
                self.reserved = None;
            }
            Ok(())
        }
        fn allow_pdn(&self, action: Action, _: &Observation) -> bool {
            assert!(matches!(action, Action::Define | Action::Activate));
            self.pdn
        }
        fn submit_pdn(&mut self, p: &mut Pending, _: &mut iface::Interface, _: u64) -> Result<()> {
            assert!(self.reserved == Some(p.marker) && self.pdn);
            if self.port_busy > 0 {
                self.port_busy -= 1;
                return Err(Error::InProgress);
            }
            self.log.borrow_mut().push(Event::Pdn(p.intent.action));
            Ok(())
        }
        fn poll_pdn(
            &mut self,
            p: &Pending,
            _: &mut iface::Interface,
            _: u64,
            _: &Observation,
        ) -> Result<Option<Outcome>> {
            assert!(self.reserved == Some(p.marker));
            self.log.borrow_mut().push(Event::Verdict);
            Ok(self.verdict)
        }
    }
    fn setup(code: Option<i32>) -> (State<JobStub>, Launcher, Gate) {
        let gate = Gate::default();
        let launch = Launcher {
            log: gate.log.clone(),
            results: VecDeque::from([Ok(Some(Exit::from_code(code)))]),
            open_error: None,
            submit_error: false,
        };
        (State::default(), launch, gate)
    }
    fn start(state: &mut State<JobStub>, launch: &Launcher, gate: &mut Gate) {
        assert_eq!(
            state.turn(0, Some(observe(false)), launch, gate),
            Ok(Step::Submitted)
        );
        assert_eq!(
            *gate.log.borrow(),
            [
                Event::Open,
                Event::Serial,
                Event::Claim(Action::Configure),
                Event::Submit
            ]
        );
        assert!(!state.idle());
    }

    #[test]
    fn stable_success_requires_post_read_and_obeys_wakeup() {
        let (mut owner, mut launch, mut gate) = setup(Some(0));
        launch.results.push_front(Ok(None));
        start(&mut owner, &launch, &mut gate);
        for n in 1..POLL_NS.min(9) {
            assert_eq!(
                owner.turn(n, Some(observe(false)), &launch, &mut gate),
                Ok(Step::Pending)
            )
        }
        assert_eq!(gate.log.borrow().len(), 4);
        assert_eq!(owner.wake, Some(POLL_NS));
        assert_eq!(
            owner.turn(POLL_NS, Some(observe(false)), &launch, &mut gate),
            Ok(Step::Pending)
        );
        assert_eq!(owner.wake, Some(2 * POLL_NS));
        assert_eq!(
            owner.turn(2 * POLL_NS, Some(observe(true)), &launch, &mut gate),
            Ok(Step::Finished(Outcome::Confirmed))
        );
        assert_eq!(
            owner.turn(3 * POLL_NS, Some(observe(true)), &launch, &mut gate),
            Ok(Step::Ready)
        );
        assert_eq!(
            gate.log.borrow()[4..],
            [Event::Poll, Event::Poll, Event::Finish(Outcome::Confirmed)]
        );
        assert!(owner.idle() && owner.wake.is_none() && gate.reserved.is_none());
        let mut changed = observe(true);
        changed.link.as_mut().unwrap().index += 1;
        assert_eq!(
            owner.turn(4 * POLL_NS, Some(changed), &launch, &mut gate),
            Ok(Step::Blocked)
        );
        assert_eq!(
            owner.turn(2 * LIMIT_NS, Some(observe(false)), &launch, &mut gate),
            Ok(Step::Blocked)
        );
        assert_eq!(gate.log.borrow().len(), 7);
    }

    #[test]
    fn distinguish_each_exit_and_repeat_only_a_refused_setup() {
        for (code, exit, outcome) in [
            (Some(0), Exit::Success, Outcome::Rejected),
            (Some(64), Exit::Usage, Outcome::Rejected),
            (Some(69), Exit::Unavailable, Outcome::Rejected),
            (Some(73), Exit::Busy, Outcome::Rejected),
            (Some(75), Exit::Uncertain, Outcome::Unknown),
            (Some(7), Exit::Unexpected, Outcome::Unknown),
            (None, Exit::Unexpected, Outcome::Unknown),
        ] {
            let (mut owner, launch, mut gate) = setup(code);
            start(&mut owner, &launch, &mut gate);
            assert_eq!(
                owner.turn(POLL_NS, Some(observe(false)), &launch, &mut gate),
                Ok(Step::Finished(outcome))
            );
            assert_eq!(owner.last_exit, Some(exit));
            assert_eq!(owner.fault, outcome == Outcome::Unknown);
            assert_eq!(gate.reserved.is_some(), owner.fault);
            assert_eq!(
                gate.log.borrow()[4..],
                [Event::Poll, Event::Finish(outcome)]
            );
            let again = outcome == Outcome::Rejected;
            for (at, step) in [
                (2 * POLL_NS, Step::Blocked),
                (
                    2 * LIMIT_NS,
                    if again {
                        Step::Submitted
                    } else {
                        Step::Blocked
                    },
                ),
            ] {
                assert_eq!(
                    owner.turn(at, Some(observe(false)), &launch, &mut gate),
                    Ok(step)
                );
            }
        }
    }

    #[test]
    fn all_generation_and_link_changes_interrupt_the_exact_claim_once() {
        for field in 0..13 {
            let (mut owner, launch, mut gate) = setup(Some(0));
            start(&mut owner, &launch, &mut gate);
            let mut next = observe(true);
            // The radio of the same card may move. The deadline decides.
            let radio = matches!(field, 5 | 6 | 7 | 12);
            match field {
                0 => next.binding.slot = Slot::One,
                1 => next.binding.generation += 1,
                2 => next.generation.epoch += 1,
                3 => next.generation.run_ns += 1,
                4 => next.generation.card_event += 1,
                5 => next.ps = 0,
                6 => next.ps_act = 0,
                7 => next.sim_ready = false,
                8 => next.link = None,
                9 => next.link.as_mut().unwrap().dir.1 += 1,
                10 => next.link.as_mut().unwrap().index += 1,
                11 => next.link.as_mut().unwrap().alias = None,
                _ => (),
            }
            let next = (field != 12).then_some(next);
            if radio {
                let pending = owner.turn(1, next.clone(), &launch, &mut gate);
                assert_eq!(pending, Ok(Step::Pending));
                assert_eq!(gate.log.borrow().len(), 4);
            }
            let at = if radio { 1 + LIMIT_NS } else { 1 };
            assert_eq!(
                owner.turn(at, next, &launch, &mut gate),
                Ok(Step::Finished(Outcome::Unknown))
            );
            assert_eq!(
                gate.log.borrow()[4..],
                [Event::Cancel, Event::Finish(Outcome::Unknown)]
            );
            assert_eq!(
                owner.turn(at + 2 * POLL_NS, Some(observe(true)), &launch, &mut gate),
                Ok(Step::Blocked)
            );
            assert_eq!(gate.log.borrow()[6..], [Event::Poll]);
            assert!(owner.fault && gate.reserved.is_some() && owner.process.is_none());
        }
    }
    #[test]
    fn preconditions_and_competing_clients_cannot_create_an_extra_process() {
        let (mut owner, mut launch, mut gate) = setup(Some(0));
        for n in 0..7 {
            let mut denied = observe(false);
            match n {
                0 => denied.binding.slot = Slot::One,
                1 => denied.sim_ready = false,
                2 => denied.ps = 1,
                3 => denied.ps_act = 0,
                4 => denied.generation.epoch = 0,
                5 => denied.generation.run_ns = u64::MAX,
                _ => denied.link = Some(header(Slot::One)),
            }
            assert!(matches!(
                owner.turn(0, Some(denied), &launch, &mut gate),
                Ok(Step::Idle) | Err(Error::Stale)
            ));
        }
        assert!(gate.log.borrow().is_empty());
        launch.open_error = Some(Error::InProgress);
        assert_eq!(
            owner.turn(0, Some(observe(false)), &launch, &mut gate),
            Err(Error::InProgress)
        );
        assert_eq!(*gate.log.borrow(), [Event::Open]);
        launch.open_error = None;
        assert_eq!(
            owner.turn(0, Some(observe(false)), &launch, &mut gate),
            Ok(Step::Submitted)
        );
        let mut competitor = State::default();
        assert_eq!(
            competitor.turn(0, Some(observe(false)), &launch, &mut gate),
            Err(Error::InProgress)
        );
        assert!(competitor.idle());
        assert_eq!(
            gate.log
                .borrow()
                .iter()
                .filter(|v| **v == Event::Submit)
                .count(),
            1
        );
        assert_eq!(
            owner.turn(POLL_NS, Some(observe(true)), &launch, &mut gate),
            Ok(Step::Finished(Outcome::Confirmed))
        );
        assert!(gate.reserved.is_none());
    }

    #[test]
    fn marker_and_owner_mismatch_stop_before_handoff() {
        for n in 1..=5 {
            let (mut owner, launch, mut gate) = setup(Some(0));
            gate.bad_marker = n;
            assert_eq!(
                owner.turn(0, Some(observe(false)), &launch, &mut gate),
                Err(Error::Stale)
            );
            assert!(owner.fault && gate.reserved.is_some());
            assert_eq!(
                owner.turn(1, Some(observe(false)), &launch, &mut gate),
                Ok(Step::Blocked)
            );
            assert_eq!(
                *gate.log.borrow(),
                [
                    Event::Open,
                    Event::Serial,
                    Event::Claim(Action::Configure),
                    Event::Finish(Outcome::Unknown)
                ]
            );
        }
        let (mut owner, launch, mut gate) = setup(Some(0));
        gate.refusal = Some(Error::Aborted);
        assert_eq!(
            owner.turn(0, Some(observe(false)), &launch, &mut gate),
            Err(Error::Aborted)
        );
        assert_eq!(
            owner.turn(1, Some(observe(false)), &launch, &mut gate),
            Ok(Step::Blocked)
        );
        assert!(owner.fault && !gate.log.borrow().contains(&Event::Submit));
    }

    #[test]
    fn all_uncertain_boundaries_block_without_replaying() {
        for n in 0..6 {
            let (mut owner, mut launch, mut gate) = setup(Some(0));
            match n {
                0 => launch.submit_error = true,
                1 => launch.results.push_front(Err(Error::Protocol)),
                2 => gate.settle_error = true,
                _ => (),
            }
            let mut result = owner.turn(1, Some(observe(false)), &launch, &mut gate);
            if n > 0 {
                assert_eq!(result, Ok(Step::Submitted));
                match n {
                    3 => result = owner.turn(1 + LIMIT_NS, Some(observe(true)), &launch, &mut gate),
                    4 => result = owner.turn(0, Some(observe(true)), &launch, &mut gate),
                    5 => {
                        owner.interrupt(&mut gate).unwrap();
                        owner.interrupt(&mut gate).unwrap()
                    }
                    _ => result = owner.turn(POLL_NS + 1, Some(observe(true)), &launch, &mut gate),
                }
            }
            match n {
                2 => assert_eq!(result, Err(Error::Aborted)),
                4 => assert_eq!(result, Err(Error::Stale)),
                5 => (),
                _ => assert_eq!(result, Ok(Step::Finished(Outcome::Unknown))),
            }
            assert!(owner.fault && gate.reserved.is_some());
            let mut new = observe(false);
            new.binding.generation += 1;
            new.generation.epoch += 1;
            assert_eq!(
                owner.turn(2 * LIMIT_NS, Some(new), &launch, &mut gate),
                Ok(Step::Blocked)
            );
            let log = gate.log.borrow();
            assert_eq!(log.iter().filter(|v| **v == Event::Submit).count(), 1);
            assert_eq!(
                log.iter().filter(|v| matches!(v, Event::Finish(_))).count(),
                1
            );
            assert!(log.iter().filter(|v| **v == Event::Cancel).count() <= 1);
        }
    }

    #[test]
    fn once_per_generation_across_public_rebind_and_monotonic_serial_and_tag() {
        for failure in 0..=2 {
            let (mut owner, launch, mut gate) = setup(Some(69));
            start(&mut owner, &launch, &mut gate);
            assert_eq!(
                owner.turn(POLL_NS, Some(observe(false)), &launch, &mut gate),
                Ok(Step::Finished(Outcome::Rejected))
            );
            let mut new = observe(false);
            assert_eq!(
                owner.turn(2 * POLL_NS, Some(new.clone()), &launch, &mut gate),
                Ok(Step::Blocked)
            );
            new.binding.generation += 1;
            // A new public binding of the same card, without service.
            let mut away = new.clone();
            away.ps = 0;
            assert_eq!(
                owner.turn(3 * POLL_NS, Some(away), &launch, &mut gate),
                Ok(Step::Idle)
            );
            new.generation.card_event += 1;
            assert_eq!(
                owner.turn(2 * LIMIT_NS, Some(new.clone()), &launch, &mut gate),
                Err(Error::Stale)
            );
            new.binding.generation += 1;
            if failure == 1 {
                gate.serial = 0;
            }
            if failure == 2 {
                gate.bad_marker = 6;
            }
            let step = owner.turn(2 * LIMIT_NS, Some(new), &launch, &mut gate);
            if failure == 0 {
                assert_eq!(step, Ok(Step::Submitted));
            } else {
                assert_eq!(step, Err(Error::Stale));
                assert_eq!(
                    gate.log
                        .borrow()
                        .iter()
                        .filter(|v| **v == Event::Submit)
                        .count(),
                    1
                );
            }
        }
    }

    #[test]
    fn pdn_requires_separate_permission_for_every_action_and_exact_completion() {
        let (mut owner, launch, mut gate) = setup(Some(0));
        let mut absent = observe(false);
        absent.link = None;
        assert_eq!(
            owner.turn(0, Some(absent.clone()), &launch, &mut gate),
            Ok(Step::Blocked)
        );
        assert!(gate.log.borrow().is_empty());
        gate.pdn = true;
        assert_eq!(
            owner.turn(1, Some(absent.clone()), &launch, &mut gate),
            Ok(Step::Submitted)
        );
        assert_eq!(
            owner.turn(1 + POLL_NS, Some(absent.clone()), &launch, &mut gate),
            Ok(Step::Pending)
        );
        gate.verdict = Some(Outcome::Confirmed);
        assert_eq!(
            owner.turn(1 + 2 * POLL_NS, Some(absent.clone()), &launch, &mut gate),
            Ok(Step::Finished(Outcome::Confirmed))
        );
        gate.pdn = false;
        assert_eq!(
            owner.turn(3 * POLL_NS, Some(absent.clone()), &launch, &mut gate),
            Ok(Step::Blocked)
        );
        gate.pdn = true;
        assert_eq!(
            owner.turn(4 * POLL_NS, Some(absent.clone()), &launch, &mut gate),
            Ok(Step::Submitted)
        );
        assert_eq!(
            owner.turn(5 * POLL_NS, Some(observe(false)), &launch, &mut gate),
            Ok(Step::Finished(Outcome::Confirmed))
        );
        assert_eq!(
            owner.turn(6 * POLL_NS, Some(observe(false)), &launch, &mut gate),
            Ok(Step::Submitted)
        );
        assert_eq!(
            gate.log
                .borrow()
                .iter()
                .filter(|e| matches!(e, Event::Pdn(_)))
                .copied()
                .collect::<Vec<_>>(),
            [Event::Pdn(Action::Define), Event::Pdn(Action::Activate)]
        );
        assert_eq!(
            gate.log
                .borrow()
                .iter()
                .filter(|v| **v == Event::Open)
                .count(),
            1
        );
    }

    #[test]
    fn a_busy_port_delays_the_claimed_command_until_the_deadline() {
        let (mut owner, launch, mut gate) = setup(None);
        let mut absent = observe(false);
        absent.link = None;
        gate.pdn = true;
        gate.port_busy = 2;
        for at in [0, POLL_NS, 2 * POLL_NS] {
            assert_eq!(
                owner.turn(at, Some(absent.clone()), &launch, &mut gate),
                Ok(Step::Pending)
            );
        }
        assert_eq!(
            gate.log.borrow()[..],
            [
                Event::Serial,
                Event::Claim(Action::Define),
                Event::Pdn(Action::Define)
            ]
        );
        gate.verdict = Some(Outcome::Confirmed);
        assert_eq!(
            owner.turn(3 * POLL_NS, Some(absent.clone()), &launch, &mut gate),
            Ok(Step::Finished(Outcome::Confirmed))
        );
        assert!(!owner.fault);

        let (mut owner, launch, mut gate) = setup(None);
        gate.pdn = true;
        gate.port_busy = usize::MAX;
        for at in [0, POLL_NS] {
            assert_eq!(
                owner.turn(at, Some(absent.clone()), &launch, &mut gate),
                Ok(Step::Pending)
            );
        }
        assert_eq!(
            owner.turn(LIMIT_NS, Some(absent), &launch, &mut gate),
            Ok(Step::Finished(Outcome::Unknown))
        );
        assert!(!gate.log.borrow().contains(&Event::Pdn(Action::Define)));
    }

    #[test]
    fn lost_eligibility_revokes_unissued_activation() {
        let (mut owner, launch, mut gate) = setup(None);
        let mut absent = observe(false);
        absent.link = None;
        gate.pdn = true;
        gate.verdict = Some(Outcome::Confirmed);
        assert_eq!(
            owner.turn(0, Some(absent.clone()), &launch, &mut gate),
            Ok(Step::Submitted)
        );
        assert_eq!(
            owner.turn(POLL_NS, Some(absent.clone()), &launch, &mut gate),
            Ok(Step::Finished(Outcome::Confirmed))
        );
        assert_eq!(
            owner.turn(2 * POLL_NS, None, &launch, &mut gate),
            Ok(Step::Idle)
        );
        assert_eq!(
            owner.turn(4 * LIMIT_NS, Some(absent), &launch, &mut gate),
            Ok(Step::Blocked)
        );
        assert!(!gate.log.borrow().contains(&Event::Pdn(Action::Activate)));
    }

    #[test]
    fn invalid_sample_or_clock_revokes_activation_before_returning_error() {
        for field in 0..3 {
            let (mut owner, launch, mut gate) = setup(None);
            let mut absent = observe(false);
            absent.link = None;
            gate.pdn = true;
            gate.verdict = Some(Outcome::Confirmed);
            assert_eq!(
                owner.turn(0, Some(absent.clone()), &launch, &mut gate),
                Ok(Step::Submitted)
            );
            assert_eq!(
                owner.turn(POLL_NS, Some(absent.clone()), &launch, &mut gate),
                Ok(Step::Finished(Outcome::Confirmed))
            );
            let mut invalid = absent.clone();
            let mut now = 2 * POLL_NS;
            match field {
                0 => invalid.generation.epoch = 0,
                1 => invalid.generation.epoch += 1,
                _ => now = 1,
            }
            assert_eq!(
                owner.turn(now, Some(invalid), &launch, &mut gate),
                Err(Error::Stale)
            );
            assert_eq!(
                owner.turn(4 * LIMIT_NS, Some(absent), &launch, &mut gate),
                Ok(Step::Blocked)
            );
            assert!(!gate.log.borrow().contains(&Event::Pdn(Action::Activate)));
        }
    }

    #[test]
    fn an_unknown_pdn_result_keeps_its_marker_and_blocks_both_followups() {
        let (mut owner, launch, mut gate) = setup(Some(0));
        gate.pdn = true;
        gate.verdict = Some(Outcome::Unknown);
        let mut absent = observe(false);
        absent.link = None;
        assert_eq!(
            owner.turn(0, Some(absent.clone()), &launch, &mut gate),
            Ok(Step::Submitted)
        );
        assert_eq!(
            owner.turn(POLL_NS, Some(absent.clone()), &launch, &mut gate),
            Ok(Step::Finished(Outcome::Unknown))
        );
        assert_eq!(
            owner.turn(2 * POLL_NS, Some(absent), &launch, &mut gate),
            Ok(Step::Blocked)
        );
        assert_eq!(
            owner.turn(4 * LIMIT_NS, Some(observe(false)), &launch, &mut gate),
            Ok(Step::Blocked)
        );
        assert!(gate.reserved.is_some() && owner.fault);
        assert_eq!(
            *gate.log.borrow(),
            [
                Event::Serial,
                Event::Claim(Action::Define),
                Event::Pdn(Action::Define),
                Event::Verdict,
                Event::Finish(Outcome::Unknown)
            ]
        );
    }
}
