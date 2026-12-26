//! A P-CSCF, a modem and the dispatcher's end of every path, all in memory.
//! Synthetic identities only: test network 001/01 and documentation prefixes.
use super::*;
use crate::{
    digest::Version,
    esp::{Integrity, TCP, UDP},
    stream::{Opening, Stream, Tunnel},
    StreamEvent,
};
use std::{
    cell::RefCell,
    collections::HashMap,
    io::{self, ErrorKind},
    net::SocketAddrV6,
    os::{
        fd::AsRawFd,
        unix::net::{UnixDatagram, UnixStream},
    },
    rc::Rc,
};

const USER: &str = "001010123456789";
const DOMAIN: &str = "ims.mnc001.mcc001.3gppnetwork.org";
const DEVICE: &str = "35000000000001";
const PRIMARY: &str = "2001:db8:2::1";
const BACKUP: &str = "2001:db8:2::2";
const RES: [u8; 8] = *b"RES-0001";
const START: u64 = 1_000 * SECOND;

fn local(lane: u8) -> Ipv6Addr {
    Ipv6Addr::new(0x2001, 0xdb8, 1, lane.into(), 0, 0, 0, 1)
}

#[derive(Default)]
struct Wires {
    clients: Vec<UnixStream>,
    slow: bool,
    offers: Vec<(Ipv6Addr, UnixDatagram)>,
    esp: Vec<(Ipv6Addr, UnixDatagram)>,
    /// UDP and TCP without associations.
    plain: Vec<UnixDatagram>,
    listeners: usize,
    tunnels: Vec<Rc<RefCell<Far>>>,
    closed: bool,
}

struct Wire(UnixDatagram);
impl Socket for Wire {
    fn fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }
    fn recv(&mut self, buffer: &mut [u8]) -> io::Result<Option<usize>> {
        match self.0.recv(buffer) {
            Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(None),
            other => other.map(Some),
        }
    }
    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.0.send(bytes).map(drop)
    }
}

/// The far side of a private TCP endpoint.
#[derive(Default)]
struct Far {
    packets: Vec<Vec<u8>>,
    reply: VecDeque<Vec<u8>>,
    accept: VecDeque<(UnixStream, SocketAddrV6)>,
}
struct Near(Rc<RefCell<Far>>, UnixDatagram);
impl Opening for Near {
    fn poll(&mut self) -> Option<io::Result<Box<dyn Tunnel>>> {
        let fd = self.1.try_clone().unwrap();
        Some(Ok(Box::new(Near(self.0.clone(), fd))))
    }
}
impl Tunnel for Near {
    fn fds(&self) -> [RawFd; 2] {
        [self.1.as_raw_fd(); 2]
    }
    fn recv(&mut self, buffer: &mut [u8]) -> io::Result<Option<usize>> {
        Ok(self.0.borrow_mut().reply.pop_front().map(|p| {
            buffer[..p.len()].copy_from_slice(&p);
            p.len()
        }))
    }
    fn send(&mut self, packet: &[u8]) -> io::Result<()> {
        self.0.borrow_mut().packets.push(packet.to_vec());
        Ok(())
    }
    fn accept(&mut self) -> io::Result<Option<(Box<dyn Stream>, SocketAddrV6)>> {
        let next = self.0.borrow_mut().accept.pop_front();
        Ok(next.map(|(s, from)| (Box::new(s) as Box<dyn Stream>, from)))
    }
}

struct Network(Rc<RefCell<Wires>>);
impl Network {
    fn wire(&self) -> io::Result<(Box<dyn Socket>, UnixDatagram)> {
        if self.0.borrow().closed {
            return Err(ErrorKind::NetworkUnreachable.into());
        }
        let (a, b) = UnixDatagram::pair()?;
        a.set_nonblocking(true)?;
        b.set_nonblocking(true)?;
        Ok((Box::new(Wire(a)), b))
    }
}
impl Net for Network {
    fn connect(
        &mut self,
        _: Ipv6Addr,
        peer: Ipv6Addr,
        ports: (u16, u16),
    ) -> io::Result<Box<dyn Opening>> {
        assert_eq!(peer, PRIMARY.parse::<Ipv6Addr>().unwrap());
        assert_eq!(ports, (5061, 9900));
        if self.0.borrow().closed {
            return Err(ErrorKind::NetworkUnreachable.into());
        }
        let (a, b) = UnixStream::pair()?;
        a.set_nonblocking(true)?;
        b.set_nonblocking(true)?;
        let mut wires = self.0.borrow_mut();
        wires.clients.push(b);
        Ok(Box::new(Dial(a, wires.slow)))
    }
    fn offer(&mut self, _: Ipv6Addr, peer: Ipv6Addr) -> io::Result<Box<dyn Socket>> {
        let (a, b) = self.wire()?;
        self.0.borrow_mut().offers.push((peer, b));
        Ok(a)
    }
    fn esp(&mut self, _: Ipv6Addr, peer: Ipv6Addr) -> io::Result<Box<dyn Socket>> {
        let (a, b) = self.wire()?;
        self.0.borrow_mut().esp.push((peer, b));
        Ok(a)
    }
    fn plain(&mut self, _: Ipv6Addr, peer: Ipv6Addr, port: u16) -> io::Result<Box<dyn Socket>> {
        assert_eq!((peer, port), (PRIMARY.parse().unwrap(), 5062));
        let (a, b) = self.wire()?;
        self.0.borrow_mut().plain.push(b);
        Ok(a)
    }
    fn plain_stream(
        &mut self,
        from: Ipv6Addr,
        to: Ipv6Addr,
        port: u16,
    ) -> io::Result<Box<dyn Opening>> {
        self.0.borrow_mut().listeners += 1;
        self.stream(from, to, port)
    }
    fn plain_connect(&mut self, from: Ipv6Addr, peer: Ipv6Addr) -> io::Result<Box<dyn Opening>> {
        self.connect(from, peer, (5061, 9900))
    }
    fn stream(&mut self, _: Ipv6Addr, _: Ipv6Addr, port: u16) -> io::Result<Box<dyn Opening>> {
        assert_eq!(port, 5062);
        let far = Rc::new(RefCell::new(Far::default()));
        self.0.borrow_mut().tunnels.push(far.clone());
        Ok(Box::new(Near(far, UnixDatagram::unbound()?)))
    }
}

struct Dial(UnixStream, bool);
impl Opening for Dial {
    fn poll(&mut self) -> Option<io::Result<Box<dyn Tunnel>>> {
        Some(Ok(Box::new(Dial(self.0.try_clone().unwrap(), self.1))))
    }
}
impl Tunnel for Dial {
    fn fds(&self) -> [RawFd; 2] {
        [self.0.as_raw_fd(); 2]
    }
    fn recv(&mut self, _: &mut [u8]) -> io::Result<Option<usize>> {
        Ok(None)
    }
    fn send(&mut self, _: &[u8]) -> io::Result<()> {
        unreachable!()
    }
    fn accept(&mut self) -> io::Result<Option<(Box<dyn Stream>, SocketAddrV6)>> {
        unreachable!()
    }
    fn client(&mut self) -> io::Result<Option<&mut dyn Stream>> {
        if self.1 {
            Ok(None)
        } else {
            Ok(Some(&mut self.0))
        }
    }
}

fn tcp_invite() -> String {
    format!("INVITE sip:b@example.invalid SIP/2.0\r\nVia: SIP/2.0/TCP [2001:db8::1]:5062;branch=z9hG4bK-1\r\nFrom: a\r\nTo: b\r\nCall-ID: synthetic\r\nCSeq: 1 INVITE\r\nX-Long: {}\r\nContent-Length: 0\r\n\r\n", "a".repeat(1500))
}

#[test]
fn protected_client_reuses_one_connection_and_delivers_only_complete_replies() {
    use std::io::{Read, Write};
    for lane in [1, 2] {
        let (mut lab, route) = Lab::registered(lane);
        let request = tcp_invite();
        lab.paths[&route].send(request.as_bytes()).unwrap();
        lab.run(30 * MS);
        assert!(lab.guarded().is_none());
        let mut peer = lab.wires.borrow().clients[0].try_clone().unwrap();
        let mut received = vec![0; request.len()];
        peer.read_exact(&mut received).unwrap();
        assert_eq!(received, request.as_bytes());
        let first = reply(&request, "100 Trying", "");
        let answered = reply(&request, "200 OK", "");
        peer.write_all(&first.as_bytes()[..15]).unwrap();
        lab.poll();
        assert!(lab.heard(route).is_none());
        peer.write_all(&first.as_bytes()[15..]).unwrap();
        peer.write_all(answered.as_bytes()).unwrap();
        lab.poll();
        assert_eq!(lab.heard(route).unwrap(), first);
        assert_eq!(lab.heard(route).unwrap(), answered);
        let bye = request.replace("INVITE", "BYE");
        lab.paths[&route].send(bye.as_bytes()).unwrap();
        lab.poll();
        let mut received = vec![0; bye.len()];
        peer.read_exact(&mut received).unwrap();
        assert_eq!(received, bye.as_bytes());
        assert_eq!(lab.wires.borrow().clients.len(), 1);
        peer.write_all(answered.replace("INVITE", "REGISTER").as_bytes())
            .unwrap();
        peer.write_all(answered.replace("SIP/2.0/TCP", "SIP/2.0/UDP").as_bytes())
            .unwrap();
        lab.poll();
        assert!(lab.heard(route).is_none());
        assert_eq!(lab.agent.current, Some(route));
        peer.write_all(answered.replace("INVITE", "BYE").as_bytes())
            .unwrap();
        peer.shutdown(std::net::Shutdown::Write).unwrap();
        lab.poll();
        assert_eq!(lab.heard(route).unwrap(), answered.replace("INVITE", "BYE"));
        assert!(lab
            .agent
            .link(route)
            .unwrap()
            .association()
            .unwrap()
            .outbound
            .is_none());
        assert!(lab.guarded().is_none());
    }
}

/// A request of the P-CSCF on the connection we opened. It used to close that
/// connection and was lost.
#[test]
fn a_request_on_our_connection_is_delivered_and_answered_there() {
    use std::io::{Read, Write};
    for lane in [1, 2] {
        let (mut lab, route) = Lab::registered(lane);
        let request = tcp_invite();
        lab.paths[&route].send(request.as_bytes()).unwrap();
        lab.poll();
        let mut peer = lab.wires.borrow().clients[0].try_clone().unwrap();
        let mut received = vec![0; request.len()];
        peer.read_exact(&mut received).unwrap();
        let hold = request
            .replace("[2001:db8::1]:5062", "[2001:db8::9]:9950")
            .replace("CSeq: 1", "CSeq: 7");
        let answered = reply(&request, "200 OK", "");
        peer.write_all(format!("{answered}{hold}").as_bytes())
            .unwrap();
        lab.poll();
        assert_eq!(lab.heard(route).unwrap(), answered);
        assert_eq!(lab.heard(route).unwrap(), hold);
        for status in ["100 Trying", "200 OK"] {
            let ours = reply(&hold, status, "");
            lab.paths[&route].send(ours.as_bytes()).unwrap();
            lab.poll();
            let mut received = vec![0; ours.len()];
            peer.read_exact(&mut received).unwrap();
            assert_eq!(received, ours.as_bytes());
        }
        // Nothing left through the datagram path, and no second connection.
        assert!(lab.guarded().is_none());
        assert_eq!(lab.wires.borrow().clients.len(), 1);
        // Without the connection the answer has no other way out.
        peer.shutdown(std::net::Shutdown::Both).unwrap();
        lab.poll();
        lab.paths[&route]
            .send(reply(&hold, "200 OK", "").as_bytes())
            .unwrap();
        lab.poll();
        assert!(lab.guarded().is_none());
        assert_eq!(lab.wires.borrow().clients.len(), 1);
    }
}

/// Penny, 23.12.: `ims2 tcp Invite over1300=true`, `Opening`, 6 s later
/// `Expired`, and nothing more until the call gave up after 32 s.
#[test]
fn an_invite_whose_connection_never_opens_leaves_once_as_a_datagram() {
    for closed in [false, true] {
        let (mut lab, route) = Lab::registered(1);
        lab.wires.borrow_mut().slow = true;
        lab.wires.borrow_mut().closed = closed;
        let request = tcp_invite();
        lab.paths[&route].send(request.as_bytes()).unwrap();
        lab.poll();
        if !closed {
            lab.run(3 * SECOND);
            assert!(lab.guarded().is_none() && !lab.agent.doubted());
        }
        lab.run(300 * MS);
        // The same transaction, so the network cannot see two calls.
        let sent = request.replace("/TCP", "/UDP");
        assert_eq!(lab.guarded().unwrap().2, sent);
        assert!(lab.agent.doubted());
        lab.run(600 * MS);
        assert_eq!(lab.guarded().unwrap().2, sent);
        assert!(lab.guarded().is_none());
        lab.tell(0, false, &reply(&sent, "100 Trying", ""));
        assert_eq!(lab.heard(route).unwrap(), reply(&request, "100 Trying", ""));
        lab.run(10 * SECOND);
        assert!(lab.guarded().is_none());
        // The rest of this call does not wait for another connection.
        let cancel = request.replace("INVITE", "CANCEL");
        lab.paths[&route].send(cancel.as_bytes()).unwrap();
        lab.poll();
        assert_eq!(lab.guarded().unwrap().2, cancel.replace("/TCP", "/UDP"));
        assert_eq!(lab.wires.borrow().clients.len(), usize::from(!closed));
        assert_eq!(lab.agent.current, Some(route));
    }
}

#[test]
fn an_operator_with_tcp_alone_is_asked_for_one_more_connection() {
    use std::io::Read;
    for opens in [true, false] {
        let (mut lab, route) = Lab::registered(1);
        lab.agent.carry(Transport::Tcp);
        lab.wires.borrow_mut().slow = true;
        lab.paths[&route].send(tcp_invite().as_bytes()).unwrap();
        lab.poll();
        lab.wires.borrow_mut().slow = !opens;
        lab.run(3300 * MS);
        assert_eq!(lab.wires.borrow().clients.len(), 2);
        lab.run(10 * SECOND);
        assert_eq!(lab.wires.borrow().clients.len(), 2);
        let mut peer = lab.wires.borrow().clients[1].try_clone().unwrap();
        let mut received = vec![0; 4096];
        let n = peer.read(&mut received).unwrap_or(0);
        let expected = if opens { tcp_invite() } else { String::new() };
        assert_eq!(&received[..n], expected.as_bytes());
        assert!(lab.guarded().is_none() && lab.agent.doubted());
    }
}

#[test]
fn a_trial_shows_the_way_without_a_connection() {
    let (mut lab, route) = Lab::registered(1);
    let terms = crate::InviteTerms::parse("no-connection");
    assert!(lab.agent.invite_terms(terms));
    lab.paths[&route].send(tcp_invite().as_bytes()).unwrap();
    lab.poll();
    let sent = tcp_invite().replace("/TCP", "/UDP");
    assert_eq!(lab.guarded().unwrap().2, sent);
    assert!(lab.wires.borrow().clients.is_empty());
}

/// Fragments get lost one after another: four times within the 10 s of the
/// call, and never after its end. An answer that comes later is still heard,
/// and the CANCEL for it takes the way of the INVITE.
#[test]
fn a_lost_datagram_is_repeated_within_the_call_and_a_late_answer_is_heard() {
    let (mut lab, route) = Lab::registered(1);
    lab.wires.borrow_mut().slow = true;
    let request = tcp_invite();
    let sent = request.replace("/TCP", "/UDP");
    lab.paths[&route].send(request.as_bytes()).unwrap();
    let mut times = Vec::new();
    for step in 0..400 {
        lab.run(100 * MS);
        while let Some((_, _, text)) = lab.guarded() {
            assert_eq!(text, sent);
            times.push(step);
        }
    }
    assert_eq!(times.len(), 4, "{times:?}");
    let after: Vec<_> = times.iter().map(|t| t - times[0]).collect();
    assert!((31..=33).contains(&times[0]) && *times.last().unwrap() < 70);
    for (seen, expected) in after.iter().zip([0, 5, 15, 35]) {
        assert!((expected..=expected + 1).contains(seen), "{times:?}");
    }
    lab.tell(0, false, &reply(&sent, "180 Ringing", ""));
    let ringing = reply(&request, "180 Ringing", "");
    assert_eq!(lab.heard(route).unwrap(), ringing);
    let cancel = request.replace("INVITE", "CANCEL");
    lab.paths[&route].send(cancel.as_bytes()).unwrap();
    lab.poll();
    assert_eq!(lab.guarded().unwrap().2, cancel.replace("/TCP", "/UDP"));
}

/// The peer took a part of the first of these and closed. What still waited
/// must not leave as a datagram: the network may know the call already.
#[test]
fn a_broken_connection_with_waiting_requests_sends_no_datagram() {
    let (mut lab, route) = Lab::registered(1);
    let long = "a".repeat(60_000);
    for n in 0..7 {
        let request = tcp_invite()
            .replace("branch=z9hG4bK-1", &format!("branch=z9hG4bK-{n}"))
            .replace("X-Long: ", &format!("X-Long: {long}"));
        lab.paths[&route].send(request.as_bytes()).unwrap();
        lab.poll();
    }
    // The buffer of the socket is full, so some of them wait.
    let waiting = |lab: &mut Lab| {
        let link = lab.agent.link(route).unwrap();
        link.association().unwrap().outbound.is_some()
    };
    assert!(waiting(&mut lab));
    let peer = lab.wires.borrow_mut().clients.remove(0);
    drop(peer);
    lab.run(2 * SECOND);
    assert!(!waiting(&mut lab));
    lab.run(8 * SECOND);
    assert!(lab.guarded().is_none() && !lab.agent.doubted());
}

/// A connection that was there may have carried a part of the request.
#[test]
fn broken_or_revoked_clients_never_replay_via_udp() {
    for revoke in [true, false] {
        let (mut lab, route) = Lab::registered(1);
        lab.wires.borrow_mut().slow = revoke;
        lab.paths[&route].send(tcp_invite().as_bytes()).unwrap();
        lab.poll();
        if revoke {
            lab.agent.revoke();
            assert!(lab.agent.links.is_empty());
        } else {
            let peer = lab.wires.borrow_mut().clients.remove(0);
            drop(peer);
        }
        lab.run(7 * SECOND);
        assert!(lab.guarded().is_none() && !lab.agent.doubted());
        assert!(lab.wires.borrow().clients.len() <= 1);
    }
}

struct Counter(u64);
impl Entropy for Counter {
    fn word(&mut self) -> Result<u64> {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        Ok(self.0 ^ self.0 >> 29)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Sim {
    Good,
    Auts,
    Refuse,
    Silent,
}

struct Radio {
    sim: VecDeque<Sim>,
    imsi: &'static [u8],
    cell: bool,
    /// The modem takes no question for the cell now.
    busy: bool,
    log: Vec<&'static str>,
    ready: HashMap<u8, Vec<u8>>,
    receipt: String,
    rand: Vec<[u8; 16]>,
}

impl Default for Radio {
    fn default() -> Self {
        Self {
            sim: VecDeque::new(),
            imsi: b"\x0f001010123456789",
            cell: true,
            busy: false,
            log: Vec::new(),
            ready: HashMap::new(),
            receipt: "v1 0 0\n".into(),
            rand: Vec::new(),
        }
    }
}

fn network_info() -> Vec<u8> {
    let mut d = vec![0; 37];
    d[0] = 1;
    d[1..7].copy_from_slice(b"00101#");
    d[7] = 0x21;
    d[8..10].copy_from_slice(&1u16.to_le_bytes());
    d[12..16].copy_from_slice(&255u32.to_le_bytes());
    d
}
const CELL: &str = "3GPP-E-UTRAN-FDD;utran-cell-id-3gpp=00101000100000FF";

impl Modem for Radio {
    fn submit(&mut self, query: &Query<'_>) -> std::result::Result<bool, Fault> {
        match query {
            Query::Identity => {
                self.log.push("imsi");
                self.ready.insert(0, self.imsi.to_vec());
            }
            Query::Equipment => {
                self.log.push("equipment");
                self.receipt = format!("v1 1 2 {DEVICE}\n");
            }
            Query::Detached => self.log.push("detached"),
            Query::Idle => self.log.push("idle"),
            Query::Cell if self.busy => return Ok(false),
            Query::Cell => {
                self.log.push("cell");
                if self.cell {
                    self.ready.insert(1, network_info());
                }
            }
            Query::Challenge { rand, autn } => {
                self.log.push("aka");
                assert_eq!(autn[0], rand[0] ^ 0xff);
                self.rand.push(**rand);
                let mut d = vec![2, 0, 8];
                match self.sim.pop_front().unwrap_or(Sim::Good) {
                    Sim::Good => {
                        d.extend(RES);
                        d.push(16);
                        d.extend([0xcc; 16]);
                        d.push(16);
                        d.extend([rand[0]; 16]);
                    }
                    Sim::Auts => {
                        d = vec![2, 1, 14];
                        d.extend([0xa5; 14]);
                    }
                    Sim::Refuse => d = vec![2, 1, 0],
                    Sim::Silent => return Ok(true),
                }
                d.resize(514, 0);
                self.ready.insert(2, d);
            }
        }
        Ok(true)
    }
    fn reply(&mut self, reply: Reply) -> Option<Sensitive> {
        self.ready.remove(&(reply as u8)).map(Sensitive::new)
    }
    fn equipment(&mut self) -> std::result::Result<Receipt, Fault> {
        Receipt::parse(self.receipt.as_bytes()).map_err(|_| Fault::Lost)
    }
    fn radio(&mut self) -> std::result::Result<RadioGeneration, EquipmentError> {
        Err(EquipmentError::Unstable)
    }
}

/// One security association set as the P-CSCF sees it.
struct Guard {
    esp: Esp,
    aes: bool,
    client: [u32; 2],
    ue_port: u16,
    port_c: u16,
    nonce: String,
}

struct Lab {
    lane: u8,
    agent: Agent,
    wires: Rc<RefCell<Wires>>,
    radio: Radio,
    now: u64,
    lte: Option<bool>,
    paths: HashMap<u64, UnixDatagram>,
    guards: Vec<Guard>,
    challenges: u8,
    version: Version,
}

fn parameter<'a>(text: &'a str, name: &str) -> &'a str {
    let at = text.find(name).unwrap_or_else(|| panic!("no {name}")) + name.len();
    text[at..].split([';', ',', '"', '\r']).next().unwrap()
}

impl Lab {
    fn raw(lane: u8, radio: Radio) -> Self {
        let wires = Rc::new(RefCell::new(Wires::default()));
        let policy = sip::VoicePolicy::default();
        Self {
            lane,
            agent: Agent::new(
                Config {
                    home: "00101".into(),
                    domain: DOMAIN.into(),
                    policy,
                },
                Box::new(Network(wires.clone())),
                Box::new(Counter(lane.into())),
                START,
            ),
            wires,
            radio,
            now: START,
            lte: Some(true),
            paths: HashMap::new(),
            guards: Vec::new(),
            challenges: 0,
            version: Version::One,
        }
    }

    fn new(lane: u8) -> Self {
        let mut lab = Self::raw(lane, Radio::default());
        lab.run(SECOND);
        assert!(lab.agent.ready());
        lab
    }

    fn poll(&mut self) {
        let clock = Clock {
            boot_ns: self.now,
            mono_ns: self.now,
        };
        self.agent.poll(clock, self.lte, &mut self.radio);
    }

    /// Follow the agent's own deadlines for this long.
    fn run(&mut self, span: u64) {
        let end = self.now + span;
        self.poll();
        for _ in 0..100_000 {
            match self.agent.deadline_ns() {
                Some(at) if at <= end => self.now = self.now.max(at),
                _ => {
                    self.now = end;
                    return self.poll();
                }
            }
            self.poll();
        }
        panic!("the agent never sleeps");
    }

    fn ask(&self, kind: Kind) -> Ask {
        Ask {
            kind,
            expires: if kind == Kind::Withdraw { 0 } else { 7200 },
            local: local(self.lane),
            primary: PRIMARY.parse().unwrap(),
            backup: Some(BACKUP.parse().unwrap()),
        }
    }

    /// The dispatcher's attempt on one path.
    fn attempt(&mut self, path: u64, attempt: u8) -> String {
        let r = self.agent.datagram(path, attempt).unwrap();
        if let Some(channel) = r.channel {
            let socket = UnixDatagram::from(channel);
            socket.set_nonblocking(true).unwrap();
            assert!(self.paths.insert(path, socket).is_none());
        }
        self.paths[&path].send(&r.bytes).unwrap();
        self.run(MS * 100);
        String::from_utf8(r.bytes).unwrap()
    }

    fn heard(&self, path: u64) -> Option<String> {
        let mut buffer = vec![0; 65536];
        let n = self.paths[&path].recv(&mut buffer).ok()?;
        Some(String::from_utf8(buffer[..n].to_vec()).unwrap())
    }

    /// Unprotected requests on the newest socket of port 5060.
    fn offered(&self) -> Option<String> {
        let mut buffer = vec![0; 65536];
        let wires = self.wires.borrow();
        let n = wires.offers.last()?.1.recv(&mut buffer).ok()?;
        Some(String::from_utf8(buffer[..n].to_vec()).unwrap())
    }

    /// One decrypted packet for the P-CSCF: (association, ports, SIP).
    fn guarded(&mut self) -> Option<(usize, (u16, u16), String)> {
        let mut buffer = vec![0; 65536];
        let n = self.wires.borrow().esp.last()?.1.recv(&mut buffer).ok()?;
        let i = self
            .guards
            .iter()
            .position(|g| g.esp.owns(&buffer[..n]))
            .expect("unknown SPI");
        let ports = (
            u16::from_be_bytes([buffer[8], buffer[9]]),
            u16::from_be_bytes([buffer[10], buffer[11]]),
        );
        let Some(Payload::Udp(p)) = self.guards[i].esp.open(&buffer[..n], |_, _| false) else {
            panic!("bad packet")
        };
        // Encrypted ports are not readable here; null has the same ones.
        let ports = if self.guards[i].aes {
            (self.guards[i].ue_port, 9900)
        } else {
            ports
        };
        Some((i, ports, String::from_utf8(p.to_vec()).unwrap()))
    }

    /// Issue a challenge and set up the P-CSCF side of its associations.
    fn unauthorized(&mut self, request: &str) -> String {
        self.challenges += 1;
        let k = self.challenges;
        let mut nonce = vec![k; 16];
        nonce.extend([k ^ 0xff; 16]);
        let nonce = crate::hash::base64_encode(&nonce);
        let offer = sip::header(request, "Security-Client");
        let n = |name: &str| parameter(offer, name).parse::<u32>().unwrap();
        let spi = 5000 + u32::from(k) * 10;
        // This network prefers MD5 where it has the choice.
        let (integrity, alg) = if offer.contains("alg=hmac-md5-96") {
            (Integrity::Md5, "hmac-md5-96")
        } else {
            (Integrity::Sha1, "hmac-sha-1-96")
        };
        // And encryption, with the CK of the SIM.
        let esp = Esp::new(integrity, &[k; 16], [spi, spi + 1]);
        let (esp, ealg) = if offer.contains("ealg=aes-cbc") {
            (esp.encrypted(&[0xcc; 16]), "aes-cbc")
        } else {
            (esp, "null")
        };
        self.guards.push(Guard {
            esp,
            aes: ealg == "aes-cbc",
            client: [n("spi-c="), n("spi-s=")],
            ue_port: n("port-c=") as u16,
            port_c: 9950,
            nonce: nonce.clone(),
        });
        assert!(n("spi-c=") >= 0x10000 && n("port-s=") == 5062);
        let version = match self.version {
            Version::One => "AKAv1-MD5",
            Version::Two => "AKAv2-MD5",
        };
        reply(
            request,
            "401 Unauthorized",
            &format!(
                "WWW-Authenticate: Digest realm=\"{DOMAIN}\",nonce=\"{nonce}\",\
                 algorithm={version},qop=\"auth\"\r\nSecurity-Server: ipsec-3gpp;q=0.1;\
                 alg={alg};ealg={ealg};spi-c={spi};spi-s={};port-c=9950;port-s=9900\r\n",
                spi + 1
            ),
        )
    }

    fn answer_offer(&self, text: &str) {
        let wires = self.wires.borrow();
        wires
            .offers
            .last()
            .unwrap()
            .1
            .send(text.as_bytes())
            .unwrap();
    }

    /// Protected SIP from the P-CSCF, to our client or server port.
    fn protect(&mut self, guard: usize, server: bool, text: &str) -> Vec<u8> {
        let (from, to) = (PRIMARY.parse().unwrap(), local(self.lane));
        let g = &mut self.guards[guard];
        let ports = if server {
            (g.port_c, 5062)
        } else {
            (9900, g.ue_port)
        };
        let inner = esp::udp(from, to, ports, text.as_bytes()).unwrap();
        g.esp
            .seal(g.client[usize::from(server)], UDP, &inner)
            .unwrap()
    }

    fn inject(&self, packet: &[u8]) {
        self.wires
            .borrow()
            .esp
            .last()
            .unwrap()
            .1
            .send(packet)
            .unwrap();
    }

    fn tell(&mut self, guard: usize, server: bool, text: &str) {
        let packet = self.protect(guard, server, text);
        self.inject(&packet);
        self.poll();
    }

    fn check_digest(&self, request: &str, guard: usize, count: u32) {
        let field = sip::header(request, "Authorization");
        let password = self.version.password(&Keys {
            res: Sensitive::new(RES.to_vec()),
            ck: Secret::new(&[0xcc; 16]),
            ik: Secret::new(&[guard as u8 + 1; 16]),
        });
        let expected = Digest {
            user: &format!("{USER}@{DOMAIN}"),
            realm: DOMAIN,
            nonce: &self.guards[guard].nonce,
            uri: &format!("sip:{DOMAIN}"),
            count,
            client: u64::from_str_radix(parameter(field, "cnonce=\""), 16).unwrap(),
            version: self.version,
        }
        .register(&password, None);
        assert_eq!(field, expected);
    }

    /// Offer, 401, AKA and the handoff. Returns the new route.
    fn challenged(&mut self) -> (u64, String) {
        let b = self.agent.begin(&self.ask(Kind::Initial)).unwrap();
        let offer = b.offer.unwrap();
        assert_eq!((offer.user.as_str(), b.sequence), (USER, 1));
        let sent = self.attempt(offer.primary, 1);
        let seen = self.offered().unwrap();
        assert_eq!(seen, sent);
        assert!(!seen.contains("P-Access-Network-Info") && !seen.contains("sip.instance"));
        let answer = self.unauthorized(&seen);
        self.answer_offer(&answer);
        self.run(MS * 100);
        assert_eq!(sip::status(&self.heard(offer.primary).unwrap()), 401);
        let p = self
            .agent
            .protected(PRIMARY.parse().unwrap(), 5061)
            .unwrap();
        assert_eq!((p.proxy, p.sequence, p.client), (9900, 2, 5061));
        assert_eq!(p.server, sip::header(&answer, "Security-Server"));
        (p.route, offer.call)
    }

    /// A complete initial registration.
    fn registered(lane: u8) -> (Self, u64) {
        let mut lab = Self::new(lane);
        let (route, _) = lab.challenged();
        lab.attempt(route, 1);
        let (guard, ports, request) = lab.guarded().unwrap();
        assert_eq!((guard, ports), (0, (5061, 9900)));
        lab.check_digest(&request, 0, 1);
        lab.tell(0, false, &granted(&request, 7200));
        assert_eq!(sip::status(&lab.heard(route).unwrap()), 200);
        assert_eq!(lab.agent.current, Some(route));
        (lab, route)
    }
}

fn reply(request: &str, status: &str, extra: &str) -> String {
    let h = |n| sip::header(request, n);
    format!(
        "SIP/2.0 {status}\r\nVia: {}\r\nFrom: {}\r\nTo: {};tag=p\r\nCall-ID: {}\r\nCSeq: {}\r\n{extra}Content-Length: 0\r\n\r\n",
        h("Via"), h("From"), h("To"), h("Call-ID"), h("CSeq")
    )
}

fn granted(request: &str, expires: u32) -> String {
    let contact = sip::header(request, "Contact");
    let extra = if expires == 0 {
        String::new()
    } else {
        format!("Contact: {contact};expires={expires}\r\nService-Route: <sip:s.example;lr>\r\n")
    };
    reply(request, "200 OK", &extra)
}

/// The registrar lists every contact of the number (TS 24.229 5.4.1.2.2F).
/// One which it has ended just now is no other contact any more.
#[test]
fn the_other_contacts_of_the_number_are_counted_and_never_named() {
    let row = |n: u8, ttl: u32| format!("Contact: <sip:a@[2001:db8::{n}]:5060>;expires={ttl}\r\n");
    for (rows, others) in [
        (String::new(), 0),
        (row(0x77, 3600), 1),
        (row(0x77, 0), 0),
        (row(0x77, 3600) + &row(0x78, 7000), 2),
    ] {
        let mut lab = Lab::new(1);
        let path = lab.agent.begin(&lab.ask(Kind::Initial)).unwrap();
        let path = path.offer.unwrap().primary;
        lab.attempt(path, 1);
        let offer = lab.offered().unwrap();
        let answer = lab.unauthorized(&offer);
        lab.answer_offer(&answer);
        lab.run(MS * 100);
        lab.heard(path).unwrap();
        let p = lab.agent.protected(PRIMARY.parse().unwrap(), 5061).unwrap();
        lab.attempt(p.route, 1);
        let request = lab.guarded().unwrap().2;
        let answer = granted(&request, 7200).replacen("Contact: ", &format!("{rows}Contact: "), 1);
        lab.tell(0, false, &answer);
        let notes: Vec<_> = std::iter::from_fn(|| lab.agent.note()).collect();
        assert!(notes.contains(&Note::Others(others)), "{others}: {notes:?}");
        assert!(notes.contains(&Note::Registered(7200)));
        assert!(!format!("{notes:?}").contains("2001:"));
    }
}

fn options(n: u32) -> String {
    format!(
        "OPTIONS sip:a SIP/2.0\r\nVia: SIP/2.0/UDP [2001:db8::9];branch=z9hG4bK{n}\r\n\
         From: <sip:n>;tag=1\r\nTo: <sip:a>\r\nCall-ID: {n}\r\nCSeq: {n} OPTIONS\r\n\
         Content-Length: 0\r\n\r\n"
    )
}

#[test]
fn an_encrypted_registration_carries_calls_in_both_directions() {
    for null in [false, true] {
        let mut lab = Lab::new(1);
        lab.agent.secure(Security {
            null,
            aes: true,
            ..Default::default()
        });
        let (route, _) = lab.challenged();
        lab.attempt(route, 1);
        let (_, _, request) = lab.guarded().unwrap();
        let offer = sip::header(&request, "Security-Client");
        assert_eq!(offer.contains("ealg=null"), null);
        assert!(sip::header(&request, "Security-Verify").contains("ealg=aes-cbc"));
        lab.check_digest(&request, 0, 1);
        lab.tell(0, false, &granted(&request, 7200));
        assert_eq!(lab.agent.current, Some(route));
        lab.heard(route).unwrap();
        for server in [false, true] {
            lab.tell(0, server, &options(7));
            assert_eq!(lab.heard(route).unwrap(), options(7));
        }
        lab.paths[&route].send(options(8).as_bytes()).unwrap();
        lab.poll();
        assert_eq!(lab.guarded().unwrap().2, options(8));
    }
}

#[test]
fn a_registration_over_ipv4_never_shows_its_mapped_address() {
    let ip = |v: &str| format!("::ffff:{v}").parse::<Ipv6Addr>().unwrap();
    let mut lab = Lab::new(1);
    let ask = Ask {
        local: ip("10.20.30.40"),
        primary: ip("10.0.0.5"),
        backup: None,
        ..lab.ask(Kind::Initial)
    };
    let path = lab.agent.begin(&ask).unwrap().offer.unwrap().primary;
    lab.attempt(path, 1);
    let offer = lab.offered().unwrap();
    assert!(offer.contains("\r\nVia: SIP/2.0/UDP 10.20.30.40:5060;branch="));
    let answer = lab.unauthorized(&offer);
    lab.answer_offer(&answer);
    lab.run(MS * 100);
    lab.heard(path).unwrap();
    let route = lab.agent.protected(ask.primary, 5061).unwrap().route;
    lab.attempt(route, 1);
    let request = lab.guarded().unwrap().2;
    assert!(sip::header(&request, "Contact").contains("@10.20.30.40:5062>"));
    for text in [&offer, &request] {
        assert!(!text.contains("ffff:") && !text.contains('['));
    }
    lab.tell(0, false, &granted(&request, 7200));
    assert_eq!(sip::status(&lab.heard(route).unwrap()), 200);
    assert_eq!(lab.agent.current, Some(route));
}

#[test]
fn an_operator_with_its_own_registrar_keeps_the_identities_at_home() {
    let mut lab = Lab::new(1);
    lab.agent.register_at(Some("ims.operator.example".into()));
    let path = lab.agent.begin(&lab.ask(Kind::Initial)).unwrap();
    // A setting which comes now waits for the next registration.
    lab.agent.register_at(None);
    let path = path.offer.unwrap().primary;
    lab.attempt(path, 1);
    let offer = lab.offered().unwrap();
    let answer = lab.unauthorized(&offer);
    lab.answer_offer(&answer);
    lab.run(MS * 100);
    lab.heard(path).unwrap();
    let p = lab.agent.protected(PRIMARY.parse().unwrap(), 5061).unwrap();
    lab.attempt(p.route, 1);
    let request = lab.guarded().unwrap().2;
    for text in [&offer, &request] {
        assert!(text.starts_with("REGISTER sip:ims.operator.example SIP/2.0\r\n"));
        let aor = format!("<sip:{USER}@{DOMAIN}>");
        assert!(sip::header(text, "From").starts_with(&aor));
        assert_eq!(sip::header(text, "To"), aor);
        let field = sip::header(text, "Authorization");
        assert!(field.contains(&format!("username=\"{USER}@{DOMAIN}\"")));
        assert!(field.contains(",uri=\"sip:ims.operator.example\""));
    }
    assert!(sip::header(&offer, "Authorization").contains(",realm=\"ims.operator.example\""));
    lab.tell(0, false, &granted(&request, 7200));
    assert_eq!(lab.agent.current, Some(p.route));
}

#[test]
fn a_network_can_ask_for_the_second_version_of_aka() {
    let mut lab = Lab::new(1);
    lab.version = Version::Two;
    let (route, _) = lab.challenged();
    lab.attempt(route, 1);
    let (_, _, request) = lab.guarded().unwrap();
    assert!(request.contains(",algorithm=AKAv2-MD5,"));
    lab.check_digest(&request, 0, 1);
    lab.tell(0, false, &granted(&request, 7200));
    assert_eq!(lab.agent.current, Some(route));
    // The renewal signs with the same password and counts on.
    lab.agent.begin(&lab.ask(Kind::Refresh)).unwrap();
    lab.attempt(route, 1);
    let (_, _, request) = lab.guarded().unwrap();
    lab.check_digest(&request, 0, 2);
}

#[test]
fn a_network_can_choose_md5_only_where_it_was_offered() {
    for md5 in [false, true] {
        let mut lab = Lab::new(1);
        lab.agent.secure(Security {
            md5,
            ..Default::default()
        });
        let (route, _) = lab.challenged();
        // Our protected request opens with the algorithm of the network.
        lab.attempt(route, 1);
        let (_, _, request) = lab.guarded().unwrap();
        let offer = sip::header(&request, "Security-Client");
        assert_eq!(offer.matches("ipsec-3gpp").count(), 1 + usize::from(md5));
        let verify = sip::header(&request, "Security-Verify");
        assert_eq!(verify.contains("hmac-md5-96"), md5);
        lab.check_digest(&request, 0, 1);
        // And so does its answer.
        lab.tell(0, false, &granted(&request, 7200));
        assert_eq!(sip::status(&lab.heard(route).unwrap()), 200);
        assert_eq!(lab.agent.current, Some(route));
    }
}

/// A challenge of a network without associations.
fn plain_challenge(request: &str, k: u8) -> String {
    let nonce = crate::hash::base64_encode(&[[k; 16], [k ^ 0xff; 16]].concat());
    reply(
        request,
        "401 Unauthorized",
        &format!(
            "WWW-Authenticate: Digest realm=\"{DOMAIN}\",nonce=\"{nonce}\",\
             algorithm=AKAv1-MD5,qop=\"auth\"\r\n"
        ),
    )
}

impl Lab {
    /// What the P-CSCF got on the plain socket.
    fn bare(&self) -> Option<String> {
        let mut buffer = vec![0; 65536];
        let n = self.wires.borrow().plain.last()?.recv(&mut buffer).ok()?;
        let text = String::from_utf8(buffer[..n].to_vec()).unwrap();
        assert!(!text.contains("sec-agree") && !text.contains("Security-"));
        Some(text)
    }

    fn say(&mut self, text: &str) {
        let wires = self.wires.borrow();
        wires.plain.last().unwrap().send(text.as_bytes()).unwrap();
        drop(wires);
        self.run(MS * 100);
    }
}

fn plain_registered(lane: u8) -> (Lab, u64) {
    let mut lab = Lab::new(lane);
    lab.agent.secure(Security {
        ipsec: false,
        ..Default::default()
    });
    let offer = lab.agent.begin(&lab.ask(Kind::Initial)).unwrap().offer;
    let path = offer.unwrap().primary;
    lab.attempt(path, 1);
    let seen = lab.offered().unwrap();
    assert!(!seen.contains("sec-agree") && !seen.contains("Security-"));
    assert!(seen.contains("\r\nSupported: path\r\n"));
    lab.answer_offer(&plain_challenge(&seen, 1));
    lab.run(MS * 100);
    assert_eq!(sip::status(&lab.heard(path).unwrap()), 401);
    let p = lab.agent.protected(PRIMARY.parse().unwrap(), 5061).unwrap();
    assert_eq!((p.proxy, p.server.as_str()), (5060, "none"));
    lab.attempt(p.route, 1);
    let request = lab.bare().unwrap();
    assert!(request.contains(",nc=00000001,") && request.contains("]:5062;branch="));
    lab.say(&granted(&request, 7200));
    assert_eq!(sip::status(&lab.heard(p.route).unwrap()), 200);
    assert_eq!(lab.agent.current, Some(p.route));
    (lab, p.route)
}

#[test]
fn an_operator_without_associations_has_plain_sip_from_register_to_withdrawal() {
    use std::io::{Read, Write};
    for lane in [1, 2] {
        let (mut lab, first) = plain_registered(lane);
        assert!(lab.wires.borrow().esp.is_empty());
        // Any request loses its agreement on the way out, in both transports.
        let secured = "Security-Verify: none\r\nProxy-Require: sec-agree\r\n\
                       Require: sec-agree\r\nContent-Length";
        let request = options(1).replace("Content-Length", secured);
        lab.paths[&first].send(request.as_bytes()).unwrap();
        lab.poll();
        assert_eq!(lab.bare().unwrap(), options(1));
        let invite = tcp_invite();
        let request = invite.replace("Content-Length", secured);
        lab.paths[&first].send(request.as_bytes()).unwrap();
        lab.run(30 * MS);
        let mut peer = lab.wires.borrow().clients[0].try_clone().unwrap();
        let mut received = vec![0; invite.len()];
        peer.read_exact(&mut received).unwrap();
        assert_eq!(received, invite.as_bytes());
        peer.write_all(reply(&invite, "200 OK", "").as_bytes())
            .unwrap();
        lab.poll();
        assert_eq!(lab.heard(first).unwrap(), reply(&invite, "200 OK", ""));
        // Requests of the network arrive on the port of the Contact, over
        // UDP at once and over TCP as soon as the scheduler has the path.
        lab.say(&options(2));
        assert_eq!(lab.heard(first).unwrap(), options(2));
        assert!(lab.wires.borrow().listeners == 0);
        lab.run(3 * SECOND);
        assert!(matches!(
            lab.agent.stream(),
            Some((path, StreamEvent::Attach { peer_port: 5060, .. })) if path == first
        ));
        assert!(matches!(
            lab.agent.stream(),
            Some((_, StreamEvent::Input { .. }))
        ));
        let far = lab.wires.borrow().tunnels[0].clone();
        let stranger = "2001:db8:9::9".parse().unwrap();
        for (from, taken) in [(stranger, false), (PRIMARY.parse().unwrap(), true)] {
            let (near, _far) = UnixStream::pair().unwrap();
            near.set_nonblocking(true).unwrap();
            let from = SocketAddrV6::new(from, 40_000, 0, 0);
            far.borrow_mut().accept.push_back((near, from));
            lab.poll();
            let event = lab.agent.stream();
            assert_eq!(
                matches!(event, Some((_, StreamEvent::Connected { port: 5060, .. }))),
                taken
            );
        }

        // The renewal is challenged and moves to a new path on the same port.
        lab.run(3600 * SECOND);
        lab.agent.begin(&lab.ask(Kind::Refresh)).unwrap();
        lab.attempt(first, 1);
        let request = lab.bare().unwrap();
        assert!(request.contains(",nc=00000002,"));
        lab.say(&plain_challenge(&request, 2));
        assert_eq!(sip::status(&lab.heard(first).unwrap()), 401);
        let p = lab.agent.protected(PRIMARY.parse().unwrap(), 5071).unwrap();
        let second = p.route;
        lab.attempt(second, 1);
        let request = lab.bare().unwrap();
        lab.say(&granted(&request, 7200));
        assert_eq!(sip::status(&lab.heard(second).unwrap()), 200);
        assert!(lab.heard(first).is_none());
        // An answer to a request from before still finds its reader.
        lab.paths[&first].send(options(3).as_bytes()).unwrap();
        lab.poll();
        assert_eq!(lab.bare().unwrap(), options(3));
        lab.say(&reply(&options(3), "200 OK", ""));
        assert_eq!(sip::status(&lab.heard(second).unwrap()), 200);
        lab.run(40 * SECOND);
        assert_eq!(lab.wires.borrow().listeners, 2);
        assert_eq!(lab.wires.borrow().plain.len(), 1);

        // Refused on the old path, then the end.
        lab.agent.begin(&lab.ask(Kind::Refresh)).unwrap();
        lab.attempt(second, 1);
        let request = lab.bare().unwrap();
        lab.say(&reply(&request, "503 Busy", ""));
        assert_eq!(sip::status(&lab.heard(second).unwrap()), 503);
        assert_eq!(lab.agent.current, Some(second));
        lab.agent.begin(&lab.ask(Kind::Withdraw)).unwrap();
        lab.attempt(second, 1);
        let request = lab.bare().unwrap();
        assert!(request.contains("\r\nExpires: 0\r\n"));
        lab.say(&granted(&request, 0));
        lab.run(2 * SECOND);
        assert!(lab.agent.links.is_empty() && lab.agent.current.is_none());
    }
}

impl Lab {
    /// Everything which has arrived on the TCP connection of this number.
    fn piped(&self, n: usize) -> String {
        use std::io::Read;
        let mut peer = self.wires.borrow().clients[n].try_clone().unwrap();
        let mut out = vec![0; 65536];
        let n = peer.read(&mut out).unwrap_or(0);
        String::from_utf8(out[..n].to_vec()).unwrap()
    }

    fn pipe(&mut self, n: usize, text: &str) {
        use std::io::Write;
        let mut peer = self.wires.borrow().clients[n].try_clone().unwrap();
        peer.write_all(text.as_bytes()).unwrap();
        self.run(MS * 100);
    }
}

#[test]
fn an_operator_with_tcp_alone_never_sees_a_datagram() {
    for ipsec in [true, false] {
        let mut lab = Lab::new(1);
        lab.agent.carry(Transport::Tcp);
        lab.agent.secure(Security {
            ipsec,
            ..Default::default()
        });
        let offer = lab.agent.begin(&lab.ask(Kind::Initial)).unwrap().offer;
        let path = offer.unwrap().primary;
        lab.attempt(path, 1);
        let request = lab.piped(0);
        assert!(request.contains("\r\nVia: SIP/2.0/TCP ["));
        // The connection still runs, so the timer of the dispatcher adds
        // nothing to it.
        lab.run(3 * SECOND);
        lab.attempt(path, 2);
        assert_eq!(lab.piped(0), "");
        let answer = if ipsec {
            lab.unauthorized(&request)
        } else {
            plain_challenge(&request, 1)
        };
        lab.pipe(0, &answer);
        let heard = lab.heard(path).unwrap();
        assert!(sip::status(&heard) == 401 && heard.contains("\r\nVia: SIP/2.0/UDP ["));
        let p = lab.agent.protected(PRIMARY.parse().unwrap(), 5061).unwrap();
        lab.attempt(p.route, 1);
        let request = lab.piped(1);
        assert_eq!(request.contains("Security-Verify"), ipsec);
        lab.pipe(1, &granted(&request, 7200));
        assert_eq!(sip::status(&lab.heard(p.route).unwrap()), 200);
        assert_eq!(lab.agent.current, Some(p.route));
        // A short request of a call uses the same connection.
        lab.paths[&p.route].send(options(1).as_bytes()).unwrap();
        lab.poll();
        let request = lab.piped(1);
        assert_eq!(request, options(1).replace("/UDP", "/TCP"));
        lab.pipe(1, &reply(&request, "200 OK", ""));
        let heard = lab.heard(p.route).unwrap();
        assert_eq!(heard, reply(&options(1), "200 OK", ""));
        assert_eq!(lab.wires.borrow().clients.len(), 2);
        assert!(lab.wires.borrow().offers.is_empty());
        let esp = lab.wires.borrow().esp.len();
        assert!(esp == usize::from(ipsec) && (esp == 0 || lab.guarded().is_none()));
        assert!(ipsec || lab.bare().is_none());
    }
}

#[test]
fn an_operator_with_udp_alone_gets_a_long_invite_as_a_datagram() {
    let (mut lab, route) = Lab::registered(1);
    lab.agent.carry(Transport::Udp);
    lab.paths[&route].send(tcp_invite().as_bytes()).unwrap();
    lab.poll();
    let sent = tcp_invite().replace("/TCP", "/UDP");
    assert_eq!(lab.guarded().unwrap().2, sent);
    assert!(lab.wires.borrow().clients.is_empty());
    // The writer counts on a stream, so a lost one is repeated for it.
    lab.run(600 * MS);
    assert_eq!(lab.guarded().unwrap().2, sent);
    lab.tell(0, false, &reply(&sent, "100 Trying", ""));
    assert_eq!(
        lab.heard(route).unwrap(),
        reply(&tcp_invite(), "100 Trying", "")
    );
    lab.run(10 * SECOND);
    assert!(lab.guarded().is_none());
}

#[test]
fn no_answer_of_a_network_takes_the_associations_away() {
    // A 401 without Security-Server, and refusals of the offer.
    let answers: [fn(&str) -> String; 4] = [
        |r| plain_challenge(r, 1),
        |r| reply(r, "403 Forbidden", ""),
        |r| reply(r, "420 Bad Extension", "Unsupported: sec-agree\r\n"),
        |r| reply(r, "494 Security Agreement Required", ""),
    ];
    let mut lab = Lab::new(1);
    for (n, answer) in answers.iter().enumerate() {
        let offer = lab.agent.begin(&lab.ask(Kind::Initial)).unwrap().offer;
        let path = offer.unwrap().primary;
        lab.attempt(path, 1);
        let seen = lab.offered().unwrap();
        assert!(
            seen.contains("Security-Client: ipsec-3gpp") && seen.contains("Require: sec-agree")
        );
        lab.answer_offer(&answer(&seen));
        lab.run(SECOND);
        lab.heard(path).unwrap();
        assert!(lab.agent.protected(PRIMARY.parse().unwrap(), 5061).is_err());
        assert!(lab.radio.rand.is_empty(), "{n}: the SIM was asked");
        assert!(lab.wires.borrow().plain.is_empty() && lab.agent.registration.is_some());
        lab.run(5 * SECOND);
        lab.paths.clear();
    }
    // The setting of another card does not move a registration either.
    let (mut lab, first) = Lab::registered(1);
    lab.agent.secure(Security {
        ipsec: false,
        ..Default::default()
    });
    lab.agent.begin(&lab.ask(Kind::Refresh)).unwrap();
    lab.attempt(first, 1);
    let request = lab.guarded().unwrap().2;
    assert!(request.contains("Security-Client: ipsec-3gpp"));
}

#[test]
fn register_refresh_and_withdraw_on_both_sims() {
    for lane in [1, 2] {
        let (mut lab, first) = Lab::registered(lane);
        assert_eq!(lab.radio.log, ["imsi", "equipment", "aka", "cell"]);
        // A keep-alive, a replay and a broken datagram never reach MM.
        let packet = lab.protect(0, true, &options(1));
        lab.inject(&packet);
        lab.inject(&packet);
        lab.tell(0, true, "\r\n\r\n");
        lab.tell(0, true, "no header end");
        assert_eq!(lab.heard(first).unwrap(), options(1));
        assert!(lab.heard(first).unwrap().trim().is_empty());
        assert!(lab.heard(first).is_none());

        // Half of the lease later the network challenges again.
        lab.run(3600 * SECOND);
        let b = lab.agent.begin(&lab.ask(Kind::Refresh)).unwrap();
        assert!(b.sequence == 3 && b.offer.is_none());
        let sent = lab.attempt(first, 1);
        let (guard, ports, request) = lab.guarded().unwrap();
        assert_eq!((guard, ports), (0, (5061, 9900)));
        lab.check_digest(&request, 0, 2);
        assert!(!sent.contains("P-Access") && request.contains(CELL));
        assert!(request.contains("port-c=5071;port-s=5062"));
        assert!(request.contains("urn:gsma:imei:35000000-000001-0"));
        let answer = lab.unauthorized(&request);
        // Other traffic goes on while the SIM works.
        lab.tell(0, false, &answer);
        lab.paths[&first].send(options(2).as_bytes()).unwrap();
        lab.tell(0, true, &options(3));
        assert_eq!(lab.guarded().unwrap().2, options(2));
        assert_eq!(lab.heard(first).unwrap(), options(3));
        lab.run(MS * 100);
        assert_eq!(sip::status(&lab.heard(first).unwrap()), 401);
        let p = lab.agent.protected(PRIMARY.parse().unwrap(), 5071).unwrap();
        let second = p.route;
        lab.attempt(second, 1);
        let (guard, ports, request) = lab.guarded().unwrap();
        assert_eq!((guard, ports), (1, (5071, 9900)));
        lab.check_digest(&request, 1, 1);
        // Success on the old association is not a success.
        lab.tell(0, false, &granted(&request, 7200));
        assert!(lab.heard(first).is_none() && lab.heard(second).is_none());
        lab.tell(1, false, &granted(&request, 7200));
        assert_eq!(sip::status(&lab.heard(second).unwrap()), 200);

        // The old path still serves its transactions for a short time.
        lab.tell(0, true, &options(4));
        assert_eq!(lab.heard(first).unwrap(), options(4));
        lab.run(35 * SECOND);
        lab.tell(0, true, &options(5));
        assert!(lab.heard(first).is_none());

        // A refresh can also be accepted without a new challenge.
        lab.agent.begin(&lab.ask(Kind::Refresh)).unwrap();
        lab.attempt(second, 1);
        let request = lab.guarded().unwrap().2;
        lab.check_digest(&request, 1, 2);
        assert!(request.contains("port-c=5061;port-s=5062"));
        lab.tell(1, false, &granted(&request, 600));
        assert_eq!(sip::status(&lab.heard(second).unwrap()), 200);

        let b = lab.agent.begin(&lab.ask(Kind::Withdraw)).unwrap();
        assert_eq!(b.sequence, 6);
        lab.attempt(second, 1);
        let request = lab.guarded().unwrap().2;
        assert!(request.contains("\r\nExpires: 0\r\n"));
        lab.tell(1, false, &granted(&request, 0));
        assert_eq!(sip::status(&lab.heard(second).unwrap()), 200);
        lab.run(2 * SECOND);
        assert!(lab.agent.links.is_empty() && lab.agent.current.is_none());
        assert!(matches!(
            lab.agent.begin(&lab.ask(Kind::Refresh)),
            Err(Error::Stale)
        ));
        // The next registration starts over with a new identity.
        lab.paths.clear();
        lab.guards.clear();
        lab.challenges = 0;
        lab.challenged();
    }
}

#[test]
fn lost_requests_repeat_identically_and_the_backup_proxy_takes_over() {
    let mut lab = Lab::new(1);
    let b = lab.agent.begin(&lab.ask(Kind::Initial)).unwrap();
    let offer = b.offer.unwrap();
    let mut first = None;
    for n in 1..=3 {
        lab.attempt(offer.primary, n);
        let seen = lab.offered().unwrap();
        assert_eq!(*first.get_or_insert(seen.clone()), seen);
        lab.run(4 * SECOND - 100 * MS);
        assert!(lab.heard(offer.primary).is_none());
    }
    let backup = offer.backup.unwrap();
    lab.attempt(backup, 1);
    assert_eq!(lab.wires.borrow().offers.len(), 2);
    assert_eq!(
        lab.wires.borrow().offers[1].0,
        BACKUP.parse::<Ipv6Addr>().unwrap()
    );
    let seen = lab.offered().unwrap();
    assert_eq!(Some(&seen), first.as_ref());
    // The primary is closed, a wrong transaction is ignored.
    assert!(lab.agent.datagram(offer.primary, 2).is_err());
    lab.answer_offer(&reply(&seen.replace("CSeq: 1", "CSeq: 9"), "200 OK", ""));
    lab.answer_offer(&reply(&seen, "100 Trying", ""));
    lab.run(SECOND);
    assert!(lab.heard(backup).is_none());
    let answer = lab.unauthorized(&seen);
    lab.answer_offer(&answer);
    // A duplicate 401 does not start another SIM operation.
    lab.answer_offer(&answer);
    lab.run(SECOND);
    assert_eq!(sip::status(&lab.heard(backup).unwrap()), 401);
    assert!(lab.heard(backup).is_none());
    assert_eq!(lab.radio.rand.len(), 1);
    assert!(lab.agent.protected(PRIMARY.parse().unwrap(), 5061).is_err());
    let p = lab.agent.protected(BACKUP.parse().unwrap(), 5061).unwrap();
    // The protected request is lost twice. Its access value stays the same.
    let mut first = None;
    for n in 1..=3 {
        lab.attempt(p.route, n);
        let seen = lab.guarded().unwrap().2;
        assert!(seen.contains(CELL));
        assert_eq!(*first.get_or_insert(seen.clone()), seen);
        if n < 3 {
            lab.run(6 * SECOND - 100 * MS);
        }
    }
    assert_eq!(lab.radio.log.iter().filter(|s| **s == "cell").count(), 1);
    lab.tell(0, false, &granted(&first.unwrap(), 3600));
    assert_eq!(sip::status(&lab.heard(p.route).unwrap()), 200);
}

#[test]
fn silence_becomes_a_local_timeout_just_before_the_dispatcher_gives_up() {
    // Offer without a backup.
    let mut lab = Lab::new(1);
    let mut ask = lab.ask(Kind::Initial);
    ask.backup = None;
    let path = lab.agent.begin(&ask).unwrap().offer.unwrap().primary;
    for n in 1..=3 {
        lab.attempt(path, n);
        let spent = if n < 3 { 3900 } else { 3600 };
        lab.run(spent * MS);
        assert!(lab.heard(path).is_none());
        if n < 3 {
            lab.run(0);
        }
    }
    lab.run(100 * MS);
    assert_eq!(sip::status(&lab.heard(path).unwrap()), 408);
    assert!(lab.agent.exchange.is_none());

    // A protected initial request fails on its own path.
    let mut lab = Lab::new(1);
    let (route, _) = lab.challenged();
    for n in 1..=3 {
        lab.attempt(route, n);
        lab.run(5_750 * MS);
    }
    assert_eq!(sip::status(&lab.heard(route).unwrap()), 408);
    assert!(lab.agent.current.is_none());

    // A renewal reports on the old path and keeps it.
    let (mut lab, first) = Lab::registered(2);
    lab.agent.begin(&lab.ask(Kind::Refresh)).unwrap();
    for n in 1..=3 {
        lab.attempt(first, n);
        lab.run(3_900 * MS);
    }
    assert_eq!(sip::status(&lab.heard(first).unwrap()), 408);
    assert_eq!(lab.agent.current, Some(first));
    lab.guarded().unwrap();
    // The withdrawal still works there, with the next sequence number.
    let b = lab.agent.begin(&lab.ask(Kind::Withdraw)).unwrap();
    assert_eq!(b.sequence, 4);
}

#[test]
fn a_sequence_failure_is_resynchronized_once() {
    for renewal in [false, true] {
        let (mut lab, path) = if renewal {
            let (lab, path) = Lab::registered(1);
            (lab, Some(path))
        } else {
            (Lab::new(1), None)
        };
        lab.radio.sim = [Sim::Auts, Sim::Good].into();
        let kind = if renewal {
            Kind::Refresh
        } else {
            Kind::Initial
        };
        let b = lab.agent.begin(&lab.ask(kind)).unwrap();
        let path = path.unwrap_or_else(|| b.offer.unwrap().primary);
        lab.attempt(path, 1);
        let take = |lab: &mut Lab| {
            if renewal {
                lab.guarded().unwrap().2
            } else {
                lab.offered().unwrap()
            }
        };
        let give = |lab: &mut Lab, text: &str| {
            if renewal {
                lab.tell(0, false, text);
            } else {
                lab.answer_offer(text);
            }
            lab.run(MS * 100);
        };
        let request = take(&mut lab);
        let held = lab.unauthorized(&request);
        give(&mut lab, &held);
        let again = take(&mut lab);
        assert!(again.contains(",auts=\"paWlpaWlpaWlpaWlpaU=\""));
        assert_ne!(sip::header(&again, "CSeq"), sip::header(&request, "CSeq"));
        assert!(lab.heard(path).is_none());
        // The dispatcher's next attempt repeats the lost resynchronization.
        lab.run(3 * SECOND);
        lab.attempt(path, 2);
        assert_eq!(take(&mut lab), again);
        let fresh = lab.unauthorized(&again);
        give(&mut lab, &fresh);
        assert_eq!(lab.radio.rand.last(), Some(&[lab.challenges; 16]));
        // It sees the answer to its own request, then the new keys work.
        let first = lab.heard(path).unwrap();
        assert!(sip::matches_response(&request, &first));
        let client = if renewal { 5071 } else { 5061 };
        let p = lab
            .agent
            .protected(PRIMARY.parse().unwrap(), client)
            .unwrap();
        lab.attempt(p.route, 1);
        let (guard, _, request) = lab.guarded().unwrap();
        assert_eq!(guard, lab.guards.len() - 1);
        lab.check_digest(&request, guard, 1);
        lab.tell(guard, false, &granted(&request, 7200));
        assert_eq!(lab.agent.current, Some(p.route));
    }
    let mut lab = Lab::new(1);
    lab.radio.sim = [Sim::Auts, Sim::Auts].into();
    let path = lab
        .agent
        .begin(&lab.ask(Kind::Initial))
        .unwrap()
        .offer
        .unwrap()
        .primary;
    lab.attempt(path, 1);
    for _ in 0..2 {
        let request = lab.offered().unwrap();
        let answer = lab.unauthorized(&request);
        lab.answer_offer(&answer);
        lab.run(MS * 100);
    }
    assert_eq!(sip::status(&lab.heard(path).unwrap()), 401);
    assert!(lab.agent.protected(PRIMARY.parse().unwrap(), 5061).is_err());
}

#[test]
fn a_sim_refusal_or_silence_is_a_definite_refusal() {
    for (sim, wait) in [(Sim::Refuse, SECOND), (Sim::Silent, 9 * SECOND)] {
        let mut lab = Lab::new(1);
        lab.radio.sim = [sim].into();
        let ask = lab.ask(Kind::Initial);
        let path = lab.agent.begin(&ask).unwrap().offer.unwrap().primary;
        lab.attempt(path, 1);
        let request = lab.offered().unwrap();
        let answer = lab.unauthorized(&request);
        lab.answer_offer(&answer);
        lab.run(wait);
        assert_eq!(sip::status(&lab.heard(path).unwrap()), 401);
        assert!(matches!(
            lab.agent.protected(PRIMARY.parse().unwrap(), 5061),
            Err(Error::Refused)
        ));
        assert!(lab.agent.datagram(path, 2).is_err());
        assert!(lab.wires.borrow().esp.is_empty());
    }
    // The last attempt does not outlive the dispatcher's timer either.
    let mut lab = Lab::new(1);
    lab.radio.sim = [Sim::Silent].into();
    let path = lab
        .agent
        .begin(&lab.ask(Kind::Initial))
        .unwrap()
        .offer
        .unwrap()
        .primary;
    for n in 1..=3 {
        lab.attempt(path, n);
        lab.run(3_900 * MS - if n == 3 { 2 * SECOND } else { 0 });
    }
    let request = lab.offered().unwrap();
    let answer = lab.unauthorized(&request);
    lab.answer_offer(&answer);
    lab.run(1_800 * MS);
    assert_eq!(sip::status(&lab.heard(path).unwrap()), 401);
}

#[test]
fn a_cancelled_sim_operation_never_supplies_the_next_keys() {
    let (mut lab, first) = Lab::registered(1);
    lab.agent.begin(&lab.ask(Kind::Refresh)).unwrap();
    lab.attempt(first, 1);
    let request = lab.guarded().unwrap().2;
    lab.radio.sim = [Sim::Silent].into();
    let answer = lab.unauthorized(&request);
    lab.tell(0, false, &answer);
    assert_eq!(lab.radio.rand.len(), 2);
    // The worker gives up on the refresh and withdraws the binding.
    lab.agent.begin(&lab.ask(Kind::Withdraw)).unwrap();
    lab.attempt(first, 1);
    let request = lab.guarded().unwrap().2;
    let answer = lab.unauthorized(&request);
    lab.tell(0, false, &answer);
    lab.run(SECOND);
    assert_eq!(lab.radio.rand.len(), 2);
    // Now the abandoned operation answers. Only then the next one starts.
    let mut late = vec![2, 0, 8];
    late.extend(*b"OLD-KEYS");
    late.push(16);
    late.extend([0; 16]);
    late.push(16);
    late.extend([0; 16]);
    lab.radio.ready.insert(2, late);
    lab.run(MS * 100);
    assert_eq!(lab.radio.rand.len(), 3);
    assert_eq!(sip::status(&lab.heard(first).unwrap()), 401);
    let p = lab.agent.protected(PRIMARY.parse().unwrap(), 5071).unwrap();
    lab.attempt(p.route, 1);
    let (guard, _, request) = lab.guarded().unwrap();
    lab.check_digest(&request, guard, 1);
    assert_eq!(guard, 2);
    lab.tell(guard, false, &granted(&request, 0));
    assert_eq!(sip::status(&lab.heard(p.route).unwrap()), 200);
}

#[test]
fn refusals_reach_the_dispatcher_and_leave_the_old_binding() {
    for status in ["403 Forbidden", "503 Service Unavailable", "500 X", "401 Y"] {
        let code = status[..3].parse().unwrap();
        if code != 401 {
            let mut lab = Lab::new(1);
            let ask = lab.ask(Kind::Initial);
            let path = lab.agent.begin(&ask).unwrap().offer.unwrap().primary;
            lab.attempt(path, 1);
            let request = lab.offered().unwrap();
            lab.answer_offer(&reply(&request, status, ""));
            lab.run(MS * 50);
            assert_eq!(sip::status(&lab.heard(path).unwrap()), code);
        }
        let mut lab = Lab::new(1);
        let (route, _) = lab.challenged();
        lab.attempt(route, 1);
        let request = lab.guarded().unwrap().2;
        lab.tell(0, false, &reply(&request, status, ""));
        assert_eq!(sip::status(&lab.heard(route).unwrap()), code);
        assert!(lab.agent.current.is_none());

        let (mut lab, first) = Lab::registered(1);
        lab.agent.begin(&lab.ask(Kind::Refresh)).unwrap();
        lab.attempt(first, 1);
        let request = lab.guarded().unwrap().2;
        let answer = lab.unauthorized(&request);
        lab.tell(0, false, &answer);
        lab.run(MS * 100);
        lab.heard(first).unwrap();
        let peer = PRIMARY.parse().unwrap();
        let route = lab.agent.protected(peer, 5071).unwrap().route;
        lab.attempt(route, 1);
        let request = lab.guarded().unwrap().2;
        // TS 33.203 §7.4.1a: such a refusal counts on the old path only.
        lab.tell(1, false, &reply(&request, status, ""));
        assert!(lab.heard(route).is_none());
        lab.tell(0, false, &reply(&request, status, ""));
        assert_eq!(sip::status(&lab.heard(first).unwrap()), code);
        assert_eq!(lab.agent.current, Some(first));
    }
}

#[test]
fn unusable_challenges_and_grants_are_refusals() {
    for (from, to) in [
        ("alg=hmac-sha-1-96", "alg=unknown"),
        ("nonce=\"", "nonce=\"!"),
        ("Security-Server", "X-Server"),
        ("realm=", "x="),
    ] {
        let mut lab = Lab::new(1);
        let ask = lab.ask(Kind::Initial);
        let path = lab.agent.begin(&ask).unwrap().offer.unwrap().primary;
        lab.attempt(path, 1);
        let request = lab.offered().unwrap();
        let answer = lab.unauthorized(&request).replacen(from, to, 1);
        lab.answer_offer(&answer);
        lab.run(MS * 50);
        assert_eq!(sip::status(&lab.heard(path).unwrap()), 401);
        assert!(lab.agent.protected(PRIMARY.parse().unwrap(), 5061).is_err());
        assert!(lab.radio.rand.is_empty());
    }
    // 200 without our Contact, or with a lifetime of zero.
    for expires in [0, 1] {
        let mut lab = Lab::new(1);
        let (route, _) = lab.challenged();
        lab.attempt(route, 1);
        let request = lab.guarded().unwrap().2;
        let answer = if expires == 0 {
            granted(&request, 0)
        } else {
            granted(&request, 1).replace(";expires=1", ";expires=0")
        };
        lab.tell(0, false, &answer);
        assert_eq!(sip::status(&lab.heard(route).unwrap()), 500);
        assert!(lab.agent.current.is_none());
    }
    // A withdrawal which still lists the binding did not withdraw it. The
    // body of a positive answer is not passed on.
    let (mut lab, first) = Lab::registered(1);
    lab.agent.begin(&lab.ask(Kind::Withdraw)).unwrap();
    lab.attempt(first, 1);
    let request = lab.guarded().unwrap().2;
    lab.tell(0, false, &granted(&request, 60));
    assert_eq!(sip::status(&lab.heard(first).unwrap()), 500);
    let (mut lab, first) = Lab::registered(1);
    lab.agent.begin(&lab.ask(Kind::Refresh)).unwrap();
    lab.attempt(first, 1);
    let request = lab.guarded().unwrap().2;
    let body = granted(&request, 60).replace("Content-Length: 0", "Content-Length: 4") + "body";
    lab.tell(0, false, &body);
    let heard = lab.heard(first).unwrap();
    assert!(sip::status(&heard) == 200 && heard.ends_with("\r\n\r\n"));
}

#[test]
fn a_changed_sim_stops_everything_at_once() {
    for stage in 0..3 {
        let mut lab = Lab::new(1);
        let ask = lab.ask(Kind::Initial);
        let path = lab.agent.begin(&ask).unwrap().offer.unwrap().primary;
        lab.attempt(path, 1);
        if stage > 0 {
            lab.radio.sim = [if stage == 1 { Sim::Silent } else { Sim::Good }].into();
            let request = lab.offered().unwrap();
            let answer = lab.unauthorized(&request);
            lab.answer_offer(&answer);
            lab.run(MS * 100);
        }
        lab.agent.revoke();
        assert!(!lab.agent.ready() && lab.agent.fds().is_empty());
        assert!(lab.agent.deadline_ns().is_none());
        let queries = lab.radio.log.len();
        lab.run(60 * SECOND);
        assert_eq!(lab.radio.log.len(), queries);
        assert!(lab.agent.begin(&ask).is_err());
        assert!(lab.agent.datagram(path, 2).is_err());
        assert!(lab.agent.protected(PRIMARY.parse().unwrap(), 5061).is_err());
        assert!(lab.agent.stream().is_none());
        assert!(lab.agent.user.is_none() && lab.agent.equipment.is_none());
    }
}

#[test]
fn two_sims_register_side_by_side() {
    let (mut a, path_a) = Lab::registered(1);
    let (mut b, path_b) = Lab::registered(2);
    // Same peer and key material in this lab, but separate owners.
    let spis = |l: &Lab| l.guards[0].client;
    assert!(spis(&a).iter().all(|s| !spis(&b).contains(s)));
    let packet = a.protect(0, true, &options(1));
    b.inject(&packet);
    b.poll();
    assert!(b.heard(path_b).is_none());
    a.inject(&packet);
    a.poll();
    assert_eq!(a.heard(path_a).unwrap(), options(1));
    a.agent.revoke();
    b.tell(0, true, &options(2));
    assert_eq!(b.heard(path_b).unwrap(), options(2));
}

#[test]
fn a_failed_look_at_the_card_is_repeated_soon_and_then_like_a_registration() {
    // Another home network, a short reply, then the right card.
    for bad in [&b"\x0f001020123456789"[..], b"\x0f00101"] {
        let radio = Radio {
            imsi: bad,
            ..Radio::default()
        };
        let mut lab = Lab::raw(1, radio);
        lab.run(SECOND / 2);
        assert!(!lab.agent.ready());
        assert!(matches!(
            lab.agent.begin(&lab.ask(Kind::Initial)),
            Err(Error::Identity)
        ));
        assert_eq!(lab.radio.log, ["imsi"]);
        // 1 s, 2 s, 5 s and 10 s later: at 1 s, 3 s, 8 s and 18 s.
        for (after, looks) in [(1, 2), (2, 3), (4, 3), (1, 4), (9, 4), (1, 5)] {
            lab.run(after * SECOND);
            assert_eq!(lab.radio.log.len(), looks);
        }
        // From here on the pauses of a refused registration.
        lab.radio.imsi = b"\x0f001010123456789";
        lab.run(29 * SECOND);
        assert!(!lab.agent.ready());
        lab.run(2 * SECOND);
        assert!(lab.agent.ready());
        // A short loss of the radio costs a second, not half a minute.
        let radio = Radio {
            imsi: bad,
            ..Radio::default()
        };
        let mut lab = Lab::raw(1, radio);
        lab.run(SECOND / 2);
        lab.radio.imsi = b"\x0f001010123456789";
        lab.run(SECOND);
        assert!(lab.agent.ready());
    }
    // Without a device identity the registration continues as in ims.py.
    let radio = Radio {
        receipt: "v1 3 1\n".into(),
        ..Radio::default()
    };
    let mut lab = Lab::raw(1, radio);
    lab.run(SECOND);
    assert!(lab.agent.ready());
    let (route, _) = lab.challenged();
    lab.attempt(route, 1);
    assert!(!lab.guarded().unwrap().2.contains("sip.instance"));
}

fn invite(branch: &str) -> String {
    format!(
        "INVITE tel:+15550100 SIP/2.0\r\nVia: SIP/2.0/UDP [2001:db8::1]:5061;branch={branch}\r\n\
         To: <tel:+15550100>\r\nCall-ID: c\r\nCSeq: 1 INVITE\r\n\
         Accept-Contact: *{INVITE_MARK}Content-Length: 0\r\n\r\n"
    )
}

#[test]
fn only_the_first_invite_of_a_call_waits_for_one_access_query() {
    let (mut lab, path) = Lab::registered(1);
    let cells = |lab: &Lab| lab.radio.log.iter().filter(|s| **s == "cell").count();
    let with = |text: &str| {
        text.replace(
            INVITE_MARK,
            &format!("\r\nP-Access-Network-Info: {CELL}{INVITE_MARK}"),
        )
    };
    // The order of the queue is kept, a repeated INVITE asks nothing.
    for text in [&invite("a"), &options(1), &invite("a")] {
        lab.paths[&path].send(text.as_bytes()).unwrap();
    }
    lab.run(MS * 30);
    for expected in [with(&invite("a")), options(1), with(&invite("a"))] {
        assert_eq!(lab.guarded().unwrap().2, expected);
    }
    assert_eq!(cells(&lab), 2);
    // No LTE, no query and no header.
    lab.lte = Some(false);
    lab.paths[&path].send(invite("b").as_bytes()).unwrap();
    lab.run(MS * 5);
    assert_eq!(lab.guarded().unwrap().2, invite("b"));
    assert_eq!(cells(&lab), 2);
    // A silent modem delays it for 250 ms. Its late answer is discarded.
    lab.lte = Some(true);
    lab.radio.cell = false;
    lab.paths[&path].send(invite("c").as_bytes()).unwrap();
    lab.run(MS * 240);
    assert!(lab.guarded().is_none());
    lab.run(MS * 20);
    assert_eq!(lab.guarded().unwrap().2, invite("c"));
    lab.paths[&path].send(invite("d").as_bytes()).unwrap();
    lab.run(MS * 5);
    assert_eq!(cells(&lab), 3);
    assert_eq!(lab.guarded().unwrap().2, invite("d"));
    lab.radio.ready.insert(1, b"late".to_vec());
    lab.radio.cell = true;
    lab.paths[&path].send(invite("e").as_bytes()).unwrap();
    lab.run(MS * 30);
    assert_eq!(lab.guarded().unwrap().2, with(&invite("e")));
    assert_eq!(cells(&lab), 4);
}

#[test]
fn the_cell_is_asked_before_the_call_and_serves_one_invite() {
    let (mut lab, path) = Lab::registered(1);
    let cells = |lab: &Lab| lab.radio.log.iter().filter(|s| **s == "cell").count();
    let with = |text: &str| {
        text.replace(
            INVITE_MARK,
            &format!("\r\nP-Access-Network-Info: {CELL}{INVITE_MARK}"),
        )
    };
    let dial = |lab: &mut Lab, branch: &str, wait| {
        lab.paths[&path].send(invite(branch).as_bytes()).unwrap();
        lab.run(wait);
        lab.guarded().map(|g| g.2)
    };
    let before = cells(&lab);
    lab.agent.expect_call();
    lab.run(MS * 30);
    assert_eq!(cells(&lab), before + 1);
    // The modem is busy with the call now and answers nothing.
    lab.radio.cell = false;
    assert_eq!(dial(&mut lab, "a", MS), Some(with(&invite("a"))));
    assert_eq!(cells(&lab), before + 1);
    assert!(
        !lab.agent.place_pending(lab.now),
        "nothing left to wait for"
    );
    // The next call does not name the cell of this one.
    assert_eq!(dial(&mut lab, "b", MS * 200), None);
    lab.run(MS * 60);
    assert_eq!(lab.guarded().unwrap().2, invite("b"));
    // Neither an old answer nor one without LTE is used.
    lab.radio.cell = true;
    lab.radio.ready.insert(1, b"late".to_vec());
    lab.run(MS * 30);
    for lte in [true, false] {
        lab.agent.expect_call();
        lab.run(MS * 30);
        let known = cells(&lab);
        if lte {
            lab.run(MS * 5_100);
            assert_eq!(dial(&mut lab, "c", MS * 30), Some(with(&invite("c"))));
            assert_eq!(cells(&lab), known + 1);
        } else {
            lab.lte = Some(false);
            assert_eq!(dial(&mut lab, "d", MS * 5), Some(invite("d")));
            assert_eq!(cells(&lab), known);
        }
    }
    // An answer that takes long holds the INVITE for 250 ms at most.
    (lab.lte, lab.radio.cell) = (Some(true), false);
    lab.agent.expect_call();
    lab.run(MS * 100);
    assert_eq!(dial(&mut lab, "e", MS * 240), None);
    lab.run(MS * 20);
    assert_eq!(lab.guarded().unwrap().2, invite("e"));
}

/// A dial waits for the answer, and never longer than 400 ms.
#[test]
fn a_dial_waits_for_its_place_and_not_for_a_silent_modem() {
    let (mut lab, _) = Lab::registered(1);
    assert!(!lab.agent.place_pending(lab.now));
    lab.agent.expect_call();
    assert!(lab.agent.place_pending(lab.now));
    lab.run(MS * 30);
    assert!(!lab.agent.place_pending(lab.now), "the modem has answered");
    lab.radio.cell = false;
    lab.agent.expect_call();
    lab.run(MS * 380);
    assert!(lab.agent.place_pending(lab.now));
    lab.run(MS * 30);
    assert!(!lab.agent.place_pending(lab.now));
    // That lost answer does not silence the question of the next call.
    lab.radio.cell = true;
    lab.agent.expect_call();
    lab.run(MS * 30);
    assert!(!lab.agent.place_pending(lab.now));
    // A modem that takes no question at all holds a dial for 150 ms only.
    lab.radio.busy = true;
    lab.agent.expect_call();
    lab.run(MS * 140);
    assert!(lab.agent.place_pending(lab.now));
    lab.run(MS * 20);
    assert!(!lab.agent.place_pending(lab.now));
    lab.radio.busy = false;
    // Without LTE there is no such cell to ask for.
    lab.lte = Some(false);
    lab.agent.expect_call();
    lab.run(MS * 5);
    assert!(!lab.agent.place_pending(lab.now));
}

/// The whole way of a dial: gate first, then the INVITE, which does not wait
/// a second time and says in the journal whether it names the cell.
#[test]
fn an_invite_after_the_gate_leaves_at_once() {
    for (known, wait) in [(true, 30), (false, 400)] {
        let (mut lab, path) = Lab::registered(1);
        lab.radio.cell = known;
        lab.agent.expect_call();
        lab.run(MS * wait);
        assert!(!lab.agent.place_pending(lab.now));
        while lab.agent.note().is_some() {}
        lab.paths[&path].send(invite("g").as_bytes()).unwrap();
        lab.run(MS * 2);
        let sent = lab.guarded().expect("no second wait").2;
        assert_eq!(
            sent.contains(&format!("P-Access-Network-Info: {CELL}")),
            known
        );
        let notes: Vec<_> = std::iter::from_fn(|| lab.agent.note()).collect();
        assert!(notes.contains(&Note::Place(known)), "{notes:?}");
    }
}

/// The journal shows a request as the network gets it.
#[test]
fn a_trial_term_shows_in_the_shape_of_what_left() {
    let (mut lab, path) = Lab::registered(1);
    lab.lte = Some(false);
    let call = invite("a").replace(
        "CSeq: 1 INVITE\r\n",
        "CSeq: 1 INVITE\r\nSupported: 100rel,timer\r\nSession-Expires: 1800\r\n",
    );
    let probe = "OPTIONS sip:b SIP/2.0\r\nVia: SIP/2.0/UDP [2001:db8::1]:5061;branch=p\r\n\
                 To: <sip:b>;tag=x\r\nCSeq: 5 OPTIONS\r\n\r\n";
    let mut run = |words: &str| {
        lab.agent.invite_terms(crate::InviteTerms::parse(words));
        while lab.agent.note().is_some() {}
        for text in [&call, probe] {
            lab.paths[&path].send(text.as_bytes()).unwrap();
        }
        lab.run(MS * 5);
        let left: Vec<_> = std::iter::from_fn(|| lab.guarded()).map(|g| g.2).collect();
        let shapes: Vec<_> = std::iter::from_fn(|| lab.agent.sent()).collect();
        let withheld = std::iter::from_fn(|| lab.agent.note())
            .filter(|n| *n == Note::Withheld(CallMethod::Options))
            .count();
        (left, shapes, withheld)
    };
    let (left, shapes, withheld) = run("");
    assert_eq!(left, [call.as_str(), probe]);
    assert_eq!(shapes.len(), 2);
    assert!(shapes[0].contains(" timer=1800/- supported=100rel+timer"));
    assert!(shapes[1].starts_with("Options 0 ") && withheld == 0);
    let (left, shapes, withheld) = run("no-timer no-options");
    assert!(left.len() == 1 && !left[0].contains("timer") && withheld == 1);
    assert!(shapes.len() == 1 && shapes[0].contains(" supported=100rel"));
    assert!(!shapes[0].contains("timer"));
}

#[test]
fn a_protected_tcp_connection_crosses_the_private_endpoint() {
    let (mut lab, path) = Lab::registered(1);
    let mut segment = vec![0u8; 20];
    segment[..2].copy_from_slice(&9950u16.to_be_bytes());
    segment[2..4].copy_from_slice(&5062u16.to_be_bytes());
    segment[12] = 0x50;
    let mut inject = |lab: &mut Lab, flags: u8, server: usize| {
        segment[13] = flags;
        let g = &mut lab.guards[0];
        let packet = g.esp.seal(g.client[server], TCP, &segment).unwrap();
        lab.inject(&packet);
        lab.poll();
        segment.clone()
    };
    // Neither data without a connection nor the client SPI opens a port.
    inject(&mut lab, 0x10, 1);
    inject(&mut lab, 0x02, 0);
    assert!(lab.wires.borrow().tunnels.is_empty());
    let syn = inject(&mut lab, 0x02, 1);
    let far = lab.wires.borrow().tunnels[0].clone();
    let Some((
        id,
        StreamEvent::Attach {
            peer_port: 9950,
            link,
            forward,
            input_channel,
            output_channel,
        },
    )) = lab.agent.stream()
    else {
        panic!()
    };
    assert!(id == path && input_channel != output_channel);
    let (link, forward) = (UnixDatagram::from(link), UnixDatagram::from(forward));
    let Some((_, StreamEvent::Input { channel, socket })) = lab.agent.stream() else {
        panic!()
    };
    assert_eq!(channel, input_channel);
    let input = UnixDatagram::from(socket);
    let mut buffer = [0; 2048];
    assert_eq!(input.recv(&mut buffer).unwrap(), 20);
    assert_eq!(buffer[..20], syn);
    // IP packets in both directions, then one sealed outgoing segment.
    link.send(&[0x60; 60]).unwrap();
    far.borrow_mut().reply.push_back(vec![0x61; 60]);
    forward.send(&[0x62; 24]).unwrap();
    lab.poll();
    assert_eq!(far.borrow().packets, [vec![0x60; 60]]);
    assert_eq!(link.recv(&mut buffer).unwrap(), 60);
    assert_eq!(buffer[..60], [0x61; 60]);
    let n = {
        let wires = lab.wires.borrow();
        wires.esp[0].1.recv(&mut buffer).unwrap()
    };
    let opened = lab.guards[0].esp.open(&buffer[..n], |spi, _| spi == 5010);
    assert!(matches!(opened, Some(Payload::Tcp(s)) if s[0] == 0x62));
    // Only the registered peer gets a stream, and only one at a time.
    let peer = |port| SocketAddrV6::new(PRIMARY.parse().unwrap(), port, 0, 0);
    let mut ends = Vec::new();
    for port in [1, 9950, 9950] {
        let (a, b) = UnixStream::pair().unwrap();
        a.set_nonblocking(true).unwrap();
        b.set_nonblocking(true).unwrap();
        far.borrow_mut().accept.push_back((a, peer(port)));
        ends.push(b);
    }
    lab.poll();
    let Some((
        _,
        StreamEvent::Connected {
            port: 9950, stream, ..
        },
    )) = lab.agent.stream()
    else {
        panic!()
    };
    assert!(lab.agent.stream().is_none());
    let mut stream = UnixStream::from(stream);
    use std::io::{Read, Write};
    ends[1].write_all(b"NOTIFY").unwrap();
    stream.write_all(b"SIP/2.0 200 OK").unwrap();
    lab.poll();
    assert_eq!(stream.read(&mut buffer).unwrap(), 6);
    assert_eq!(ends[1].read(&mut buffer).unwrap(), 14);
    assert_eq!(ends[0].read(&mut buffer).unwrap(), 0);
    drop(ends);
    lab.poll();
    assert_eq!(stream.read(&mut buffer).unwrap(), 0);
}

/// The P-CSCF closes its connection and opens the next one at once, with the
/// request that matters. A tunnel that broke comes back with the next attempt.
#[test]
fn the_next_connection_is_never_lost_behind_the_previous_one() {
    let (mut lab, _) = Lab::registered(1);
    let mut syn = vec![0u8; 20];
    syn[..2].copy_from_slice(&9950u16.to_be_bytes());
    syn[2..4].copy_from_slice(&5062u16.to_be_bytes());
    syn[12] = 0x50;
    syn[13] = 0x02;
    let attempt = |lab: &mut Lab| {
        let g = &mut lab.guards[0];
        let packet = g.esp.seal(g.client[1], TCP, &syn).unwrap();
        lab.inject(&packet);
        lab.poll();
    };
    let listener = |lab: &mut Lab| {
        let mut seen = Vec::new();
        while let Some(note) = lab.agent.note() {
            if let Note::Listener(event) = note {
                seen.push(event);
            }
        }
        seen
    };
    let connect = |far: &Rc<RefCell<Far>>| {
        let (a, b) = UnixStream::pair().unwrap();
        a.set_nonblocking(true).unwrap();
        let from = SocketAddrV6::new(PRIMARY.parse().unwrap(), 9950, 0, 0);
        far.borrow_mut().accept.push_back((a, from));
        b
    };
    attempt(&mut lab);
    assert_eq!(listener(&mut lab), [Listening::Opening, Listening::Ready]);
    let far = lab.wires.borrow().tunnels[0].clone();
    let attached = [lab.agent.stream(), lab.agent.stream()];
    let old = connect(&far);
    lab.poll();
    assert_eq!(listener(&mut lab), [Listening::Accepted]);
    let first = lab.agent.stream();
    assert!(matches!(first, Some((_, StreamEvent::Connected { .. }))));
    drop(old);
    let _next = connect(&far);
    lab.poll();
    assert_eq!(listener(&mut lab), [Listening::Ended, Listening::Accepted]);
    assert!(matches!(
        lab.agent.stream(),
        Some((_, StreamEvent::Connected { .. }))
    ));
    // The local ends vanish, so the tunnel ends. No waiting time follows.
    drop((attached, first));
    attempt(&mut lab);
    assert_eq!(listener(&mut lab), [Listening::Lost]);
    attempt(&mut lab);
    assert_eq!(listener(&mut lab), [Listening::Opening, Listening::Ready]);
    assert_eq!(lab.wires.borrow().tunnels.len(), 2);
}

#[test]
fn a_lookup_for_another_exchange_is_refused() {
    let mut lab = Lab::new(1);
    let mut wrong = lab.ask(Kind::Initial);
    wrong.expires = 0;
    assert!(lab.agent.begin(&wrong).is_err());
    assert!(lab.agent.begin(&lab.ask(Kind::Withdraw)).is_err());
    assert!(lab.agent.datagram(1, 1).is_err());
    let ask = lab.ask(Kind::Initial);
    let path = lab.agent.begin(&ask).unwrap().offer.unwrap().primary;
    for (p, n) in [(path, 0), (path, 4), (path + 9, 1), (path, 2)] {
        assert!(lab.agent.datagram(p, n).is_err());
    }
    assert!(lab.agent.protected(PRIMARY.parse().unwrap(), 5061).is_err());
    let (route, _) = lab.challenged();
    assert!(lab.agent.protected(PRIMARY.parse().unwrap(), 5071).is_err());
    assert!(lab.agent.protected(BACKUP.parse().unwrap(), 5061).is_err());
    assert!(lab.agent.datagram(route, 1).is_ok());
    // A network which disappears is only a lost packet.
    let mut lab = Lab::new(1);
    lab.wires.borrow_mut().closed = true;
    let path = lab.agent.begin(&ask).unwrap().offer.unwrap().primary;
    lab.attempt(path, 1);
    assert!(lab.wires.borrow().offers.is_empty());
    lab.wires.borrow_mut().closed = false;
    lab.attempt(path, 2);
    assert!(lab.offered().is_some());
}

impl Lab {
    /// Answer an unprotected offer on the newest socket with a challenge.
    fn challenge_offer(&mut self) -> String {
        let request = self.offered().unwrap();
        let answer = self.unauthorized(&request);
        self.answer_offer(&answer);
        self.run(MS * 100);
        request
    }
}

#[test]
fn a_stopped_worker_still_withdraws_its_binding() {
    for lane in [1, 2] {
        for challenged in [false, true] {
            let (mut lab, _) = Lab::registered(lane);
            assert!(lab.agent.withdraw() && lab.agent.withdraw());
            lab.run(MS * 50);
            let (guard, _, request) = lab.guarded().unwrap();
            assert!(request.contains("\r\nExpires: 0\r\n"));
            lab.check_digest(&request, guard, 2);
            if challenged {
                let answer = lab.unauthorized(&request);
                lab.tell(0, false, &answer);
                lab.run(MS * 100);
                let (guard, _, request) = lab.guarded().unwrap();
                assert_eq!(guard, 1);
                lab.check_digest(&request, 1, 1);
                // A lost answer, the same request once more.
                lab.run(6 * SECOND);
                assert_eq!(lab.guarded().unwrap().2, request);
                lab.tell(1, false, &granted(&request, 0));
            } else {
                lab.tell(0, false, &granted(&request, 0));
            }
            lab.run(MS * 50);
            assert!(!lab.agent.withdraw() && lab.agent.fds().is_empty());
            assert!(lab.agent.user.is_none());
            assert!(lab.radio.log.ends_with(&["detached", "idle"]));
        }
    }
    // Nothing was ever granted.
    let mut lab = Lab::new(1);
    assert!(!lab.agent.withdraw());
    let mut lab = Lab::new(1);
    let path = lab.agent.begin(&lab.ask(Kind::Initial)).unwrap();
    lab.attempt(path.offer.unwrap().primary, 1);
    // Only the modem has to forget an attempt without any credentials.
    assert!(lab.agent.withdraw());
    lab.run(0);
    assert!(!lab.agent.withdraw());
    assert!(lab.radio.log.ends_with(&["equipment", "detached", "idle"]));
    // A grant can still be on its way to a first protected request.
    let mut lab = Lab::new(1);
    let (route, _) = lab.challenged();
    lab.attempt(route, 1);
    lab.guarded().unwrap();
    assert!(lab.agent.withdraw());
    lab.run(MS * 50);
    assert!(lab.guarded().unwrap().2.contains("\r\nExpires: 0\r\n"));
}

/// SIM2 in j5, j7, conf1 and log2: no answer to three requests over the old
/// association nor to six over a fresh one, 36 s. The other line, or this one
/// at its second request, had its answer after half a second.
#[test]
fn nobody_waits_long_for_a_network_that_ignores_the_withdrawal() {
    let silent = |hurry: bool| {
        let (mut lab, _) = Lab::registered(2);
        if hurry {
            lab.agent.hurry();
        }
        assert!(lab.agent.withdraw());
        let (mut tenths, mut sent) = (0, 0);
        while lab.agent.withdraw() {
            lab.run(100 * MS);
            tenths += 1;
            while let Some((_, _, request)) = lab.guarded() {
                assert!(request.contains("\r\nExpires: 0\r\n"));
                sent += 1;
            }
            assert!(tenths < 600);
        }
        assert!(lab.radio.log.ends_with(&["detached", "idle"]));
        (tenths, sent)
    };
    let (long, sent) = silent(false);
    assert!((355..=375).contains(&long) && sent == 3, "{long} {sent}");
    let (short, sent) = silent(true);
    assert!(short <= 62 && sent == 3, "{short} {sent}");
    // The second request is answered, 1 s and not 4 s after the first.
    let (mut lab, _) = Lab::registered(2);
    lab.agent.hurry();
    assert!(lab.agent.withdraw());
    lab.run(50 * MS);
    let first = lab.guarded().unwrap().2;
    lab.run(SECOND);
    let (_, _, request) = lab.guarded().unwrap();
    assert_eq!(request, first);
    lab.tell(0, false, &granted(&request, 0));
    lab.run(50 * MS);
    assert!(!lab.agent.withdraw());
    // Also when the stop comes in the middle of an ordinary withdrawal.
    let (mut lab, _) = Lab::registered(2);
    assert!(lab.agent.withdraw());
    lab.run(5 * SECOND);
    lab.agent.hurry();
    lab.run(6200 * MS);
    assert!(!lab.agent.withdraw());
}

#[test]
fn confirmed_bearer_loss_finishes_locally_without_another_register() {
    let (mut lab, _) = Lab::registered(2);
    lab.radio.log.clear();
    lab.agent.bearer_released(lab.now);
    assert!(lab.agent.withdraw());
    assert!(!lab.agent.ready());
    assert!(lab.agent.begin(&lab.ask(Kind::Initial)).is_err());
    lab.run(MS);
    assert!(lab.guarded().is_none());
    assert_eq!(lab.radio.log, ["detached", "idle"]);
    assert!(!lab.agent.withdraw());
    assert!(lab.agent.fds().is_empty());
    assert!(lab.agent.deadline_ns().is_none());
}

#[test]
fn bearer_loss_keeps_the_modem_progress_and_does_not_extend_the_deadline() {
    let (mut lab, _) = Lab::registered(2);
    lab.radio.log.clear();
    assert!(lab.agent.withdraw());
    lab.agent.leaving.as_mut().unwrap().reports = 1;
    lab.agent.bearer_released(lab.now);
    lab.agent.bearer_released(lab.now + SECOND);
    assert_eq!(lab.agent.leaving.as_ref().unwrap().limit_ns, lab.now);
    lab.run(MS);
    assert_eq!(lab.radio.log, ["idle"]);
    assert!(lab.guarded().is_none());
    assert!(lab.agent.revoked);

    let mut lab = Lab::new(2);
    lab.radio.log.clear();
    lab.agent.bearer_released(lab.now);
    lab.run(MS);
    assert!(lab.agent.revoked);
    assert!(lab.radio.log.is_empty());
}

#[test]
fn a_dead_association_is_withdrawn_over_a_fresh_one() {
    for stopped in [true, false] {
        let (mut lab, first) = Lab::registered(1);
        if stopped {
            assert!(lab.agent.withdraw());
            lab.run(12 * SECOND + 100 * MS);
        } else {
            lab.agent.begin(&lab.ask(Kind::Withdraw)).unwrap();
            for n in 1..=3 {
                lab.attempt(first, n);
                lab.run(3_900 * MS);
            }
            assert_eq!(sip::status(&lab.heard(first).unwrap()), 408);
            lab.run(SECOND);
        }
        for _ in 0..3 {
            lab.guarded().unwrap();
        }
        assert!(lab.guarded().is_none());
        let request = lab.challenge_offer();
        assert!(request.contains("\r\nExpires: 0\r\n") && request.contains("CSeq: 1 R"));
        let (guard, ports, request) = lab.guarded().unwrap();
        assert_eq!((guard, ports), (1, (5061, 9900)));
        assert!(request.contains("\r\nExpires: 0\r\n"));
        lab.tell(1, false, &granted(&request, 0));
        lab.run(SECOND);
        assert_eq!(lab.agent.revoked, stopped);
        assert!(lab.agent.current.is_none() && lab.agent.leaving.is_none());
        assert!(lab.agent.fds().is_empty());
        if !stopped {
            // The same worker can register again after its backoff.
            lab.paths.clear();
            lab.guards.clear();
            lab.challenges = 0;
            lab.challenged();
        }
    }
    // A new registration does not wait for the leftover one.
    let (mut lab, first) = Lab::registered(1);
    lab.agent.begin(&lab.ask(Kind::Withdraw)).unwrap();
    lab.attempt(first, 1);
    let request = lab.guarded().unwrap().2;
    lab.tell(0, false, &reply(&request, "403 Forbidden", ""));
    assert_eq!(sip::status(&lab.heard(first).unwrap()), 403);
    lab.run(MS * 1_100);
    assert!(lab.offered().unwrap().contains("\r\nExpires: 0\r\n"));
    lab.paths.clear();
    lab.guards.clear();
    lab.challenges = 0;
    lab.challenged();
    // Without any coverage the end is bounded and quiet: three offers on the
    // old association, then on each proxy.
    let (mut lab, _) = Lab::registered(1);
    assert!(lab.agent.withdraw());
    lab.run(35 * SECOND);
    assert!(lab.agent.withdraw());
    lab.run(2 * SECOND);
    assert!(!lab.agent.withdraw());
    assert_eq!(lab.wires.borrow().offers.len(), 3);
    // The limit itself ends whatever exchange is still running.
    let (mut lab, _) = Lab::registered(1);
    assert!(lab.agent.withdraw());
    lab.run(SECOND);
    lab.agent.leaving.as_mut().unwrap().limit_ns = lab.now + SECOND;
    lab.run(SECOND);
    assert!(!lab.agent.withdraw());
}

#[test]
fn response_notes_never_include_header_values_or_a_reason_phrase() {
    let packet =
        |cseq: &str| format!("SIP/2.0 183 private\r\nCSeq: {cseq}\r\nX-Test: private\r\n\r\n");
    assert_eq!(
        call_response(&packet("123 INVITE")),
        Some(Note::CallStatus(CallMethod::Invite, 183))
    );
    assert_eq!(
        call_response(&packet("4 PRACK")),
        Some(Note::CallStatus(CallMethod::Prack, 183))
    );
    for bad in [
        "13 REGISTER",
        "14 UNKNOWN",
        "5 BYE extra",
        "x UPDATE",
        "5 INVITE\r\nCSeq: 5 INVITE",
    ] {
        assert_eq!(call_response(&packet(bad)), None);
    }
    assert_eq!(
        call_response("INVITE sip:example.invalid SIP/2.0\r\nCSeq: 1 INVITE\r\n\r\n"),
        None
    );
}

#[test]
fn trace_only_exposes_dialog_classes_and_precondition_flags() {
    let text = concat!(
        "INVITE sip:private@host.invalid SIP/2.0\r\n",
        "v: SIP/2.0/TCP secret.invalid;branch=private\r\n",
        "CSeq: 37 INVITE\r\nSupported: timer, precondition\r\nRequire: 100rel\r\n\r\n",
        "a=des:qos optional remote sendrecv\r\na=curr:qos local sendrecv\r\n",
        "a=conf:qos remote sendrecv\r\n",
    );
    let trace = call_trace(text).unwrap();
    assert_eq!(trace.method, CallMethod::Invite);
    assert_eq!(trace.via, Via::Tcp);
    assert!(trace.confirm && trace.local && !trace.remote && trace.desired && !trace.mandatory);
    assert!(trace.precondition && trace.reliable && trace.response == 0);
    assert!(!trace.audio && !trace.audio_connection && !trace.multiple_media);
    for (body, flags) in [
        (
            "c=IN IP6 hidden\r\nm=audio 1 RTP/AVP 3\r\n",
            (true, false, false),
        ),
        (
            "m=audio 1 RTP/AVP 3\r\nc=IN IP6 hidden\r\n",
            (true, true, false),
        ),
        (
            "m=audio 1 RTP/AVP 3\r\nm=video 0 RTP/AVP 4\r\nc=IN IP6 hidden\r\n",
            (true, false, true),
        ),
        (
            "m=video 0 RTP/AVP 4\r\nm=audio 1 RTP/AVP 3\r\nc=IN IP6 hidden\r\n",
            (true, true, true),
        ),
        (
            "a=note:m=audio hidden\r\nm=audiox 3\r\n",
            (false, false, false),
        ),
    ] {
        let t = call_trace(&format!("{text}{body}")).unwrap();
        assert_eq!((t.audio, t.audio_connection, t.multiple_media), flags);
        assert!(!format!("{t:?}").contains("hidden"));
    }
    for private in ["private", "secret", "37", "host.invalid"] {
        assert!(!format!("{trace:?}").contains(private));
    }
    for bad in ["MESSAGE", "REGISTER", "NOTIFY", "SUBSCRIBE", "X-private"] {
        assert_eq!(call_trace(&text.replace("INVITE", bad)), None);
    }
    assert_eq!(call_trace(&text.replacen("INVITE", "UPDATE", 1)), None);
    assert!(
        call_trace(&text.replace("optional", "mandatory"))
            .unwrap()
            .mandatory
    );
    assert_eq!(DatagramResult::classify(Ok(())), DatagramResult::Sent);
    for (errno, result) in [
        (libc::EWOULDBLOCK, DatagramResult::Blocked),
        (libc::EMSGSIZE, DatagramResult::TooLarge),
        (libc::ENETUNREACH, DatagramResult::Unreachable),
        (libc::EHOSTUNREACH, DatagramResult::Unreachable),
        (libc::EIO, DatagramResult::Failed),
    ] {
        assert_eq!(
            DatagramResult::classify(Err(std::io::Error::from_raw_os_error(errno))),
            result
        );
    }
}

/// The card can name its operator after the first offer. The wish counts when
/// the registrar's list is on its way.
#[test]
fn the_wish_for_an_identity_goes_along_with_the_new_association() {
    let mut lab = Lab::new(1);
    let path = lab.agent.begin(&lab.ask(Kind::Initial)).unwrap();
    let path = path.offer.unwrap().primary;
    lab.attempt(path, 1);
    let offer = lab.offered().unwrap();
    lab.agent.name_by(sip::Naming::Tel);
    let answer = lab.unauthorized(&offer);
    lab.answer_offer(&answer);
    lab.run(MS * 100);
    lab.heard(path).unwrap();
    let p = lab.agent.protected(PRIMARY.parse().unwrap(), 5061).unwrap();
    assert_eq!(p.naming, sip::Naming::Tel);
    lab.attempt(p.route, 1);
    let request = lab.guarded().unwrap().2;
    let list = "\r\nP-Associated-URI: <sip:a@example.invalid>, <tel:0001>\r\n";
    let granted = granted(&request, 7200).replacen("\r\n", list, 1);
    lab.tell(0, false, &granted);
    let mut said = None;
    while let Some(note) = lab.agent.note() {
        if let Note::Named(schemes) = note {
            assert!(said.replace(schemes.to_string()).is_none());
        }
    }
    assert_eq!(said.as_deref(), Some("sip,tel chosen=tel"));
}
