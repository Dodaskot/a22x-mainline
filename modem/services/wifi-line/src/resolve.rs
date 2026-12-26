// SPDX-License-Identifier: GPL-2.0-or-later
//! The address of one name, asked only over one interface and only from the
//! name servers of that interface. The system resolver is not used: it could
//! answer from a mobile bearer, a VPN or its cache of another network.
//!
//! An answer is not authentic. A wrong one leads to a host which cannot show
//! the certificate of this name, so the lookup needs no trust.
use crate::SECOND;
use std::{
    io::{self, ErrorKind, Read},
    mem::size_of,
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV6, UdpSocket},
    num::NonZeroU32,
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
};

const DNS: u16 = 53;
const TRY_NS: u64 = 2 * SECOND;
/// Every server twice for each kind of address.
const ROUNDS: usize = 2;
const LIMIT_NS: u64 = 15 * SECOND;
const A: u16 = 1;
const CNAME: u16 = 5;
const AAAA: u16 = 28;
const ANSWERS: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Failure {
    /// The uplink has no name server.
    NoServer,
    /// The name does not exist, or has no address.
    NoName,
    /// Nobody answered in time.
    Silent,
    /// The interface is gone.
    Network,
}

pub struct Lookup {
    name: String,
    servers: Vec<IpAddr>,
    index: NonZeroU32,
    port: u16,
    socket: Option<UdpSocket>,
    query: Vec<u8>,
    kind: u16,
    tries: usize,
    next_ns: u64,
    end_ns: u64,
    /// Some server has said that there is no such name or address.
    denied: bool,
}

fn labels(name: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(name.len() + 2);
    for label in name.split('.') {
        let fine = |b: u8| b.is_ascii_alphanumeric() || b == b'-';
        if !(1..=63).contains(&label.len()) || !label.bytes().all(fine) {
            return None;
        }
        out.push(label.len() as u8);
        out.extend(label.bytes());
    }
    out.push(0);
    (out.len() <= 255).then_some(out)
}

fn query(name: &str, kind: u16) -> io::Result<Vec<u8>> {
    let mut id = [0; 2];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut id)?;
    let mut out = id.to_vec();
    // One question, recursion desired, one EDNS record for 1232 octets.
    out.extend([1, 0, 0, 1, 0, 0, 0, 0, 0, 1]);
    out.extend(labels(name).ok_or(ErrorKind::InvalidInput)?);
    out.extend(kind.to_be_bytes());
    out.extend([0, 1]);
    out.extend([0, 0, 41, 4, 0xd0, 0, 0, 0, 0, 0, 0]);
    Ok(out)
}

/// A name of a message in lower case, and the place after it.
fn read_name(data: &[u8], mut at: usize) -> Option<(Vec<u8>, usize)> {
    let (mut out, mut end) = (Vec::new(), None);
    for _ in 0..128 {
        let size = usize::from(*data.get(at)?);
        match size {
            0 => return Some((out, end.unwrap_or(at + 1))),
            1..=63 => {
                let label = data.get(at..=at + size)?;
                out.extend(label.iter().map(u8::to_ascii_lowercase));
                at += size + 1;
            }
            0xc0.. => {
                end = end.or(Some(at + 2));
                at = (size & 0x3f) << 8 | usize::from(*data.get(at + 1)?);
            }
            _ => return None,
        }
        if out.len() > 255 {
            return None;
        }
    }
    None
}

enum Answer {
    /// Not an answer to this question.
    Foreign,
    /// This server cannot say.
    Useless,
    None,
    Some(Vec<IpAddr>),
}

fn answer(data: &[u8], query: &[u8], kind: u16) -> Answer {
    parse(data, query, kind).unwrap_or(Answer::Foreign)
}

fn parse(data: &[u8], query: &[u8], kind: u16) -> Option<Answer> {
    let half = |at: usize| Some(u16::from_be_bytes([*data.get(at)?, *data.get(at + 1)?]));
    let asked = read_name(query, 12)?;
    let (name, at) = read_name(data, 12)?;
    if data.get(..2)? != &query[..2]
        || data[2] & 0xf8 != 0x80
        || half(4)? != 1
        || name != asked.0
        || data.get(at..at + 4)? != &query[asked.1..asked.1 + 4]
    {
        return None;
    }
    // A truncated answer still has complete records, or none.
    match data[3] & 15 {
        0 => {}
        3 => return Some(Answer::None),
        _ => return Some(Answer::Useless),
    }
    let (mut at, mut names, mut found) = (at + 4, vec![name], Vec::new());
    for _ in 0..half(6)? {
        let Some((owner, next)) = read_name(data, at) else {
            break;
        };
        let (Some(record), Some(size)) = (half(next), half(next + 8)) else {
            break;
        };
        let start = next + 10;
        let Some(value) = data.get(start..start + usize::from(size)) else {
            break;
        };
        at = start + value.len();
        // An alias counts only if it belongs to this name.
        if !names.contains(&owner) {
            continue;
        }
        let ip = match (record, value.len()) {
            (CNAME, _) => {
                names.push(read_name(data, start)?.0);
                continue;
            }
            (A, 4) => IpAddr::from(<[u8; 4]>::try_from(value).ok()?),
            (AAAA, 16) => IpAddr::from(<[u8; 16]>::try_from(value).ok()?),
            _ => continue,
        };
        if record == kind && usable(ip) && !found.contains(&ip) && found.len() < ANSWERS {
            found.push(ip);
        }
    }
    Some(if found.is_empty() {
        Answer::None
    } else {
        Answer::Some(found)
    })
}

/// An ePDG is a public host. A home router which answers with its own
/// address for every name is none.
fn usable(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => !four_is_local(a),
        IpAddr::V6(a) => {
            let first = a.segments()[0];
            first & 0xe000 == 0x2000 && a.to_ipv4_mapped().is_none()
        }
    }
}

fn four_is_local(a: Ipv4Addr) -> bool {
    a.is_unspecified()
        || a.is_loopback()
        || a.is_private()
        || a.is_link_local()
        || a.is_multicast()
        || a.is_broadcast()
        || a.octets()[0] == 0
}

impl Lookup {
    pub fn new(name: &str, servers: &[IpAddr], index: NonZeroU32, now: u64) -> Self {
        Self::to(name, servers, index, now, DNS)
    }

    fn to(name: &str, servers: &[IpAddr], index: NonZeroU32, now: u64, port: u16) -> Self {
        Self {
            name: name.into(),
            servers: servers.to_vec(),
            index,
            port,
            socket: None,
            query: Vec::new(),
            kind: A,
            tries: 0,
            next_ns: now,
            end_ns: now + LIMIT_NS,
            denied: false,
        }
    }

    pub fn fd(&self) -> Option<RawFd> {
        self.socket.as_ref().map(AsRawFd::as_raw_fd)
    }

    pub fn deadline_ns(&self) -> u64 {
        self.next_ns.min(self.end_ns)
    }

    /// Some once, at the end. IPv4 comes first, IPv6 only without it.
    pub fn poll(&mut self, now: u64) -> Option<Result<Vec<IpAddr>, Failure>> {
        if self.servers.is_empty() {
            return Some(Err(Failure::NoServer));
        }
        let mut data = [0; 2048];
        while let Some(socket) = &self.socket {
            match socket.recv(&mut data) {
                Ok(size) => match answer(&data[..size], &self.query, self.kind) {
                    Answer::Foreign => {}
                    Answer::Useless => self.next_ns = now,
                    Answer::Some(all) => return Some(Ok(all)),
                    Answer::None if self.kind == A => {
                        self.denied = true;
                        (self.kind, self.tries, self.next_ns) = (AAAA, 0, now);
                        self.socket = None;
                    }
                    Answer::None => return Some(Err(Failure::NoName)),
                },
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                // Nobody listens there. The next server may.
                Err(_) => {
                    self.next_ns = now;
                    self.socket = None;
                }
            }
        }
        if now >= self.end_ns {
            return Some(Err(self.silent()));
        }
        while now >= self.next_ns {
            if self.tries == ROUNDS * self.servers.len() {
                return Some(Err(self.silent()));
            }
            let server = self.servers[self.tries % self.servers.len()];
            self.tries += 1;
            match self.ask(server) {
                Ok(()) => self.next_ns = now + TRY_NS,
                Err(e) if e.kind() == ErrorKind::NotFound => return Some(Err(Failure::Network)),
                Err(e) if e.raw_os_error() == Some(libc::ENODEV) => {
                    return Some(Err(Failure::Network))
                }
                // This server has no route here.
                Err(_) => {}
            }
        }
        None
    }

    fn silent(&self) -> Failure {
        if self.denied {
            Failure::NoName
        } else {
            Failure::Silent
        }
    }

    fn ask(&mut self, server: IpAddr) -> io::Result<()> {
        self.socket = None;
        let socket = bound(server.is_ipv4(), self.index)?;
        let target = match server {
            IpAddr::V6(a) if a.is_unicast_link_local() => {
                SocketAddrV6::new(a, self.port, 0, self.index.get()).into()
            }
            _ => SocketAddr::new(server, self.port),
        };
        // A connected socket hears only this server.
        socket.connect(target)?;
        self.query = query(&self.name, self.kind)?;
        socket.send(&self.query)?;
        self.socket = Some(socket);
        Ok(())
    }
}

/// A UDP socket which can only use this interface.
fn bound(four: bool, index: NonZeroU32) -> io::Result<UdpSocket> {
    let family = if four { libc::AF_INET } else { libc::AF_INET6 };
    let kind = libc::SOCK_DGRAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK;
    let index = index.get();
    // SAFETY: plain calls. The descriptor is new and only ours, and the
    // option value is live and has the given size.
    unsafe {
        let fd = libc::socket(family, kind, 0);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = OwnedFd::from_raw_fd(fd);
        let size = size_of::<u32>() as libc::socklen_t;
        let set = libc::setsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_BINDTOIFINDEX,
            (&raw const index).cast(),
            size,
        );
        if set < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(fd.into())
    }
}

#[cfg(test)]
#[path = "resolve_tests.rs"]
mod tests;
