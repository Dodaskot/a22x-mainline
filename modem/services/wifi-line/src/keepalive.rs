// SPDX-License-Identifier: GPL-2.0-or-later
//! The packet which keeps the way through a home router open while the phone
//! sleeps (RFC 3948 §4), sent by the Wi-Fi chip itself.
//!
//! nl80211 has only vendor commands for it, those of Android's offload HAL.
//! Every step runs in a thread of its own: a driver whose own thread has died
//! answers after 30 s, and no call may wait for that.
use std::{
    io,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::{Arc, Mutex},
};

/// The two ends of the tunnel's own packets, and the interface.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Mapping {
    pub index: u32,
    pub own: SocketAddr,
    pub gateway: SocketAddr,
}

type Mac = [u8; 6];

const PERIOD_MS: u32 = 20_000;
/// OUI of Google, and its commands to start and to stop.
const VENDOR: u32 = 0x001a11;
const START: u32 = 0x1600;
const STOP: u32 = 0x1601;

/// IPv4 and UDP around the one byte which no ePDG answers.
fn packet(own: SocketAddrV4, gateway: SocketAddrV4) -> [u8; 29] {
    fn sum(bytes: &[u8], start: u32) -> u16 {
        let words = bytes.chunks(2);
        let mut sum = words.fold(start, |s, w| {
            s + u32::from(u16::from_be_bytes([w[0], *w.get(1).unwrap_or(&0)]))
        });
        while sum > 0xffff {
            sum = (sum & 0xffff) + (sum >> 16);
        }
        !(sum as u16)
    }
    let mut out = [0; 29];
    out[0] = 0x45;
    out[3] = 29;
    // Never in pieces. 64 hops, UDP.
    (out[6], out[8], out[9]) = (0x40, 64, 17);
    out[12..16].copy_from_slice(&own.ip().octets());
    out[16..20].copy_from_slice(&gateway.ip().octets());
    let head = sum(&out[..20], 0);
    out[10..12].copy_from_slice(&head.to_be_bytes());
    out[20..22].copy_from_slice(&own.port().to_be_bytes());
    out[22..24].copy_from_slice(&gateway.port().to_be_bytes());
    out[25] = 9;
    out[28] = 0xff;
    // The two addresses are part of the sum of UDP.
    let pseudo: u32 = out[12..20]
        .chunks(2)
        .map(|w| u32::from(u16::from_be_bytes([w[0], w[1]])))
        .sum();
    let body = match sum(&out[20..], pseudo + 17 + 9) {
        0 => 0xffff,
        sum => sum,
    };
    out[26..28].copy_from_slice(&body.to_be_bytes());
    out
}

fn attribute(kind: u16, value: &[u8]) -> Vec<u8> {
    let mut out = Vec::from(((value.len() + 4) as u16).to_ne_bytes());
    out.extend(kind.to_ne_bytes());
    out.extend(value);
    out.resize(out.len().next_multiple_of(4), 0);
    out
}

/// One generic netlink request which wants an answer.
fn message(family: u16, serial: u32, command: u8, attributes: &[Vec<u8>]) -> Vec<u8> {
    const REQUEST_ACK: u16 = 1 | 4;
    let body = attributes.concat();
    let mut out = Vec::from(((20 + body.len()) as u32).to_ne_bytes());
    out.extend(family.to_ne_bytes());
    out.extend(REQUEST_ACK.to_ne_bytes());
    out.extend(serial.to_ne_bytes());
    out.extend([0; 4]);
    out.extend([command, 1, 0, 0]);
    out.extend(body);
    out
}

fn vendor(index: u32, command: u32, data: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
    const NESTED: u16 = 1 << 15;
    vec![
        attribute(3, &index.to_ne_bytes()),
        attribute(195, &VENDOR.to_ne_bytes()),
        attribute(196, &command.to_ne_bytes()),
        attribute(197 | NESTED, &data.concat()),
    ]
}

fn start(id: u8, index: u32, ip: &[u8], own: Mac, next: Mac) -> Vec<Vec<u8>> {
    let data = vec![
        attribute(1, &[id]),
        attribute(2, &(ip.len() as u16).to_ne_bytes()),
        attribute(3, ip),
        attribute(4, &own),
        attribute(5, &next),
        attribute(6, &PERIOD_MS.to_ne_bytes()),
    ];
    vendor(index, START, data)
}

struct Generic {
    fd: OwnedFd,
    serial: u32,
}

impl Generic {
    fn open() -> io::Result<Self> {
        // SAFETY: plain system calls. The descriptor has one owner.
        let fd = unsafe {
            let kind = libc::SOCK_RAW | libc::SOCK_CLOEXEC;
            let fd = libc::socket(libc::AF_NETLINK, kind, libc::NETLINK_GENERIC);
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            OwnedFd::from_raw_fd(fd)
        };
        let limit = libc::timeval {
            tv_sec: 40,
            tv_usec: 0,
        };
        // SAFETY: the value lives until the call returns, with its own size.
        let done = unsafe {
            libc::setsockopt(
                fd.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_RCVTIMEO,
                (&raw const limit).cast(),
                size_of_val(&limit) as u32,
            )
        };
        if done != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { fd, serial: 0 })
    }

    /// The first message of the answer, or its error.
    fn ask(&mut self, family: u16, command: u8, attributes: &[Vec<u8>]) -> io::Result<Vec<u8>> {
        self.serial += 1;
        let out = message(family, self.serial, command, attributes);
        let fd = self.fd.as_raw_fd();
        // SAFETY: the buffer is valid for its length. An unbound socket sends
        // to the kernel.
        let sent = unsafe { libc::send(fd, out.as_ptr().cast(), out.len(), 0) };
        if sent != out.len() as isize {
            return Err(io::Error::last_os_error());
        }
        let mut answer = vec![0u8; 8192];
        loop {
            // SAFETY: as above, and the kernel writes at most this length.
            let size = unsafe { libc::recv(fd, answer.as_mut_ptr().cast(), answer.len(), 0) };
            if size < 0 {
                return Err(io::Error::last_os_error());
            }
            if let Some(result) = verdict(&answer[..size as usize], self.serial) {
                return result;
            }
        }
    }
}

/// None for an answer to another request.
fn verdict(answer: &[u8], serial: u32) -> Option<io::Result<Vec<u8>>> {
    const ERROR: u16 = 2;
    let word = |at: usize| Some(u32::from_ne_bytes(answer.get(at..at + 4)?.try_into().ok()?));
    if word(8)? != serial {
        return None;
    }
    let kind = u16::from_ne_bytes(answer.get(4..6)?.try_into().ok()?);
    Some(match (kind, word(16).unwrap_or(1) as i32) {
        (ERROR, 0) => Ok(Vec::new()),
        (ERROR, code) => Err(io::Error::from_raw_os_error(code.saturating_neg())),
        _ => Ok(answer.get(20..).unwrap_or_default().to_vec()),
    })
}

fn find(attributes: &[u8], wanted: u16) -> Option<&[u8]> {
    let mut rest = attributes;
    while let [a, b, c, d, ..] = *rest {
        let size = usize::from(u16::from_ne_bytes([a, b]));
        let value = rest.get(4..size)?;
        if u16::from_ne_bytes([c, d]) == wanted {
            return Some(value);
        }
        rest = rest.get(size.next_multiple_of(4)..)?;
    }
    None
}

fn mac(text: &str) -> Option<Mac> {
    let mut out = [0; 6];
    let mut parts = text.trim().split(':');
    for byte in &mut out {
        *byte = u8::from_str_radix(parts.next()?, 16).ok()?;
    }
    (parts.next().is_none() && out != [0; 6]).then_some(out)
}

/// The next hop to the gateway: the router of this interface.
fn router(routes: &str, name: &str) -> Option<Ipv4Addr> {
    let row = |line: &str| {
        let mut fields = line.split_ascii_whitespace();
        let (interface, to, via) = (fields.next()?, fields.next()?, fields.next()?);
        let via = u32::from_str_radix(via, 16).ok()?;
        (interface == name && to == "00000000" && via != 0)
            .then(|| Ipv4Addr::from(via.to_ne_bytes()))
    };
    routes.lines().find_map(row)
}

fn neighbor(table: &str, name: &str, ip: Ipv4Addr) -> Option<Mac> {
    let row = |line: &str| {
        let fields: Vec<_> = line.split_ascii_whitespace().collect();
        let [address, _, _, hardware, _, interface] = fields[..] else {
            return None;
        };
        (address.parse() == Ok(ip) && interface == name).then(|| mac(hardware))?
    };
    table.lines().find_map(row)
}

fn name(index: u32) -> io::Result<String> {
    let mut raw = [0u8; libc::IF_NAMESIZE];
    // SAFETY: the buffer has the size which the call wants.
    let found = unsafe { libc::if_indextoname(index, raw.as_mut_ptr().cast()) };
    if found.is_null() {
        return Err(io::Error::last_os_error());
    }
    let text = raw.split(|b| *b == 0).next().unwrap_or_default();
    String::from_utf8(text.to_vec()).map_err(|_| io::ErrorKind::InvalidData.into())
}

fn send(id: u8, index: u32, mapping: Option<Mapping>) -> io::Result<()> {
    let mut generic = Generic::open()?;
    // CTRL_CMD_GETFAMILY of the controller, for the number of nl80211.
    let answer = generic.ask(16, 3, &[attribute(2, b"nl80211\0")])?;
    let family = find(&answer, 1).and_then(|v| v.try_into().ok());
    let family = u16::from_ne_bytes(family.ok_or(io::ErrorKind::Unsupported)?);
    let attributes = match mapping {
        None => vendor(index, STOP, vec![attribute(1, &[id])]),
        Some(m) => {
            let (SocketAddr::V4(own), SocketAddr::V4(gateway)) = (m.own, m.gateway) else {
                return Err(io::ErrorKind::Unsupported.into());
            };
            let name = name(index)?;
            let read = |path: &str| std::fs::read_to_string(path);
            let hardware = mac(&read(&format!("/sys/class/net/{name}/address"))?);
            let next = router(&read("/proc/net/route")?, &name)
                .and_then(|ip| neighbor(&read("/proc/net/arp").ok()?, &name, ip));
            let (hardware, next) = hardware.zip(next).ok_or(io::ErrorKind::NotFound)?;
            start(id, index, &packet(own, gateway), hardware, next)
        }
    };
    // NL80211_CMD_VENDOR.
    generic.ask(family, 103, &attributes).map(drop)
}

/// What a step has come to. Accepted is no proof that the chip sends.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Offload {
    Asked,
    Accepted,
    Refused,
}

/// One step after the other for one line, away from the service.
#[derive(Default)]
pub struct Chip {
    last: Option<(std::thread::JoinHandle<()>, Arc<Mutex<Offload>>)>,
}

impl Chip {
    /// The former step ends first, so that a stop never overtakes a start.
    pub fn set(&mut self, id: u8, index: u32, mapping: Option<Mapping>) {
        let before = self.last.take().map(|(thread, _)| thread);
        let state = Arc::new(Mutex::new(Offload::Asked));
        let told = state.clone();
        let step = move || {
            if let Some(before) = before {
                let _ = before.join();
            }
            let result = send(id, index, mapping);
            if mapping.is_some() {
                eprintln!(
                    "a22x-modemd: wifi keepalive by the chip: {}",
                    result
                        .as_ref()
                        .map_or_else(|e| e.to_string(), |()| "accepted".into())
                );
            }
            if let Ok(mut told) = told.lock() {
                *told = result.map_or(Offload::Refused, |()| Offload::Accepted);
            }
        };
        let thread = std::thread::Builder::new().name("wifi-keepalive".into());
        self.last = thread.spawn(step).ok().map(|thread| (thread, state));
    }

    pub fn state(&self) -> Offload {
        let state = self.last.as_ref().and_then(|(_, s)| Some(*s.lock().ok()?));
        state.unwrap_or(Offload::Refused)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_packet_is_one_which_a_router_forwards() {
        let own = "192.168.2.117:49152".parse().unwrap();
        let gateway = "198.51.100.7:4500".parse().unwrap();
        let p = packet(own, gateway);
        assert_eq!((p[0], p[2], p[3], p[9], p[28]), (0x45, 0, 29, 17, 0xff));
        assert_eq!(p[20..24], [0xc0, 0x00, 0x11, 0x94]);
        let words = |b: &[u8]| -> u32 {
            let pairs = b.chunks(2);
            pairs
                .map(|w| u32::from(w[0]) << 8 | u32::from(*w.get(1).unwrap_or(&0)))
                .sum()
        };
        let fold = |mut s: u32| {
            while s > 0xffff {
                s = (s & 0xffff) + (s >> 16);
            }
            s
        };
        // A sum over all of it, with the sum itself, is all ones.
        assert_eq!(fold(words(&p[..20])), 0xffff);
        assert_eq!(fold(words(&p[12..20]) + 17 + 9 + words(&p[20..])), 0xffff);
    }

    #[test]
    fn a_request_has_the_attributes_of_the_driver() {
        let attributes = start(2, 7, &[9; 29], [1; 6], [2; 6]);
        let raw = message(28, 5, 103, &attributes);
        assert_eq!(
            raw.len(),
            u32::from_ne_bytes(raw[..4].try_into().unwrap()) as usize
        );
        assert_eq!((raw.len() % 4, raw[16]), (0, 103));
        let all = &raw[20..];
        assert_eq!(find(all, 3), Some(&7u32.to_ne_bytes()[..]));
        assert_eq!(find(all, 195), Some(&0x001a11u32.to_ne_bytes()[..]));
        assert_eq!(find(all, 196), Some(&0x1600u32.to_ne_bytes()[..]));
        // The driver refuses the data without the mark of a nest.
        let data = find(all, 197 | 1 << 15).unwrap();
        assert_eq!(find(data, 1), Some(&[2][..]));
        assert_eq!(find(data, 2), Some(&29u16.to_ne_bytes()[..]));
        assert_eq!(find(data, 3), Some(&[9; 29][..]));
        assert_eq!(
            (find(data, 4), find(data, 5)),
            (Some(&[1; 6][..]), Some(&[2; 6][..]))
        );
        assert_eq!(find(data, 6), Some(&20_000u32.to_ne_bytes()[..]));
        assert_eq!(find(data, 7), None);
    }

    #[test]
    fn answers_are_told_apart() {
        let answer = |kind: u16, serial: u32, code: i32| {
            let mut out = vec![0; 4];
            out.extend(kind.to_ne_bytes());
            out.extend([0; 2]);
            out.extend(serial.to_ne_bytes());
            out.extend([0; 4]);
            out.extend(code.to_ne_bytes());
            out.extend(attribute(1, &31u16.to_ne_bytes()));
            out
        };
        assert!(verdict(&answer(2, 4, 0), 5).is_none());
        assert!(verdict(&answer(2, 5, 0), 5).unwrap().is_ok());
        let refused = verdict(&answer(2, 5, -95), 5).unwrap().unwrap_err();
        assert_eq!(refused.raw_os_error(), Some(95));
        let family = verdict(&answer(16, 5, 7), 5).unwrap().unwrap();
        assert_eq!(find(&family, 1), Some(&31u16.to_ne_bytes()[..]));
        assert!(verdict(&[0; 6], 0).is_none());
    }

    #[test]
    fn the_next_hop_is_the_router_of_the_same_interface() {
        let row = |name: &str, ip: [u8; 4]| {
            format!("{name}\t00000000\t{:08X}\t0003\n", u32::from_ne_bytes(ip))
        };
        let routes = String::from("Iface\tDestination\tGateway\tFlags\n")
            + &row("wlan1", [10, 0, 0, 1])
            + "wlan0\t0002A8C0\t00000000\t0001\n"
            + &row("wlan0", [192, 168, 2, 1]);
        let ip = router(&routes, "wlan0").unwrap();
        assert_eq!(ip, Ipv4Addr::new(192, 168, 2, 1));
        assert_eq!(router(&routes, "wlan2"), None);
        let table = "IP address HW type Flags HW address Mask Device\n\
            192.168.2.1 0x1 0x2 02:00:5e:00:53:01 * wlan1\n\
            192.168.2.1 0x1 0x2 02:00:5e:00:53:02 * wlan0\n\
            192.168.2.9 0x1 0x0 00:00:00:00:00:00 * wlan0\n";
        assert_eq!(neighbor(table, "wlan0", ip), Some([2, 0, 0x5e, 0, 0x53, 2]));
        assert_eq!(
            neighbor(table, "wlan0", Ipv4Addr::new(192, 168, 2, 9)),
            None
        );
    }
}
