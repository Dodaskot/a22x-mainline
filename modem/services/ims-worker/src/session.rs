//! Pure parsing of a supplied lane-specific sample. No sysfs or modem I/O.
use crate::Slot;
use std::net::Ipv6Addr;

mod observation;
pub use observation::{
    equipment_quiet, equipment_radio, packet_lte, EquipmentError, PacketLte, QuietSource,
    QuietWindow, RadioGeneration, Terminal,
};

pub fn interface(slot: Slot) -> &'static str {
    match slot {
        Slot::One => "a22x1",
        Slot::Two => "a22x2",
    }
}

/// The bearer is intentionally not Debug. Only equality and the selected proxy
/// are needed by the controller. An unused backup may change without teardown.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Session {
    local: Ipv6Addr,
    primary: Ipv6Addr,
    backup: Option<Ipv6Addr>,
}

use crate::address::{same_version, usable as valid};

impl Session {
    pub fn new(local: Ipv6Addr, primary: Ipv6Addr, backup: Option<Ipv6Addr>) -> Option<Self> {
        // The path to a proxy has the IP version of its own address.
        let reachable = |p: Ipv6Addr| valid(p) && same_version(local, p);
        if !valid(local) || !reachable(primary) || backup.is_some_and(|p| !reachable(p)) {
            return None;
        }
        Some(Self {
            local,
            primary,
            backup: backup.filter(|p| p != &primary),
        })
    }

    pub fn parse(slot: Slot, alias: &str, if_inet6: &str) -> Option<Self> {
        let mut words = alias.split_ascii_whitespace();
        words.next()?;
        let candidates = [words.next()?, words.next()?];
        if words.next().is_some() {
            return None;
        }
        let mut peers = candidates
            .into_iter()
            .filter_map(|s| s.parse().ok())
            .filter(|ip| valid(*ip));
        let primary = peers.next()?;
        let backup = peers.next();
        for row in if_inet6.lines() {
            let mut fields = row.split_ascii_whitespace();
            let Some(ip) = fields.next() else { continue };
            if fields.nth(2) != Some("00") || fields.nth(1) != Some(interface(slot)) {
                continue;
            }
            if ip.len() != 32 || !ip.as_bytes().iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            return Self::new(
                Ipv6Addr::from(u128::from_str_radix(ip, 16).ok()?),
                primary,
                backup,
            );
        }
        None
    }

    pub fn local(self) -> Ipv6Addr {
        self.local
    }
    pub fn primary(self) -> Ipv6Addr {
        self.primary
    }
    pub fn backup(self) -> Option<Ipv6Addr> {
        self.backup
    }
    pub fn contains(self, peer: Ipv6Addr) -> bool {
        peer == self.primary || Some(peer) == self.backup
    }

    pub fn same(self, current: Self, peer: Option<Ipv6Addr>) -> bool {
        match peer {
            None => self == current,
            Some(p) => self.local == current.local && self.contains(p) && current.contains(p),
        }
    }
}

/// A missing observation never proves continuity, even if both are missing.
/// Before selection the ordered candidate list must match. Afterwards an
/// unused backup may change, but the selected peer must be present in both.
pub fn same_session(
    original: Option<Session>,
    current: Option<Session>,
    peer: Option<Ipv6Addr>,
) -> bool {
    original
        .zip(current)
        .is_some_and(|(old, new)| old.same(new, peer))
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Network {
    pub lte: bool,
    pub session: Option<Session>,
}
