// SPDX-License-Identifier: GPL-2.0-or-later
//! Native, lane-specific IMS link owner. All Linux operations are behind a
//! narrow private port. No command execution or IP packet generation.
#![deny(unsafe_op_in_unsafe_fn)]
use std::{ffi::OsStr, net::Ipv6Addr};

mod controller;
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
    Unknown = 75,
}

/// The foreground service and the one-shot adapter share identical link
/// policy. Only main chooses a mode. No addresses appear in diagnostics.
pub fn run(mode: Mode) -> Exit {
    linux::run(mode)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Fault {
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
/// Exactly one on-link IPv6 /128 destination, with a specific preferred source.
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
    Up,
}

impl Setting {
    const ORDER: [Self; 6] = [
        Self::NoDefault,
        Self::NoRouterPreference,
        Self::Prefix,
        Self::Autoconf,
        Self::AcceptRa,
        Self::Up,
    ];

    fn value(self) -> u32 {
        match self {
            Self::NoDefault | Self::NoRouterPreference => 0,
            Self::AcceptRa => 2,
            _ => 1,
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq, Debug)]
enum Match {
    Missing,
    Exact,
    Foreign,
}

/// Every effect has a separate readback. The owner only ever receives
/// coarse faults. Failure after a possibly delivered request is terminal.
trait Port {
    fn attached(&self) -> bool;
    fn binding(&self) -> Result<Binding>;
    fn setting(&self, which: Setting) -> Result<u32>;
    fn configure(&mut self, which: Setting) -> Result<()>;
    fn lease(&self, owner: &Binding) -> Result<Option<Lease>>;
    fn route(&self, target: Route) -> Result<Match>;
    fn add(&mut self, target: Route, valid_s: u32) -> Result<()>;
    fn remove(&mut self, target: Route) -> Result<()>;
    fn stopping(&self) -> bool;
}
