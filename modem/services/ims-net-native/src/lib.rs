// SPDX-License-Identifier: GPL-2.0-or-later
//! Native, lane-specific IMS link owner. All Linux operations are behind a
//! narrow private port. No command execution or IP packet generation.
#![deny(unsafe_op_in_unsafe_fn)]
use std::{ffi::OsStr, net::Ipv6Addr};

// The one address type of the service, see there.
#[allow(dead_code)]
#[path = "../../ims-core/src/address.rs"]
mod address;
mod cid3;
mod controller;
mod journal;
mod linux;
mod netlink;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Service,
    Sim2Once,
}

impl Mode {
    pub fn select(
        runtime: Option<&OsStr>,
        mut args: impl Iterator<Item = impl AsRef<OsStr>>,
    ) -> Option<Self> {
        let path = runtime?.to_str()?;
        match (path, args.next()) {
            ("/run/a22x", None) => Some(Self::Service),
            ("/run/a22x" | "/run/a22x-selected", Some(single))
                if single.as_ref() == "--sim2-once" && args.next().is_none() =>
            {
                Some(Self::Sim2Once)
            }
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Service => "a22x1",
            Self::Sim2Once => "a22x2",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Exit {
    Success = 0,
    Usage = 64,
    Unavailable = 69,
    Busy = 73,
    /// One-shot call only. It ended without a usable address or without all
    /// routes, and every change of its own was read back afterwards: the
    /// same link, exactly the wanted settings, no route in doubt. The same
    /// call can be made again at any time.
    Unfinished = 74,
    Unknown = 75,
}

/// The foreground service and the one-shot adapter share identical link
/// policy. Only main chooses a mode. No addresses appear in diagnostics.
pub fn run(mode: Mode) -> Exit {
    linux::run(mode)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Fault {
    ReceiptPending,
    Missing,
    Invalid,
    Stale,
    Busy,
    Stopped,
    Unknown,
}
type Result<T> = std::result::Result<T, Fault>;
const MAX_ROUTE_SECONDS: u32 = 3600;

/// Restrict the session to real IPv6 unicast space and locally assigned
/// private IPv6. In particular no zones, mapped or compatible IPv4, loopback,
/// multicast, link-local peers, textual routes, or unspecified destinations.
fn unicast(ip: Ipv6Addr) -> bool {
    let first = ip.segments()[0];
    first & 0xe000 == 0x2000 || first & 0xfe00 == 0xfc00
}

#[derive(Clone, Eq, PartialEq)]
struct Alias {
    raw: Box<[u8]>,
    /// The link-local address of the network, or for IPv4 the address of the
    /// session.
    local: Ipv6Addr,
    peers: [Option<Ipv6Addr>; 2],
}
impl Alias {
    fn parse(raw: &[u8]) -> Result<Option<Self>> {
        let text = std::str::from_utf8(raw)
            .map_err(|_| Fault::Invalid)?
            .strip_suffix('\n')
            .ok_or(Fault::Invalid)?;
        if text.is_empty() {
            return Ok(None);
        }
        if text.len() > 255 {
            return Err(Fault::Invalid);
        }
        if text.starts_with("v4=") {
            let (local, peers) = address::v4_session(text).ok_or(Fault::Invalid)?;
            return Ok(Some(Self {
                raw: raw.into(),
                local,
                peers: [peers.first().copied(), peers.get(1).copied()],
            }));
        }
        let mut words = text.split(' ');
        let mut next = || {
            let s = words.next().ok_or(Fault::Invalid)?;
            if s.is_empty() || !s.bytes().all(|c| c.is_ascii_hexdigit() || c == b':') {
                return Err(Fault::Invalid);
            }
            s.parse::<Ipv6Addr>().map_err(|_| Fault::Invalid)
        };
        let local = next()?;
        let slots = [next()?, next()?];
        if words.next().is_some() || !local.is_unicast_link_local() {
            return Err(Fault::Invalid);
        }
        let mut peers = [None, None];
        for peer in slots {
            if peer.is_unspecified() {
                continue;
            }
            if !unicast(peer) {
                return Err(Fault::Invalid);
            }
            if peers[0] != Some(peer) {
                peers[usize::from(peers[0].is_some())] = Some(peer);
            }
        }
        if peers[0].is_none() {
            return Err(Fault::Invalid);
        }
        Ok(Some(Self {
            raw: raw.into(),
            local,
            peers,
        }))
    }
}

impl Alias {
    fn is_v4(&self) -> bool {
        address::ipv4(self.local).is_some()
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct Identity {
    device: u64,
    inode: u64,
    index: u32,
}
#[derive(Clone, Eq, PartialEq)]
struct Binding {
    iface: Identity,
    alias: Option<Alias>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct Source {
    address: Ipv6Addr,
    created: u32,
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct Lease {
    source: Source,
    valid_s: u32,
}
struct Leases {
    usable: Option<Lease>,
    multiple: bool,
}
/// Exactly one on-link host destination, with a specific preferred source.
/// Only the route of IPv6 has a lifetime.
#[derive(Clone, Copy, Eq, PartialEq)]
struct Route {
    iface: Identity,
    peer: Ipv6Addr,
    source: Source,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Setting {
    NoDefault,
    NoRouterPreference,
    Prefix,
    Autoconf,
    AcceptRa,
    /// The first question for a router again after 1 s, and then every 2 s
    /// until one answers. The kernel doubles the pause without an end: on 24
    /// December the first ones were lost, and SIM1 had its address after 129 s.
    Again,
    Pause,
    Up,
    /// The knob of `Pause` once nobody has answered for some time: from there
    /// the kernel doubles the pause up to a minute, so that a network which
    /// never answers does not keep the radio awake.
    Rest,
}

impl Setting {
    const ORDER: [Self; 8] = [
        Self::NoDefault,
        Self::NoRouterPreference,
        Self::Prefix,
        Self::Autoconf,
        Self::AcceptRa,
        Self::Again,
        Self::Pause,
        Self::Up,
    ];

    fn value(self) -> u32 {
        match self {
            Self::NoDefault | Self::NoRouterPreference => 0,
            Self::AcceptRa | Self::Pause => 2,
            Self::Rest => 60,
            _ => 1,
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq, Debug)]
enum Match {
    Missing,
    /// Our own entry, with its remaining lifetime in whole seconds.
    Exact(u32),
    /// Our own entry whose preferred source the kernel has cleared, as it
    /// does when the address itself goes away. Everything else is ours.
    Orphan,
    Foreign,
}

/// What a waiting link shows, in numbers only: never an address, a prefix
/// or an identifier. Diagnostics, no decision depends on it.
#[derive(Clone, Copy, Default, Eq, PartialEq, Debug)]
struct Facts {
    /// Link-local addresses, public addresses, and public ones which are
    /// tentative, deprecated or temporary.
    local: u32,
    global: u32,
    unusable: u32,
    rx: u32,
    tx: u32,
    dropped: u32,
}

/// A route of ours is renewed once half of the lifetime it could have now
/// has gone: the 5 s service tick and a one-shot call at half-life both
/// renew long before it lapses, and never more often than needed.
fn renewal_due(left_s: u32, valid_s: u32) -> bool {
    left_s.saturating_mul(2) <= valid_s
}

/// Every effect has a separate readback. The owner only ever receives
/// coarse faults. Failure after a possibly delivered request is terminal.
trait Port {
    fn attached(&self) -> bool;
    fn binding(&self) -> Result<Binding>;
    fn setting(&self, which: Setting) -> Result<u32>;
    fn configure(&mut self, which: Setting) -> Result<()>;
    fn leases(&self, owner: &Binding) -> Result<Leases>;
    fn route(&self, target: Route) -> Result<Match>;
    fn add(&mut self, target: Route, valid_s: u32) -> Result<()>;
    /// Replace an existing exact entry with the same one and a new lifetime.
    fn refresh(&mut self, target: Route, valid_s: u32) -> Result<()>;
    fn remove(&mut self, target: Route) -> Result<()>;
    /// The one IPv4 address of the link: ours, none, or somebody else's.
    fn v4_address(&self, _owner: &Binding, _own: Ipv6Addr) -> Result<Match> {
        Err(Fault::Invalid)
    }
    /// Another address with our private mark, from a session which is over.
    /// The link going down does not take it away, unlike one of IPv6.
    fn v4_leftover(&self, _owner: &Binding, _own: Ipv6Addr) -> Result<Option<Ipv6Addr>> {
        Err(Fault::Invalid)
    }
    /// Whether a packet may arrive here although the best route to its sender
    /// leads elsewhere, e.g. to the same private address on the other line.
    fn v4_loose(&self) -> Result<bool> {
        Err(Fault::Invalid)
    }
    fn set_v4_loose(&mut self) -> Result<()> {
        Err(Fault::Invalid)
    }
    fn set_v4_address(&mut self, _own: Ipv6Addr, _present: bool) -> Result<()> {
        Err(Fault::Invalid)
    }
    fn primary_capture(&self, owner: &Binding) -> Result<cid3::Snapshot>;
    fn primary_snapshot(&self, owner: &Binding) -> Option<cid3::Snapshot> {
        self.primary_capture(owner).ok()
    }
    fn retire(&mut self, owner: &Binding, plan: &cid3::Plan) -> Result<()>;
    fn stopping(&self) -> bool;
    fn facts(&self) -> Option<Facts> {
        None
    }
}
