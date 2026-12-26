// SPDX-License-Identifier: GPL-2.0-or-later
//! SWu: the path of one SIM's IMS client through untrusted Wi-Fi to its
//! operator's ePDG (TS 33.402 §8, TS 24.302 §7).
//!
//! [`Path`] owns one attempt, from the identity to the deletion. It never
//! retries, looks up a name, installs a route or adds an interface. The
//! inner packets exist only in this process, and [`Path::net`] gives them to
//! one [`crate::Agent`] in place of a cellular interface. So the end of a path
//! cannot change the other line, its bearer or the default route.
//!
//! The owner decides whether a path may exist. Emergency calls have no way
//! into this module.
mod certificate;
mod child;
mod eap;
mod ike;
mod inner;
mod keys;
#[cfg(feature = "lab")]
pub mod lab;
mod modp;
mod wire;

use crate::{
    esp::{self, UDP},
    identity::{self, Answer},
    secret::Sensitive,
    Entropy, Error, Modem, Net, Opening, Query, Reply, Result, Socket,
};
pub use certificate::{Distrust, Proof, Trust};
use child::Child;
pub use ike::{Assignment, Basis, Disclosure, End, Versions};
use ike::{Event, Ike, Purpose};
use modp::Group;
use std::{
    cell::{Cell, RefCell},
    io::{self, ErrorKind},
    net::{IpAddr, Ipv6Addr, SocketAddr},
    os::{
        fd::{AsRawFd, RawFd},
        unix::net::UnixDatagram,
    },
    rc::Rc,
};

const SECOND: u64 = 1_000_000_000;
const SIP: u16 = 5060;
const ESP: u8 = 50;
const IDENTITY_NS: u64 = 3 * SECOND;
const SIM_NS: u64 = 8 * SECOND;
const TICK_NS: u64 = SECOND / 50;
/// RFC 3948 §4. The mapping of a home router has to outlive an idle line.
const KEEPALIVE_NS: u64 = 20 * SECOND;
/// Sent something, heard nothing: ask the ePDG before the user has to.
const QUIET_NS: u64 = 10 * SECOND;
/// The same while somebody is talking: a call without sound is a question.
const CALL_QUIET_NS: u64 = 3 * SECOND;
/// Nothing authentic for so long, not even that answer, ends the call. An
/// honest end is better than a call into the void.
const CALL_DEAD_NS: u64 = 12 * SECOND;
/// An unused line asks as well, so that it does not wait for a call which
/// can no longer arrive.
const IDLE_NS: u64 = 900 * SECOND;
const PACKETS: usize = 32;
/// The first local port for media. The one of SIP lies above it.
const MEDIA: u16 = 1024;

fn media_port(port: u16) -> bool {
    port >= MEDIA && port != SIP
}

/// Two connected UDP sockets to the ePDG, on the Wi-Fi interface only.
pub trait Outer {
    fn fds(&self) -> [RawFd; 2];
    /// The next datagram and whether it came from port 4500.
    fn recv(&mut self, buffer: &mut [u8]) -> io::Result<Option<(bool, usize)>>;
    fn send(&mut self, floated: bool, bytes: &[u8]) -> io::Result<()>;
    /// Our end and that of the ePDG on port 4500, for whoever keeps the
    /// mapping of a router alive in place of this process.
    fn ends(&self) -> Option<(SocketAddr, SocketAddr)> {
        None
    }
}

/// Public values of one attempt. name is the ePDG which the operator's policy
/// selected, and gateway is the address which this name has on this Wi-Fi.
pub struct Settings {
    /// MCC and MNC of this SIM with their exact length.
    pub home: String,
    /// The access point name of the IMS PDN.
    pub apn: String,
    /// The ePDG expects this name as ID_KEY_ID, not as ID_FQDN.
    pub opaque: bool,
    /// What the operator's bearer has, if its profile says so.
    pub versions: Versions,
    /// Under which numbers the ePDG knows the P-CSCF attributes for IPv4 and
    /// IPv6. None asks under all which are in use.
    pub proxies: Option<(u16, u16)>,
    /// IKE numbers of the Diffie-Hellman groups which the operator has, the
    /// first one to be tried first. Without a setting it is [`GROUPS`].
    pub groups: Vec<u16>,
    pub gateway: IpAddr,
    pub name: String,
    pub disclosure: Disclosure,
    pub trust: Rc<dyn Trust>,
    pub basis: Basis,
}

impl Settings {
    fn ike(&self, purpose: Purpose, identity: Sensitive) -> Result<ike::Settings> {
        let basis = match purpose {
            Purpose::Connect => self.basis,
            _ => Basis::Certificate,
        };
        if basis == Basis::Eap && self.disclosure != Disclosure::AtOnce {
            return Err(Error::Identity);
        }
        let user = match self.disclosure {
            Disclosure::AtOnce if purpose == Purpose::Connect => Sensitive::new(identity.to_vec()),
            _ => ike::anonymous(&self.home)?,
        };
        Ok(ike::Settings {
            purpose,
            user,
            identity,
            apn: self.apn.clone(),
            opaque: self.opaque,
            versions: self.versions,
            proxies: self.proxies,
            groups: groups(&self.groups)?,
            gateway: self.gateway,
            name: self.name.clone(),
            trust: Some(self.trust.clone()),
            basis,
        })
    }
}

/// 2048, 3072 and 4096 bits.
pub const GROUPS: [u16; 3] = [14, 15, 16];

fn groups(numbers: &[u16]) -> Result<Vec<Group>> {
    let known = |id: &u16| Group::known(*id).ok_or(Error::Agreement);
    numbers.iter().map(known).collect()
}

/// One inner socket. The far end is held by the agent.
struct Inner {
    protocol: u8,
    /// Ours and the one of the peer, for UDP.
    ports: (u16, u16),
    peer: Ipv6Addr,
    near: UnixDatagram,
    owner: std::rc::Weak<()>,
}

#[derive(Default)]
struct Shared {
    up: Cell<bool>,
    ends: RefCell<Vec<Inner>>,
}

enum Sim {
    Idle,
    Ask { rand: [u8; 16], autn: [u8; 16] },
    Wait,
}

enum Stage {
    /// The identity query, and whether it was written.
    Identity(bool),
    Ike(Box<Ike>),
    Ended(End),
}

/// See [`Path::standing`].
#[derive(Clone, Copy, Debug)]
pub struct Standing {
    pub ends: Option<(SocketAddr, SocketAddr)>,
    /// The last packet of ours, and the last authentic one of the ePDG.
    pub sent_ns: u64,
    pub heard_ns: u64,
    /// New keys, a repetition, or the question to a silent gateway.
    pub duty_ns: Option<u64>,
}

pub struct Path {
    settings: Option<Settings>,
    stage: Stage,
    sim: Sim,
    sim_ns: Option<u64>,
    outer: Option<Box<dyn Outer>>,
    entropy: Box<dyn Entropy>,
    /// The one which carries our packets, then others which only receive:
    /// an older one until its deletion, a newer one until its first use.
    children: Vec<Child>,
    assignment: Option<Assignment>,
    shared: Rc<Shared>,
    reader: inner::Reader,
    fragment: u32,
    sent_ns: u64,
    heard_ns: u64,
    quiet_ns: Option<u64>,
    /// The last authentic packet. A question of ours does not renew it.
    alive_ns: u64,
    /// Since when a call has its ports.
    talks_ns: Option<u64>,
    buffer: Vec<u8>,
    seen: String,
}

/// A name for the card behind a [`Reply::Identity`], which only the holder of
/// the salt can compare. The subscriber number does not leave this function.
pub fn card(reply: &[u8], salt: &[u8]) -> Option<[u8; 32]> {
    let imsi = identity::imsi(reply).ok()?;
    let mac = keys::Hmac::Sha256.mac(salt, &[b"a22x wifi calling", &imsi]);
    mac[..].try_into().ok()
}

fn transient(error: &io::Error) -> bool {
    // An ICMP error is not authentic, the timers decide about a silent peer.
    matches!(
        error.kind(),
        ErrorKind::WouldBlock | ErrorKind::Interrupted | ErrorKind::ConnectionRefused
    )
}

impl Path {
    pub fn new(
        settings: Settings,
        outer: Box<dyn Outer>,
        entropy: Box<dyn Entropy>,
        now_ns: u64,
    ) -> Self {
        Self::with(Some(settings), outer, entropy, now_ns)
    }

    fn with(
        settings: Option<Settings>,
        outer: Box<dyn Outer>,
        entropy: Box<dyn Entropy>,
        now_ns: u64,
    ) -> Self {
        Self {
            settings,
            stage: Stage::Identity(false),
            sim: Sim::Idle,
            sim_ns: Some(now_ns.saturating_add(IDENTITY_NS)),
            outer: Some(outer),
            entropy,
            children: Vec::new(),
            assignment: None,
            shared: Rc::default(),
            reader: inner::Reader::default(),
            fragment: 0,
            sent_ns: now_ns,
            heard_ns: now_ns,
            quiet_ns: None,
            alive_ns: now_ns,
            talks_ns: None,
            buffer: vec![0; 65_536],
            seen: String::new(),
        }
    }

    /// Only the first exchange, which has no identity and needs no SIM. The
    /// path ends with [`End::Reachable`], or with the reason why not.
    pub fn reach(
        gateway: IpAddr,
        outer: Box<dyn Outer>,
        entropy: Box<dyn Entropy>,
        now_ns: u64,
    ) -> Result<Self> {
        let nobody = ike::Settings {
            purpose: Purpose::Reach,
            user: Sensitive::new(Vec::new()),
            identity: Sensitive::new(Vec::new()),
            apn: String::new(),
            opaque: false,
            versions: Versions::default(),
            proxies: None,
            groups: groups(&GROUPS)?,
            gateway,
            name: String::new(),
            trust: None,
            basis: Basis::default(),
        };
        Self::with(None, outer, entropy, now_ns).check(nobody, now_ns)
    }

    /// The same and one more exchange, which names only the home network and
    /// asks for the certificate. A right one ends it with [`End::Certified`].
    pub fn inspect(
        settings: Settings,
        outer: Box<dyn Outer>,
        entropy: Box<dyn Entropy>,
        now_ns: u64,
    ) -> Result<Self> {
        let nobody = settings.ike(Purpose::Inspect, Sensitive::new(Vec::new()))?;
        Self::with(None, outer, entropy, now_ns).check(nobody, now_ns)
    }

    fn check(mut self, nobody: ike::Settings, now: u64) -> Result<Self> {
        let ike = Ike::new(nobody, now, &mut *self.entropy)?;
        self.stage = Stage::Ike(Box::new(ike));
        self.sim_ns = None;
        self.events(now);
        Ok(self)
    }

    /// Set after the ePDG has proven itself, until the end of the path.
    pub fn assignment(&self) -> Option<&Assignment> {
        self.assignment.as_ref()
    }

    /// Which payloads the ePDG has answered to the first IKE_AUTH, also after
    /// the end. Names and public numbers only, for the journal.
    pub fn seen(&self) -> &str {
        &self.seen
    }

    /// Final. Everything of this path is released when it is set.
    pub fn ended(&self) -> Option<End> {
        match self.stage {
            Stage::Ended(why) => Some(why),
            _ => None,
        }
    }

    /// The network of an agent on this path. streams supplies its isolated
    /// TCP endpoints. They have no way out except through the agent's ESP.
    pub fn net(&self, streams: Box<dyn Net>) -> Option<Box<dyn Net>> {
        let a = self.assignment.clone()?;
        Some(Box::new(Inside {
            shared: self.shared.clone(),
            assignment: a,
            streams,
        }))
    }

    /// One UDP port for the media of a call, or for their reports. ports has
    /// ours first. The media gateway is another address than the P-CSCF, so
    /// the ePDG must have granted it. The kernel sees nothing of this.
    pub fn media(&self, peer: Ipv6Addr, ports: (u16, u16)) -> io::Result<Box<dyn Socket>> {
        let (Some(a), Stage::Ike(ike)) = (&self.assignment, &self.stage) else {
            return Err(ErrorKind::NotConnected.into());
        };
        let same = a.local.to_ipv4_mapped().is_some() == peer.to_ipv4_mapped().is_some();
        if !same || peer == a.local || !ike.reaches(peer) {
            return Err(ErrorKind::AddrNotAvailable.into());
        }
        // The port of SIP belongs to the agent.
        if !media_port(ports.0) || ports.1 == 0 {
            return Err(ErrorKind::InvalidInput.into());
        }
        self.shared.open(UDP, peer, ports)
    }

    pub fn fds(&self) -> Vec<RawFd> {
        let outer = self.outer.iter().flat_map(|o| o.fds());
        let ends = self.shared.ends.borrow();
        outer
            .chain(ends.iter().map(|e| e.near.as_raw_fd()))
            .collect()
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        let Stage::Ike(ike) = &self.stage else {
            return self.sim_ns.map(|t| t.min(self.sent_ns + TICK_NS));
        };
        let up = !self.children.is_empty();
        ike.deadline()
            .into_iter()
            .chain(self.sim_ns.map(|t| t.min(self.sent_ns + TICK_NS)))
            .chain(up.then(|| self.sent_ns.saturating_add(KEEPALIVE_NS)))
            .chain(self.quiet_ns)
            .chain(self.dead_ns())
            .chain(up.then(|| self.heard_ns.saturating_add(IDLE_NS)))
            .min()
    }

    /// What a sleeping phone must not miss, while the tunnel stands.
    pub fn standing(&self) -> Option<Standing> {
        let Stage::Ike(ike) = &self.stage else {
            return None;
        };
        (!self.children.is_empty()).then(|| Standing {
            ends: self.outer.as_ref().and_then(|o| o.ends()),
            sent_ns: self.sent_ns,
            heard_ns: self.alive_ns,
            duty_ns: ike
                .deadline()
                .into_iter()
                .chain([self.heard_ns.saturating_add(IDLE_NS)])
                .min(),
        })
    }

    /// Tell the ePDG once, and stop carrying anything at once.
    pub fn close(&mut self, now_ns: u64) {
        self.cut();
        match &mut self.stage {
            Stage::Identity(_) => self.end(End::Closed),
            Stage::Ike(ike) => {
                ike.close(now_ns, &mut *self.entropy);
                self.events(now_ns);
            }
            Stage::Ended(_) => {}
        }
    }

    /// The Wi-Fi link or its address changed. Nothing can be sent anymore.
    pub fn network_lost(&mut self) {
        self.end(End::Network);
    }

    /// The agent sees every later operation fail.
    fn cut(&mut self) {
        self.shared.up.set(false);
        self.shared.ends.borrow_mut().clear();
        self.children.clear();
        self.assignment = None;
        self.quiet_ns = None;
    }

    fn end(&mut self, why: End) {
        if self.ended().is_none() {
            self.cut();
            self.outer = None;
            self.sim = Sim::Idle;
            self.sim_ns = None;
            self.stage = Stage::Ended(why);
        }
    }

    /// A call has its ports open.
    fn talks(&self) -> bool {
        let ends = self.shared.ends.borrow();
        let mut open = ends.iter().filter(|e| e.owner.strong_count() > 0);
        open.any(|e| e.protocol == UDP && media_port(e.ports.0))
    }

    fn dead_ns(&self) -> Option<u64> {
        let since = self.talks_ns.filter(|_| !self.children.is_empty())?;
        Some(since.max(self.alive_ns).saturating_add(CALL_DEAD_NS))
    }

    pub fn poll(&mut self, now_ns: u64, modem: &mut dyn Modem) {
        self.identify(now_ns, modem);
        self.receive(now_ns);
        self.challenge(now_ns, modem);
        self.transmit(now_ns);
        // An idle path may have been quiet for long before a call.
        self.talks_ns = self.talks().then(|| self.talks_ns.unwrap_or(now_ns));
        let dead_ns = self.dead_ns();
        if let Stage::Ike(ike) = &mut self.stage {
            ike.poll(now_ns, &mut *self.entropy);
            if dead_ns.is_some_and(|t| now_ns >= t) {
                return self.end(End::Silent);
            }
            let idle = !self.children.is_empty() && now_ns >= self.heard_ns.saturating_add(IDLE_NS);
            if idle || self.quiet_ns.is_some_and(|t| now_ns >= t) {
                self.quiet_ns = None;
                // Without an answer the exchange itself ends the path.
                self.heard_ns = now_ns;
                ike.probe(now_ns, &mut *self.entropy);
            }
        }
        self.events(now_ns);
        if !self.children.is_empty() && now_ns >= self.sent_ns.saturating_add(KEEPALIVE_NS) {
            self.put(true, &[0xff], now_ns);
        }
    }

    fn identify(&mut self, now: u64, modem: &mut dyn Modem) {
        let Stage::Identity(asked) = &mut self.stage else {
            return;
        };
        if self.sim_ns.is_some_and(|t| now >= t) {
            return self.end(End::Subscriber);
        }
        if !*asked {
            match modem.submit(&Query::Identity) {
                Ok(done) => *asked = done,
                Err(_) => return self.end(End::Subscriber),
            }
            self.sent_ns = now;
            return;
        }
        self.sent_ns = now;
        let Some(reply) = modem.reply(Reply::Identity) else {
            return;
        };
        let Some(settings) = &self.settings else {
            return self.end(End::Subscriber);
        };
        let started = identity::imsi(&reply)
            .and_then(|imsi| ike::permanent(&settings.home, imsi.text()))
            .and_then(|identity| settings.ike(Purpose::Connect, identity))
            .and_then(|settings| Ike::new(settings, now, &mut *self.entropy));
        match started {
            Ok(ike) => {
                self.sim_ns = None;
                self.stage = Stage::Ike(Box::new(ike));
                self.events(now);
            }
            Err(_) => self.end(End::Subscriber),
        }
    }

    /// One AUTHENTICATE at a time, with its answer bound to this path.
    fn challenge(&mut self, now: u64, modem: &mut dyn Modem) {
        if self.ended().is_some() || matches!(self.sim, Sim::Idle) {
            return;
        }
        // An unanswered SIM is no refusal, so the network hears nothing.
        if self.sim_ns.is_some_and(|t| now >= t) {
            return self.end(End::Subscriber);
        }
        self.sent_ns = now;
        let result = match &self.sim {
            Sim::Ask { rand, autn } => {
                match modem.submit(&Query::Challenge { rand, autn }) {
                    Ok(true) => self.sim = Sim::Wait,
                    Ok(false) => {}
                    Err(_) => self.end(End::Subscriber),
                }
                return;
            }
            Sim::Wait => match modem.reply(Reply::Challenge) {
                Some(reply) => identity::aka(&reply),
                None => return,
            },
            Sim::Idle => return,
        };
        self.sim = Sim::Idle;
        self.sim_ns = None;
        self.answer(result, now);
    }

    fn answer(&mut self, result: Result<Answer>, now: u64) {
        if let Stage::Ike(ike) = &mut self.stage {
            ike.answer(result, now, &mut *self.entropy);
            self.events(now);
        }
    }

    fn events(&mut self, now: u64) {
        while let Stage::Ike(ike) = &mut self.stage {
            let Some(event) = ike.event() else { return };
            match event {
                Event::Send { floated, bytes } => {
                    if floated {
                        self.put(true, &[&[0; 4], &bytes[..]].concat(), now);
                    } else {
                        self.put(false, &bytes, now);
                    }
                }
                Event::Authenticate { rand, autn } => {
                    self.sim = Sim::Ask { rand, autn };
                    self.sim_ns = Some(now.saturating_add(SIM_NS));
                }
                Event::Up(assignment, child) => {
                    self.assignment = Some(assignment);
                    self.children = vec![*child];
                    self.heard_ns = now;
                    self.shared.up.set(true);
                }
                Event::Child(mut child, first) => {
                    let newest = self.children.iter().map(|c| c.serial).max();
                    child.serial = newest.unwrap_or(0) + 1;
                    let at = if first { 0 } else { self.children.len() };
                    self.children.insert(at, *child);
                }
                // The next one takes over if this one was carrying.
                Event::Retire(spi) => self.children.retain(|c| c.inbound != spi),
                Event::Down(why) => self.end(why),
            }
        }
    }

    fn put(&mut self, floated: bool, bytes: &[u8], now: u64) {
        self.sent_ns = now;
        let Some(outer) = &mut self.outer else { return };
        if outer.send(floated, bytes).is_err_and(|e| !transient(&e)) {
            self.end(End::Network);
        }
    }

    fn receive(&mut self, now: u64) {
        for _ in 0..PACKETS {
            let Some(outer) = &mut self.outer else { return };
            let (floated, size) = match outer.recv(&mut self.buffer) {
                Ok(Some(got)) => got,
                Ok(None) => return,
                Err(e) if transient(&e) => return,
                Err(_) => return self.end(End::Network),
            };
            let packet = &self.buffer[..size];
            let message = match (floated, packet) {
                (false, all) => all,
                (true, [0, 0, 0, 0, message @ ..]) => message,
                (true, _) => {
                    let mut children = self.children.iter_mut().enumerate();
                    let got = children.find_map(|(i, c)| Some((i, c.unwrap(packet)?)));
                    if let Some((i, plain)) = got {
                        // The ePDG uses the new child, so it can receive on it.
                        if self.children[i].serial > self.children[0].serial {
                            self.children.swap(0, i);
                        }
                        (self.quiet_ns, self.heard_ns) = (None, now);
                        self.alive_ns = now;
                        self.deliver(&plain, now);
                    }
                    continue;
                }
            };
            if let Stage::Ike(ike) = &mut self.stage {
                if ike.input(message, now, &mut *self.entropy) {
                    (self.heard_ns, self.alive_ns) = (now, now);
                }
                if self.seen.is_empty() {
                    self.seen = ike.seen().into();
                }
                self.events(now);
            }
        }
    }

    /// Only to our address, and only from an address, a protocol and a port
    /// which the agent or a call has opened. Nothing else is behind this path.
    fn deliver(&mut self, packet: &Sensitive, now: u64) {
        let Some(d) = self.reader.read(packet, now) else {
            return;
        };
        if self.assignment.as_ref().is_none_or(|a| a.local != d.to) {
            return;
        }
        let mut ports = (0, 0);
        let bytes = if d.next == UDP {
            let Some((&[a, b, c, e, ..], text)) = d.payload.split_first_chunk::<8>() else {
                return;
            };
            // The sender's port comes first, and ports has ours first.
            ports = (u16::from_be_bytes([c, e]), u16::from_be_bytes([a, b]));
            let mut whole = d.payload.clone();
            // Rebuilding also checks the ports, the length and the checksum,
            // which only IPv4 may leave out.
            let good = esp::udp(d.from, d.to, (ports.1, ports.0), text).filter(|good| {
                if d.from.to_ipv4_mapped().is_some() && whole[6..8] == [0, 0] {
                    whole[6..8].copy_from_slice(&good[6..8]);
                }
                *good == whole
            });
            if good.is_none() {
                return;
            }
            text
        } else {
            &d.payload
        };
        let ends = self.shared.ends.borrow();
        if let Some(end) = ends
            .iter()
            .find(|e| (e.protocol, e.peer, e.ports) == (d.next, d.from, ports))
        {
            // A full queue loses a datagram, like any UDP path.
            let _ = end.near.send(bytes);
        }
    }

    fn transmit(&mut self, now: u64) {
        let Some(local) = self.assignment.as_ref().map(|a| a.local) else {
            return;
        };
        self.shared
            .ends
            .borrow_mut()
            .retain(|e| e.owner.strong_count() > 0);
        let mut packets = Vec::new();
        for end in self.shared.ends.borrow().iter() {
            for _ in 0..PACKETS {
                let Ok(size) = end.near.recv(&mut self.buffer) else {
                    break;
                };
                let data = &self.buffer[..size];
                let ends = (local, end.peer);
                self.fragment = self.fragment.wrapping_add(1);
                if end.protocol == UDP {
                    if let Some(u) = esp::udp(local, end.peer, end.ports, data) {
                        packets.extend(inner::build(ends, UDP, &u, self.fragment));
                    }
                } else {
                    packets.extend(inner::build(ends, end.protocol, data, self.fragment));
                }
            }
        }
        for packet in packets {
            let Some(child) = self.children.first_mut() else {
                return;
            };
            match child.wrap(&packet, &mut *self.entropy) {
                Ok(bytes) => self.put(true, &bytes, now),
                Err(_) => return self.end(End::Protocol),
            }
            let patience = if self.talks() {
                CALL_QUIET_NS
            } else {
                QUIET_NS
            };
            self.quiet_ns.get_or_insert(now.saturating_add(patience));
        }
    }
}

struct Inside {
    shared: Rc<Shared>,
    assignment: Assignment,
    streams: Box<dyn Net>,
}

impl Inside {
    fn check(&self, local: Ipv6Addr, peer: Ipv6Addr) -> io::Result<()> {
        if !self.shared.up.get() {
            return Err(ErrorKind::NotConnected.into());
        }
        if local != self.assignment.local || !self.assignment.pcscf.contains(&peer) {
            return Err(ErrorKind::AddrNotAvailable.into());
        }
        Ok(())
    }

    fn open(&self, protocol: u8, local: Ipv6Addr, peer: Ipv6Addr) -> io::Result<Box<dyn Socket>> {
        self.check(local, peer)?;
        let ports = if protocol == UDP { (SIP, SIP) } else { (0, 0) };
        self.shared.open(protocol, peer, ports)
    }
}

trait Open {
    fn open(&self, protocol: u8, peer: Ipv6Addr, ports: (u16, u16)) -> io::Result<Box<dyn Socket>>;
}

impl Open for Rc<Shared> {
    fn open(&self, protocol: u8, peer: Ipv6Addr, ports: (u16, u16)) -> io::Result<Box<dyn Socket>> {
        let mut ends = self.ends.borrow_mut();
        ends.retain(|e| e.owner.strong_count() > 0);
        // The kernel would refuse a second owner of this pair as well, and
        // one port of ours never serves two gateways.
        let taken = |e: &Inner| {
            e.protocol == protocol
                && (e.peer == peer && e.ports == ports
                    || media_port(ports.0) && e.ports.0 == ports.0)
        };
        if ends.iter().any(taken) {
            return Err(ErrorKind::AddrInUse.into());
        }
        let (near, far) = UnixDatagram::pair()?;
        near.set_nonblocking(true)?;
        far.set_nonblocking(true)?;
        let life = Rc::new(());
        ends.push(Inner {
            protocol,
            ports,
            peer,
            near,
            owner: Rc::downgrade(&life),
        });
        Ok(Box::new(Far {
            socket: far,
            shared: self.clone(),
            _life: life,
        }))
    }
}

impl Net for Inside {
    fn offer(&mut self, local: Ipv6Addr, peer: Ipv6Addr) -> io::Result<Box<dyn Socket>> {
        self.open(UDP, local, peer)
    }
    fn esp(&mut self, local: Ipv6Addr, peer: Ipv6Addr) -> io::Result<Box<dyn Socket>> {
        self.open(ESP, local, peer)
    }
    fn stream(
        &mut self,
        local: Ipv6Addr,
        peer: Ipv6Addr,
        port: u16,
    ) -> io::Result<Box<dyn Opening>> {
        self.check(local, peer)?;
        self.streams.stream(local, peer, port)
    }
    fn connect(
        &mut self,
        local: Ipv6Addr,
        peer: Ipv6Addr,
        ports: (u16, u16),
    ) -> io::Result<Box<dyn Opening>> {
        self.check(local, peer)?;
        self.streams.connect(local, peer, ports)
    }
}

struct Far {
    socket: UnixDatagram,
    shared: Rc<Shared>,
    _life: Rc<()>,
}

impl Socket for Far {
    fn fd(&self) -> RawFd {
        self.socket.as_raw_fd()
    }
    fn recv(&mut self, buffer: &mut [u8]) -> io::Result<Option<usize>> {
        match self.socket.recv(buffer) {
            Ok(n) => Ok(Some(n)),
            Err(e) if e.kind() == ErrorKind::WouldBlock && self.shared.up.get() => Ok(None),
            Err(e) if e.kind() == ErrorKind::WouldBlock => Err(ErrorKind::NotConnected.into()),
            Err(e) => Err(e),
        }
    }
    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        if !self.shared.up.get() {
            return Err(ErrorKind::NotConnected.into());
        }
        self.socket.send(bytes).map(drop)
    }
}

#[cfg(all(test, feature = "lab"))]
mod tests;
