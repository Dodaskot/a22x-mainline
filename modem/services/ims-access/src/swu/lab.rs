// SPDX-License-Identifier: GPL-2.0-or-later
//! An ePDG with its AAA server and a SIM, in memory. It checks everything the
//! client sends, and can be told to break any single rule. Only for tests of
//! this crate and of the service which embeds it.
use super::{
    child::Child,
    eap::expand,
    inner,
    keys::{same, Hmac, Integrity, Lock},
    modp::{Group, Private},
    wire::{self, Body, Chain, Header},
    Disclosure, Distrust, Outer, Proof, Settings, Trust, Versions,
};
use crate::{
    hash::{digest, hmac, Sha1},
    lab::{Numbers, Registrar, SimCard},
    secret::Sensitive,
    EquipmentError, Fault, Modem, Query, RadioGeneration, Receipt, Reply, Socket,
};
use std::{cell::RefCell, collections::VecDeque, io, net::Ipv6Addr, os::fd::RawFd, rc::Rc};

pub const LOCAL: &str = "2001:db8:1::a22";
pub const PCSCF: &str = "2001:db8:5::5060";
/// Public test set 1 of TS 35.208: RAND, AUTN, RES, CK, IK.
pub(super) const RAND: &str = "23553cbe9637a89d218ae64dae47bf35";
pub(super) const AUTN: &str = "55f328b43577b9b94a9ffac354dfafb3";
pub(super) const RES: &str = "a54211d5e3ba50bf";
pub(super) const CK: &str = "b40ba9a3c58b2a05bbf0d987b21bf8cb";
pub(super) const IK: &str = "f769bcd751044604127672711c6d3441";
pub const IMSI: &str = "001010123456789";
pub(super) const NAI: &str = "0001010123456789@nai.epc.mnc001.mcc001.3gppnetwork.org";
pub(super) const NOBODY: &str = "anonymous@nai.epc.mnc001.mcc001.3gppnetwork.org";
pub const NAME: &str = "epdg.epc.mnc001.mcc001.pub.3gppnetwork.org";

/// Not a certificate. It proves that a path asks, with the right octets, and
/// obeys. The X.509 rules have their own tests where they are implemented.
pub struct Pinned;

const PINNED: &[u8] = b"lab certificate";

fn pinned(signed: &[u8]) -> Vec<u8> {
    hmac::<Sha1>(PINNED, &[signed]).to_vec()
}

impl Trust for Pinned {
    fn verify(&self, proof: &Proof<'_>) -> std::result::Result<(), Distrust> {
        if proof.name != NAME {
            Err(Distrust::Name)
        } else if proof.chain != [PINNED] {
            Err(Distrust::Issuer)
        } else if proof.method != 1 || !same(proof.signature, &pinned(proof.signed)) {
            Err(Distrust::Signature)
        } else {
            Ok(())
        }
    }
}

/// The settings which fit to [`Gateway`] and [`Card`].
pub fn settings() -> Settings {
    Settings {
        home: "00101".into(),
        apn: "ims".into(),
        opaque: false,
        versions: Versions::Six,
        proxies: None,
        groups: super::GROUPS.into(),
        gateway: "192.0.2.1".parse().unwrap(),
        name: NAME.into(),
        disclosure: Disclosure::default(),
        trust: Rc::new(Pinned),
        basis: super::Basis::default(),
    }
}

pub(super) fn unhex(text: &str) -> Vec<u8> {
    let digits: Vec<u8> = text
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .map(|b| (b as char).to_digit(16).expect("digit") as u8)
        .collect();
    digits.chunks(2).map(|d| d[0] << 4 | d[1]).collect()
}

#[derive(Default)]
pub struct Wire {
    pub out: VecDeque<(bool, Vec<u8>)>,
    pub back: VecDeque<(bool, Vec<u8>)>,
    pub error: Option<io::ErrorKind>,
}

pub struct Link(pub Rc<RefCell<Wire>>);

impl Outer for Link {
    fn fds(&self) -> [RawFd; 2] {
        [-1, -1]
    }
    fn recv(&mut self, buffer: &mut [u8]) -> io::Result<Option<(bool, usize)>> {
        let mut wire = self.0.borrow_mut();
        if let Some(kind) = wire.error {
            return Err(kind.into());
        }
        Ok(wire.back.pop_front().map(|(floated, bytes)| {
            buffer[..bytes.len()].copy_from_slice(&bytes);
            (floated, bytes.len())
        }))
    }
    fn send(&mut self, floated: bool, bytes: &[u8]) -> io::Result<()> {
        let mut wire = self.0.borrow_mut();
        if let Some(kind) = wire.error {
            return Err(kind.into());
        }
        wire.out.push_back((floated, bytes.to_vec()));
        Ok(())
    }
}

/// One deviation from a plain, correct setup.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Quirk {
    None,
    Cookie,
    /// SHA-1 and AES-128 everywhere.
    Old,
    /// AES-XCBC-MAC-96 for ESP.
    Xcbc,
    /// The only Diffie-Hellman group which it has.
    Group(u8),
    /// SHA-384 or SHA-512 everywhere.
    Sha384,
    Sha512,
    /// The bearer has both IP versions. The client asks for both, and gets
    /// both, only the old one, or only asks for this.
    Both,
    OnlyV4,
    AskV4,
    /// The access point name has to be an ID_KEY_ID.
    OpaqueName,
    /// The P-CSCF comes under a number from before RFC 7651.
    OldProxy,
    /// The first protected answer comes in fragments.
    Fragments,
    /// It asks with EAP-Request/Identity instead of EAP-AKA.
    PlainIdentity,
    Resync,
    /// Answers of the ePDG which must end the attempt.
    WrongGroup,
    SameGroup,
    NoProposal,
    ForeignSuite,
    /// No certificate, one of somebody else, a signature of something else.
    NoCertificate,
    ForeignCertificate,
    WrongSignature,
    WrongMac,
    EapFailure,
    EarlySuccess,
    WrongProof,
    NoProof,
    NotAllowed,
    ChildRefused,
    NoAddress,
    PrefixOnly,
    NoPeer,
    NarrowSelector,
    WrongChildSuite,
}

struct Security {
    prf: Hmac,
    seal: Lock,
    open: Lock,
    derive: Vec<u8>,
    ours: Vec<u8>,
    theirs: Vec<u8>,
    /// The initiator's first, and whether that is this gateway.
    spi: [u64; 2],
    initiator: bool,
    /// The ID of our next request.
    next: u32,
}

/// A replacement which this gateway has asked for.
struct Asking {
    private: Option<Private>,
    nonce: Vec<u8>,
    spi: u64,
    ike: bool,
}

pub type Signer = Box<dyn Fn(&[u8]) -> (u8, Vec<u8>)>;

pub struct Gateway {
    pub wire: Rc<RefCell<Wire>>,
    pub quirk: Quirk,
    /// CERT payloads, and the method and signature of its first AUTH.
    pub chain: Vec<Vec<u8>>,
    pub signer: Signer,
    /// The next replacement of the client is refused with this.
    pub refuse: Option<u16>,
    /// It has no certificate, and wants to be asked for that (RFC 5998).
    pub eap_only: bool,
    numbers: Numbers,
    first: [Vec<u8>; 2],
    nonces: [Vec<u8>; 2],
    security: Option<Security>,
    old: Option<Security>,
    asking: Option<Asking>,
    step: u8,
    user: Vec<u8>,
    child_spi: u32,
    master: Vec<u8>,
    transcript: Vec<u8>,
    done: Option<(u64, u32, Vec<Vec<u8>>)>,
    /// The first one sends.
    pub(super) children: Vec<Child>,
    /// Decrypted inner packets, IKE requests after the setup, keepalives.
    pub inner: Vec<Vec<u8>>,
    pub informed: Vec<(u8, Vec<u8>)>,
    pub answers: Vec<(u32, Vec<u8>)>,
    /// Completed replacements of children and of the IKE SA.
    pub replaced: [u32; 2],
    pub keepalives: u32,
    pub handled: u32,
    /// First messages which did not have its group.
    pub hellos: u32,
    /// Its first IKE_AUTH had the permanent identity.
    pub named: bool,
}

const RESPONDER: &[u8] = b"\x02\0\0\0epdg.example.invalid";

fn eap(code: u8, id: u8, body: &[u8]) -> Vec<u8> {
    let size = ((4 + body.len()) as u16).to_be_bytes();
    [&[code, id, size[0], size[1]], body].concat()
}

impl Security {
    /// RFC 7296 §2.14, seen from this gateway.
    fn new(
        (hash, cipher): (Hmac, usize),
        seed: &[u8],
        nonces: &[u8],
        spi: [u64; 2],
        initiator: bool,
    ) -> Self {
        let spis = [spi[0].to_be_bytes(), spi[1].to_be_bytes()].concat();
        let n = hash.size();
        let all = hash.plus(seed, &[nonces, &spis], 5 * n + 2 * cipher);
        let at = |i: usize| all[i * n..(i + 1) * n].to_vec();
        let ciphers = &all[3 * n..3 * n + 2 * cipher];
        let ids = &all[3 * n + 2 * cipher..];
        let mut sides = [
            (&ciphers[..cipher], at(1), &ids[..n]),
            (&ciphers[cipher..], at(2), &ids[n..]),
        ];
        if initiator {
            sides.reverse();
        }
        let kind = Integrity::Hmac(hash);
        let lock = |i: usize| Lock::new(sides[i].0, kind, &sides[i].1).unwrap();
        Self {
            prf: hash,
            open: lock(0),
            seal: lock(1),
            derive: at(0),
            theirs: sides[0].2.to_vec(),
            ours: sides[1].2.to_vec(),
            spi,
            initiator,
            next: 0,
        }
    }

    fn head(&self, exchange: u8, response: bool, id: u32, next: u8) -> Vec<u8> {
        Header {
            initiator: self.spi[0],
            responder: self.spi[1],
            next,
            exchange,
            flags: if self.initiator { 8 } else { 0 } | if response { 0x20 } else { 0 },
            id,
        }
        .write()
    }

    fn protect(
        &self,
        numbers: &mut Numbers,
        split: bool,
        (exchange, response, id): (u8, bool, u32),
        body: Body,
    ) -> Vec<Vec<u8>> {
        let chunks: Vec<&[u8]> = if split && body.bytes.len() > 300 {
            body.bytes.chunks(200).collect()
        } else {
            vec![&body.bytes]
        };
        let total = chunks.len();
        let mut out = Vec::new();
        for (i, chunk) in chunks.into_iter().enumerate() {
            let kind = if total > 1 { wire::SKF } else { wire::SK };
            let mut data = chunk.to_vec();
            data.resize((data.len() + 1).next_multiple_of(16), 0);
            *data.last_mut().unwrap() = (data.len() - chunk.len() - 1) as u8;
            let extra = if total > 1 { 4 } else { 0 };
            let size = 4 + extra + 16 + data.len() + self.seal.tag();
            let mut message = self.head(exchange, response, id, kind);
            let first = if i == 0 { body.first } else { 0 };
            message.extend([first, 0, (size >> 8) as u8, size as u8]);
            if total > 1 {
                message.extend([0, i as u8 + 1, 0, total as u8]);
            }
            wire::finish(&mut message, wire::HEADER + size);
            self.seal
                .seal(&mut message, Sensitive::new(data), numbers)
                .unwrap();
            out.push(message);
        }
        // Fragments may arrive in any order.
        out.reverse();
        out
    }

    /// §2.17: to the client and from it. first is true if we have asked.
    fn child(&self, (kind, e): (Integrity, usize), seed: &[&[u8]], first: bool) -> [Lock; 2] {
        let one = e + kind.size();
        let all = self.prf.plus(&self.derive, seed, 2 * one);
        let lock = |k: &[u8]| Lock::new(&k[..e], kind, &k[e..]).unwrap();
        let (a, b) = (lock(&all[..one]), lock(&all[one..]));
        if first {
            [a, b]
        } else {
            [b, a]
        }
    }
}

impl Gateway {
    /// The client's only network.
    pub fn link(&self) -> Box<dyn Outer> {
        Box::new(Link(self.wire.clone()))
    }

    pub fn new(quirk: Quirk) -> Self {
        Self {
            wire: Rc::default(),
            quirk,
            chain: vec![PINNED.to_vec()],
            signer: Box::new(|signed| (1, pinned(signed))),
            refuse: None,
            eap_only: false,
            numbers: Numbers(99),
            first: Default::default(),
            nonces: Default::default(),
            security: None,
            old: None,
            asking: None,
            step: 0,
            user: Vec::new(),
            child_spi: 0,
            master: Vec::new(),
            transcript: Vec::new(),
            done: None,
            children: Vec::new(),
            inner: Vec::new(),
            informed: Vec::new(),
            answers: Vec::new(),
            replaced: [0; 2],
            keepalives: 0,
            handled: 0,
            hellos: 0,
            named: false,
        }
    }

    fn group(&self) -> Group {
        match self.quirk {
            Quirk::Group(id) => Group::known(id.into()).unwrap(),
            _ => Group::G14,
        }
    }

    fn suite(&self) -> (Hmac, usize) {
        match self.quirk {
            Quirk::Old => (Hmac::Sha1, 16),
            Quirk::Sha384 => (Hmac::Sha384, 32),
            Quirk::Sha512 => (Hmac::Sha512, 32),
            _ => (Hmac::Sha256, 32),
        }
    }

    fn push(&self, floated: bool, bytes: Vec<u8>) {
        let bytes = if floated {
            [&[0; 4], &bytes[..]].concat()
        } else {
            bytes
        };
        self.wire.borrow_mut().back.push_back((floated, bytes));
    }

    fn send(&mut self, old: bool, head: (u8, bool, u32), body: Body) -> Vec<Vec<u8>> {
        let split = self.quirk == Quirk::Fragments;
        let s = if old { &self.old } else { &self.security };
        let out = s
            .as_ref()
            .unwrap()
            .protect(&mut self.numbers, split, head, body);
        for message in out.clone() {
            self.push(true, message);
        }
        out
    }

    /// A request of the ePDG itself, with any ID.
    pub(super) fn ask(&mut self, exchange: u8, id: u32, body: Body) {
        self.send(false, (exchange, false, id), body);
    }

    fn request(&mut self, exchange: u8, body: Body) {
        let s = self.security.as_mut().unwrap();
        s.next += 1;
        let id = s.next - 1;
        self.ask(exchange, id, body);
    }

    /// The operator ends this session.
    pub fn delete(&mut self) {
        let mut body = Body::new();
        body.put(wire::DELETE, &[&[1, 0, 0, 0]]);
        self.request(wire::INFORMATIONAL, body);
    }

    /// Ask for a new child, with or without a new key exchange.
    pub fn renew(&mut self, group: bool) {
        let (nonce, spi) = (vec![0x6e; 32], self.children[0].inbound + 1);
        let private = group.then(|| Private::new(self.group(), &mut self.numbers).unwrap());
        let mut body = Body::new();
        body.put(
            wire::NOTIFY,
            &[&[3, 4, 0x40, 0x09], &self.children[0].inbound.to_be_bytes()],
        )
        .put(
            wire::SA,
            &[&wire::offer(
                wire::ESP,
                &spi.to_be_bytes(),
                private.as_ref().map(Private::group).as_slice(),
            )],
        )
        .put(wire::NONCE, &[&nonce]);
        if let Some(p) = &private {
            body.put(wire::KE, &[&p.share()]);
        }
        body.put(wire::TSI, &[&wire::EVERYTHING])
            .put(wire::TSR, &[&narrow(LOCAL)]);
        self.asking = Some(Asking {
            private,
            nonce,
            spi: spi.into(),
            ike: false,
        });
        self.request(wire::CREATE_CHILD, body);
    }

    pub fn rekey(&mut self) {
        let (nonce, spi) = (vec![0x7e; 24], 0x99aa_0000 + u64::from(self.replaced[1]));
        let private = Private::new(self.group(), &mut self.numbers).unwrap();
        let mut body = Body::new();
        body.put(
            wire::SA,
            &[&wire::offer(
                wire::ISAKMP,
                &spi.to_be_bytes(),
                &[self.group()],
            )],
        )
        .put(wire::NONCE, &[&nonce])
        .put(wire::KE, &[&private.share()]);
        self.asking = Some(Asking {
            private: Some(private),
            nonce,
            spi,
            ike: true,
        });
        self.request(wire::CREATE_CHILD, body);
    }

    /// The client's answer to one of these two.
    fn asked(&mut self, asking: Asking, payloads: &[(u8, Vec<u8>)]) {
        let find = |kind| payloads.iter().find(|p| p.0 == kind).map(|p| &p.1[..]);
        let Some(sa) = find(wire::SA) else { return };
        let protocol = if asking.ike { wire::ISAKMP } else { wire::ESP };
        let group = asking.private.as_ref().map(Private::group);
        let (suite, spi) = wire::select(sa, protocol, group).unwrap();
        let shared = asking.private.map_or(Vec::new(), |p| {
            p.agree(find(wire::KE).unwrap()).ok().unwrap().to_vec()
        });
        let nonces = [&asking.nonce, find(wire::NONCE).unwrap()].concat();
        let s = self.security.as_ref().unwrap();
        if asking.ike {
            let seed = s.prf.mac(&s.derive, &[&shared, &nonces]);
            let peer = u64::from_be_bytes(spi.try_into().unwrap());
            let new = (suite.prf, suite.cipher);
            let new = Security::new(new, &seed, &nonces, [asking.spi, peer], true);
            self.delete();
            self.old = self.security.replace(new);
            self.replaced[1] += 1;
        } else {
            let peer = u32::from_be_bytes(spi.try_into().unwrap());
            let kind = (suite.integrity, suite.cipher);
            let [seal, open] = s.child(kind, &[&shared, &nonces], true);
            let child = Child::new(asking.spi as u32, peer, seal, open);
            let old = self.children[0].inbound.to_be_bytes();
            self.children.insert(0, child);
            let mut body = Body::new();
            body.put(wire::DELETE, &[&[3, 4, 0, 1], &old]);
            self.request(wire::INFORMATIONAL, body);
            self.replaced[0] += 1;
        }
    }

    /// The client asks for one of them. The new IKE SA is used afterwards.
    fn create(&mut self, payloads: &[(u8, Vec<u8>)], body: &mut Body) -> Option<Security> {
        if let Some(kind) = self.refuse.take() {
            body.notify(kind, &[]);
            return None;
        }
        let find = |kind| payloads.iter().find(|p| p.0 == kind).map(|p| &p.1[..]);
        let sa = find(wire::SA).unwrap();
        let ike = sa[5] == wire::ISAKMP;
        let protocol = if ike { wire::ISAKMP } else { wire::ESP };
        let chosen = wire::choose(sa, protocol, find(wire::KE), &[self.group()]).unwrap();
        let suite = chosen.suite;
        assert!(chosen.group.is_none_or(|g| g == self.group()));
        let private = Private::new(self.group(), &mut self.numbers).unwrap();
        let (mut shared, nonce) = (Vec::new(), [0x3c; 32]);
        if chosen.group.is_some() {
            shared = private
                .agree(find(wire::KE).unwrap())
                .ok()
                .unwrap()
                .to_vec();
        }
        let nonces = [find(wire::NONCE).unwrap(), &nonce].concat();
        let s = self.security.as_ref().unwrap();
        let mut new = None;
        let spi = if ike {
            let peer = u64::from_be_bytes(chosen.spi.try_into().unwrap());
            let seed = s.prf.mac(&s.derive, &[&shared, &nonces]);
            let ours = 0x77_0000 + u64::from(self.replaced[1]);
            new = Some(Security::new(
                (suite.prf, suite.cipher),
                &seed,
                &nonces,
                [peer, ours],
                false,
            ));
            ours.to_be_bytes().to_vec()
        } else {
            let old = self.children[0].outbound.to_be_bytes();
            let expected = [&[3, 4, 0x40, 0x09], &old[..]].concat();
            assert_eq!(find(wire::NOTIFY).unwrap(), expected);
            let v4 = self.quirk == Quirk::Both;
            let ours = beside(&narrow(LOCAL), v4, [192, 0, 2, 22]);
            assert_eq!(find(wire::TSI).unwrap(), ours);
            let peer = u32::from_be_bytes(chosen.spi.try_into().unwrap());
            let kind = (suite.integrity, suite.cipher);
            let [seal, open] = s.child(kind, &[&shared, &nonces], false);
            let ours = self.children[0].inbound + 1;
            self.children.push(Child::new(ours, peer, seal, open));
            ours.to_be_bytes().to_vec()
        };
        body.put(wire::SA, &[&chosen.answer(protocol, &spi)])
            .put(wire::NONCE, &[&nonce]);
        if chosen.group.is_some() {
            body.put(wire::KE, &[&private.share()]);
        }
        if !ike {
            body.put(wire::TSI, &[find(wire::TSI).unwrap()])
                .put(wire::TSR, &[find(wire::TSR).unwrap()]);
        }
        self.replaced[usize::from(ike)] += 1;
        new
    }

    /// DELETE of a child: its pair goes away, and its successor sends.
    fn deleted(&mut self, payloads: &[(u8, Vec<u8>)], body: &mut Body) {
        for (_, gone) in payloads.iter().filter(|p| p.0 == wire::DELETE) {
            if let [3, 4, 0, 1, spi @ ..] = &gone[..] {
                let at = self
                    .children
                    .iter()
                    .position(|c| c.outbound.to_be_bytes() == *spi)
                    .unwrap();
                let own = self.children.remove(at).inbound.to_be_bytes();
                body.put(wire::DELETE, &[&[3, 4, 0, 1], &own]);
            }
        }
    }

    pub fn poll(&mut self) {
        loop {
            let next = self.wire.borrow_mut().out.pop_front();
            let Some((floated, bytes)) = next else { return };
            self.handled += 1;
            if !floated {
                self.hello(&bytes);
            } else if bytes == [0xff] {
                self.keepalives += 1;
            } else if let Some(message) = bytes.strip_prefix(&[0; 4]) {
                self.message(message);
            } else {
                assert!(!self.children.is_empty(), "ESP before the setup");
                let packet = self.children.iter_mut().find_map(|c| c.unwrap(&bytes));
                self.inner.push(packet.expect("ESP").to_vec());
            }
        }
    }

    pub fn inside(&mut self, packet: &[u8]) {
        self.inside_on(0, packet);
    }

    pub(super) fn inside_on(&mut self, child: usize, packet: &[u8]) {
        let bytes = self.children[child]
            .wrap(packet, &mut self.numbers)
            .unwrap();
        self.wire.borrow_mut().back.push_back((true, bytes));
    }

    fn hello(&mut self, bytes: &[u8]) {
        let h = Header::parse(bytes).unwrap();
        assert!(h.exchange == 34 && h.flags == 8 && h.id == 0 && h.responder == 0);
        if self.security.is_some() {
            // A repeated request gets the same answer.
            assert_eq!(bytes, self.first[0]);
            return self.push(false, self.first[1].clone());
        }
        let mut spi = [h.initiator, 0];
        let (mut sa, mut share, mut nonce, mut cookie) = (None, None, None, None);
        let mut notes = Vec::new();
        for payload in Chain::new(h.next, &bytes[wire::HEADER..]) {
            match payload.unwrap() {
                (wire::SA, b) => sa = Some(b),
                (wire::KE, b) => share = Some(b),
                (wire::NONCE, b) => nonce = Some(b),
                (wire::NOTIFY, b) => {
                    let (kind, data) = wire::notification(b).unwrap();
                    notes.push(kind);
                    if kind == wire::COOKIE {
                        cookie = Some(data);
                    }
                }
                _ => panic!(),
            }
        }
        if matches!(self.quirk, Quirk::Group(id) if share.unwrap()[1] != id) {
            self.hellos += 1;
        }
        let refuse = |kind: u16, data: &[u8]| {
            let mut body = Body::new();
            body.notify(kind, data);
            self.push(false, clear(spi, &body));
        };
        match self.quirk {
            Quirk::Cookie if cookie.is_none() => return refuse(wire::COOKIE, b"lab cookie"),
            Quirk::Cookie => assert_eq!((cookie, notes[0]), (Some(&b"lab cookie"[..]), 16390)),
            // Two which nobody has, and one again and again.
            Quirk::WrongGroup => return refuse(wire::INVALID_KE, &[0, 1]),
            Quirk::SameGroup => return refuse(wire::INVALID_KE, &[0, 14]),
            Quirk::Group(id) if share.unwrap()[1] != id => {
                return refuse(wire::INVALID_KE, &[0, id]);
            }
            Quirk::NoProposal => return refuse(14, &[]),
            _ => assert!(cookie.is_none()),
        }
        assert_eq!(notes[notes.len() - 4..], [16388, 16389, 16430, 16431]);
        let own = [self.group()];
        let groups = match self.quirk {
            Quirk::Group(id) if id < 14 => &own[..],
            _ => Group::STRONG,
        };
        assert_eq!(sa.unwrap(), wire::offer(wire::ISAKMP, &[], groups));
        spi[1] = 0x1122_3344_5566_7788;
        let private = Private::new(self.group(), &mut self.numbers).unwrap();
        self.nonces = [nonce.unwrap().to_vec(), vec![0x5e; 24]];
        let mut choice = choose(wire::ISAKMP, &[], self.quirk);
        if self.quirk == Quirk::ForeignSuite {
            // 3DES, which nobody has offered.
            choice[15] = 3;
        }
        let mut body = Body::new();
        body.put(wire::SA, &[&choice])
            .put(wire::KE, &[&private.share()])
            .put(wire::NONCE, &[&self.nonces[1]])
            .notify(wire::NAT_SOURCE, &[1; 20])
            .notify(wire::NAT_DESTINATION, &[2; 20])
            .notify(wire::FRAGMENTATION, &[]);
        let out = clear(spi, &body);
        let shared = private.agree(share.unwrap()).ok().unwrap();
        let nonces = self.nonces.concat();
        let suite = self.suite();
        let seed = suite.0.mac(&nonces, &[&shared[..]]);
        self.security = Some(Security::new(suite, &seed, &nonces, spi, false));
        self.first = [bytes.to_vec(), out.clone()];
        self.push(false, out);
    }

    fn message(&mut self, bytes: &[u8]) {
        let h = Header::parse(bytes).unwrap();
        let spi = [h.initiator, h.responder];
        let old = self.security.as_ref().unwrap().spi != spi;
        let s = if old { &self.old } else { &self.security };
        let s = s.as_ref().expect("an SA of this path");
        assert_eq!(s.spi, spi);
        let mut plain = s
            .open
            .open(bytes, wire::HEADER + 4)
            .expect("integrity")
            .to_vec();
        plain.truncate(plain.len() - 1 - usize::from(*plain.last().unwrap()));
        let first = bytes[wire::HEADER];
        let role = if s.initiator { 0 } else { 8 };
        let payloads: Vec<(u8, Vec<u8>)> = Chain::new(first, &plain)
            .map(|p| p.unwrap())
            .map(|(kind, b)| (kind, b.to_vec()))
            .collect();
        if h.flags == role | 0x20 {
            self.answers.push((h.id, [&[first], &plain[..]].concat()));
            if h.exchange == wire::CREATE_CHILD {
                if let Some(asking) = self.asking.take() {
                    self.asked(asking, &payloads);
                }
            } else if payloads.iter().any(|p| p.0 == wire::DELETE) {
                // The client's half of the child which we have replaced.
                self.children.truncate(1);
            } else if old {
                self.old = None;
            }
            return;
        }
        assert_eq!(h.flags, role);
        let same = |d: &&(u64, u32, Vec<Vec<u8>>)| (d.0, d.1) == (h.initiator, h.id);
        if let Some((_, _, old)) = self.done.as_ref().filter(same) {
            for message in old.clone() {
                self.push(true, message);
            }
            return;
        }
        let find = |kind| payloads.iter().find(|p| p.0 == kind).map(|p| &p.1[..]);
        let (mut body, mut new) = (Body::new(), None);
        match h.exchange {
            wire::INFORMATIONAL => {
                self.informed.extend(payloads.clone());
                self.deleted(&payloads, &mut body);
            }
            wire::CREATE_CHILD => new = self.create(&payloads, &mut body),
            _ => {
                assert_eq!(h.exchange, wire::IKE_AUTH);
                self.authenticate(&find, &mut body);
            }
        }
        let out = self.send(old, (h.exchange, true, h.id), body);
        self.done = Some((h.initiator, h.id, out));
        if new.is_some() {
            self.old = std::mem::replace(&mut self.security, new);
        }
    }

    fn challenge(&mut self, id: u8) -> Vec<u8> {
        let mk = digest::<Sha1>(&[NAI.as_bytes(), &unhex(IK), &unhex(CK)]);
        let keys = expand(&mk);
        self.master = keys[32..96].to_vec();
        let check = digest::<Sha1>(&[&self.transcript]);
        let check = if self.transcript.is_empty() {
            &[][..]
        } else {
            &check
        };
        let mut packet = eap(
            1,
            id,
            &[
                &[23, 1, 0, 0, 1, 5, 0, 0][..],
                &unhex(RAND),
                &[2, 5, 0, 0],
                &unhex(AUTN),
                &[134, 1 + check.len() as u8 / 4, 0, 0],
                check,
                &[11, 5, 0, 0],
                &[0; 16],
            ]
            .concat(),
        );
        let mut mac = hmac::<Sha1>(&keys[16..32], &[&packet]);
        if self.quirk == Quirk::WrongMac {
            mac[3] ^= 4;
        }
        let at = packet.len() - 16;
        packet[at..].copy_from_slice(&mac[..16]);
        packet
    }

    fn authenticate<'a>(&mut self, find: &dyn Fn(u8) -> Option<&'a [u8]>, body: &mut Body) {
        self.step += 1;
        let said = find(wire::EAP);
        match self.step {
            1 => {
                let user = &find(wire::IDI).unwrap()[4..];
                let named = user == NAI.as_bytes();
                assert!(named || user == NOBODY.as_bytes());
                self.named = named;
                let only = [0, 0, 0x40, 0x21];
                let expected = if self.eap_only {
                    (None, Some(&only[..]))
                } else {
                    (Some(&[4][..]), None)
                };
                assert_eq!((find(wire::CERTREQ), find(wire::NOTIFY)), expected);
                let opaque = self.quirk == Quirk::OpaqueName;
                let kind = if opaque { 11 } else { 2 };
                let name = [&[kind, 0, 0, 0], &b"ims"[..]].concat();
                assert_eq!(find(wire::IDR).unwrap(), name);
                let asked = (find(wire::CP).unwrap(), find(wire::TSI).unwrap());
                let versions = match self.quirk {
                    Quirk::Both | Quirk::OnlyV4 => Versions::Both,
                    Quirk::AskV4 => Versions::Four,
                    _ => Versions::Six,
                };
                let proxies = (self.quirk == Quirk::OldProxy).then_some((16389, 16390));
                let all = wire::everything(versions);
                assert_eq!(asked, (&wire::request(versions, proxies)[..], &all[..]));
                assert_eq!(find(wire::TSI), find(wire::TSR));
                assert!(find(wire::AUTH).is_none());
                let sa = find(wire::SA).unwrap();
                self.child_spi = u32::from_be_bytes(sa[8..12].try_into().unwrap());
                assert_eq!(sa, wire::offer(wire::ESP, &sa[8..12], &[]));
                self.user = find(wire::IDI).unwrap().to_vec();
                if self.quirk == Quirk::NotAllowed {
                    body.notify(9000, &[]);
                    return;
                }
                body.put(wire::IDR, &[RESPONDER]);
                let s = self.security.as_ref().unwrap();
                let mac = s.prf.mac(&s.ours, &[RESPONDER]);
                let mut signed = [&self.first[1][..], &self.nonces[0], &mac].concat();
                if self.quirk == Quirk::WrongSignature {
                    signed[9] ^= 1;
                }
                let (method, signature) = (self.signer)(&signed);
                let shown = matches!(self.quirk, Quirk::ForeignCertificate | Quirk::Cookie);
                let silent = self.eap_only && !shown;
                if silent {
                } else if self.quirk == Quirk::ForeignCertificate {
                    body.put(wire::CERT, &[&[4], b"another one"]);
                } else if self.quirk != Quirk::NoCertificate {
                    for one in &self.chain {
                        body.put(wire::CERT, &[&[4], one]);
                    }
                }
                if !silent {
                    body.put(wire::AUTH, &[&[method, 0, 0, 0], &signature]);
                }
                let packet = match self.quirk {
                    Quirk::EapFailure => eap(4, 60, &[]),
                    Quirk::EarlySuccess => eap(3, 60, &[]),
                    Quirk::PlainIdentity => eap(1, 60, &[1]),
                    _ if named => self.challenge(61),
                    _ => eap(1, 60, &[23, 5, 0, 0, 10, 1, 0, 0]),
                };
                if named {
                    self.step += 1;
                } else if self.quirk != Quirk::PlainIdentity {
                    self.transcript = packet.clone();
                }
                body.put(wire::EAP, &[&packet]);
            }
            2 => {
                let said = said.unwrap();
                if self.quirk == Quirk::PlainIdentity {
                    assert_eq!((said[4], &said[5..]), (1, NAI.as_bytes()));
                } else {
                    assert_eq!(said[5], 5);
                    assert_eq!(&said[12..12 + NAI.len()], NAI.as_bytes());
                    self.transcript.extend(said);
                }
                let packet = self.challenge(61);
                body.put(wire::EAP, &[&packet]);
            }
            3 => {
                let said = said.unwrap();
                let packet = match said[5] {
                    1 => {
                        assert_eq!(said[8..12], [3, 3, 0, 64]);
                        assert_eq!(said[12..20], unhex(RES));
                        eap(3, 61, &[])
                    }
                    4 if self.quirk == Quirk::Resync => {
                        assert_eq!(said[8..], [&[4, 4][..], &[0x5c; 14]].concat());
                        self.step -= 1;
                        self.challenge(62)
                    }
                    // A client error or a reject.
                    _ => eap(4, 61, &[]),
                };
                body.put(wire::EAP, &[&packet]);
            }
            4 => self.finish(find(wire::AUTH).unwrap(), body),
            _ => panic!("unexpected request"),
        }
    }

    fn finish(&mut self, auth: &[u8], body: &mut Body) {
        let s = self.security.as_ref().unwrap();
        let prove = |message: &[u8], nonce: &[u8], key: &[u8], id: &[u8]| {
            let id = s.prf.mac(key, &[id]);
            let secret = s.prf.mac(&self.master, &[b"Key Pad for IKEv2"]);
            s.prf.mac(&secret, &[message, nonce, &id])
        };
        let theirs = prove(&self.first[0], &self.nonces[1], &s.theirs, &self.user);
        assert_eq!(auth, [&[2, 0, 0, 0], &theirs[..]].concat());
        let mut ours = prove(&self.first[1], &self.nonces[0], &s.ours, RESPONDER).to_vec();
        if self.quirk == Quirk::WrongProof {
            ours[0] ^= 1;
        }
        if self.quirk != Quirk::NoProof {
            body.put(wire::AUTH, &[&[2, 0, 0, 0], &ours]);
        }
        if self.quirk == Quirk::ChildRefused {
            body.notify(36, &[]);
            return;
        }
        let ip = |text: &str| text.parse::<Ipv6Addr>().unwrap().octets();
        let local = if self.quirk == Quirk::PrefixOnly {
            ip("2001:db8:1::")
        } else {
            ip(LOCAL)
        };
        let mut config = vec![2, 0, 0, 0];
        let only = matches!(self.quirk, Quirk::OnlyV4 | Quirk::AskV4);
        let v4 = only || self.quirk == Quirk::Both;
        if v4 {
            config.extend([0, 1, 0, 4, 192, 0, 2, 22, 0, 20, 0, 4, 192, 0, 2, 5]);
        }
        if self.quirk != Quirk::NoAddress && !only {
            config.extend([&[0, 8, 0, 17], &local[..], &[64]].concat());
        }
        if self.quirk != Quirk::NoPeer && !only {
            let kind: u16 = match self.quirk {
                Quirk::OldProxy => 16390,
                _ => 21,
            };
            config.extend(kind.to_be_bytes());
            config.extend([&[0, 16], &ip(PCSCF)[..]].concat());
        }
        let mut choice = choose(wire::ESP, &0x4444_5555u32.to_be_bytes(), self.quirk);
        if self.quirk == Quirk::WrongChildSuite {
            // Extended sequence numbers.
            *choice.last_mut().unwrap() = 1;
        }
        let narrow = narrow(LOCAL);
        let peers = if self.quirk == Quirk::NarrowSelector {
            narrow
        } else {
            wire::EVERYTHING
        };
        body.put(wire::CP, &[&config])
            .put(wire::SA, &[&choice])
            .put(wire::TSI, &[&beside(&narrow, v4, [192, 0, 2, 22])])
            .put(wire::TSR, &[&beside(&peers, v4, [192, 0, 2, 5])]);
        let (hash, cipher) = self.suite();
        let kind = match self.quirk {
            Quirk::Xcbc => Integrity::Xcbc,
            _ => Integrity::Hmac(hash),
        };
        let [seal, open] = s.child((kind, cipher), &[&self.nonces.concat()], false);
        self.children = vec![Child::new(0x4444_5555, self.child_spi, seal, open)];
    }
}

/// An SA_INIT answer.
fn clear(spi: [u64; 2], body: &Body) -> Vec<u8> {
    let mut out = Header {
        initiator: spi[0],
        responder: spi[1],
        next: body.first,
        exchange: wire::SA_INIT,
        flags: 0x20,
        id: 0,
    }
    .write();
    out.extend(&body.bytes);
    let size = out.len();
    wire::finish(&mut out, size);
    out
}

/// The same selectors, behind one of an IPv4 address if v4.
fn beside(selectors: &[u8], v4: bool, ip: [u8; 4]) -> Vec<u8> {
    if !v4 {
        return selectors.to_vec();
    }
    let mut out = vec![selectors[0] + 1, 0, 0, 0, 7, 0, 0, 16, 0, 0, 0xff, 0xff];
    out.extend([ip, ip].concat());
    out.extend(&selectors[4..]);
    out
}

/// The selector of one address.
fn narrow(address: &str) -> [u8; 44] {
    let ip = address.parse::<Ipv6Addr>().unwrap().octets();
    let mut out = wire::EVERYTHING;
    out[12..28].copy_from_slice(&ip);
    out[28..].copy_from_slice(&ip);
    out
}

fn choose(protocol: u8, spi: &[u8], quirk: Quirk) -> Vec<u8> {
    let (bits, integrity, prf) = match quirk {
        Quirk::Old => ([0, 128], 2, 2),
        Quirk::Xcbc if protocol == wire::ESP => ([1, 0], 5, 0),
        Quirk::Sha384 => ([1, 0], 13, 6),
        Quirk::Sha512 => ([1, 0], 14, 7),
        _ => ([1, 0], 12, 5),
    };
    let group = match quirk {
        Quirk::Group(id) => id,
        _ => 14,
    };
    let mut list = vec![
        [&[1, 0, 0, 12, 0x80, 14][..], &bits].concat(),
        vec![3, 0, 0, integrity],
    ];
    if protocol == wire::ISAKMP {
        list.extend([vec![2, 0, 0, prf], vec![4, 0, 0, group]]);
    } else {
        list.push(vec![5, 0, 0, 0]);
    }
    let mut out = vec![0, 0, 0, 0, 1, protocol, spi.len() as u8, list.len() as u8];
    out.extend(spi);
    for (i, t) in list.iter().enumerate() {
        let more = if i + 1 < list.len() { 3 } else { 0 };
        out.extend([more, 0, 0, 4 + t.len() as u8]);
        out.extend(t);
    }
    out[3] = out.len() as u8;
    out
}

/// Both networks behind one path: the ePDG, and the registrar which only sees
/// what leaves it.
pub struct Operator {
    pub gateway: Gateway,
    pub registrar: Registrar,
    offer: Box<dyn Socket>,
    esp: Box<dyn Socket>,
    reader: inner::Reader,
}

impl Operator {
    pub fn new(quirk: Quirk) -> Self {
        let (local, peer) = (LOCAL.parse().unwrap(), PCSCF.parse().unwrap());
        let (registrar, mut far) = Registrar::new(600_000);
        Self {
            gateway: Gateway::new(quirk),
            registrar,
            offer: far.offer(peer, local).unwrap(),
            esp: far.esp(peer, local).unwrap(),
            reader: inner::Reader::default(),
        }
    }

    pub fn poll(&mut self) {
        let (local, peer): (Ipv6Addr, Ipv6Addr) = (LOCAL.parse().unwrap(), PCSCF.parse().unwrap());
        self.gateway.poll();
        for packet in std::mem::take(&mut self.gateway.inner) {
            let Some(d) = self.reader.read(&packet, 1) else {
                continue;
            };
            assert_eq!((d.from, d.to), (local, peer));
            match d.next {
                17 => self.offer.send(&d.payload[8..]).unwrap(),
                50 => self.esp.send(&d.payload).unwrap(),
                _ => panic!("another protocol"),
            }
        }
        self.registrar.poll();
        let mut buffer = vec![0; 65_536];
        while let Ok(Some(n)) = self.offer.recv(&mut buffer) {
            let u = crate::esp::udp(peer, local, (5060, 5060), &buffer[..n]).unwrap();
            for p in inner::build((peer, local), 17, &u, 1) {
                self.gateway.inside(&p);
            }
        }
        while let Ok(Some(n)) = self.esp.recv(&mut buffer) {
            for p in inner::build((peer, local), 50, &buffer[..n], 2) {
                self.gateway.inside(&p);
            }
        }
    }
}

/// One SIM for both networks: they send different challenges.
pub struct Sim {
    pub card: Card,
    pub line: SimCard,
    last: bool,
}

impl Sim {
    pub fn new() -> Self {
        let mut card = Card::new();
        card.busy = 0;
        Self {
            card,
            line: SimCard::new(IMSI),
            last: false,
        }
    }
}

impl Default for Sim {
    fn default() -> Self {
        Self::new()
    }
}

impl Modem for Sim {
    fn submit(&mut self, query: &Query<'_>) -> std::result::Result<bool, Fault> {
        match query {
            Query::Challenge { rand, .. } => {
                self.last = rand[..] == unhex(RAND);
                if self.last {
                    self.card.submit(query)
                } else {
                    self.line.submit(query)
                }
            }
            Query::Identity => self.card.submit(query),
            _ => self.line.submit(query),
        }
    }
    fn reply(&mut self, reply: Reply) -> Option<Sensitive> {
        match reply {
            Reply::Challenge if !self.last => self.line.reply(reply),
            Reply::Cell => self.line.reply(reply),
            _ => self.card.reply(reply),
        }
    }
    fn equipment(&mut self) -> std::result::Result<Receipt, Fault> {
        self.line.equipment()
    }
    fn radio(&mut self) -> std::result::Result<RadioGeneration, EquipmentError> {
        self.line.radio()
    }
}

/// Test set 1 of TS 35.208 in the reply format of 0509.
pub struct Card {
    pub imsi: &'static str,
    pub auts: u8,
    pub dead: bool,
    pub busy: u8,
    pub queries: Vec<&'static str>,
    replies: [Option<Vec<u8>>; 3],
}

impl Default for Card {
    fn default() -> Self {
        Self::new()
    }
}

impl Card {
    pub fn new() -> Self {
        Self {
            imsi: IMSI,
            auts: 0,
            dead: false,
            busy: 1,
            queries: Vec::new(),
            replies: Default::default(),
        }
    }
}

impl Modem for Card {
    fn submit(&mut self, query: &Query<'_>) -> std::result::Result<bool, Fault> {
        if self.busy > 0 {
            self.busy -= 1;
            return Ok(false);
        }
        match query {
            Query::Identity => {
                self.queries.push("identity");
                let size = [self.imsi.len() as u8];
                self.replies[0] = Some([&size, self.imsi.as_bytes()].concat());
            }
            Query::Challenge { rand, autn } => {
                self.queries.push("challenge");
                assert_eq!(
                    (rand[..].to_vec(), autn[..].to_vec()),
                    (unhex(RAND), unhex(AUTN))
                );
                self.replies[Reply::Challenge as usize] = Some(if self.auts > 0 {
                    self.auts -= 1;
                    [&[2, 1, 14][..], &[0x5c; 14]].concat()
                } else {
                    let (res, ck, ik) = (unhex(RES), unhex(CK), unhex(IK));
                    [&[2, 0, 8][..], &res, &[16], &ck, &[16], &ik].concat()
                });
            }
            _ => panic!("a tunnel has no other modem query"),
        }
        Ok(true)
    }
    fn reply(&mut self, reply: Reply) -> Option<Sensitive> {
        if self.dead && reply == Reply::Challenge {
            return None;
        }
        self.replies[reply as usize].take().map(Sensitive::new)
    }
    fn equipment(&mut self) -> std::result::Result<Receipt, Fault> {
        Err(Fault::Missing)
    }
    fn radio(&mut self) -> std::result::Result<RadioGeneration, EquipmentError> {
        Err(EquipmentError::Unstable)
    }
}
