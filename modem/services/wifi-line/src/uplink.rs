// SPDX-License-Identifier: GPL-2.0-or-later
//! The one validated Wi-Fi uplink. The kernel says when something changes,
//! and at once when the link or its address is gone. NetworkManager says
//! what the link is good for: its single reply with all objects is one
//! coherent sample. An uplink which is not the same anymore gets a new epoch,
//! even if the interface index is.
use crate::SECOND;
use dbus::{
    arg::{prop_cast, PropMap, RefArg},
    Message, MessageType, Path,
};
use std::{
    collections::HashMap,
    io,
    mem::{size_of, zeroed},
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    num::{NonZeroU32, NonZeroU64},
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
};

pub(crate) const NM: &str = "org.freedesktop.NetworkManager";
pub(crate) const DEVICE: &str = "org.freedesktop.NetworkManager.Device";
pub(crate) const WIRELESS: &str = "org.freedesktop.NetworkManager.Device.Wireless";
pub(crate) const POINT: &str = "org.freedesktop.NetworkManager.AccessPoint";
pub(crate) const IP4: &str = "org.freedesktop.NetworkManager.IP4Config";
pub(crate) const IP6: &str = "org.freedesktop.NetworkManager.IP6Config";

const WIFI: u32 = 2;
const ACTIVATED: u32 = 100;
const FULL: u32 = 4;

const REPLY_NS: u64 = 5 * SECOND;
/// Several kernel messages belong to one change.
const SETTLE_NS: u64 = SECOND / 4;
const RETRY_NS: u64 = 10 * SECOND;
/// Connectivity can change without any kernel message.
const AGAIN_NS: u64 = 60 * SECOND;
const SERVERS: usize = 3;

/// The values which make an uplink the same one.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Link {
    pub interface: String,
    /// The activation, which is new after every reconnect.
    active: String,
    /// IPv4 if there is a complete one, otherwise the IPv6 router.
    address: Option<Ipv4Addr>,
    gateway: Option<IpAddr>,
    pub servers: Vec<IpAddr>,
    /// The access point. Roaming within one network does not change the link.
    pub node: [u8; 6],
}

impl Link {
    fn same(&self, other: &Self) -> bool {
        (&self.interface, &self.active, self.address, self.gateway)
            == (
                &other.interface,
                &other.active,
                other.address,
                other.gateway,
            )
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Uplink {
    pub epoch: NonZeroU64,
    pub index: NonZeroU32,
    pub link: Link,
    /// The present connection has no Internet at the moment, or a check has
    /// failed. A path which stands knows better, and a new one must wait.
    pub doubtful: bool,
}

/// What NetworkManager says about the Wi-Fi of this phone.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Wifi {
    /// Not connected, or nobody has answered.
    #[default]
    Absent,
    /// Connected, but there is no way into the Internet: perhaps a login page.
    Closed,
    Open,
}

/// The connection which would be used, and how good it is.
struct Found {
    link: Link,
    open: bool,
    /// Of the access point in percent.
    strength: Option<u8>,
}

pub(crate) type Objects = HashMap<Path<'static>, HashMap<String, PropMap>>;

fn path(map: &PropMap, key: &str) -> Option<String> {
    let path = map.get(key)?.as_str()?;
    (path != "/").then(|| path.to_owned())
}

/// Exactly one activated Wi-Fi device with the whole Internet behind it. A
/// login page, a limited network and two candidates are no uplink. Without
/// such a one, a single connected device without the Internet is told.
fn select(objects: &Objects) -> Option<Found> {
    let number = |map: &PropMap, key: &str| prop_cast::<u32>(map, key).copied();
    // Without its own check NetworkManager cannot say more than unknown.
    let checked = objects
        .values()
        .filter_map(|o| o.get(NM))
        .any(|root| prop_cast::<bool>(root, "ConnectivityCheckAvailable") == Some(&true));
    let object = |path: &str, kind: &str| objects.get(&Path::new(path).ok()?)?.get(kind);
    let found = objects.values().filter_map(|o| {
        let device = o.get(DEVICE)?;
        let good = |key| match number(device, key) {
            Some(FULL) => true,
            Some(0) => !checked,
            _ => false,
        };
        if number(device, "DeviceType") != Some(WIFI) || number(device, "State") != Some(ACTIVATED)
        {
            return None;
        }
        let open = good("Ip4Connectivity") || good("Ip6Connectivity");
        let interface = prop_cast::<String>(device, "Interface")?.clone();
        let active = path(device, "ActiveConnection")?;
        let four = path(device, "Ip4Config").and_then(|p| object(&p, IP4));
        let six = path(device, "Ip6Config").and_then(|p| object(&p, IP6));
        let router = |map: Option<&PropMap>| -> Option<IpAddr> {
            prop_cast::<String>(map?, "Gateway")?.parse().ok()
        };
        let address = four.and_then(address);
        let (address, gateway) = match (address, router(four)) {
            (Some(a), Some(g)) => (Some(a), Some(g)),
            _ => (None, Some(router(six)?)),
        };
        let mut servers = four.map(named).unwrap_or_default();
        servers.extend(six.map(numbered).unwrap_or_default());
        servers.truncate(SERVERS);
        let point = o
            .get(WIRELESS)
            .and_then(|w| path(w, "ActiveAccessPoint"))
            .and_then(|p| object(&p, POINT));
        let node = point
            .and_then(|p| hardware(prop_cast::<String>(p, "HwAddress")?))
            .unwrap_or_default();
        Some(Found {
            link: Link {
                interface,
                active,
                address,
                gateway,
                servers,
                node,
            },
            open,
            strength: point.and_then(|p| prop_cast::<u8>(p, "Strength").copied()),
        })
    });
    let (open, closed): (Vec<_>, Vec<_>) = found.partition(|f| f.open);
    let mut best = if open.is_empty() { closed } else { open };
    best.pop().filter(|_| best.is_empty())
}

/// The rows of an aa{sv} property which have this text.
fn rows(map: &PropMap, key: &str, field: &str) -> Vec<String> {
    let Some(list) = map.get(key).and_then(|v| v.0.as_iter()) else {
        return Vec::new();
    };
    // A variant of an array may itself be wrapped once.
    let list: Vec<&dyn RefArg> = list.collect();
    let mut out = Vec::new();
    for row in list {
        let Some(mut pairs) = row.as_iter() else {
            continue;
        };
        while let (Some(k), Some(v)) = (pairs.next(), pairs.next()) {
            if k.as_str() == Some(field) {
                let text = v
                    .as_str()
                    .or_else(|| v.as_iter()?.next()?.as_str())
                    .map(str::to_owned);
                out.extend(text);
            }
        }
    }
    out
}

fn address(map: &PropMap) -> Option<Ipv4Addr> {
    let all = rows(map, "AddressData", "address");
    all.iter()
        .filter_map(|t| t.parse::<Ipv4Addr>().ok())
        .find(|a| !a.is_link_local() && !a.is_loopback())
}

fn named(map: &PropMap) -> Vec<IpAddr> {
    let all = rows(map, "NameserverData", "address");
    all.iter().filter_map(|t| t.parse().ok()).collect()
}

/// IPv6 servers have been octet strings in every version.
fn numbered(map: &PropMap) -> Vec<IpAddr> {
    let Some(list) = map.get("Nameservers").and_then(|v| v.0.as_iter()) else {
        return Vec::new();
    };
    list.filter_map(|row| {
        let octets: Vec<u8> = row
            .as_iter()?
            .filter_map(|b| b.as_u64().and_then(|b| b.try_into().ok()))
            .collect();
        let octets: [u8; 16] = octets.try_into().ok()?;
        Some(IpAddr::V6(Ipv6Addr::from(octets)))
    })
    .collect()
}

fn hardware(text: &str) -> Option<[u8; 6]> {
    let octets: Option<Vec<u8>> = text
        .split(':')
        .map(|part| u8::from_str_radix(part, 16).ok())
        .collect();
    octets?.try_into().ok()
}

/// What a batch of kernel messages means for one interface.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Change {
    /// Something moved. Ask again.
    pub any: bool,
    /// The carrier, the interface or an IPv4 address of it is gone.
    pub lost: bool,
}

/// One datagram of route netlink messages.
fn read(mut data: &[u8], index: u32) -> Change {
    let mut out = Change::default();
    let half = |d: &[u8], at: usize| Some(u16::from_ne_bytes([*d.get(at)?, *d.get(at + 1)?]));
    let word = |d: &[u8], at: usize| {
        d.get(at..at + 4)
            .and_then(|b| b.try_into().ok())
            .map(u32::from_ne_bytes)
    };
    while let (Some(size), Some(kind)) = (word(data, 0), half(data, 4)) {
        let size = size as usize;
        let Some(body) = data.get(16..size) else {
            break;
        };
        // ifinfomsg and ifaddrmsg both have the index at the same place.
        let own = index != 0 && word(body, 4) == Some(index);
        match kind {
            libc::RTM_NEWLINK => {
                let up = word(body, 8).is_some_and(|f| f & libc::IFF_RUNNING as u32 != 0);
                out.lost |= own && !up;
            }
            libc::RTM_DELLINK => out.lost |= own,
            libc::RTM_DELADDR => {
                out.lost |= own && body.first() == Some(&(libc::AF_INET as u8));
            }
            _ => {}
        }
        out.any = true;
        data = data.get(size.next_multiple_of(4)..).unwrap_or_default();
    }
    out
}

/// The kernel's announcements about links, addresses and default routes.
struct Kernel(OwnedFd);

impl Kernel {
    fn open() -> io::Result<Self> {
        let groups = libc::RTMGRP_LINK
            | libc::RTMGRP_IPV4_IFADDR
            | libc::RTMGRP_IPV4_ROUTE
            | libc::RTMGRP_IPV6_ROUTE;
        // SAFETY: plain calls. The descriptor is new and only ours, and the
        // address is a complete, initialized sockaddr_nl.
        unsafe {
            let kind = libc::SOCK_RAW | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK;
            let fd = libc::socket(libc::AF_NETLINK, kind, libc::NETLINK_ROUTE);
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            let fd = OwnedFd::from_raw_fd(fd);
            let mut address: libc::sockaddr_nl = zeroed();
            address.nl_family = libc::AF_NETLINK as libc::sa_family_t;
            address.nl_groups = groups as u32;
            let size = size_of::<libc::sockaddr_nl>() as libc::socklen_t;
            if libc::bind(fd.as_raw_fd(), (&raw const address).cast(), size) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(fd))
        }
    }

    fn drain(&self, index: u32) -> Change {
        let mut out = Change::default();
        let mut buffer = [0u8; 32_768];
        for _ in 0..64 {
            // SAFETY: the buffer is live and has the given size.
            let size = unsafe {
                libc::recv(
                    self.0.as_raw_fd(),
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                    0,
                )
            };
            if size < 0 {
                // Lost announcements are a change like any other.
                out.any |= io::Error::last_os_error().raw_os_error() == Some(libc::ENOBUFS);
                break;
            }
            let one = read(&buffer[..size as usize], index);
            out.any |= one.any;
            out.lost |= one.lost;
        }
        out
    }
}

/// How the owner reaches the bus and the interface table.
pub trait Host {
    /// Send without waiting. The reply comes back through [`Observer::reply`].
    fn send(&mut self, message: Message) -> Option<u32>;
    fn index(&mut self, interface: &str) -> Option<NonZeroU32>;
}

pub struct Observer {
    kernel: Option<Kernel>,
    epoch: u64,
    current: Option<Uplink>,
    wifi: Wifi,
    strength: Option<u8>,
    /// The serial of the open question and its deadline.
    asked: Option<(u32, u64)>,
    /// A change came after the question.
    stale: bool,
    ask_ns: u64,
}

impl Observer {
    /// Create it for the first allowed card, drop it with the last one.
    pub fn open(now: u64) -> io::Result<Self> {
        Ok(Self::with(Some(Kernel::open()?), now))
    }

    fn with(kernel: Option<Kernel>, now: u64) -> Self {
        Self {
            kernel,
            // A later observer must not repeat the epochs of an earlier one.
            epoch: now.saturating_sub(1),
            current: None,
            wifi: Wifi::Absent,
            strength: None,
            asked: None,
            stale: false,
            ask_ns: now,
        }
    }

    pub fn uplink(&self) -> Option<&Uplink> {
        self.current.as_ref()
    }

    pub fn wifi(&self) -> Wifi {
        self.wifi
    }

    /// Of the access point in percent, as NetworkManager has it.
    pub fn strength(&self) -> Option<u8> {
        self.strength.filter(|_| self.wifi != Wifi::Absent)
    }

    /// Ask again by then. The strength has no announcement of its own.
    pub fn refresh_by(&mut self, at: u64) {
        self.ask_ns = self.ask_ns.min(at);
    }

    pub fn fd(&self) -> Option<RawFd> {
        self.kernel.as_ref().map(|k| k.0.as_raw_fd())
    }

    pub fn deadline_ns(&self) -> u64 {
        self.asked.map_or(self.ask_ns, |(_, until)| until)
    }

    pub fn poll(&mut self, now: u64, host: &mut dyn Host) {
        let index = self.current.as_ref().map_or(0, |u| u.index.get());
        let change = self.kernel.as_ref().map(|k| k.drain(index));
        self.changed(change.unwrap_or_default(), now);
        if self.asked.is_some_and(|(_, until)| now >= until) {
            // No NetworkManager, no validation.
            self.asked = None;
            self.gone();
            self.ask_ns = now + RETRY_NS;
        }
        if self.asked.is_none() && now >= self.ask_ns {
            let call = Message::new_method_call(
                NM,
                "/org/freedesktop",
                "org.freedesktop.DBus.ObjectManager",
                "GetManagedObjects",
            );
            self.stale = false;
            self.ask_ns = now + RETRY_NS;
            let serial = call.ok().and_then(|mut call| {
                call.set_auto_start(false);
                host.send(call)
            });
            self.asked = serial.map(|serial| (serial, now + REPLY_NS));
        }
    }

    fn gone(&mut self) {
        (self.current, self.wifi) = (None, Wifi::Absent);
    }

    fn changed(&mut self, change: Change, now: u64) {
        if change.lost {
            self.gone();
        }
        if change.any {
            self.stale = true;
            self.ask_ns = self.ask_ns.min(now + SETTLE_NS);
        }
    }

    /// True if this message was the awaited one.
    pub fn reply(&mut self, message: &Message, now: u64, host: &mut dyn Host) -> bool {
        let Some((serial, _)) = self.asked else {
            return false;
        };
        if message.get_reply_serial() != Some(serial) {
            return false;
        }
        self.asked = None;
        let link = (message.msg_type() == MessageType::MethodReturn)
            .then(|| message.read1::<Objects>().ok())
            .flatten()
            .and_then(|objects| select(&objects));
        self.ask_ns = now + if self.stale { SETTLE_NS } else { AGAIN_NS };
        self.sample(link, host);
        true
    }

    fn sample(&mut self, found: Option<Found>, host: &mut dyn Host) {
        let found = found.and_then(|f| Some((host.index(&f.link.interface)?, f)));
        self.strength = found.as_ref().and_then(|(_, f)| f.strength);
        self.wifi = match &found {
            None => Wifi::Absent,
            Some((_, f)) if f.open => Wifi::Open,
            Some(_) => Wifi::Closed,
        };
        self.current = match (self.current.take(), found) {
            // One check which fails does not end a connection in use.
            (Some(old), Some((index, f))) if old.index == index && old.link.same(&f.link) => {
                Some(Uplink {
                    link: f.link,
                    doubtful: !f.open,
                    ..old
                })
            }
            (_, Some((index, f))) if f.open => {
                self.epoch += 1;
                NonZeroU64::new(self.epoch).map(|epoch| Uplink {
                    epoch,
                    index,
                    link: f.link,
                    doubtful: false,
                })
            }
            _ => None,
        };
    }
}

/// The index which the kernel gives this name now.
pub fn index(interface: &str) -> Option<NonZeroU32> {
    let name = std::ffi::CString::new(interface).ok()?;
    // SAFETY: a terminated string which is live for the call.
    NonZeroU32::new(unsafe { libc::if_nametoindex(name.as_ptr()) })
}

#[cfg(test)]
#[path = "uplink_tests.rs"]
mod tests;
