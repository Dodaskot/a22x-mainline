//! SIM2 IMS interface ownership. The enclosing MM owns current radio proof,
//! Work serials, durable claims, and settlement. Neither time nor process
//! exit alone can authorize re-entry. No address or alias is logged.
//! The one timed run is a renewal of the route lifetimes of a proven
//! configuration, under the same observation (see Renewal).
use super::{rt, Binding, Error, Result};
use crate::{admission::service::Profile, transport::Attempt};
use a22x_ims_access::sip::address;
#[path = "ims_iface_complete.rs"]
mod complete;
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
const MAX_ROUTES: usize = 256 * 1024;
/// RTF_UP and RTF_EXPIRES from linux/ipv6_route.h, RTF_GATEWAY too.
const RTF_UP: u32 = 0x0001;
const RTF_GATEWAY: u32 = 0x0002;
const RTF_EXPIRES: u32 = 0x0040_0000;
const POLL_NS: u64 = 100_000_000;
const LIMIT_NS: u64 = 20_000_000_000;

fn name(slot: Slot) -> &'static str {
    match slot {
        Slot::One => "a22x1",
        Slot::Two => "a22x2",
    }
}

/// The module has opened an IMS session of this SIM since the modem started.
pub(crate) fn opened(slot: Slot) -> bool {
    Path::new("/sys/class/net").join(name(slot)).exists()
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
        if text.starts_with("v4=") {
            let (local, peers) = address::v4_session(text).ok_or(Error::Protocol)?;
            return Ok(Some(Self {
                bytes: raw.into(),
                local,
                peers: [peers.first().copied(), peers.get(1).copied()],
            }));
        }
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
#[derive(Clone)]
pub(crate) struct Link {
    slot: Slot,
    dir: (u64, u64),
    index: u32,
    alias: Option<Alias>,
    session: Option<Session>,
    /// Advisory route proof: every P-CSCF of the alias has its own
    /// expiring /128 host route with the helper's metric on this very
    /// interface. Only read along with a usable session. It is a hint for
    /// the renewal and nothing else: never part of the identity of a link,
    /// never a condition of readiness, and an unreadable or unexpected
    /// /proc/net/ipv6_route only means "not seen" (live 19.12: an error
    /// here reached the journal's finishing check, aborted the IMS step
    /// and ended the daemon with 73).
    routed: bool,
}
impl PartialEq for Link {
    fn eq(&self, other: &Self) -> bool {
        self.same_owner(other) && self.session == other.session
    }
}
impl Eq for Link {}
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
    /// A usable session whose P-CSCF routes were all seen in place.
    pub(crate) fn routed(&self) -> bool {
        self.session.is_some() && self.routed
    }
    /// The same interface, alias and session, whatever its routes.
    fn same_session(&self, other: &Self) -> bool {
        self.same_owner(other) && self.session.is_some() && self.session == other.session
    }
    pub(crate) fn same_owner(&self, other: &Self) -> bool {
        self.slot == other.slot
            && self.dir == other.dir
            && self.index == other.index
            && self.alias == other.alias
    }
    /// The same link with its route proof, as after its configuration.
    #[cfg(test)]
    pub(crate) fn with_routes(mut self) -> Self {
        self.routed = true;
        self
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
            routed: false,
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
            let v4 = first.is_v4();
            let bytes = if v4 {
                read_bound(Path::new("/proc/net/route"), MAX_ROUTES)?
            } else {
                read_bound(Path::new("/proc/net/if_inet6"), MAX_INET6)?
            };
            let current = File::open(&path).map_err(|_| Error::Stale)?;
            let second = Self::from_dir(slot, &current)?;
            if v4 {
                return Ok(Some(first.sample_v4(&bytes, &second)?));
            }
            let link = first.sample(&bytes, &second)?;
            // Best effort, outside the identity bracket: see `routed`.
            let routes = link
                .session
                .and_then(|_| read_bound(Path::new("/proc/net/ipv6_route"), MAX_ROUTES).ok());
            Some(link.route(routes.as_deref()))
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
    fn is_v4(&self) -> bool {
        self.alias
            .as_ref()
            .is_some_and(|a| address::ipv4(a.local).is_some())
    }

    /// The helper adds the address of the session first and then a host route
    /// to each proxy, which names that address as its source. The kernel drops
    /// such a route together with the address, so all routes prove both.
    fn sample_v4(mut self, raw: &[u8], after: &Self) -> Result<Self> {
        if !self.same_owner(after) {
            return Err(Error::Stale);
        }
        let alias = self.alias.as_ref().ok_or(Error::Protocol)?;
        let text = std::str::from_utf8(raw).map_err(|_| Error::Protocol)?;
        let mut found = [false; 2];
        for row in text.lines().skip(1) {
            let mut fields = row.split_ascii_whitespace();
            let [Some(dev), Some(to), Some(hop), Some(flags), Some(_), Some(_), Some(metric), Some(mask)] =
                std::array::from_fn(|_| fields.next())
            else {
                continue;
            };
            let on_link = dev == name(self.slot)
                && hop == "00000000"
                && mask == "FFFFFFFF"
                && metric.parse() == Ok(address::route_metric(self.index))
                && hex(flags, 4..=4).is_ok_and(|f| f & (RTF_UP | RTF_GATEWAY) == RTF_UP);
            let Some(to) = hex(to, 8..=8).ok().filter(|_| on_link) else {
                continue;
            };
            // Printed as the number which this CPU sees in the four bytes.
            let to = std::net::Ipv4Addr::from(to.to_ne_bytes()).to_ipv6_mapped();
            for (seen, peer) in found.iter_mut().zip(alias.peers) {
                *seen |= peer == Some(to);
            }
        }
        let all = found
            .into_iter()
            .zip(alias.peers)
            .all(|(seen, peer)| seen || peer.is_none());
        let primary = alias.peers[0].ok_or(Error::Protocol)?;
        if all {
            self.session =
                Some(Session::new(alias.local, primary, alias.peers[1]).ok_or(Error::Protocol)?);
        }
        self.routed = all;
        Ok(self)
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

impl Link {
    /// Read the advisory route proof out of /proc/net/ipv6_route. Without
    /// a usable session there is nothing to prove. Never an error: an
    /// unreadable file, a row of another layout (a kernel prints e.g. no
    /// device for some routes) or an unknown format is just "not seen".
    fn route(mut self, raw: Option<&[u8]>) -> Self {
        self.routed = false;
        let Some(alias) = self.alias.as_ref().filter(|_| self.session.is_some()) else {
            return self;
        };
        let Some(text) = raw
            .filter(|raw| raw.len() <= MAX_ROUTES)
            .and_then(|raw| std::str::from_utf8(raw).ok())
        else {
            return self;
        };
        let address = |field: &str| {
            (field.len() == 32 && field.bytes().all(|c| c.is_ascii_hexdigit()))
                .then(|| u128::from_str_radix(field, 16).ok().map(Ipv6Addr::from))
                .flatten()
        };
        let number = |field: &str, len: usize| hex(field, len..=len).ok();
        let mut found = [false; 2];
        for row in text.lines() {
            let mut fields = row.split_ascii_whitespace();
            let [Some(dst), Some(plen), Some(src), Some(src_plen), Some(hop), Some(metric), Some(_), Some(_), Some(flags), Some(dev)] =
                std::array::from_fn(|_| fields.next())
            else {
                continue;
            };
            if fields.next().is_some() || dev != name(self.slot) {
                continue;
            }
            let host = number(plen, 2) == Some(128)
                && address(src).is_some_and(|a| a.is_unspecified())
                && number(src_plen, 2) == Some(0)
                && address(hop).is_some_and(|a| a.is_unspecified())
                // The private metric of a22x-ims-net. Protocol and source are not
                // printed here; the helper itself checks them.
                && number(metric, 8) == Some(address::route_metric(self.index));
            let expiring = number(flags, 8)
                .is_some_and(|f| f & (RTF_UP | RTF_EXPIRES | RTF_GATEWAY) == RTF_UP | RTF_EXPIRES);
            let Some(dst) = address(dst).filter(|_| host && expiring) else {
                continue;
            };
            for (seen, peer) in found.iter_mut().zip(alias.peers) {
                *seen |= peer == Some(dst);
            }
        }
        self.routed = found
            .into_iter()
            .zip(alias.peers)
            .all(|(seen, peer)| seen || peer.is_none());
        self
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
    /// Number of the last configured CID6, now proven closed by the owner.
    pub(crate) closed: Option<u32>,
    /// How many were closed before the one which is configured now.
    pub(crate) losses: Option<u32>,
    pub(crate) link: Option<Link>,
}
impl Observation {
    fn sample(&self) -> Result<iface::Sample> {
        let g = self.generation;
        if self.binding.slot != Slot::Two
            || self.link.as_ref().is_some_and(|l| l.slot() != Slot::Two)
            || self
                .closed
                .is_some_and(|n| n == 0 || n == u32::MAX || self.link.is_some())
            || [self.binding.generation, g.run_ns, g.epoch, g.card_event]
                .into_iter()
                .any(|v| v == 0 || v == u64::MAX)
        {
            return Err(Error::Stale);
        }
        let link = match self.link.as_ref() {
            // Readiness is the address. The routes are the helper's own
            // proof (exit 0) and the renewal's business, never a /proc
            // reading that a kernel may print differently.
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
            || (self.closed != observed.closed
                && !(action == Action::Activate
                    && observed.closed.is_some()
                    && self.closed.is_none()
                    && self.link.as_ref().is_some_and(Link::has_alias)))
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
    first: Option<&'a mut dyn FnMut() -> bool>,
    again: u32,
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

    /// No entry of an earlier step is open any more. Asked before another
    /// card may use the lane after a step without a known end.
    fn settled(&mut self) -> bool;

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
    /// No address in time, with every change of its own read back.
    Unfinished,
    Uncertain,
    Unexpected,
}
impl Exit {
    /// The helper has ended and does not know the state of the interface.
    /// Nothing runs on it again: only a new session starts from a link which
    /// the module has taken down.
    fn doubtful(self) -> bool {
        matches!(self, Self::Uncertain | Self::Unexpected)
    }

    fn from_code(code: Option<i32>) -> Self {
        match code {
            Some(0) => Self::Success,
            Some(64) => Self::Usage,
            Some(69) => Self::Unavailable,
            Some(73) => Self::Busy,
            Some(74) => Self::Unfinished,
            Some(75) => Self::Uncertain,
            _ => Self::Unexpected,
        }
    }
    fn outcome(self) -> Outcome {
        match self {
            Self::Success => Outcome::Confirmed,
            Self::Usage | Self::Unavailable | Self::Busy | Self::Unfinished => Outcome::Rejected,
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
    /// The admitted image stays pinned: a renewal runs the very same one.
    fn submit(&self, file: &Self::Program) -> Result<Self::Process>;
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
    fn submit(&self, image: &Program) -> Result<Child> {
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
            // Its few lines carry states and counters, never an address.
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|_| Error::Aborted)
    }
}

/// The helper bounds each P-CSCF route to at most 3600 s
/// (ims-net-native MAX_ROUTE_SECONDS). Renew at half of that.
const RENEW_NS: u64 = 1_800_000_000_000;
/// The least time between two renewals, whatever their result.
const RETRY_NS: u64 = 60_000_000_000;
/// While a renewal waits for the radio or the configuration path.
const RECHECK_NS: u64 = 1_000_000_000;

/// Keeps the routes of one proven configuration alive: the same card and
/// generation, the same interface, alias and session address. The helper
/// sets a bounded lifetime on every route and cannot watch them itself,
/// so the very same admitted image runs again before they would lapse,
/// or at once when they are found gone. It renews only what the helper
/// recognizes as exactly its own; nothing else is authorized by time.
/// Any change of card, generation, interface or session ends it, and the
/// routes then lapse by themselves.
struct Renewal<P> {
    binding: Binding,
    generation: Generation,
    link: Link,
    image: P,
    due: u64,
    not_before: u64,
    stopped: bool,
    /// This exact session has a positive helper exit, independently of
    /// whether the proc route hint was visible.
    verified: bool,
    /// The routes of this configuration have been seen in /proc. Only
    /// then is their absence there a reason to renew early: on a kernel
    /// that prints them otherwise, the schedule alone runs.
    seen: bool,
}
impl<P> Renewal<P> {
    fn covers(&self, obs: &Observation) -> bool {
        self.binding == obs.binding
            && self.generation == obs.generation
            && obs
                .link
                .as_ref()
                .is_some_and(|l| l.same_session(&self.link))
    }
}

struct Refresh<C> {
    child: C,
    before: Observation,
    expires: u64,
    cancelled: bool,
    /// A run of `complete`, not of a renewal.
    completes: bool,
}

/// What a renewal turn did. Only for the log and tests.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Renew {
    Idle,
    Waiting,
    Started,
    Renewed,
    /// A configuration which had ended without an address is complete.
    Completed,
    Retry,
    /// The session of this configuration never got an address. The owner
    /// closes it, so that a new one can be opened.
    Dead,
    /// Uncertain result, changed image or a lost deadline: no more
    /// renewals for this configuration.
    Stopped,
    /// The lane, generation, interface or session has changed.
    Ended,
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
    /// The steps were those of an earlier line with this very card. It was
    /// published anew in the middle of them, and nobody follows them up.
    inherited: bool,
    /// Present only between retirement of a proven session and the next
    /// confirmed activation. No other observation may issue either stage.
    reopening: Option<u32>,
    /// A successor can inherit the previous global address on the same
    /// netdev. Wait for Configure or Renew to verify it before starting SIP.
    verify_successor: bool,
    approved: Option<Link>,
    interrupted: bool,
    /// The configuration has ended, settled, without any address.
    dead: bool,
    /// What the modem last showed of this card, and since when.
    seen: Option<(iface::Sample, u64)>,
    accepted: Accepted,
}

/// How the network has taken the sessions of this card. When the data moves
/// from one SIM to the other, the modem changes 5G, registers the card anew
/// and ends its IMS session. The user can do that several times in a minute.
/// This is no refusal: after it the next session follows without the pauses
/// which grow to minutes. A network which refuses the connection or the
/// registration still has them.
#[derive(Default)]
struct Accepted {
    /// Since when the line has been registered in the open session.
    since: Option<u64>,
    /// How many sessions in a row have ended soon.
    short: usize,
    /// So many more may end before their registration.
    trust: u8,
}

/// A session of this length ends the row of short ones.
const SERVED_NS: u64 = 30_000_000_000;
/// From one request to the next in such a row. A network which registers the
/// line and drops it each time is not asked more often than that.
const SHORT_NS: [u64; 4] = [0, 10_000_000_000, 20_000_000_000, 30_000_000_000];
const TRUST: u8 = 2;

impl Accepted {
    fn registered(&mut self, now_ns: u64) {
        self.since.get_or_insert(now_ns);
        self.trust = TRUST;
    }

    /// The session has ended by itself: the pause, if it was accepted.
    fn ended(&mut self, now_ns: u64) -> Option<u64> {
        let since = self.since.take();
        if since.is_none() {
            self.trust = self.trust.checked_sub(1)?;
        }
        if since.is_some_and(|at| now_ns.saturating_sub(at) >= SERVED_NS) {
            self.short = 0;
            return Some(0);
        }
        self.short += 1;
        Some(SHORT_NS[(self.short - 1).min(SHORT_NS.len() - 1)])
    }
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

/// The pauses before the set-up begins again after a step in doubt.
const AGAIN_NS: [u64; 5] = [
    2_000_000_000,
    5_000_000_000,
    10_000_000_000,
    30_000_000_000,
    60_000_000_000,
];

/// What to do after a step in doubt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Recovery {
    /// It has just failed. The next attempt begins after this time.
    Paused {
        pause: u64,
    },
    Waiting,
    /// Have the module take the session down, and call again.
    Close,
    /// Everything begins again. What the modem may have been told of the
    /// last attempt is closed first.
    Anew {
        close: bool,
    },
}

struct State<C, P> {
    lane: Option<Lane>,
    pending: Option<Pending>,
    process: Option<C>,
    /// The image of the configuration in flight, for its renewals.
    image: Option<P>,
    renewal: Option<Renewal<P>>,
    completion: Option<complete::Completion<P>>,
    refresh: Option<Refresh<C>>,
    renew_wake: Option<u64>,
    renew_now: u64,
    fault: bool,
    now_ns: u64,
    wake: Option<u64>,
    last_exit: Option<Exit>,
    last_action: Option<Action>,
    refused: Option<Error>,
    /// The claimed command waits for a free port.
    unsent: bool,
    /// The session was closed for a new one, which follows at once.
    prompt: bool,
    /// A session was given up in doubt since the last good configuration.
    doubted: bool,
    /// A pause between two set-ups, with its end.
    pause: Option<u64>,
    /// How often all of this was forgotten, see `start_over`.
    again: u32,
    /// Something of the open attempt may have reached the modem.
    sent: bool,
    /// Steps of this card in a row which ended in doubt.
    failures: (Option<Generation>, usize),
    /// When the attempt after such a step begins.
    retry: Option<u64>,
    /// The module was told to close what the helper has left.
    closing: bool,
    serial: u64,
    tag: u64,
}

impl<C, P> Default for State<C, P> {
    fn default() -> Self {
        Self {
            lane: None,
            pending: None,
            process: None,
            image: None,
            renewal: None,
            completion: None,
            refresh: None,
            renew_wake: None,
            renew_now: 0,
            fault: false,
            now_ns: 0,
            wake: None,
            last_exit: None,
            last_action: None,
            refused: None,
            unsent: false,
            prompt: false,
            doubted: false,
            pause: None,
            again: 0,
            sent: false,
            failures: (None, 0),
            retry: None,
            closing: false,
            serial: 0,
            tag: 0,
        }
    }
}
impl<C: Job, P> State<C, P> {
    fn idle(&self) -> bool {
        // A fault stops every later step until `recover`, but occupies nothing.
        self.pending.is_none() && self.process.is_none()
    }

    /// Forget the session, its proofs and its doubts. The caller has had it
    /// closed in the modem. Not while a step is under way: its end counts.
    fn start_over(&mut self) -> bool {
        self.start_as(self.again.saturating_add(1))
    }

    fn start_as(&mut self, again: u32) -> bool {
        if !self.idle() {
            return false;
        }
        self.end_renewal();
        *self = Self {
            refresh: self.refresh.take(),
            now_ns: self.now_ns,
            last_action: self.last_action,
            again,
            failures: self.failures,
            serial: self.serial,
            tag: self.tag,
            ..Self::default()
        };
        true
    }

    /// A step without a known end is no answer of the network, so it never
    /// is the last one of this card: after a pause everything begins again.
    /// Call it on each turn on which the card and its network are there.
    fn recover(&mut self, at: u64, current: &Observation) -> Recovery {
        let Some(due) = self.retry else {
            let card = self.lane.as_ref().map(|l| l.generation);
            if self.failures.0 != card {
                self.failures = (card, 0);
            }
            return self.put_off(at);
        };
        if at < due || !self.idle() {
            return Recovery::Waiting;
        }
        if current.link.is_some() && self.last_action == Some(Action::Configure) {
            // Nobody knows what the helper left there. It has to be gone
            // before the next session, which takes the module a moment.
            self.closing = !self.closing;
            if !self.closing {
                return self.put_off(at);
            }
            self.sent = false;
            self.retry = Some(at.saturating_add(AGAIN_NS[0]));
            return Recovery::Close;
        }
        let close = self.sent && current.link.is_none();
        self.start_over();
        Recovery::Anew { close }
    }

    fn put_off(&mut self, at: u64) -> Recovery {
        let pause = AGAIN_NS[self.failures.1.min(AGAIN_NS.len() - 1)];
        self.failures.1 += 1;
        self.retry = Some(at.saturating_add(pause));
        Recovery::Paused { pause }
    }

    fn close_for_new(&mut self, at_once: bool) {
        self.prompt = at_once;
        if let Some(lane) = self.lane.as_mut() {
            // Nobody answers in it any more: that is no accepted session.
            lane.accepted = Accepted::default();
        }
    }

    /// The operator has registered this line in the open session.
    fn registered(&mut self, owner: Binding, now_ns: u64) {
        let lane = self.lane.as_mut().filter(|l| l.binding == owner);
        if let Some(lane) = lane.filter(|l| l.reopening.is_none()) {
            lane.accepted.registered(now_ns);
        }
    }

    /// There is a reason to wait which ends by itself or is not ours.
    fn excused(&self, at: u64) -> bool {
        !self.idle()
            || self.fault
            || self.pause.is_some_and(|until| until > at)
            || self.lane.as_ref().is_some_and(|l| l.machine.refused())
    }

    /// During the wait for a successor Define, the live owner may skip the
    /// journal turn. Renewal still sees that cut. Invalidate only the old
    /// stability interval, never the retry deadline or a claimed operation.
    fn check_reopening_cut(&mut self, now: u64, current: Option<&Observation>) {
        let Some(lane) = self
            .lane
            .as_mut()
            .filter(|l| l.reopening.is_some() && !l.used[offset(Action::Define)])
        else {
            return;
        };
        let same = current.is_some_and(|obs| {
            obs.binding == lane.binding
                && obs.closed == lane.reopening
                && lane.seen.is_some_and(|(old, _)| obs.sample() == Ok(old))
        });
        if !same {
            lane.seen = None;
        }
        // A busy turn after the one stability wake must not spin the owner.
        if !same || self.wake.is_some_and(|at| at <= now) {
            self.wake = None;
        }
    }

    fn revoke(&mut self) -> Result<()> {
        self.check_reopening_cut(self.now_ns, None);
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
        let mut inherited = false;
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
                if old.reopening.is_some() || old.verify_successor {
                    return Err(Error::Stale);
                }
                // A new public binding alone is no new physical generation.
                used = old.used;
                inherited = true;
                approved = old.approved.clone();
            } else if !newer(obs.generation, old.generation) {
                return Err(Error::Stale);
            } else {
                // Nothing of the card before belongs to this one.
                self.sent = false;
            }
        }
        Ok(self.lane.insert(Lane {
            machine: iface::Interface::new(obs.binding)?,
            binding: obs.binding,
            generation: obs.generation,
            used,
            inherited,
            reopening: None,
            verify_successor: false,
            approved,
            interrupted: false,
            dead: false,
            seen: None,
            accepted: Accepted::default(),
        }))
    }

    fn finish(&mut self, journal: &mut impl Journal, outcome: Outcome) -> Result<Step> {
        let pending = self.pending.take().ok_or(Error::WrongState)?;
        self.image = None;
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
        if pending.intent.action == Action::Activate
            && final_outcome == Outcome::Confirmed
            && lane.reopening.take().is_some()
        {
            lane.verify_successor = true;
            self.renewal = None;
            self.renew_wake = None;
        }
        if again {
            lane.used[offset(Action::Configure)] = false;
            lane.approved = None;
        } else {
            settled?;
        }
        self.fault = final_outcome == Outcome::Unknown;
        Ok(Step::Finished(final_outcome))
    }

    /// Another card than that of the last lane, with nothing left to reap.
    fn replaced(&self, current: Option<&Observation>) -> bool {
        self.idle()
            && self.lane.as_ref().zip(current).is_some_and(|(old, obs)| {
                obs.binding.generation > old.binding.generation
                    && newer(obs.generation, old.generation)
            })
    }

    fn interrupt(&mut self, journal: &mut impl Journal) -> Result<()> {
        self.end_renewal();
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
                let polled = child.poll();
                if matches!(polled, Ok(Some(_))) {
                    self.process = None;
                } else {
                    // Also after an error: a child which nobody asks for
                    // again would keep this line closed.
                    self.wake = Some(self.now_ns.saturating_add(POLL_NS));
                }
                polled?;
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
            Ok(()) => {
                self.sent = true;
                Ok(if again {
                    Step::Pending
                } else {
                    Step::Submitted
                })
            }
            Err(Error::InProgress) if pending.key.is_none() => {
                self.unsent = true;
                self.wake = Some(self.now_ns.saturating_add(POLL_NS).min(pending.expires));
                Ok(Step::Pending)
            }
            Err(error) => {
                #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
                eprintln!("a22x-modemd: SIM2 IMS {action:?} not submitted ({error:?})");
                let _ = action;
                self.sent |= error == Error::Aborted;
                self.finish(journal, Outcome::Unknown)
            }
        }
    }

    fn poll(&mut self, current: Option<&Observation>, journal: &mut impl Journal) -> Result<Step> {
        let pending = self.pending.as_ref().ok_or(Error::WrongState)?;
        let intent = pending.intent;
        let action = intent.action;
        if pending.before.closed.is_some()
            && current.is_some_and(|v| {
                (self.unsent && v != &pending.before)
                    || (v.closed != pending.before.closed && !v.continues(&pending.before, action))
            })
        {
            return self.finish(journal, Outcome::Unknown);
        }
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
                    // Exit 0 carries the helper's own netlink route proof.
                    let ready = now.link.as_ref().and_then(Link::session).is_some();
                    Some(if exit == Exit::Success && !ready || exit.doubtful() {
                        // Its address has gone again. Ask for it once more.
                        // Or it could not read back its own change: that is
                        // local, and ends with the session.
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
                self.doubted = false;
                self.lane.as_mut().ok_or(Error::WrongState)?.approved = now.link.clone();
            }
            let image = self.image.take();
            let (binding, generation) = (intent.binding, intent.generation);
            let link = now.link.clone();
            let step = self.finish(journal, outcome);
            let doubt = self.last_exit.is_some_and(Exit::doubtful);
            if action == Action::Configure && (doubt || self.last_exit == Some(Exit::Unfinished)) {
                if let (
                    Ok(Step::Finished(Outcome::Rejected)),
                    Some(image),
                    Some(link),
                    Some(lane),
                ) = (&step, image, link, self.lane.as_mut())
                {
                    // The claim is settled. Only the local rest is open, and
                    // no second claim may compete with it.
                    lane.used[offset(action)] = true;
                    lane.dead = doubt || link.session().is_none();
                    let mut rest = complete::Completion::new(generation, link, image, self.now_ns);
                    if doubt {
                        rest.doubt(self.now_ns);
                    }
                    self.completion = Some(rest);
                }
                return step;
            }
            // Only a settled, confirmed configuration is kept alive.
            if let (Ok(Step::Finished(Outcome::Confirmed)), Some(image), Some(link)) =
                (&step, image, link)
            {
                self.renewal = Some(Renewal {
                    binding,
                    generation,
                    link,
                    image,
                    due: self.now_ns.saturating_add(RENEW_NS),
                    not_before: self.now_ns,
                    stopped: false,
                    verified: true,
                    seen: false,
                });
            }
            return step;
        }
        self.wake = Some(self.now_ns.saturating_add(POLL_NS).min(pending.expires));
        Ok(Step::Pending)
    }

    /// Stopping may collect a local helper which was already submitted.
    /// No new claims, PDN commands, follow-ups or route renewals are allowed.
    fn drain_configure(
        &mut self,
        now_ns: u64,
        current: Option<&Observation>,
        journal: &mut impl Journal,
    ) -> Result<bool> {
        if self.fault
            || self.unsent
            || self.process.is_none()
            || !self
                .pending
                .as_ref()
                .is_some_and(|p| p.intent.action == Action::Configure)
        {
            return Err(Error::InProgress);
        }
        if now_ns < self.now_ns || now_ns > u64::MAX - LIMIT_NS {
            return Err(Error::Stale);
        }
        self.now_ns = now_ns;
        let result = self.poll(current, journal);
        self.end_renewal();
        match result? {
            Step::Pending => Ok(false),
            Step::Finished(Outcome::Confirmed | Outcome::Rejected)
                if self.idle() && !self.fault =>
            {
                Ok(true)
            }
            _ => Err(Error::Aborted),
        }
    }

    /// A ready interface with its routes, not configured in this run of
    /// the service (the service has restarted): the age of the routes is
    /// unknown, so pin the admitted helper and renew them at once.
    fn adopt<L: Launch<Process = C, Program = P>>(
        &mut self,
        obs: &Observation,
        launch: &L,
    ) -> Result<Step> {
        if !self.renewal.as_ref().is_some_and(|r| r.covers(obs)) {
            // On an ordinary service restart the address remains sufficient.
            // A confirmed CID6 loss, however, invalidated its previous proof.
            if let (Some(link), Ok(image)) = (obs.link.clone(), launch.open()) {
                self.renewal = Some(Renewal {
                    binding: obs.binding,
                    generation: obs.generation,
                    link,
                    image,
                    due: self.now_ns,
                    not_before: self.now_ns,
                    stopped: false,
                    verified: false,
                    seen: false,
                });
            }
        }
        if let Some(lane) = self.lane.as_mut().filter(|l| l.verify_successor) {
            if !self
                .renewal
                .as_ref()
                .is_some_and(|r| r.verified && r.covers(obs))
            {
                return Ok(Step::Blocked);
            }
            lane.verify_successor = false;
        }
        Ok(Step::Ready)
    }

    fn deadline_ns(&self) -> Option<u64> {
        self.wake.into_iter().chain(self.renew_wake).min()
    }

    fn end_renewal(&mut self) {
        self.drop_completion();
        self.renewal = None;
        self.renew_wake = None;
        if let Some(r) = self.refresh.as_mut().filter(|r| !r.cancelled) {
            r.child.cancel();
            r.cancelled = true;
        }
    }

    /// Keep the routes of the proven configuration alive, also while the
    /// IMS client runs. Needs no journal: it changes nothing but the
    /// lifetime of the helper's own routes on the same interface, for the
    /// same card, generation and session, with the same admitted image.
    fn renew<L: Launch<Process = C, Program = P>>(
        &mut self,
        now_ns: u64,
        current: Option<&Observation>,
        launch: &L,
    ) -> Renew {
        // Its own clock: a renewal never moves the clock of the journal
        // path, whose regression check would settle a pending step Unknown.
        self.check_reopening_cut(now_ns, current.filter(|_| now_ns >= self.renew_now));
        if now_ns < self.renew_now {
            self.end_renewal();
            return Renew::Stopped;
        }
        self.renew_now = now_ns;
        self.renew_wake = None;
        let poll_at = now_ns.saturating_add(POLL_NS);
        if let Some(r) = self.refresh.as_mut() {
            if r.cancelled {
                // Reap only. A cancelled run settles nothing.
                if matches!(r.child.poll(), Ok(None)) {
                    self.renew_wake = Some(poll_at);
                    return Renew::Waiting;
                }
                self.refresh = None;
                return Renew::Idle;
            }
            if r.completes {
                return self.completed(now_ns, current);
            }
            // A torn sample or a radio move is no verdict; the deadline is.
            let same = current.is_none_or(|c| {
                c.binding == r.before.binding
                    && c.generation == r.before.generation
                    && c.link
                        .as_ref()
                        .zip(r.before.link.as_ref())
                        .is_some_and(|(now, old)| now.same_owner(old))
            });
            let polled = if same && now_ns < r.expires {
                r.child.poll()
            } else {
                Err(Error::Stale)
            };
            let exit = match polled {
                Ok(None) => {
                    self.renew_wake = Some(poll_at.min(r.expires));
                    return Renew::Waiting;
                }
                Ok(Some(exit)) => exit,
                Err(_) => {
                    r.child.cancel();
                    r.cancelled = true;
                    self.renew_wake = Some(poll_at);
                    if same {
                        if let Some(renewal) = self.renewal.as_mut() {
                            renewal.stopped = true;
                        }
                        return Renew::Stopped;
                    }
                    self.renewal = None;
                    return Renew::Ended;
                }
            };
            self.refresh = None;
            let Some(renewal) = self.renewal.as_mut() else {
                return Renew::Idle;
            };
            return match exit.outcome() {
                // Exit 0 is the helper's own netlink proof of the renewed
                // lifetimes; a torn sample now does not take it back.
                Outcome::Confirmed
                    if current.is_none_or(|c| {
                        c.link
                            .as_ref()
                            .is_some_and(|l| l.same_session(&renewal.link))
                    }) =>
                {
                    renewal.verified = true;
                    renewal.seen |= current
                        .and_then(|c| c.link.as_ref())
                        .is_some_and(Link::routed);
                    renewal.due = now_ns.saturating_add(RENEW_NS);
                    self.renew_wake = Some(renewal.due);
                    Renew::Renewed
                }
                // Refused before any effect, or the session went meanwhile.
                Outcome::Confirmed | Outcome::Rejected => {
                    renewal.due = renewal.not_before;
                    self.renew_wake = Some(renewal.not_before);
                    Renew::Retry
                }
                Outcome::Unknown => {
                    renewal.stopped = true;
                    Renew::Stopped
                }
            };
        }
        if self.completion.is_some() {
            return self.complete(now_ns, current, launch);
        }
        let Some(renewal) = self.renewal.as_mut().filter(|r| !r.stopped) else {
            return Renew::Idle;
        };
        if self.fault {
            return Renew::Idle;
        }
        let Some(obs) = current else {
            // No coherent sample this turn. Keep the schedule.
            self.renew_wake = Some(renewal.due.max(renewal.not_before).max(poll_at));
            return Renew::Waiting;
        };
        if !renewal.covers(obs) {
            // Another card, generation, interface, alias or address: this
            // configuration is over. Its routes lapse by themselves.
            self.end_renewal();
            return Renew::Ended;
        }
        let routed = obs.link.as_ref().is_some_and(Link::routed);
        renewal.seen |= routed;
        let gone = renewal.seen && !routed;
        let due = if gone {
            renewal.not_before
        } else {
            renewal.due.max(renewal.not_before)
        };
        if now_ns < due {
            self.renew_wake = Some(due);
            return Renew::Idle;
        }
        let eligible = obs.sim_ready && obs.ps_act == 33 && matches!(obs.ps, 2 | 6);
        let configuring = self.pending.is_some() || self.process.is_some();
        if !eligible || configuring || self.lane.as_ref().is_some_and(|l| l.interrupted) {
            self.renew_wake = Some(now_ns.saturating_add(RECHECK_NS));
            return Renew::Waiting;
        }
        renewal.not_before = now_ns.saturating_add(RETRY_NS);
        match launch.submit(&renewal.image) {
            Ok(child) => {
                self.refresh = Some(Refresh {
                    child,
                    before: obs.clone(),
                    expires: now_ns.saturating_add(LIMIT_NS),
                    cancelled: false,
                    completes: false,
                });
                self.renew_wake = Some(poll_at);
                Renew::Started
            }
            // The pinned image has changed: never run another one.
            Err(Error::Stale) => {
                renewal.stopped = true;
                Renew::Stopped
            }
            // Nothing has run.
            Err(_) => {
                renewal.due = renewal.not_before;
                self.renew_wake = Some(renewal.not_before);
                Renew::Retry
            }
        }
    }

    fn turn<L: Launch<Process = C, Program = P>>(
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
            if !self.replaced(current.as_ref()) || !journal.settled() {
                return self.reap();
            }
            // The step without a known end belonged to a card which is gone,
            // and with it its session. The next card starts with nothing.
            self.end_renewal();
            self.fault = false;
            self.retry = None;
            self.closing = false;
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
        let (prompt, doubted) = (self.prompt, self.doubted);
        let lane = match self.bind(&obs) {
            Ok(lane) => lane,
            Err(error) => {
                self.revoke()?;
                // A newer line which cannot take the open steps over.
                let old = self.lane.as_ref().map(|l| l.binding.generation);
                self.fault = self.idle() && old.is_some_and(|g| obs.binding.generation > g);
                return Err(error);
            }
        };
        if lane.interrupted {
            return Ok(Step::Blocked);
        }
        if let Some(n) = lane.reopening {
            if obs.closed != Some(n) {
                lane.machine.plan(obs.binding, now_ns, None)?;
                lane.seen = None;
                return Ok(Step::Blocked);
            }
        } else if let Some(n) = obs.closed {
            // A session without an address is over for good as well. Nothing
            // of it is uncertain, and no client has ever used it.
            let dead = lane.dead && lane.approved.is_none();
            let mut spent = false;
            let retired = if dead {
                // With an address once seen it is an ordinary loss. The next
                // one follows at once only the first time.
                let had = lane
                    .machine
                    .retire_dead_pdn(obs.binding, now_ns, sample, n)
                    .is_err();
                let done = !had
                    || lane
                        .machine
                        .retire_pdn(obs.binding, now_ns, sample, n)
                        .is_ok();
                spent = had && done;
                if spent && !doubted {
                    lane.machine.follow_at_once();
                }
                done
            } else {
                !lane.verify_successor
                    && (!lane.used[offset(Action::Configure)] || lane.approved.is_some())
                    && lane
                        .machine
                        .retire_pdn(obs.binding, now_ns, sample, n)
                        .is_ok()
                    || lane
                        .machine
                        .adopt_closed(obs.binding, now_ns, sample, n)
                        .is_ok()
            };
            if !retired {
                return Ok(Step::Blocked);
            }
            if dead {
                lane.dead = false;
                lane.verify_successor = false;
                lane.accepted = Accepted::default();
            } else if let Some(pause) = lane.accepted.ended(now_ns) {
                lane.machine.begin_anew(pause);
            }
            if prompt {
                lane.machine.follow_at_once();
            }
            lane.reopening = Some(n);
            lane.used = [false; 3];
            lane.seen = None;
            if dead {
                self.completion = None;
            }
            self.prompt = false;
            self.doubted |= spent;
        }
        let lane = self.lane.as_mut().ok_or(Error::WrongState)?;
        if lane.approved != obs.link {
            lane.approved = None;
        }
        let unsteady = steady(&mut lane.seen, sample, now_ns, STEADY_NS);
        let plan = lane.machine.plan(obs.binding, now_ns, Some(sample))?;
        self.pause = match plan {
            Plan::Until(at) => Some(at),
            _ => None,
        };
        if let (Plan::Ready, Some(losses)) = (&plan, obs.losses) {
            let _ = lane.machine.count_pdn(obs.binding, now_ns, sample, losses);
        }
        let action = match plan {
            Plan::Ready if lane.used[offset(Action::Configure)] && lane.approved != obs.link => {
                return Ok(Step::Blocked)
            }
            Plan::Ready => {
                self.failures.1 = 0;
                return self.adopt(&obs, launch);
            }
            Plan::Idle => return Ok(Step::Idle),
            Plan::Until(_) | Plan::Blocked => return Ok(Step::Blocked),
            Plan::Request(action) => action,
        };
        // A renewal run of the helper owns the interface for a moment.
        if self.refresh.is_some() {
            return Ok(Step::Blocked);
        }
        if lane.used[offset(action)] {
            self.fault = std::mem::take(&mut lane.inherited);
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
            Some(file) => launch.submit(&file).map(|child| {
                self.process = Some(child);
                self.image = Some(file);
            }),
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
pub(crate) struct Interface(State<Child, Program>);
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
    pub(crate) fn drain_configure(
        &mut self,
        now_ns: u64,
        current: Option<&Observation>,
        journal: &mut impl Journal,
    ) -> Result<bool> {
        self.0.drain_configure(now_ns, current, journal)
    }
    pub(crate) fn idle(&self) -> bool {
        self.0.idle()
    }
    pub(crate) fn start_over(&mut self) -> bool {
        self.0.start_over()
    }
    /// The same under a number which was not used in this run of the phone.
    pub(crate) fn start_as(&mut self, again: u32) -> bool {
        self.0.start_as(again)
    }
    pub(crate) fn again(&self) -> u32 {
        self.0.again
    }
    pub(crate) fn excused(&self, at: u64) -> bool {
        self.0.excused(at)
    }
    pub(crate) fn fault(&self) -> bool {
        self.0.fault
    }
    pub(crate) fn recover(&mut self, at: u64, current: &Observation) -> Recovery {
        self.0.recover(at, current)
    }
    pub(crate) fn deadline_ns(&self) -> Option<u64> {
        self.0.deadline_ns()
    }
    /// The network took every quick request and gave no connection.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn refused(&self) -> bool {
        self.0.lane.as_ref().is_some_and(|l| l.machine.refused())
    }
    /// Keep the routes of the proven SIM2 configuration alive. Call on
    /// every turn with the freshest observation, also while a client runs.
    pub(crate) fn renew(
        &mut self,
        now_ns: u64,
        current: Option<&Observation>,
        profile: &Profile,
    ) -> Renew {
        self.0.renew(now_ns, current, profile)
    }
    /// The SIM2 lane is over, or the service stops.
    pub(crate) fn end_renewal(&mut self) {
        self.0.end_renewal()
    }
    pub(crate) fn holds(&self, binding: Binding) -> bool {
        binding.slot == Slot::Two && !self.idle()
    }
    pub(crate) fn last_exit(&self) -> Option<Exit> {
        self.0.last_exit
    }
    /// Runs without and with an address since the configuration ended
    /// unfinished. None: nothing is open.
    #[cfg(all(feature = "service", not(test)))]
    pub(crate) fn completion(&self) -> Option<(u32, u32)> {
        self.0.completion.as_ref().map(|c| c.runs())
    }
    pub(crate) fn registered(&mut self, owner: Binding, now_ns: u64) {
        self.0.registered(owner, now_ns);
    }
    /// Until when the next request for a session waits.
    #[cfg(all(feature = "service", not(test)))]
    pub(crate) fn pause(&self) -> Option<u64> {
        self.0.pause
    }
    /// The modem was told to close a session on which nobody answers.
    pub(crate) fn close_for_new(&mut self, at_once: bool) {
        self.0.close_for_new(at_once);
    }
    /// The modem was told to close the session reported as `Renew::Dead`.
    pub(crate) fn close_sent(&mut self) {
        self.0.close_sent()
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

    mod complete_runs {
        use super::*;
        include!("ims_iface_complete_tests.rs");
    }
    mod moves {
        use super::*;
        include!("ims_iface_moves_tests.rs");
    }
    mod netns {
        use super::*;
        include!("ims_iface_netns_tests.rs");
    }

    #[test]
    fn an_ipv4_session_is_ready_with_the_routes_to_all_its_proxies() {
        const ALIAS: &[u8] = b"v4=10.20.30.40 pcscf4=10.0.0.5,10.0.0.6,0.0.0.0\n";
        const HEAD: &str =
            "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT\n";
        for (slot, dev, other) in [(Slot::One, "a22x1", "a22x2"), (Slot::Two, "a22x2", "a22x1")] {
            let row = |dev: &str, last: u8, metric: u32, flags: &str, mask: &str| {
                let to = u32::from_ne_bytes([10, 0, 0, last]);
                format!("{dev}\t{to:08X}\t00000000\t{flags}\t0\t0\t{metric}\t{mask}\t0\t0\t0\n")
            };
            let good = |last| row(dev, last, 42_431, "0005", "FFFFFFFF");
            let look = |rows: &str| {
                let link = Link::header(slot, (1, 1), b"7\n", ALIAS).unwrap();
                let raw = format!("{HEAD}{rows}");
                link.clone().sample_v4(raw.as_bytes(), &link).unwrap()
            };
            let ready = look(&format!("{}{}", good(5), good(6)));
            let session = ready.session().unwrap();
            let ip = |s: &str| format!("::ffff:{s}").parse::<Ipv6Addr>().unwrap();
            assert_eq!(session.local(), ip("10.20.30.40"));
            assert_eq!(session.primary(), ip("10.0.0.5"));
            assert_eq!(session.backup(), Some(ip("10.0.0.6")));
            assert!(ready.routed() && ready.is_v4());
            for second in [
                String::new(),
                row(other, 6, 42_431, "0005", "FFFFFFFF"),
                row(dev, 6, 0, "0005", "FFFFFFFF"),
                // The route of the other line to the same private address.
                row(dev, 6, 42_432, "0005", "FFFFFFFF"),
                row(dev, 6, 42_431, "0007", "FFFFFFFF"),
                row(dev, 6, 42_431, "0004", "FFFFFFFF"),
                row(dev, 6, 42_431, "0005", "00FFFFFF"),
                "torn row\n".into(),
            ] {
                let link = look(&format!("{}{second}", good(5)));
                assert!(link.session().is_none() && link.has_alias());
            }
            // Another session came in between.
            let link = Link::header(slot, (1, 1), b"7\n", ALIAS).unwrap();
            let next = Link::header(slot, (1, 1), b"7\n", b"v4=10.20.30.41 pcscf4=10.0.0.5\n");
            assert!(link.sample_v4(HEAD.as_bytes(), &next.unwrap()).is_err());
        }
        let bad = Link::header(Slot::Two, (1, 1), b"7\n", b"v4=10.20.30.40\n");
        assert!(bad.is_err());
    }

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
    /// /proc/net/ipv6_route rows for both P-CSCFs of the alias of `header`.
    fn routes(slot: Slot) -> String {
        let id = u16::from(slot.number());
        [ip(id + 4), ip(id + 8)]
            .map(|peer| route_row(slot, peer, metric(slot), RTF_UP | RTF_EXPIRES))
            .concat()
    }
    /// The interfaces of `header` have the number of their slot.
    fn metric(slot: Slot) -> u32 {
        42_424 + u32::from(slot.number())
    }
    fn route_row(slot: Slot, peer: Ipv6Addr, metric: u32, flags: u32) -> String {
        format!(
            "{:032x} 80 {:032x} 00 {:032x} {metric:08x} 00000001 00000000 {flags:08x} {:>8}\n",
            u128::from(peer),
            0,
            0,
            name(slot)
        )
    }
    fn observe(ready: bool) -> Observation {
        let base = header(Slot::Two);
        let link = if ready {
            // A configured interface: its address and its routes.
            base.clone()
                .sample(rows(Slot::Two).as_bytes(), &base)
                .unwrap()
                .route(Some(routes(Slot::Two).as_bytes()))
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
            closed: None,
            losses: None,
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
        fn submit(&self, file: &usize) -> Result<JobStub> {
            assert_eq!(*file, 7);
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
        receipts: bool,
        port_busy: usize,
        verdict: Option<Outcome>,
        /// Refuse this command for good before it is written.
        unsent: Option<Action>,
        /// Close a step without a known end, as the real journal does.
        settles: bool,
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
            if outcome != Outcome::Unknown || self.settles {
                self.reserved = None;
            }
            Ok(())
        }
        fn settled(&mut self) -> bool {
            self.reserved.is_none()
        }
        fn allow_pdn(&self, action: Action, _: &Observation) -> bool {
            assert!(matches!(action, Action::Define | Action::Activate));
            self.pdn
        }
        fn submit_pdn(
            &mut self,
            p: &mut Pending,
            machine: &mut iface::Interface,
            now: u64,
        ) -> Result<()> {
            assert!(self.reserved == Some(p.marker) && self.pdn);
            if self.unsent == Some(p.intent.action) {
                return Err(Error::Timeout);
            }
            if self.port_busy > 0 {
                self.port_busy -= 1;
                return Err(Error::InProgress);
            }
            if self.receipts {
                let key = iface::pdn::Reservation {
                    intent: p.intent,
                    tag: p.marker.tag,
                    floor: u32::try_from(p.marker.tag * 2).unwrap(),
                    channel: a22x_n084_io::FileName::Calls1,
                    deadline_ns: p.expires,
                };
                machine.submit_pdn(key, now, p.before.sample()?, &mut Receipts::default())?;
                p.key = Some(key);
            }
            self.log.borrow_mut().push(Event::Pdn(p.intent.action));
            Ok(())
        }
        fn poll_pdn(
            &mut self,
            p: &Pending,
            machine: &mut iface::Interface,
            now: u64,
            current: &Observation,
        ) -> Result<Option<Outcome>> {
            assert!(self.reserved == Some(p.marker));
            self.log.borrow_mut().push(Event::Verdict);
            if self.receipts {
                let key = p.key.unwrap();
                let op = if p.intent.action == Action::Define {
                    1
                } else {
                    4
                };
                let bytes = [0x80, 1, 2, 0x0d, op, 3, 0, 0x80];
                let row = self.verdict.map(|v| {
                    let raw: &[u8] = if v == Outcome::Confirmed { &bytes } else { &[] };
                    iface::pdn::Row::parse(key, key.floor + 1, raw)
                });
                return machine.poll_pdn(key, now, Some(current.sample()?), &mut Receipts(row));
            }
            Ok(self.verdict)
        }
    }
    fn setup(code: Option<i32>) -> (State<JobStub, usize>, Launcher, Gate) {
        let gate = Gate::default();
        let launch = Launcher {
            log: gate.log.clone(),
            results: VecDeque::from([Ok(Some(Exit::from_code(code)))]),
            open_error: None,
            submit_error: false,
        };
        (State::default(), launch, gate)
    }
    fn start(state: &mut State<JobStub, usize>, launch: &Launcher, gate: &mut Gate) {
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
    fn shutdown_collects_only_the_existing_configure_without_renewal() {
        for (code, outcome) in [(0, Outcome::Confirmed), (69, Outcome::Rejected)] {
            let (mut owner, mut launch, mut gate) = setup(Some(code));
            launch.results.push_front(Ok(None));
            start(&mut owner, &launch, &mut gate);
            assert_eq!(owner.drain_configure(1, None, &mut gate), Ok(false));
            assert_eq!(
                owner.drain_configure(POLL_NS + 1, Some(&observe(false)), &mut gate),
                Ok(false)
            );
            assert_eq!(
                owner.drain_configure(2 * POLL_NS + 1, Some(&observe(true)), &mut gate),
                Ok(true)
            );
            assert!(owner.idle() && owner.renewal.is_none() && gate.reserved.is_none());
            assert_eq!(
                owner.drain_configure(3 * POLL_NS, Some(&observe(true)), &mut gate),
                Err(Error::InProgress)
            );
            assert_eq!(
                gate.log.borrow()[4..],
                [Event::Poll, Event::Poll, Event::Finish(outcome)]
            );
        }
    }

    #[test]
    fn shutdown_never_submits_a_waiting_pdn_command() {
        let (mut owner, launch, mut gate) = setup(None);
        let mut absent = observe(false);
        absent.link = None;
        gate.pdn = true;
        gate.port_busy = 1;
        assert_eq!(
            owner.turn(0, Some(absent.clone()), &launch, &mut gate),
            Ok(Step::Pending)
        );
        assert!(owner.unsent);
        assert_eq!(
            owner.drain_configure(POLL_NS, Some(&absent), &mut gate),
            Err(Error::InProgress)
        );
        assert_eq!(
            gate.log.borrow()[..],
            [Event::Serial, Event::Claim(Action::Define)]
        );
        assert!(gate.reserved.is_some());
    }

    #[test]
    fn shutdown_keeps_ambiguous_configure_unresolved() {
        // A helper which has ended in doubt is settled: what it left on the
        // interface is local, and nobody configures there again.
        let (mut owner, launch, mut gate) = setup(Some(75));
        start(&mut owner, &launch, &mut gate);
        assert_eq!(
            owner.drain_configure(POLL_NS, Some(&observe(true)), &mut gate),
            Ok(true)
        );
        assert!(gate.reserved.is_none() && !owner.fault);
        for case in 1..4 {
            let (mut owner, launch, mut gate) = setup(Some(0));
            start(&mut owner, &launch, &mut gate);
            let mut observed = observe(true);
            if case == 1 {
                observed.link.as_mut().unwrap().index += 1;
            }
            gate.settle_error = case == 2;
            let at = if case == 3 { LIMIT_NS } else { POLL_NS };
            assert!(owner
                .drain_configure(at, Some(&observed), &mut gate)
                .is_err());
            assert!(gate.reserved.is_some() && owner.fault && owner.renewal.is_none());
            assert_eq!(
                gate.log
                    .borrow()
                    .iter()
                    .filter(|e| matches!(e, Event::Finish(_)))
                    .count(),
                1
            );
        }
    }

    #[test]
    fn shutdown_clock_cannot_go_backwards() {
        let (mut owner, launch, mut gate) = setup(Some(0));
        start(&mut owner, &launch, &mut gate);
        assert_eq!(owner.drain_configure(2, None, &mut gate), Ok(false));
        assert_eq!(
            owner.drain_configure(1, Some(&observe(true)), &mut gate),
            Err(Error::Stale)
        );
        assert_eq!(gate.log.borrow().len(), 4);
        assert!(gate.reserved.is_some());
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
            (Some(75), Exit::Uncertain, Outcome::Rejected),
            (Some(7), Exit::Unexpected, Outcome::Rejected),
            (None, Exit::Unexpected, Outcome::Rejected),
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
            // In doubt the interface is left alone until its session is over.
            let again = !exit.doubtful();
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
    fn a_step_lost_with_its_card_does_not_bind_the_next_card() {
        let (mut owner, mut launch, mut gate) = setup(Some(0));
        start(&mut owner, &launch, &mut gate);
        // The card is taken out while the address is being set up.
        assert_eq!(
            owner.turn(1 + LIMIT_NS, None, &launch, &mut gate),
            Ok(Step::Finished(Outcome::Unknown))
        );
        // The journal closes the entry of an unknown step, see `finish`.
        gate.reserved = None;
        let mut at = 1 + LIMIT_NS + 2 * POLL_NS;
        for same in 0..3 {
            let mut old = observe(false);
            match same {
                0 => (),
                // A new public number of the same card proves nothing.
                1 => old.binding.generation += 1,
                _ => old.generation.epoch += 1,
            }
            let _ = owner.turn(at, Some(old), &launch, &mut gate);
            assert!(owner.fault, "{same}");
            at += POLL_NS;
        }
        launch.results = VecDeque::from([Ok(Some(Exit::from_code(Some(0))))]);
        let mut next = observe(false);
        next.binding.generation += 1;
        next.generation.epoch += 1;
        next.generation.card_event += 1;
        assert_eq!(
            owner.turn(at, Some(next), &launch, &mut gate),
            Ok(Step::Submitted)
        );
        assert!(!owner.fault);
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

    /// Independently exercise the runtime's actual receipt tracking underneath the MM lane.
    #[derive(Default)]
    struct Receipts(Option<iface::pdn::Row>);
    impl iface::pdn::Port for Receipts {
        fn submit(
            &mut self,
            key: iface::pdn::Reservation,
            command: a22x_n084_io::Command<'_>,
        ) -> Result<a22x_n084_io::Delivery> {
            use a22x_n084_io::Command::{Ims2Activate, Ims2Define};
            assert!(matches!(
                (key.intent.action, command),
                (Action::Define, Ims2Define) | (Action::Activate, Ims2Activate)
            ));
            Ok(a22x_n084_io::Delivery::Written)
        }
        fn next(&mut self, _: u32) -> Result<Option<iface::pdn::Row>> {
            Ok(self.0.take())
        }
    }

    fn closed(n: Option<u32>) -> Observation {
        Observation {
            closed: n,
            link: None,
            ..observe(false)
        }
    }

    fn configure_cycle(
        owner: &mut State<JobStub, usize>,
        launch: &Launcher,
        gate: &mut Gate,
        at: u64,
        n: Option<u32>,
    ) {
        let missing = closed(n);
        let mut turn = |tick, obs| owner.turn(at + tick * POLL_NS, Some(obs), launch, gate);
        for (tick, obs, step) in [
            (0, missing.clone(), Step::Submitted),
            (1, missing.clone(), Step::Finished(Outcome::Confirmed)),
            (2, missing, Step::Submitted),
            (3, observe(false), Step::Finished(Outcome::Confirmed)),
            (4, observe(false), Step::Submitted),
            (5, observe(true), Step::Finished(Outcome::Confirmed)),
            (6, observe(true), Step::Ready),
        ] {
            assert_eq!(turn(tick, obs), Ok(step), "cycle {n:?} tick {tick}");
        }
    }

    fn established() -> (State<JobStub, usize>, Launcher, Gate) {
        let (mut owner, launch, mut gate) = setup(Some(0));
        gate.pdn = true;
        gate.receipts = true;
        gate.verdict = Some(Outcome::Confirmed);
        configure_cycle(&mut owner, &launch, &mut gate, 0, None);
        (owner, launch, gate)
    }

    #[test]
    fn successor_requires_four_fresh_seconds_after_an_ineligible_cut() {
        const S: u64 = 1_000_000_000;
        let mut gaps = Vec::new();
        for case in 0..8 {
            let (mut owner, launch, mut gate) = established();
            gate.log.borrow_mut().clear();
            let lost = closed(Some(1));
            let sample = lost.sample().unwrap();
            let turn = |state: &mut State<JobStub, usize>, at, current, gate: &mut Gate| {
                state.turn(at, current, &launch, gate)
            };
            assert_eq!(
                turn(&mut owner, 10 * S, Some(lost.clone()), &mut gate),
                Ok(Step::Blocked)
            );
            assert_eq!(owner.renew(10 * S, Some(&lost), &launch), Renew::Ended);
            let mut observed = lost.clone();
            let present = match case {
                0 => Some(&observed), // only the port was busy, registration unchanged
                1 => None,            // no coherent packet observation this turn
                2 => {
                    observed.sim_ready = false;
                    Some(&observed)
                }
                3 => {
                    observed.ps_act = 36;
                    Some(&observed)
                }
                4 => {
                    observed.ps = 1;
                    Some(&observed)
                }
                5 => {
                    observed.ps = 6;
                    Some(&observed)
                }
                6 => {
                    assert_eq!(turn(&mut owner, 58 * S, None, &mut gate), Ok(Step::Idle));
                    None
                }
                _ => {
                    observed.closed = None;
                    Some(&observed)
                }
            };
            // The live owner skips the journal turn when it cannot start.
            // Renewal still sees the cut, including failure to sample at all.
            let _ = owner.renew(58 * S, present, &launch);
            assert_eq!(
                turn(&mut owner, 59 * S, Some(lost.clone()), &mut gate),
                Ok(Step::Blocked)
            );
            let mut seen = owner.lane.as_ref().unwrap().seen;
            // In unit tests turn() uses a zero stability interval. Exercise
            // the actual release predicate independently with its 4 seconds.
            let until = steady(&mut seen, sample, 59 * S, 4 * S);
            let expected = (case != 0).then_some(63 * S);
            if until != expected {
                gaps.push(case);
            }
            let at = expected.unwrap_or(60 * S);
            assert_eq!(steady(&mut seen, sample, at, 4 * S), None);
            assert!(gate.log.borrow().is_empty());
            assert_eq!(
                turn(&mut owner, at, Some(lost), &mut gate),
                Ok(Step::Submitted)
            );
            assert_eq!(
                gate.log
                    .borrow()
                    .iter()
                    .filter(|e| **e == Event::Pdn(Action::Define))
                    .count(),
                1
            );
        }
        assert!(
            gaps.is_empty(),
            "stale stability evidence in cases {gaps:?}"
        );
    }

    #[test]
    fn successor_fresh_sample_progresses_before_or_after_the_existing_cooldown() {
        const S: u64 = 1_000_000_000;
        for (resume, allowed) in [(31 * S, 60 * S), (59 * S, 63 * S)] {
            let (mut owner, launch, mut gate) = established();
            gate.log.borrow_mut().clear();
            let lost = closed(Some(1));
            let sample = lost.sample().unwrap();
            assert_eq!(
                owner.turn(10 * S, Some(lost.clone()), &launch, &mut gate),
                Ok(Step::Blocked)
            );
            let _ = owner.renew(10 * S, Some(&lost), &launch);
            let _ = owner.renew(resume - S, None, &launch);
            assert!(owner.lane.as_ref().unwrap().seen.is_none());
            assert_eq!(
                owner.turn(resume, Some(lost.clone()), &launch, &mut gate),
                Ok(Step::Blocked)
            );
            let mut seen = owner.lane.as_ref().unwrap().seen;
            assert_eq!(seen, Some((sample, resume)));
            let stable = steady(&mut seen, sample, resume, 4 * S).unwrap();
            assert_eq!(stable.max(60 * S), allowed);
            // After cooldown expiry, turn schedules the remaining stability
            // deadline. Even a busy port must not leave an expired wake set.
            if stable > 60 * S {
                owner.wake = Some(stable);
            }
            for at in (resume..=allowed).step_by(S as usize) {
                let _ = owner.renew(at, Some(&lost), &launch);
                assert_eq!(owner.lane.as_ref().unwrap().seen, seen);
                if at < 60 * S {
                    assert_eq!(
                        owner.turn(at, Some(lost.clone()), &launch, &mut gate),
                        Ok(Step::Blocked)
                    );
                }
            }
            assert!(owner.wake.is_none() && gate.log.borrow().is_empty());
            assert_eq!(
                owner.turn(allowed, Some(lost.clone()), &launch, &mut gate),
                Ok(Step::Submitted)
            );
            let deadline = owner.deadline_ns();
            assert_eq!(deadline, Some(allowed + POLL_NS));
            let _ = owner.renew(allowed + POLL_NS, None, &launch);
            assert_eq!(owner.deadline_ns(), deadline);
            assert_eq!(
                owner.turn(allowed + POLL_NS, Some(lost), &launch, &mut gate),
                Ok(Step::Finished(Outcome::Confirmed))
            );
            assert_eq!(
                gate.log
                    .borrow()
                    .iter()
                    .filter(|e| **e == Event::Pdn(Action::Define))
                    .count(),
                1
            );
        }
    }

    #[test]
    fn a_session_closed_for_a_new_one_is_followed_without_the_pause_once() {
        const S: u64 = 1_000_000_000;
        let (mut owner, launch, mut gate) = established();
        owner.prompt = true;
        configure_cycle(&mut owner, &launch, &mut gate, 30 * S, Some(1));
        assert!(!owner.prompt);
        let lost = Some(closed(Some(2)));
        for at in [35 * S, 149 * S] {
            assert_eq!(
                owner.turn(at, lost.clone(), &launch, &mut gate),
                Ok(Step::Blocked)
            );
        }
        configure_cycle(&mut owner, &launch, &mut gate, 151 * S, Some(2));
    }

    const S: u64 = 1_000_000_000;

    /// The session `n` ends at `at`. When the next one is asked for, looked
    /// at every second.
    fn asked_again(
        owner: &mut State<JobStub, usize>,
        launch: &Launcher,
        gate: &mut Gate,
        at: u64,
        n: u32,
    ) -> u64 {
        for at in (at..).step_by(S as usize) {
            match owner.turn(at, Some(closed(Some(n))), launch, gate) {
                Ok(Step::Blocked) => (),
                Ok(Step::Submitted) => {
                    let mut turn =
                        |tick, obs| owner.turn(at + tick * POLL_NS, Some(obs), launch, gate);
                    let missing = closed(Some(n));
                    let confirmed = Ok(Step::Finished(Outcome::Confirmed));
                    assert_eq!(turn(1, missing.clone()), confirmed);
                    assert_eq!(turn(2, missing), Ok(Step::Submitted));
                    assert_eq!(turn(3, observe(false)), confirmed);
                    assert_eq!(turn(4, observe(false)), Ok(Step::Submitted));
                    assert_eq!(turn(5, observe(true)), confirmed);
                    assert_eq!(turn(6, observe(true)), Ok(Step::Ready));
                    return at;
                }
                other => panic!("{other:?}"),
            }
        }
        unreachable!()
    }

    /// 24.12.: the data moved from SIM2 to SIM1 two minutes after it had come,
    /// and SIM2 had no calls over LTE for 65 s.
    #[test]
    fn a_line_whose_data_moves_again_and_again_is_not_left_alone() {
        let (mut owner, launch, mut gate) = established();
        let me = observe(true).binding;
        owner.registered(me, 3 * S);
        // After a long session, and then the user cannot decide: the line
        // registers after 3 s, and the next move comes 10 s after that.
        let mut lost = 100 * S;
        let mut waits = Vec::new();
        for n in 1..=9 {
            let at = asked_again(&mut owner, &launch, &mut gate, lost, n);
            waits.push((at - lost) / S);
            owner.registered(me, at + 3 * S);
            lost = at + 13 * S;
        }
        assert_eq!(waits, [0, 0, 0, 7, 17, 17, 17, 17, 17]);
        // Once it stays, the next end is an ordinary one again.
        lost += 30 * S;
        assert_eq!(asked_again(&mut owner, &launch, &mut gate, lost, 10), lost);
    }

    /// The moves come faster than the line can register.
    #[test]
    fn a_session_which_ends_before_its_registration_is_excused_twice() {
        let (mut owner, launch, mut gate) = established();
        owner.registered(observe(true).binding, 3 * S);
        let mut lost = 100 * S;
        let mut waits = Vec::new();
        for n in 1..=5 {
            let at = asked_again(&mut owner, &launch, &mut gate, lost, n);
            waits.push((at - lost) / S);
            lost = at + 2 * S;
        }
        // The fourth one was never accepted: from here on as after a refusal.
        assert_eq!(waits, [0, 0, 8, 58, 118]);
    }

    /// The operator answers 403, or the network ends each session at once.
    #[test]
    fn a_network_which_never_registers_the_line_is_asked_ever_less() {
        for silent in [false, true] {
            let (mut owner, launch, mut gate) = established();
            let (mut last, mut gaps) = (0, Vec::new());
            for n in 1..=7 {
                if silent {
                    // Registered once, and then nobody answers any more.
                    owner.registered(observe(true).binding, last + 3 * S);
                    owner.close_for_new(false);
                }
                // However long the session was open without a registration.
                let lost = last + 40 * S;
                let at = asked_again(&mut owner, &launch, &mut gate, lost, n);
                gaps.push((at - last) / S);
                last = at;
            }
            assert_eq!(gaps, [60, 120, 240, 480, 900, 900, 900]);
        }
    }

    #[test]
    fn closed_cid6_needs_a_new_proven_session_for_each_pair_of_actions() {
        let (mut owner, launch, mut gate) = established();
        for (n, at) in [(1, 61_000_000_000), (2, 182_000_000_000)] {
            configure_cycle(&mut owner, &launch, &mut gate, at, Some(n));
            assert_eq!(
                owner.turn(
                    at + 1_000_000_000,
                    Some(closed(Some(n))),
                    &launch,
                    &mut gate
                ),
                Ok(Step::Blocked)
            );
        }
        assert_eq!(
            gate.log
                .borrow()
                .iter()
                .filter(|e| matches!(e, Event::Pdn(_)))
                .copied()
                .collect::<Vec<_>>(),
            [Event::Pdn(Action::Define), Event::Pdn(Action::Activate)].repeat(3)
        );
    }

    fn reopen_with_address() -> (State<JobStub, usize>, Launcher, Gate, u64) {
        let (mut owner, launch, mut gate) = established();
        gate.log.borrow_mut().clear();
        // An existing IPv6 address may outlive the closed CID6, even if its
        // routes remain visible. Release the earlier renewal on the loss.
        let lost = closed(Some(1));
        assert_eq!(
            owner.renew(1_000_000_000, Some(&lost), &launch),
            Renew::Ended
        );
        let at = 61_000_000_000;
        for (tick, obs, step) in [
            (0, lost.clone(), Step::Submitted),
            (1, lost.clone(), Step::Finished(Outcome::Confirmed)),
            (2, lost, Step::Submitted),
            (3, observe(true), Step::Finished(Outcome::Confirmed)),
        ] {
            assert_eq!(
                owner.turn(at + tick * POLL_NS, Some(obs), &launch, &mut gate),
                Ok(step)
            );
        }
        (owner, launch, gate, at + 4 * POLL_NS)
    }

    #[test]
    fn successor_with_retained_address_waits_for_the_helpers_own_readback() {
        for ready in [observe(true), unrouted()] {
            let (mut owner, launch, mut gate, at) = reopen_with_address();
            assert_eq!(
                owner.turn(at, Some(ready.clone()), &launch, &mut gate),
                Ok(Step::Blocked)
            );
            assert_eq!(submits(&gate), 0);
            assert_eq!(owner.renew(at, Some(&ready), &launch), Renew::Started);
            assert_eq!(
                owner.turn(at + POLL_NS, Some(ready.clone()), &launch, &mut gate),
                Ok(Step::Blocked)
            );
            assert_eq!(
                owner.renew(at + POLL_NS, Some(&ready), &launch),
                Renew::Renewed
            );
            assert_eq!(
                owner.turn(at + 2 * POLL_NS, Some(ready), &launch, &mut gate),
                Ok(Step::Ready)
            );
            assert_eq!(submits(&gate), 1);
            assert_eq!(
                gate.log
                    .borrow()
                    .iter()
                    .filter(|e| matches!(e, Event::Pdn(_)))
                    .count(),
                2
            );
        }
    }

    #[test]
    fn successor_is_blocked_without_a_successful_address_refresh() {
        for fault in 0..4 {
            let (mut owner, mut launch, mut gate, at) = reopen_with_address();
            let ready = observe(true);
            match fault {
                0 => launch.open_error = Some(Error::Stale),
                1 => launch.submit_error = true,
                2 => launch.results = VecDeque::from([Ok(Some(Exit::from_code(None)))]),
                _ => launch.results = VecDeque::from([Ok(None)]),
            }
            assert_eq!(
                owner.turn(at, Some(ready.clone()), &launch, &mut gate),
                Ok(Step::Blocked)
            );
            let _ = owner.renew(at, Some(&ready), &launch);
            let _ = owner.renew(at + POLL_NS, Some(&ready), &launch);
            assert_eq!(
                owner.turn(at + 2 * POLL_NS, Some(ready), &launch, &mut gate),
                Ok(Step::Blocked)
            );
            assert!(submits(&gate) <= 1);
        }
    }

    #[test]
    fn successor_cannot_transfer_a_helpers_readback_or_skip_it_on_another_loss() {
        for changed in 0..4 {
            let (mut owner, launch, mut gate, at) = reopen_with_address();
            let ready = observe(true);
            assert_eq!(
                owner.turn(at, Some(ready.clone()), &launch, &mut gate),
                Ok(Step::Blocked)
            );
            if changed == 3 {
                // Receipt of Activate plus an old IPv6 address is not a
                // second completed READY session, even after the cooldown.
                assert_eq!(
                    owner.turn(
                        at + 121_000_000_000,
                        Some(closed(Some(2))),
                        &launch,
                        &mut gate
                    ),
                    Ok(Step::Blocked)
                );
                assert_eq!(submits(&gate), 0);
                continue;
            }
            assert_eq!(owner.renew(at, Some(&ready), &launch), Renew::Started);
            assert_eq!(owner.renew(at + POLL_NS, None, &launch), Renew::Renewed);
            let mut other = ready;
            match changed {
                0 => other.link.as_mut().unwrap().index += 1,
                1 => other.binding.generation += 1,
                _ => other.generation.card_event += 1,
            }
            assert!(matches!(
                owner.turn(at + 2 * POLL_NS, Some(other), &launch, &mut gate),
                Ok(Step::Blocked) | Err(Error::Stale)
            ));
            assert_eq!(submits(&gate), 1);
        }
    }

    #[test]
    fn closed_cid6_rejects_adoption_gaps_rebind_and_conflicting_evidence() {
        for defect in 0..15 {
            let (mut owner, launch, mut gate) = established();
            let mut lost = closed(Some(1));
            match defect {
                0 => lost.closed = None,
                1 => lost.closed = Some(0),
                2 => lost.closed = Some(2),
                3 => lost.closed = Some(u32::MAX),
                4 => lost.binding.generation += 1,
                5 => lost.generation.run_ns += 1,
                6 => lost.generation.epoch += 1,
                7 => lost.generation.card_event += 1,
                8 => lost.link = observe(true).link,
                9 => lost.sim_ready = false,
                10 => lost.ps_act = 36,
                11 => lost.ps = 1,
                12 => gate.pdn = false,
                13 => {
                    owner.turn(1_000_000_000, None, &launch, &mut gate).unwrap();
                }
                _ => {
                    owner = State::default();
                    assert_eq!(
                        owner.turn(1_000_000_000, Some(observe(true)), &launch, &mut gate),
                        Ok(Step::Ready)
                    );
                }
            }
            gate.log.borrow_mut().clear();
            let result = owner.turn(61_000_000_000, Some(lost), &launch, &mut gate);
            // A new binding of the same card, or a new service: this owner
            // knows of no session, and the module says that none is open.
            // Both stayed without IMS for good.
            if matches!(defect, 4 | 14) {
                assert_eq!(result, Ok(Step::Submitted), "defect {defect}");
                assert!(gate.log.borrow().contains(&Event::Pdn(Action::Define)));
                continue;
            }
            assert!(matches!(result, Ok(Step::Blocked) | Err(Error::Stale)));
            assert!(gate.log.borrow().is_empty(), "defect {defect}");
        }
    }

    /// The whole of it as on 23.12.: a new process finds SIM2's session open,
    /// uses it for an hour, and the module then reports its end.
    #[test]
    fn a_session_found_open_after_a_restart_is_followed_by_a_new_one() {
        const S: u64 = 1_000_000_000;
        for before in [0, 2] {
            for gap in [false, true] {
                let (_, launch, mut gate) = setup(Some(0));
                gate.pdn = true;
                gate.receipts = true;
                gate.verdict = Some(Outcome::Confirmed);
                let mut owner = State::default();
                let mut found = observe(true);
                found.losses = Some(before);
                for at in 1..4 {
                    let step = owner.turn(at * S, Some(found.clone()), &launch, &mut gate);
                    assert_eq!(step, Ok(Step::Ready));
                }
                if gap {
                    // Wi-Fi calling, and SIM2 on 5G meanwhile.
                    let mut other = found.clone();
                    other.ps_act = 36;
                    let _ = owner.turn(3_000 * S, Some(other), &launch, &mut gate);
                }
                gate.log.borrow_mut().clear();
                configure_cycle(&mut owner, &launch, &mut gate, 3_600 * S, Some(before + 1));
            }
        }
    }

    /// The end came first: before a new start of the service, or before the
    /// line was begun again, whatever had stopped it.
    #[test]
    fn a_session_which_has_already_ended_is_followed_by_a_new_one() {
        const S: u64 = 1_000_000_000;
        for losses in [1, 3] {
            let (_, launch, mut gate) = setup(Some(0));
            gate.pdn = true;
            gate.receipts = true;
            gate.verdict = Some(Outcome::Confirmed);
            let mut owner = State::default();
            configure_cycle(&mut owner, &launch, &mut gate, 100 * S, Some(losses));
        }
        // An owner whose last step has no known end does nothing any more.
        let (mut owner, launch, mut gate) = established();
        gate.log.borrow_mut().clear();
        owner.fault = true;
        for at in 0..60 {
            let _ = owner.turn((200 + at) * S, Some(closed(Some(1))), &launch, &mut gate);
        }
        assert!(gate.log.borrow().is_empty());
        assert!(owner.start_over() && owner.again == 1 && !owner.excused(300 * S));
        configure_cycle(&mut owner, &launch, &mut gate, 300 * S, Some(1));
    }

    #[test]
    fn closed_cid6_must_keep_its_proof_until_an_actual_activation() {
        let at = 61_000_000_000;
        for fault in 0..5 {
            let (mut owner, launch, mut gate) = established();
            gate.log.borrow_mut().clear();
            gate.port_busy = usize::from(fault == 0);
            let mut turn = |tick, obs, gate: &mut Gate| {
                owner.turn(at + tick * POLL_NS, Some(obs), &launch, gate)
            };
            let lost = closed(Some(1));
            let started = turn(0, lost.clone(), &mut gate).unwrap();
            if fault == 0 {
                assert_eq!(started, Step::Pending);
            } else {
                assert_eq!(started, Step::Submitted);
            }
            let mut tick = 1;
            let evidence = match fault {
                0 | 1 => closed(Some(2)),
                2 => {
                    gate.verdict = Some(Outcome::Unknown);
                    lost.clone()
                }
                _ => {
                    assert_eq!(
                        turn(1, lost.clone(), &mut gate),
                        Ok(Step::Finished(Outcome::Confirmed))
                    );
                    if fault == 3 {
                        assert_eq!(turn(2, closed(None), &mut gate), Ok(Step::Blocked));
                        assert_eq!(turn(3, lost.clone(), &mut gate), Ok(Step::Blocked));
                        assert!(!gate.log.borrow().contains(&Event::Pdn(Action::Activate)));
                        continue;
                    }
                    gate.port_busy = 1;
                    assert_eq!(turn(2, lost.clone(), &mut gate), Ok(Step::Pending));
                    tick = 3;
                    observe(false)
                }
            };
            assert_eq!(
                turn(tick, evidence, &mut gate),
                Ok(Step::Finished(Outcome::Unknown))
            );
            assert_eq!(turn(tick + 1, lost, &mut gate), Ok(Step::Blocked));
            assert!(owner.fault);
            assert!(!gate.log.borrow().contains(&Event::Pdn(Action::Activate)));
            assert_eq!(
                gate.log
                    .borrow()
                    .iter()
                    .filter(|e| **e == Event::Pdn(Action::Define))
                    .count(),
                usize::from(fault != 0)
            );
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

    /// An address without routes: what a lapse or an earlier run leaves.
    fn unrouted() -> Observation {
        let mut obs = observe(true);
        obs.link.as_mut().unwrap().routed = false;
        obs
    }
    fn submits(gate: &Gate) -> usize {
        gate.log
            .borrow()
            .iter()
            .filter(|v| **v == Event::Submit)
            .count()
    }
    /// Configure confirmed at POLL_NS, as on the first start of a lane.
    fn configured() -> (State<JobStub, usize>, Launcher, Gate) {
        let (mut owner, launch, mut gate) = setup(Some(0));
        start(&mut owner, &launch, &mut gate);
        assert_eq!(
            owner.turn(POLL_NS, Some(observe(true)), &launch, &mut gate),
            Ok(Step::Finished(Outcome::Confirmed))
        );
        (owner, launch, gate)
    }

    #[test]
    fn route_proof_is_advisory_and_never_an_error() {
        let own = metric(Slot::Two);
        let base = header(Slot::Two);
        let session = base
            .clone()
            .sample(rows(Slot::Two).as_bytes(), &base)
            .unwrap();
        let routed = |raw: &str| session.clone().route(Some(raw.as_bytes())).routed();
        assert!(routed(&routes(Slot::Two)));
        // Unrelated rows of other interfaces and tables do not matter,
        // neither do rows of a layout this reader does not know: a route
        // without a device prints nine fields, other kernels may differ.
        let noise = route_row(Slot::One, ip(6), own, RTF_UP | RTF_EXPIRES)
            + &route_row(Slot::Two, ip(6), 1024, RTF_UP)
            + &format!(
                "{:032x} 00 {:032x} 00 {:032x} ffffffff 00000001 00000000 00200200         \n",
                0, 0, 0
            )
            + "1 2 3\n"
            + &"f".repeat(300)
            + "\n";
        assert!(routed(&(noise.clone() + &routes(Slot::Two))));
        let (first, second) = (ip(6), ip(10));
        let one = |metric, flags| route_row(Slot::Two, first, metric, flags);
        let other = route_row(Slot::Two, second, own, RTF_UP | RTF_EXPIRES);
        // Not seen: one lapsed, a permanent one, a gateway, another metric,
        // another interface, a wider prefix, garbage or an unreadable file.
        for bad in [
            String::new(),
            other.clone(),
            one(own, RTF_UP) + &other,
            one(own, RTF_EXPIRES) + &other,
            one(own, RTF_UP | RTF_EXPIRES | RTF_GATEWAY) + &other,
            one(1024, RTF_UP | RTF_EXPIRES) + &other,
            one(metric(Slot::One), RTF_UP | RTF_EXPIRES) + &other,
            route_row(Slot::One, first, own, RTF_UP | RTF_EXPIRES) + &other,
            one(own, RTF_UP | RTF_EXPIRES).replacen(" 80 ", " 7f ", 1) + &other,
            routes(Slot::Two).replacen(" 80 ", " 800 ", 1),
            noise,
        ] {
            assert!(!routed(&bad));
        }
        assert!(!session.clone().route(Some(b"\xff\xfe\n")).routed());
        assert!(!session.clone().route(None).routed());
        assert!(!session
            .clone()
            .route(Some(&vec![b'\n'; MAX_ROUTES + 1]))
            .routed());
        // Without a usable session there is nothing to prove.
        assert!(!base.route(Some(routes(Slot::Two).as_bytes())).routed());
        // The proof is no part of a link's identity or of its readiness:
        // every comparison of the journal path stays as it was.
        assert!(observe(true).link == unrouted().link);
        assert!(observe(true) == unrouted());
        assert_eq!(unrouted().sample().map(|s| s.link), Ok(iface::Link::Ready));
        assert!(unrouted().continues(&observe(true), Action::Configure));
    }

    #[test]
    fn routes_not_seen_in_proc_never_block_or_abort_the_lane_and_a_restart_renews() {
        // Live 19.12: configured, the helper's exit 0 is its proof, while
        // /proc/net/ipv6_route does not show the routes in our form.
        let (mut owner, launch, mut gate) = setup(Some(0));
        start(&mut owner, &launch, &mut gate);
        assert_eq!(
            owner.turn(POLL_NS, Some(unrouted()), &launch, &mut gate),
            Ok(Step::Finished(Outcome::Confirmed))
        );
        assert!(!owner.fault && gate.reserved.is_none());
        assert_eq!(
            owner.turn(2 * POLL_NS, Some(unrouted()), &launch, &mut gate),
            Ok(Step::Ready)
        );
        // Nothing early: the routes have never been seen in that form.
        for at in [3 * POLL_NS, RETRY_NS, 10 * RETRY_NS] {
            assert_eq!(owner.renew(at, Some(&unrouted()), &launch), Renew::Idle);
        }
        assert_eq!(owner.deadline_ns(), Some(POLL_NS + RENEW_NS));
        // The schedule alone renews; exit 0 is proof enough.
        let due = POLL_NS + RENEW_NS;
        assert_eq!(owner.renew(due, Some(&unrouted()), &launch), Renew::Started);
        assert_eq!(
            owner.renew(due + POLL_NS, Some(&unrouted()), &launch),
            Renew::Renewed
        );
        assert_eq!(
            owner.renewal.as_ref().unwrap().due,
            due + POLL_NS + RENEW_NS
        );
        assert_eq!(submits(&gate), 2);

        // The service starts again with what the last run left: the
        // interface with its address, routes of unknown age that /proc may
        // or may not show. Ready at once, no journal step; the pinned
        // helper renews (or restores) the routes right away.
        for leftover in [unrouted(), observe(true)] {
            let (mut owner, launch, mut gate) = setup(Some(0));
            assert_eq!(
                owner.turn(0, Some(leftover.clone()), &launch, &mut gate),
                Ok(Step::Ready)
            );
            assert_eq!(*gate.log.borrow(), [Event::Open]);
            assert_eq!(owner.renew(1, Some(&leftover), &launch), Renew::Started);
            // The journal path waits for that run, and claims nothing.
            assert_eq!(
                owner.turn(2, Some(leftover.clone()), &launch, &mut gate),
                Ok(Step::Ready)
            );
            assert_eq!(
                owner.renew(POLL_NS, Some(&leftover), &launch),
                Renew::Renewed
            );
            assert_eq!(owner.renewal.as_ref().unwrap().due, POLL_NS + RENEW_NS);
            assert!(!gate
                .log
                .borrow()
                .iter()
                .any(|e| matches!(e, Event::Serial | Event::Claim(_))));
            assert_eq!(submits(&gate), 1);
        }

        // A helper that cannot be admitted now takes no readiness away.
        let (mut owner, mut launch, mut gate) = setup(Some(0));
        launch.open_error = Some(Error::InProgress);
        assert_eq!(
            owner.turn(0, Some(observe(true)), &launch, &mut gate),
            Ok(Step::Ready)
        );
        assert!(owner.renewal.is_none());
        launch.open_error = None;
        assert_eq!(
            owner.turn(1, Some(observe(true)), &launch, &mut gate),
            Ok(Step::Ready)
        );
        assert!(owner.renewal.is_some());
    }

    #[test]
    fn a_renewal_never_moves_the_clock_of_the_journal_path() {
        let (mut owner, launch, mut gate) = setup(Some(0));
        start(&mut owner, &launch, &mut gate);
        // A renewal turn later than the next journal turn: the pending
        // configuration must not be settled as uncertain for it.
        assert_eq!(owner.renew(5 * POLL_NS, None, &launch), Renew::Idle);
        assert_eq!(
            owner.turn(POLL_NS, Some(observe(true)), &launch, &mut gate),
            Ok(Step::Finished(Outcome::Confirmed))
        );
        assert!(!owner.fault);
    }

    #[test]
    fn renewal_comes_before_the_routes_lapse_and_not_more_often() {
        let (mut owner, launch, gate) = configured();
        let ready = observe(true);
        let t0 = POLL_NS;
        assert_eq!(owner.renewal.as_ref().unwrap().due, t0 + RENEW_NS);
        // RENEW_NS is half of the helper's longest route lifetime.
        assert_eq!(RENEW_NS, 3_600_000_000_000 / 2);
        let mut renewed = Vec::new();
        let mut at = t0;
        // Three hours of turns, the client running all the time.
        while at < t0 + 3 * 2 * RENEW_NS {
            at += 7 * RECHECK_NS;
            match owner.renew(at, Some(&ready), &launch) {
                Renew::Started => {
                    assert_eq!(owner.deadline_ns(), Some(at + POLL_NS));
                    at += POLL_NS;
                    assert_eq!(owner.renew(at, Some(&ready), &launch), Renew::Renewed);
                    renewed.push(at);
                }
                Renew::Idle => {
                    let due = owner.renewal.as_ref().unwrap().due;
                    assert!(at < due && owner.deadline_ns() == Some(due));
                }
                other => panic!("{other:?}"),
            }
        }
        // Every half-life, never later, and only then: the sixth falls
        // just after the three hours.
        assert_eq!(renewed.len(), 5);
        let mut last = t0;
        for at in renewed {
            assert!(at - last >= RENEW_NS && at - last <= RENEW_NS + 7 * RECHECK_NS + POLL_NS);
            last = at;
        }
        assert_eq!(submits(&gate), 6);
        // The journal saw the one configuration only.
        assert_eq!(
            gate.log
                .borrow()
                .iter()
                .filter(|e| matches!(e, Event::Claim(_)))
                .count(),
            1
        );
    }

    #[test]
    fn lapsed_routes_are_restored_at_once_but_at_most_once_a_minute() {
        let (mut owner, mut launch, gate) = configured();
        let t = POLL_NS + RETRY_NS;
        // Seen in place once: from now on their absence counts.
        assert_eq!(
            owner.renew(t - 1, Some(&observe(true)), &launch),
            Renew::Idle
        );
        // The routes went early, e.g. a shorter address lifetime.
        assert_eq!(owner.renew(t, Some(&unrouted()), &launch), Renew::Started);
        assert_eq!(
            owner.renew(t + POLL_NS, Some(&unrouted()), &launch),
            Renew::Renewed
        );
        // Still not seen: again, but only after a minute.
        for at in [t + 2 * POLL_NS, t + RETRY_NS - 1] {
            assert_eq!(owner.renew(at, Some(&unrouted()), &launch), Renew::Idle);
            assert_eq!(owner.deadline_ns(), Some(t + RETRY_NS));
        }
        // A refusal (busy, unavailable) waits the same minute.
        launch.results = VecDeque::from([Ok(Some(Exit::Busy))]);
        assert_eq!(
            owner.renew(t + RETRY_NS, Some(&unrouted()), &launch),
            Renew::Started
        );
        assert_eq!(
            owner.renew(t + RETRY_NS + POLL_NS, Some(&unrouted()), &launch),
            Renew::Retry
        );
        launch.results = VecDeque::from([Ok(Some(Exit::Success))]);
        assert_eq!(
            owner.renew(t + 2 * RETRY_NS - 1, Some(&unrouted()), &launch),
            Renew::Idle
        );
        assert_eq!(
            owner.renew(t + 2 * RETRY_NS, Some(&unrouted()), &launch),
            Renew::Started
        );
        let back = t + 2 * RETRY_NS + POLL_NS;
        assert_eq!(
            owner.renew(back, Some(&observe(true)), &launch),
            Renew::Renewed
        );
        assert_eq!(owner.renewal.as_ref().unwrap().due, back + RENEW_NS);
        assert_eq!(
            owner.renew(back + RETRY_NS, Some(&observe(true)), &launch),
            Renew::Idle
        );
        assert_eq!(submits(&gate), 4);
    }

    #[test]
    fn renewal_ends_with_the_lane_generation_interface_or_session() {
        for field in 0..7 {
            let (mut owner, launch, gate) = configured();
            let mut next = observe(true);
            match field {
                0 => next.binding.generation += 1,
                1 => next.generation.epoch += 1,
                2 => next.generation.card_event += 1,
                3 => next.link = None,
                4 => next.link.as_mut().unwrap().index += 1,
                5 => next.link.as_mut().unwrap().alias = None,
                _ => next.link.as_mut().unwrap().session = None,
            }
            let due = POLL_NS + RENEW_NS;
            assert_eq!(owner.renew(due, Some(&next), &launch), Renew::Ended);
            assert!(owner.renewal.is_none());
            // Not even when the old observation comes back: the routes of
            // that configuration lapse by themselves.
            assert_eq!(
                owner.renew(due + 1, Some(&observe(true)), &launch),
                Renew::Idle
            );
            assert_eq!(
                owner.renew(due + RENEW_NS, Some(&observe(true)), &launch),
                Renew::Idle
            );
            assert_eq!(submits(&gate), 1);
            assert_eq!(owner.deadline_ns(), None);
        }
        // A change while the helper runs cancels it.
        let (mut owner, launch, gate) = configured();
        let due = POLL_NS + RENEW_NS;
        let mut slow = launch;
        slow.results = VecDeque::from([Ok(None)]);
        assert_eq!(
            owner.renew(due, Some(&observe(true)), &slow),
            Renew::Started
        );
        let mut next = observe(true);
        next.generation.epoch += 1;
        assert_eq!(owner.renew(due + POLL_NS, Some(&next), &slow), Renew::Ended);
        assert!(owner.renewal.is_none());
        assert_eq!(
            gate.log
                .borrow()
                .iter()
                .filter(|e| **e == Event::Cancel)
                .count(),
            1
        );
        // Ending the lane from outside does the same.
        let (mut owner, launch, gate) = configured();
        owner.end_renewal();
        assert_eq!(owner.renew(due, Some(&observe(true)), &launch), Renew::Idle);
        assert_eq!(submits(&gate), 1);
    }

    #[test]
    fn a_torn_sample_or_radio_move_only_postpones_and_an_unknown_end_stops() {
        let (mut owner, mut launch, gate) = configured();
        let due = POLL_NS + RENEW_NS;
        assert_eq!(owner.renew(due, None, &launch), Renew::Waiting);
        let mut moving = observe(true);
        moving.ps = 0;
        assert_eq!(owner.renew(due + 1, Some(&moving), &launch), Renew::Waiting);
        assert_eq!(owner.deadline_ns(), Some(due + 1 + RECHECK_NS));
        assert_eq!(submits(&gate), 1);
        // A torn sample while it runs waits for the deadline.
        launch.results = VecDeque::from([Ok(None)]);
        assert_eq!(
            owner.renew(due + 2, Some(&observe(true)), &launch),
            Renew::Started
        );
        assert_eq!(owner.renew(due + 3, None, &launch), Renew::Waiting);
        // An uncertain end: no further renewal of this configuration.
        assert_eq!(
            owner.renew(due + 2 + LIMIT_NS, None, &launch),
            Renew::Stopped
        );
        launch.results = VecDeque::from([Ok(Some(Exit::Success))]);
        for at in [due + 3 * LIMIT_NS, due + RENEW_NS, due + 2 * RENEW_NS] {
            // At most the cancelled run is reaped.
            let step = owner.renew(at, Some(&unrouted()), &launch);
            assert!(matches!(step, Renew::Idle | Renew::Waiting), "{step:?}");
        }
        assert_eq!(submits(&gate), 2);
        for exit in [Exit::Uncertain, Exit::Unexpected] {
            let (mut owner, mut launch, gate) = configured();
            launch.results = VecDeque::from([Ok(Some(exit))]);
            assert_eq!(
                owner.renew(due, Some(&observe(true)), &launch),
                Renew::Started
            );
            assert_eq!(
                owner.renew(due + POLL_NS, Some(&observe(true)), &launch),
                Renew::Stopped
            );
            assert_eq!(
                owner.renew(due + RENEW_NS, Some(&unrouted()), &launch),
                Renew::Idle
            );
            assert_eq!(submits(&gate), 2);
        }
    }

    #[test]
    fn a_renewal_never_runs_beside_a_configuration_of_the_journal() {
        // A renewal in flight: the journal path waits, claiming nothing.
        let (mut owner, mut launch, mut gate) = setup(Some(0));
        launch.results = VecDeque::from([Ok(None)]);
        owner.renewal = Some(Renewal {
            binding: observe(true).binding,
            generation: observe(true).generation,
            link: observe(true).link.unwrap(),
            image: 7,
            due: 0,
            not_before: 0,
            stopped: false,
            verified: false,
            seen: false,
        });
        assert_eq!(
            owner.renew(1, Some(&observe(true)), &launch),
            Renew::Started
        );
        assert_eq!(
            owner.turn(2, Some(observe(false)), &launch, &mut gate),
            Ok(Step::Blocked)
        );
        assert_eq!(*gate.log.borrow(), [Event::Submit]);
        // And a renewal waits while a configuration is in flight.
        let (mut owner, mut launch, mut gate) = setup(Some(0));
        launch.results = VecDeque::from([Ok(None)]);
        start(&mut owner, &launch, &mut gate);
        owner.renewal = Some(Renewal {
            binding: observe(true).binding,
            generation: observe(true).generation,
            link: observe(true).link.unwrap(),
            image: 7,
            due: 0,
            not_before: 0,
            stopped: false,
            verified: false,
            seen: false,
        });
        assert_eq!(
            owner.renew(1, Some(&observe(true)), &launch),
            Renew::Waiting
        );
        assert_eq!(submits(&gate), 1);
    }
}
