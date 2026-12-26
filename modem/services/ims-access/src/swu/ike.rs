// SPDX-License-Identifier: GPL-2.0-or-later
//! One IKEv2 SA to an ePDG as the initiator (RFC 7296, TS 33.402 §8), with
//! EAP-AKA and one CHILD_SA. Both are replaced before they get old, whoever
//! asks for it. No socket, clock or SIM is used here.
//!
//! The ePDG proves itself twice. Its first answer needs a certificate for
//! the name which was looked up, and a signature of this exchange. Nothing
//! which names the subscriber or uses the SIM comes before that, except on
//! explicit demand ([`Disclosure::AtOnce`]). Later its AUTH payload needs the
//! MSK of EAP-AKA, which only the home network can give it.
use super::{
    certificate::{Distrust, Proof, Trust},
    child::Child,
    eap::{Peer, Step},
    keys::{same, Lock},
    modp::{Group, Private},
    wire::{self, Body, Chain, Header, Suite},
};
use crate::{
    hash::{digest, Sha1},
    identity::Answer,
    secret::Sensitive,
    Entropy, Error, Result,
};
use std::{
    collections::VecDeque,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    rc::Rc,
};

const MS: u64 = 1_000_000;
/// 15.5 s in total for a peer which never answers.
const RETRY: [u64; 5] = [500 * MS, 1_000 * MS, 2_000 * MS, 4_000 * MS, 8_000 * MS];
/// The complete setup, including the SIM. The caller falls back afterwards.
const SETUP_NS: u64 = 30_000 * MS;
const CLOSE_NS: u64 = 1_500 * MS;
/// Replaced SAs are answered for as long as a peer may repeat a message.
const OLD_NS: u64 = 30_000 * MS;
/// Shorter than the usual limits of an ePDG, so that ours comes first.
const CHILD_LIFE_NS: u64 = 8 * 3_600_000 * MS;
const LIFE_NS: u64 = 16 * 3_600_000 * MS;
const NONCE: usize = 32;
const FRAGMENTS: usize = 32;
const PEERS: usize = 8;
/// Two cookies and another group.
const TRIES: u8 = 3;
const CERTIFICATES: usize = 8;

/// Why a path ended. No value of the exchange is part of it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum End {
    /// No answer in time, also after the tunnel was up.
    Silent,
    /// The access network or its socket is gone.
    Network,
    /// No common algorithm or group.
    Agreement,
    /// The SIM gave no usable answer, or the home network refused EAP.
    Subscriber,
    /// The ePDG did not prove the key of this EAP exchange.
    Untrusted,
    /// The ePDG has not proven its name. The SIM was not used.
    Certificate(Distrust),
    /// An error notification of RFC 7296 or TS 24.302 §8.1.2.
    Refused(u16),
    /// It asks for this Diffie-Hellman group, which the operator's settings
    /// do not name. This answer is not authentic, so nothing follows from it.
    Group(u16),
    /// An authenticated message which breaks the protocol.
    Protocol,
    /// No usable inner address or P-CSCF.
    Configuration,
    /// Only of [`super::Path::reach`]: the ePDG answers and has a common
    /// algorithm set. Nothing about a subscriber was sent.
    Reachable,
    /// Only of [`super::Path::inspect`]: the certificate is right as well.
    Certified,
    /// The ePDG deleted the SA.
    Released,
    /// This side closed it.
    Closed,
}

impl End {
    /// The name of a refusal in RFC 7296 §3.10.1 or TS 24.302 §8.1.2.2.
    pub fn reason(self) -> Option<&'static str> {
        let Self::Refused(code) = self else {
            return None;
        };
        Some(match code {
            7 => "invalid-syntax",
            14 => "no-proposal-chosen",
            24 => "authentication-failed",
            34 => "single-pair-required",
            35 => "no-additional-sas",
            36 => "internal-address-failure",
            37 => "failed-cp-required",
            38 => "ts-unacceptable",
            43 => "temporary-failure",
            8192 => "pdn-connection-rejection",
            8193 => "max-connection-reached",
            9000 => "non-3gpp-access-to-epc-not-allowed",
            9001 => "user-unknown",
            9002 => "no-apn-subscription",
            9003 => "authorization-rejected",
            9006 => "illegal-me",
            10500 => "network-failure",
            11001 => "rat-type-not-allowed",
            11005 => "imei-not-accepted",
            11011 => "plmn-not-allowed",
            11055 => "unauthenticated-emergency-not-supported",
            _ => return None,
        })
    }
}

/// When the permanent identity, which contains the IMSI, leaves the phone.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Disclosure {
    /// The first message only names the home network. The identity follows in
    /// EAP, to an ePDG which has proven its certificate.
    #[default]
    AfterCertificate,
    /// In the first IKE_AUTH, where anybody who answers for the ePDG can read
    /// it. Some networks need it to find the subscriber.
    AtOnce,
}

/// What proves that the ePDG belongs to the operator.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Basis {
    /// Its certificate, before the SIM is used.
    #[default]
    Certificate,
    /// EAP-AKA alone (RFC 5998): the SIM has checked the home network, and
    /// the last AUTH shows that the ePDG got the key of this exchange from
    /// there. Many operators have nothing else. It is weaker: anybody who
    /// gets such keys from the home network, for example its hotspot, could
    /// pretend to be the ePDG (RFC 5998 §6). A certificate which comes along
    /// is still looked at. Only with [`Disclosure::AtOnce`], as the identity
    /// goes to somebody who has proven nothing.
    Eap,
}

/// How far an attempt goes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Purpose {
    Reach,
    Inspect,
    Connect,
}

/// The IP versions which the bearer of an operator has.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Versions {
    /// Whatever the ePDG has. IPv6 is preferred if it gives both.
    #[default]
    Both,
    Four,
    Six,
}

/// The authenticated CFG_REPLY. It contains subscriber addresses. An IPv4 one
/// is written as ::ffff:a.b.c.d. All of them have the same version.
#[derive(Clone)]
pub struct Assignment {
    /// The ePDG has shown a certificate of its name, too.
    pub certified: bool,
    pub local: Ipv6Addr,
    pub pcscf: Vec<Ipv6Addr>,
}

pub(super) enum Event {
    /// To UDP port 500, or with the non-ESP marker to port 4500.
    Send {
        floated: bool,
        bytes: Vec<u8>,
    },
    Authenticate {
        rand: [u8; 16],
        autn: [u8; 16],
    },
    Up(Assignment, Box<Child>),
    /// A replacement, and whether it may carry our packets at once.
    Child(Box<Child>, bool),
    /// The child with this inbound SPI has no peer anymore.
    Retire(u32),
    Down(End),
}

pub(super) struct Settings {
    pub(super) purpose: Purpose,
    /// IDi, and the identity for EAP.
    pub(super) user: Sensitive,
    pub(super) identity: Sensitive,
    /// The access point name, sent as IDr (TS 24.302 §7.2.2.1), and whether
    /// as ID_KEY_ID instead of ID_FQDN.
    pub(super) apn: String,
    pub(super) opaque: bool,
    pub(super) versions: Versions,
    /// The numbers of P_CSCF_IP4_ADDRESS and P_CSCF_IP6_ADDRESS, or all known.
    pub(super) proxies: Option<(u16, u16)>,
    /// Not empty. The first one is tried first.
    pub(super) groups: Vec<Group>,
    pub(super) gateway: IpAddr,
    /// The name whose lookup gave the gateway.
    pub(super) name: String,
    pub(super) trust: Option<Rc<dyn Trust>>,
    pub(super) basis: Basis,
}

struct Protection {
    suite: Suite,
    seal: Lock,
    open: Lock,
    /// SK_d, and SK_pi or SK_pr of each side.
    derive: Sensitive,
    ours: Sensitive,
    theirs: Sensitive,
}

struct Pending {
    id: u32,
    bytes: Vec<u8>,
    tries: usize,
    next_ns: u64,
}

struct Fragments {
    id: u32,
    first: u8,
    parts: Vec<Option<Sensitive>>,
}

/// One IKE SA with its keys and both message windows.
struct Sa {
    ours: u64,
    theirs: u64,
    /// Whoever asked for this SA is its initiator, also after a rekeying.
    initiator: bool,
    protection: Option<Box<Protection>>,
    next_id: u32,
    peer_id: u32,
    answered: Option<Vec<u8>>,
    pending: Option<Pending>,
    fragments: Option<Fragments>,
}

/// The SPIs of one CHILD_SA. The last one of the list is the current one.
struct Pair {
    ours: u32,
    theirs: u32,
}

/// What the pending request is for, once the tunnel is up.
enum Work {
    /// A sign of life.
    Probe,
    Child(Box<Renewal>),
    Sa(Box<Renewal>),
    /// The deletion of a replaced child of ours.
    Retire(u32),
}

struct Renewal {
    nonce: [u8; NONCE],
    private: Option<Private>,
    spi: u64,
}

enum Phase {
    Idle,
    Init(Box<Private>),
    Eap(Box<Peer>),
    /// The AUTH payload of the ePDG has to be the MSK's.
    Prove(Sensitive),
    Up,
    Closing,
    Down,
}

pub(super) struct Ike {
    settings: Settings,
    phase: Phase,
    sa: Sa,
    /// A replaced SA, until its deletion is confirmed or this time.
    old: Option<(Sa, u64)>,
    work: Work,
    nonce: [u8; NONCE],
    peer_nonce: Vec<u8>,
    /// Both SA_INIT messages, as they were on the wire.
    first: [Vec<u8>; 2],
    /// Of the ePDG, to be repeated with every further SA_INIT.
    cookie: Option<Vec<u8>>,
    /// SA_INIT messages after the first one.
    tries: u8,
    /// The one of the last SA_INIT, which stays the one of this path.
    group: Group,
    /// The IDr body of the first protected answer, after its signature.
    responder: Option<Vec<u8>>,
    certified: bool,
    /// The payloads of the first protected answer.
    seen: String,
    /// The offered SPI, then all pairs.
    child: u32,
    children: Vec<Pair>,
    /// Ours and the remote traffic selectors, as they were granted.
    selectors: [Vec<u8>; 2],
    assignment: Option<Assignment>,
    /// A new key exchange for every child. Off after the ePDG refused it.
    fresh: bool,
    renew_ns: Option<u64>,
    rekey_ns: Option<u64>,
    limit_ns: Option<u64>,
    events: VecDeque<Event>,
}

const PAD: &[u8] = b"Key Pad for IKEv2";

impl Protection {
    /// AUTH from a shared secret (RFC 7296 §2.15 and §2.16).
    fn auth(&self, secret: &[u8], message: &[u8], nonce: &[u8], id: (&[u8], &[u8])) -> Sensitive {
        let prf = self.suite.prf;
        let id = prf.mac(id.0, &[id.1]);
        prf.mac(&prf.mac(secret, &[PAD]), &[message, nonce, &id])
    }

    /// All keys of an IKE SA (RFC 7296 §2.14). spis and nonces have the
    /// initiator's value first.
    fn new(
        suite: Suite,
        seed: &[u8],
        nonces: &[u8],
        spis: [u64; 2],
        initiator: bool,
    ) -> Result<Self> {
        let (n, a, e) = (suite.prf.size(), suite.integrity.size(), suite.cipher);
        let spis = spis.map(u64::to_be_bytes).concat();
        let all = suite.prf.plus(seed, &[nonces, &spis], 3 * n + 2 * (a + e));
        let mut rest = &all[..];
        let mut take = |size| {
            let (part, next) = rest.split_at(size);
            rest = next;
            part
        };
        let (d, ai, ar) = (take(n), take(a), take(a));
        let (ei, er, pi, pr) = (take(e), take(e), take(n), take(n));
        let lock = |e, a| Lock::new(e, suite.integrity, a);
        let (near, far) = if initiator {
            ((ei, ai, pi), (er, ar, pr))
        } else {
            ((er, ar, pr), (ei, ai, pi))
        };
        Ok(Self {
            suite,
            seal: lock(near.0, near.1)?,
            open: lock(far.0, far.1)?,
            derive: Sensitive::new(d.to_vec()),
            ours: Sensitive::new(near.2.to_vec()),
            theirs: Sensitive::new(far.2.to_vec()),
        })
    }

    /// The keys of a child (§2.17), outbound first. The initiator's direction
    /// is the first one, and encryption comes before integrity.
    fn child(&self, suite: Suite, seed: &[&[u8]], initiator: bool) -> Result<[Lock; 2]> {
        let (e, a) = (suite.cipher, suite.integrity.size());
        let all = self.suite.prf.plus(&self.derive, seed, 2 * (e + a));
        let lock = |part: &[u8]| Lock::new(&part[..e], suite.integrity, &part[e..]);
        let (first, second) = all.split_at(e + a);
        let (first, second) = (lock(first)?, lock(second)?);
        Ok(if initiator {
            [first, second]
        } else {
            [second, first]
        })
    }
}

impl Sa {
    fn new(ours: u64, theirs: u64, initiator: bool) -> Self {
        Self {
            ours,
            theirs,
            initiator,
            protection: None,
            next_id: 0,
            peer_id: 0,
            answered: None,
            pending: None,
            fragments: None,
        }
    }

    fn header(&self, exchange: u8, flags: u8, id: u32, next: u8) -> Header {
        let (initiator, responder, role) = if self.initiator {
            (self.ours, self.theirs, wire::INITIATOR)
        } else {
            (self.theirs, self.ours, 0)
        };
        Header {
            initiator,
            responder,
            next,
            exchange,
            flags: flags | role,
            id,
        }
    }

    /// True for a message of the peer on this SA.
    fn owns(&self, h: &Header) -> bool {
        let (ours, theirs) = if self.initiator {
            (h.initiator, h.responder)
        } else {
            (h.responder, h.initiator)
        };
        ours == self.ours
            && theirs == self.theirs
            && (h.flags & wire::INITIATOR == 0) == self.initiator
    }

    fn seal(
        &self,
        exchange: u8,
        flags: u8,
        id: u32,
        body: Body,
        entropy: &mut dyn Entropy,
    ) -> Result<Vec<u8>> {
        let p = self.protection.as_ref().ok_or(Error::Stale)?;
        let mut data = body.bytes;
        let size = (data.len() + 1).next_multiple_of(16);
        data.reserve_exact(size - data.len());
        let pad = size - data.len() - 1;
        data.resize(size - 1, 0);
        data.push(pad as u8);
        let payload = 4 + 16 + size + p.seal.tag();
        let mut out = self.header(exchange, flags, id, wire::SK).write();
        out.extend_from_slice(&[body.first, 0]);
        out.extend_from_slice(&(payload as u16).to_be_bytes());
        wire::finish(&mut out, wire::HEADER + payload);
        p.seal.seal(&mut out, Sensitive::new(data), entropy)?;
        Ok(out)
    }

    fn request(&mut self, bytes: Vec<u8>, now: u64) -> Event {
        self.pending = Some(Pending {
            id: self.next_id,
            bytes: bytes.clone(),
            tries: 0,
            next_ns: now.saturating_add(RETRY[0]),
        });
        self.next_id += 1;
        Event::Send {
            floated: self.protection.is_some(),
            bytes,
        }
    }

    fn exchange(
        &mut self,
        kind: u8,
        body: Body,
        now: u64,
        entropy: &mut dyn Entropy,
    ) -> Result<Event> {
        let bytes = self.seal(kind, 0, self.next_id, body, entropy)?;
        Ok(self.request(bytes, now))
    }

    /// Ok(None) if nothing is due, Err if the peer never answered.
    fn repeat(&mut self, now: u64) -> std::result::Result<Option<Event>, ()> {
        let Some(p) = self.pending.as_mut().filter(|p| now >= p.next_ns) else {
            return Ok(None);
        };
        p.tries += 1;
        p.next_ns = now.saturating_add(*RETRY.get(p.tries).ok_or(())?);
        Ok(Some(Event::Send {
            floated: self.protection.is_some(),
            bytes: p.bytes.clone(),
        }))
    }

    /// SK, or the last missing SKF of a message (RFC 7383 §2.6).
    fn unprotect(&mut self, h: &Header, bytes: &[u8]) -> Option<(u8, Sensitive)> {
        let p = self.protection.as_ref()?;
        let generic = bytes.get(wire::HEADER..wire::HEADER + 4)?;
        let size = usize::from(u16::from_be_bytes([generic[2], generic[3]]));
        // Both must be the last payload.
        if size != bytes.len() - wire::HEADER {
            return None;
        }
        let trim = |plain: Sensitive| {
            let pad = usize::from(*plain.last()?);
            let end = (plain.len() - 1).checked_sub(pad)?;
            Some(Sensitive::new(plain[..end].to_vec()))
        };
        match h.next {
            wire::SK => Some((generic[0], trim(p.open.open(bytes, wire::HEADER + 4)?)?)),
            wire::SKF => {
                let f = bytes.get(wire::HEADER + 4..wire::HEADER + 8)?;
                let number = usize::from(u16::from_be_bytes([f[0], f[1]]));
                let total = usize::from(u16::from_be_bytes([f[2], f[3]]));
                if !(1..=total).contains(&number) || total > FRAGMENTS {
                    return None;
                }
                let part = trim(p.open.open(bytes, wire::HEADER + 8)?)?;
                let old = self
                    .fragments
                    .take()
                    .filter(|x| x.id == h.id && x.parts.len() >= total);
                let mut all = match old {
                    Some(x) if x.parts.len() > total => {
                        self.fragments = Some(x);
                        return None;
                    }
                    Some(x) => x,
                    None => Fragments {
                        id: h.id,
                        first: 0,
                        parts: std::iter::repeat_with(|| None).take(total).collect(),
                    },
                };
                if number == 1 {
                    all.first = generic[0];
                }
                all.parts[number - 1] = Some(part);
                if all.parts.iter().any(Option::is_none) {
                    self.fragments = Some(all);
                    return None;
                }
                let parts: Vec<&[u8]> = all.parts.iter().flatten().map(|p| &p[..]).collect();
                Some((all.first, Sensitive::new(parts.concat())))
            }
            _ => None,
        }
    }
}

/// The IDi or IDr body: type, three reserved octets, value.
fn identity(kind: u8, value: &[u8]) -> Sensitive {
    Sensitive::new([&[kind, 0, 0, 0], value].concat())
}

/// Nearly the full time, never the same as that of other phones.
fn soon(life: u64, now: u64, entropy: &mut dyn Entropy) -> Option<u64> {
    let part = entropy.word().unwrap_or(0) % (life / 8);
    Some(now.saturating_add(life - part))
}

fn nonce(entropy: &mut dyn Entropy) -> Result<[u8; NONCE]> {
    let mut out = [0; NONCE];
    for part in out.as_chunks_mut::<8>().0 {
        *part = entropy.word()?.to_ne_bytes();
    }
    Ok(out)
}

/// SPI values up to 255 are reserved (RFC 4303 §2.1).
fn child_spi(entropy: &mut dyn Entropy) -> Result<u32> {
    Ok((entropy.word()? >> 32) as u32 | 0x100)
}

impl Ike {
    pub(super) fn new(settings: Settings, now: u64, entropy: &mut dyn Entropy) -> Result<Self> {
        let nonce = nonce(entropy)?;
        let ours = entropy.word()?;
        let child = child_spi(entropy)?;
        let group = *settings.groups.first().ok_or(Error::Agreement)?;
        let private = Box::new(Private::new(group, entropy)?);
        // A zero SPI marks a missing one.
        let mut this = Self {
            settings,
            phase: Phase::Idle,
            sa: Sa::new(ours | u64::from(ours == 0), 0, true),
            old: None,
            work: Work::Probe,
            nonce,
            peer_nonce: Vec::new(),
            first: [Vec::new(), Vec::new()],
            cookie: None,
            tries: 0,
            group,
            responder: None,
            certified: false,
            seen: String::new(),
            child,
            children: Vec::new(),
            selectors: [Vec::new(), Vec::new()],
            assignment: None,
            fresh: true,
            renew_ns: None,
            rekey_ns: None,
            limit_ns: Some(now.saturating_add(SETUP_NS)),
            events: VecDeque::new(),
        };
        this.first[0] = this.hello(&private, entropy.word()?);
        this.phase = Phase::Init(private);
        let hello = this.first[0].clone();
        this.events.push_back(this.sa.request(hello, now));
        Ok(this)
    }

    fn hello(&self, private: &Private, any: u64) -> Vec<u8> {
        let gateway = SocketAddr::new(self.settings.gateway, 500);
        let octets = match gateway.ip() {
            IpAddr::V4(a) => a.octets().to_vec(),
            IpAddr::V6(a) => a.octets().to_vec(),
        };
        let there = digest::<Sha1>(&[
            &self.sa.ours.to_be_bytes(),
            &[0; 8],
            &octets,
            &gateway.port().to_be_bytes(),
        ]);
        // There is no raw ESP here. A source hash which matches no address
        // makes the ePDG use UDP encapsulation in every network.
        let here = digest::<Sha1>(&[&any.to_be_bytes()]);
        let mut body = Body::new();
        if let Some(cookie) = &self.cookie {
            body.notify(wire::COOKIE, cookie);
        }
        body.put(
            wire::SA,
            &[&wire::offer(wire::ISAKMP, &[], &self.settings.groups)],
        )
        .put(wire::KE, &[&private.share()])
        .put(wire::NONCE, &[&self.nonce])
        .notify(wire::NAT_SOURCE, &here)
        .notify(wire::NAT_DESTINATION, &there)
        .notify(wire::FRAGMENTATION, &[])
        // RFC 7427: SHA2-256, SHA2-384 and SHA2-512 for its signature.
        .notify(wire::HASHES, &[0, 2, 0, 3, 0, 4]);
        let mut out = self.sa.header(wire::SA_INIT, 0, 0, body.first).write();
        out.extend_from_slice(&body.bytes);
        let size = out.len();
        wire::finish(&mut out, size);
        out
    }

    fn exchange(
        &mut self,
        kind: u8,
        body: Body,
        now: u64,
        entropy: &mut dyn Entropy,
    ) -> Result<()> {
        let event = self.sa.exchange(kind, body, now, entropy)?;
        self.events.push_back(event);
        Ok(())
    }

    fn end(&mut self, why: End) {
        if !matches!(self.phase, Phase::Down) {
            self.phase = Phase::Down;
            self.sa = Sa::new(0, 0, true);
            self.old = None;
            self.work = Work::Probe;
            self.assignment = None;
            (self.renew_ns, self.rekey_ns, self.limit_ns) = (None, None, None);
            self.events.push_back(Event::Down(why));
        }
    }

    pub(super) fn event(&mut self) -> Option<Event> {
        self.events.pop_front()
    }

    pub(super) fn deadline(&self) -> Option<u64> {
        let next = |sa: &Sa| sa.pending.as_ref().map(|p| p.next_ns);
        let old = self.old.as_ref();
        // A replacement waits for the only request which may be pending.
        let free = self.sa.pending.is_none();
        [
            self.limit_ns,
            next(&self.sa),
            old.map(|o| o.1),
            old.and_then(|o| next(&o.0)),
            self.renew_ns.filter(|_| free),
            self.rekey_ns.filter(|_| free),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    pub(super) fn poll(&mut self, now: u64, entropy: &mut dyn Entropy) {
        if self.limit_ns.is_some_and(|t| now >= t) {
            let closing = matches!(self.phase, Phase::Closing);
            return self.end(if closing { End::Closed } else { End::Silent });
        }
        if let Some((old, until)) = &mut self.old {
            match old.repeat(now) {
                Ok(event) if now < *until => self.events.extend(event),
                // The replacement does not depend on this farewell.
                _ => self.old = None,
            }
        }
        match self.sa.repeat(now) {
            Ok(event) => self.events.extend(event),
            Err(()) => return self.end(End::Silent),
        }
        if !matches!(self.phase, Phase::Up) || self.sa.pending.is_some() {
            return;
        }
        let result = if self.rekey_ns.is_some_and(|t| now >= t) && self.old.is_none() {
            self.rekey_ns = None;
            self.rekey(now, entropy)
        } else if self.renew_ns.is_some_and(|t| now >= t) {
            self.renew_ns = None;
            self.renew(now, entropy)
        } else {
            Ok(())
        };
        if result.is_err() {
            self.end(End::Protocol);
        }
    }

    /// Payload names and public numbers of the first protected answer.
    pub(super) fn seen(&self) -> &str {
        &self.seen
    }

    /// True if the selectors let this line send to an address, for media.
    pub(super) fn reaches(&self, peer: Ipv6Addr) -> bool {
        let [_, theirs] = &self.selectors;
        wire::covers(theirs, peer).unwrap_or(false)
    }

    /// Ask an idle peer for a sign of life. False if one is being awaited.
    pub(super) fn probe(&mut self, now: u64, entropy: &mut dyn Entropy) -> bool {
        if !matches!(self.phase, Phase::Up) || self.sa.pending.is_some() {
            return false;
        }
        self.work = Work::Probe;
        self.exchange(wire::INFORMATIONAL, Body::new(), now, entropy)
            .is_ok()
    }

    /// Delete the SA once. A lost answer only delays the end.
    pub(super) fn close(&mut self, now: u64, entropy: &mut dyn Entropy) {
        match self.phase {
            Phase::Closing | Phase::Down => {}
            // An unfinished setup has nothing the ePDG would keep for long.
            Phase::Up => {
                self.sa.pending = None;
                self.old = None;
                (self.renew_ns, self.rekey_ns) = (None, None);
                self.phase = Phase::Closing;
                self.limit_ns = Some(now.saturating_add(CLOSE_NS));
                let mut body = Body::new();
                body.put(wire::DELETE, &[&[wire::ISAKMP, 0, 0, 0]]);
                if self
                    .exchange(wire::INFORMATIONAL, body, now, entropy)
                    .is_err()
                {
                    self.end(End::Closed);
                }
            }
            _ => self.end(End::Closed),
        }
    }

    /// One message without its non-ESP marker. True if it is authentic. One
    /// which is not has no effect once the keys exist.
    pub(super) fn input(&mut self, bytes: &[u8], now: u64, entropy: &mut dyn Entropy) -> bool {
        let Some(h) = Header::parse(bytes) else {
            return false;
        };
        let answer = h.flags & wire::RESPONSE != 0;
        if matches!(self.phase, Phase::Init(_)) {
            if h.initiator == self.sa.ours
                && h.flags & wire::INITIATOR == 0
                && answer
                && h.exchange == wire::SA_INIT
                && h.id == 0
            {
                self.agreed(&h, bytes, now, entropy);
            }
            return false;
        }
        let (sa, old) = match &mut self.old {
            _ if self.sa.owns(&h) => (&mut self.sa, false),
            Some((sa, _)) if sa.owns(&h) => (sa, true),
            _ => return false,
        };
        if answer {
            if sa.pending.as_ref().is_none_or(|p| p.id != h.id) {
                return false;
            }
        } else if sa.peer_id.checked_sub(1) == Some(h.id) {
            // Repeat the answer only for a request which is authentic too.
            let known = h.next == wire::SK
                && sa
                    .protection
                    .as_ref()
                    .is_some_and(|p| p.open.open(bytes, wire::HEADER + 4).is_some());
            if let Some(bytes) = sa.answered.clone().filter(|_| known) {
                let floated = true;
                self.events.push_back(Event::Send { floated, bytes });
            }
            return known;
        } else if h.id != sa.peer_id {
            return false;
        }
        let Some((first, plain)) = sa.unprotect(&h, bytes) else {
            return false;
        };
        let result = if !answer {
            sa.peer_id += 1;
            self.serve(old, &h, (first, &plain), now, entropy)
        } else if old {
            // The replaced SA is deleted.
            self.old = None;
            Ok(())
        } else {
            sa.pending = None;
            self.response(first, &plain, now, entropy)
        };
        if let Err(why) = result {
            self.end(why);
        }
        true
    }

    /// The same exchange once more, still with message ID 0. Nothing about a
    /// subscriber is part of it.
    fn retry(
        &mut self,
        group: Option<Group>,
        now: u64,
        entropy: &mut dyn Entropy,
    ) -> std::result::Result<(), End> {
        let Phase::Init(private) = &self.phase else {
            return Err(End::Protocol);
        };
        if self.tries == TRIES || group == Some(private.group()) {
            return Err(End::Agreement);
        }
        self.tries += 1;
        let failed = |_| End::Protocol;
        if let Some(group) = group {
            let new = Private::new(group, entropy).map_err(failed)?;
            self.phase = Phase::Init(Box::new(new));
        }
        let Phase::Init(private) = &self.phase else {
            return Err(End::Protocol);
        };
        let hello = self.hello(private, entropy.word().map_err(failed)?);
        self.first[0] = hello.clone();
        self.sa.next_id = 0;
        self.events.push_back(self.sa.request(hello, now));
        Ok(())
    }

    /// The answer to SA_INIT has no protection. A forged one can end this
    /// attempt, but nothing derived from it survives the proof later.
    fn agreed(&mut self, h: &Header, bytes: &[u8], now: u64, entropy: &mut dyn Entropy) {
        match self.agree(h, bytes, now, entropy) {
            Ok(()) => {}
            Err(End::Protocol) if self.sa.protection.is_none() => {}
            Err(why) => self.end(why),
        }
    }

    fn agree(
        &mut self,
        h: &Header,
        bytes: &[u8],
        now: u64,
        entropy: &mut dyn Entropy,
    ) -> std::result::Result<(), End> {
        let (mut sa, mut share, mut nonce) = (None, None, None);
        for payload in Chain::new(h.next, &bytes[wire::HEADER..]) {
            match payload.map_err(|_| End::Protocol)? {
                (wire::SA, body) => sa = Some(body),
                (wire::KE, body) => share = Some(body),
                (wire::NONCE, body) => nonce = Some(body),
                (wire::NOTIFY, body) => {
                    let (kind, data) = wire::notification(body).map_err(|_| End::Protocol)?;
                    match kind {
                        wire::COOKIE if (1..=64).contains(&data.len()) => {
                            self.cookie = Some(data.to_vec());
                            return self.retry(None, now, entropy);
                        }
                        // It wants a key share of another group. Anybody in
                        // the Wi-Fi can say so, therefore only of one which
                        // was offered.
                        wire::INVALID_KE => {
                            let id = data.try_into().map_or(0, u16::from_be_bytes);
                            let known = self.settings.groups.iter().find(|g| **g as u16 == id);
                            let group = *known.ok_or(End::Group(id))?;
                            return self.retry(Some(group), now, entropy);
                        }
                        1..=16383 => return Err(End::Refused(kind)),
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        let (Some(sa), Some(share), Some(nonce)) = (sa, share, nonce) else {
            return Err(End::Protocol);
        };
        if h.responder == 0 || !(16..=256).contains(&nonce.len()) {
            return Err(End::Protocol);
        }
        let Phase::Init(private) = &self.phase else {
            return Err(End::Protocol);
        };
        self.group = private.group();
        let (suite, _) =
            wire::select(sa, wire::ISAKMP, Some(self.group)).map_err(|_| End::Agreement)?;
        let shared = private.agree(share).map_err(|_| End::Agreement)?;
        self.sa.theirs = h.responder;
        self.peer_nonce = nonce.to_vec();
        self.first[1] = bytes.to_vec();
        let nonces = [&self.nonce[..], nonce].concat();
        let seed = suite.prf.mac(&nonces, &[&shared[..]]);
        let spis = [self.sa.ours, self.sa.theirs];
        let protection =
            Protection::new(suite, &seed, &nonces, spis, true).map_err(|_| End::Agreement)?;
        self.sa.protection = Some(Box::new(protection));
        self.sa.pending = None;
        if self.settings.purpose == Purpose::Reach {
            return Err(End::Reachable);
        }
        self.introduce(now, entropy).map_err(|_| End::Protocol)
    }

    /// The first IKE_AUTH. The missing AUTH payload asks for EAP. The empty
    /// CERTREQ asks for an X.509 certificate of any issuer.
    fn introduce(&mut self, now: u64, entropy: &mut dyn Entropy) -> Result<()> {
        let peer = Peer::new(Sensitive::new(self.settings.identity.to_vec()));
        let offer = wire::offer(wire::ESP, &self.child.to_be_bytes(), &[]);
        let kind = if self.settings.opaque { 11 } else { 2 };
        let all = wire::everything(self.settings.versions);
        let config = wire::request(self.settings.versions, self.settings.proxies);
        let mut body = Body::new();
        body.put(wire::IDI, &[&identity(3, &self.settings.user)]);
        if self.settings.basis == Basis::Certificate {
            body.put(wire::CERTREQ, &[&[wire::X509]]);
        } else {
            body.notify(wire::EAP_ONLY, &[]);
        }
        body.put(wire::IDR, &[&identity(kind, self.settings.apn.as_bytes())])
            .put(wire::CP, &[&config])
            .put(wire::SA, &[&offer])
            .put(wire::TSI, &[&all])
            .put(wire::TSR, &[&all]);
        self.exchange(wire::IKE_AUTH, body, now, entropy)?;
        self.phase = Phase::Eap(Box::new(peer));
        Ok(())
    }

    fn response(
        &mut self,
        first: u8,
        plain: &[u8],
        now: u64,
        entropy: &mut dyn Entropy,
    ) -> std::result::Result<(), End> {
        match &self.phase {
            Phase::Eap(_) => self.authenticate(first, plain, now, entropy),
            Phase::Prove(_) => self.establish(first, plain, now, entropy),
            Phase::Up => match std::mem::replace(&mut self.work, Work::Probe) {
                // The answer to a probe is its own meaning.
                Work::Probe => Ok(()),
                Work::Child(r) => self.renewed(*r, first, plain, now, entropy),
                Work::Sa(r) => self.rekeyed(*r, first, plain, now, entropy),
                Work::Retire(spi) => {
                    self.retire(spi);
                    Ok(())
                }
            },
            Phase::Closing => Err(End::Closed),
            _ => Err(End::Protocol),
        }
    }

    fn authenticate(
        &mut self,
        first: u8,
        plain: &[u8],
        now: u64,
        entropy: &mut dyn Entropy,
    ) -> std::result::Result<(), End> {
        let (mut eap, mut id, mut auth) = (None, None, None);
        let mut chain = Vec::new();
        if self.responder.is_none() {
            // Also of a refusal: what comes with it can say more.
            self.seen = wire::outline(first, plain);
        }
        for payload in Chain::new(first, plain) {
            match payload.map_err(|_| End::Protocol)? {
                (wire::EAP, body) => eap = Some(body),
                (wire::IDR, body) => id = Some(body),
                (wire::AUTH, body) => auth = Some(body),
                (wire::CERT, [wire::X509, certificate @ ..]) => chain.push(certificate),
                (wire::NOTIFY, body) => {
                    let (kind, _) = wire::notification(body).map_err(|_| End::Protocol)?;
                    if kind < 16384 {
                        return Err(End::Refused(kind));
                    }
                }
                _ => {}
            }
        }
        if self.responder.is_none() {
            match self.certify(id, auth, &chain) {
                Ok(()) => self.certified = true,
                Err(End::Certificate(why)) if self.settings.basis == Basis::Eap => {
                    if why != Distrust::Missing {
                        self.seen += &format!(" certificate-{why:?}").to_lowercase();
                    }
                    self.responder = Some(id.ok_or(End::Protocol)?.to_vec());
                }
                Err(end) => return Err(end),
            }
        }
        let eap = eap.ok_or(End::Protocol)?;
        let Phase::Eap(peer) = &mut self.phase else {
            return Err(End::Protocol);
        };
        match peer.request(eap).map_err(|_| End::Subscriber)? {
            Step::Reply(reply) => {
                let mut body = Body::new();
                body.put(wire::EAP, &[&reply]);
                self.exchange(wire::IKE_AUTH, body, now, entropy)
                    .map_err(|_| End::Protocol)
            }
            Step::Authenticate { rand, autn } => {
                self.events.push_back(Event::Authenticate { rand, autn });
                Ok(())
            }
            Step::Success(master) => {
                let p = self.sa.protection.as_ref().ok_or(End::Protocol)?;
                let user = identity(3, &self.settings.user);
                let ours = p.auth(
                    &master[..],
                    &self.first[0],
                    &self.peer_nonce,
                    (&p.ours, &user),
                );
                let mut body = Body::new();
                body.put(wire::AUTH, &[&[2, 0, 0, 0], &ours]);
                self.exchange(wire::IKE_AUTH, body, now, entropy)
                    .map_err(|_| End::Protocol)?;
                self.phase = Phase::Prove(Sensitive::new(master.to_vec()));
                Ok(())
            }
        }
    }

    /// The signature of RFC 7296 §2.15 with the key of a certificate for the
    /// name which was looked up. IDr itself is only what gets signed, as an
    /// ePDG may repeat the access point name there.
    fn certify(
        &mut self,
        id: Option<&[u8]>,
        auth: Option<&[u8]>,
        chain: &[&[u8]],
    ) -> std::result::Result<(), End> {
        let missing = End::Certificate(Distrust::Missing);
        let (Some(id), Some([method, _, _, _, signature @ ..])) = (id, auth) else {
            return Err(missing);
        };
        let (Some(p), Some(trust)) = (&self.sa.protection, &self.settings.trust) else {
            return Err(missing);
        };
        if chain.is_empty() || chain.len() > CERTIFICATES {
            return Err(missing);
        }
        let mac = p.suite.prf.mac(&p.theirs, &[id]);
        let signed = [&self.first[1][..], &self.nonce, &mac].concat();
        trust
            .verify(&Proof {
                chain,
                name: &self.settings.name,
                method: *method,
                signed: &signed,
                signature,
            })
            .map_err(End::Certificate)?;
        self.responder = Some(id.to_vec());
        if self.settings.purpose == Purpose::Inspect {
            return Err(End::Certified);
        }
        Ok(())
    }

    /// Complete the challenge of the last [`Event::Authenticate`].
    pub(super) fn answer(&mut self, result: Result<Answer>, now: u64, entropy: &mut dyn Entropy) {
        let Phase::Eap(peer) = &mut self.phase else {
            return;
        };
        let Ok(reply) = peer.answer(result) else {
            return;
        };
        let mut body = Body::new();
        body.put(wire::EAP, &[&reply]);
        if self.exchange(wire::IKE_AUTH, body, now, entropy).is_err() {
            self.end(End::Protocol);
        }
    }

    fn establish(
        &mut self,
        first: u8,
        plain: &[u8],
        now: u64,
        entropy: &mut dyn Entropy,
    ) -> std::result::Result<(), End> {
        let (mut auth, mut sa, mut config, mut refused) = (None, None, None, None);
        let mut selectors = [None, None];
        for payload in Chain::new(first, plain) {
            match payload.map_err(|_| End::Protocol)? {
                (wire::AUTH, body) => auth = Some(body),
                (wire::SA, body) => sa = Some(body),
                (wire::CP, body) => config = Some(body),
                (wire::TSI, body) => selectors[0] = Some(body),
                (wire::TSR, body) => selectors[1] = Some(body),
                (wire::NOTIFY, body) => {
                    let (kind, _) = wire::notification(body).map_err(|_| End::Protocol)?;
                    if kind < 16384 {
                        refused = refused.or(Some(kind));
                    }
                }
                _ => {}
            }
        }
        let (p, Phase::Prove(master)) = (self.sa.protection.as_ref(), &self.phase) else {
            return Err(End::Protocol);
        };
        let p = p.ok_or(End::Protocol)?;
        let Some(auth) = auth else {
            return Err(refused.map_or(End::Untrusted, End::Refused));
        };
        let responder = self.responder.as_ref().ok_or(End::Protocol)?;
        let expected = p.auth(master, &self.first[1], &self.nonce, (&p.theirs, responder));
        // Method 2 is the shared key message integrity code.
        if !matches!(auth, [2, _, _, _, tag @ ..] if same(tag, &expected)) {
            return Err(End::Untrusted);
        }
        if let Some(kind) = refused {
            return Err(End::Refused(kind));
        }
        let (Some(sa), Some(config), [Some(ours), Some(theirs)]) = (sa, config, selectors) else {
            return Err(End::Configuration);
        };
        let (suite, spi) = wire::select(sa, wire::ESP, None).map_err(|_| End::Agreement)?;
        let remote = remote(spi)?;
        let mut assignment =
            assignment(config, self.settings.proxies).map_err(|_| End::Configuration)?;
        assignment.certified = self.certified;
        if !granted(&assignment, ours, theirs)? {
            return Err(End::Configuration);
        }
        let nonces = [&self.nonce[..], &self.peer_nonce];
        let [seal, open] = p.child(suite, &nonces, true).map_err(|_| End::Agreement)?;
        let child = Box::new(Child::new(self.child, remote, seal, open));
        self.selectors = [ours.to_vec(), theirs.to_vec()];
        self.children.push(Pair {
            ours: self.child,
            theirs: remote,
        });
        self.phase = Phase::Up;
        self.limit_ns = None;
        self.renew_ns = soon(CHILD_LIFE_NS, now, entropy);
        self.rekey_ns = soon(LIFE_NS, now, entropy);
        self.first = [Vec::new(), Vec::new()];
        self.assignment = Some(assignment.clone());
        self.events.push_back(Event::Up(assignment, child));
        Ok(())
    }

    /// Replace the CHILD_SA (RFC 7296 §1.3.3).
    fn renew(&mut self, now: u64, entropy: &mut dyn Entropy) -> Result<()> {
        let old = self.children.last().ok_or(Error::Stale)?.ours;
        let (nonce, spi) = (nonce(entropy)?, child_spi(entropy)?);
        let private = self
            .fresh
            .then(|| Private::new(self.group, entropy))
            .transpose()?;
        let spi_bytes = spi.to_be_bytes();
        let group = private.as_ref().map(Private::group);
        let offer = wire::offer(wire::ESP, &spi_bytes, group.as_slice());
        let mut body = Body::new();
        body.put(
            wire::NOTIFY,
            &[
                &[wire::ESP, 4],
                &wire::REKEY_SA.to_be_bytes(),
                &old.to_be_bytes(),
            ],
        )
        .put(wire::SA, &[&offer])
        .put(wire::NONCE, &[&nonce]);
        if let Some(private) = &private {
            body.put(wire::KE, &[&private.share()]);
        }
        body.put(wire::TSI, &[&self.selectors[0]])
            .put(wire::TSR, &[&self.selectors[1]]);
        self.exchange(wire::CREATE_CHILD, body, now, entropy)?;
        self.work = Work::Child(Box::new(Renewal {
            nonce,
            private,
            spi: spi.into(),
        }));
        Ok(())
    }

    /// Replace the IKE SA (§1.3.2). The children stay.
    fn rekey(&mut self, now: u64, entropy: &mut dyn Entropy) -> Result<()> {
        let (nonce, spi) = (nonce(entropy)?, entropy.word()?.max(1));
        let private = Private::new(self.group, entropy)?;
        let offer = wire::offer(wire::ISAKMP, &spi.to_be_bytes(), &[self.group]);
        let mut body = Body::new();
        body.put(wire::SA, &[&offer])
            .put(wire::NONCE, &[&nonce])
            .put(wire::KE, &[&private.share()]);
        self.exchange(wire::CREATE_CHILD, body, now, entropy)?;
        self.work = Work::Sa(Box::new(Renewal {
            nonce,
            private: Some(private),
            spi,
        }));
        Ok(())
    }

    /// The answer to [`Self::renew`]. A refusal leaves the old child in use.
    fn renewed(
        &mut self,
        mine: Renewal,
        first: u8,
        plain: &[u8],
        now: u64,
        entropy: &mut dyn Entropy,
    ) -> std::result::Result<(), End> {
        let c = Creation::parse(first, plain)?;
        match c.refused {
            None => {}
            Some(wire::TEMPORARY_FAILURE) => {
                self.renew_ns = again(now, entropy);
                return Ok(());
            }
            // No key exchange, or not this group: once more without one.
            Some(wire::NO_PROPOSAL | wire::INVALID_KE) if mine.private.is_some() => {
                self.fresh = false;
                return self.renew(now, entropy).map_err(|_| End::Protocol);
            }
            Some(wire::CHILD_NOT_FOUND) => return Err(End::Released),
            Some(_) => return Ok(()),
        }
        let (Some(sa), Some(theirs), [Some(near), Some(far)]) = (c.sa, c.nonce, c.selectors) else {
            return Err(End::Protocol);
        };
        let (suite, spi) = wire::select(sa, wire::ESP, mine.private.as_ref().map(Private::group))
            .map_err(|_| End::Agreement)?;
        let remote = remote(spi)?;
        let assignment = self.assignment.as_ref().ok_or(End::Protocol)?;
        if !granted(assignment, near, far)? {
            return Err(End::Configuration);
        }
        let shared = match &mine.private {
            Some(private) => Some(c.agree(private)?),
            None => None,
        };
        let shared = shared.as_ref().map_or(&[][..], |s| &s[..]);
        let p = self.sa.protection.as_ref().ok_or(End::Protocol)?;
        let [seal, open] = p
            .child(suite, &[shared, &mine.nonce, theirs], true)
            .map_err(|_| End::Agreement)?;
        let ours = mine.spi as u32;
        let old = self.children.last().ok_or(End::Protocol)?.ours;
        self.children.push(Pair {
            ours,
            theirs: remote,
        });
        let child = Box::new(Child::new(ours, remote, seal, open));
        self.events.push_back(Event::Child(child, true));
        self.renew_ns = soon(CHILD_LIFE_NS, now, entropy);
        // Whoever replaced a child also deletes the old one (§2.8).
        let mut body = Body::new();
        body.put(wire::DELETE, &[&[wire::ESP, 4, 0, 1], &old.to_be_bytes()]);
        self.exchange(wire::INFORMATIONAL, body, now, entropy)
            .map_err(|_| End::Protocol)?;
        self.work = Work::Retire(old);
        Ok(())
    }

    /// The answer to [`Self::rekey`].
    fn rekeyed(
        &mut self,
        mine: Renewal,
        first: u8,
        plain: &[u8],
        now: u64,
        entropy: &mut dyn Entropy,
    ) -> std::result::Result<(), End> {
        let c = Creation::parse(first, plain)?;
        match c.refused {
            None => {}
            Some(wire::TEMPORARY_FAILURE) => {
                self.rekey_ns = again(now, entropy);
                return Ok(());
            }
            // The ePDG replaces or deletes it when it wants to.
            Some(_) => return Ok(()),
        }
        let (Some(sa), Some(theirs), Some(private)) = (c.sa, c.nonce, &mine.private) else {
            return Err(End::Protocol);
        };
        let (suite, spi) =
            wire::select(sa, wire::ISAKMP, Some(private.group())).map_err(|_| End::Agreement)?;
        let peer = spi.try_into().map_or(0, u64::from_be_bytes);
        if peer == 0 {
            return Err(End::Protocol);
        }
        let shared = c.agree(private)?;
        let nonces = [&mine.nonce[..], theirs].concat();
        let mut new = Sa::new(mine.spi, peer, true);
        new.protection = Some(Box::new(self.next(
            suite,
            &shared,
            &nonces,
            [mine.spi, peer],
            true,
        )?));
        self.replace(new, now, entropy);
        let mut body = Body::new();
        body.put(wire::DELETE, &[&[wire::ISAKMP, 0, 0, 0]]);
        if let Some((old, _)) = &mut self.old {
            let event = old
                .exchange(wire::INFORMATIONAL, body, now, entropy)
                .map_err(|_| End::Protocol)?;
            self.events.push_back(event);
        }
        Ok(())
    }

    /// RFC 7296 §2.18: SK_d and the PRF of the old SA give the new seed.
    fn next(
        &self,
        suite: Suite,
        shared: &[u8],
        nonces: &[u8],
        spis: [u64; 2],
        initiator: bool,
    ) -> std::result::Result<Protection, End> {
        let p = self.sa.protection.as_ref().ok_or(End::Protocol)?;
        let seed = p.suite.prf.mac(&p.derive, &[shared, nonces]);
        Protection::new(suite, &seed, nonces, spis, initiator).map_err(|_| End::Agreement)
    }

    fn replace(&mut self, new: Sa, now: u64, entropy: &mut dyn Entropy) {
        let old = std::mem::replace(&mut self.sa, new);
        self.old = Some((old, now.saturating_add(OLD_NS)));
        self.rekey_ns = soon(LIFE_NS, now, entropy);
    }

    fn retire(&mut self, spi: u32) {
        let before = self.children.len();
        self.children.retain(|c| c.ours != spi);
        if self.children.len() != before {
            self.events.push_back(Event::Retire(spi));
        }
    }

    /// A request of the ePDG. An empty one only asks whether we are alive.
    fn serve(
        &mut self,
        old: bool,
        h: &Header,
        (first, plain): (u8, &[u8]),
        now: u64,
        entropy: &mut dyn Entropy,
    ) -> std::result::Result<(), End> {
        let (mut body, mut gone, mut new) = (Body::new(), false, None);
        match h.exchange {
            wire::INFORMATIONAL => {
                let mut lost = Vec::new();
                for payload in Chain::new(first, plain) {
                    let (wire::DELETE, delete) = payload.map_err(|_| End::Protocol)? else {
                        continue;
                    };
                    match delete {
                        [wire::ISAKMP, 0, 0, 0] => gone = true,
                        [wire::ESP, 4, _, _, spis @ ..] => {
                            for spi in spis.as_chunks::<4>().0 {
                                let spi = u32::from_be_bytes(*spi);
                                let pair = self.children.iter().find(|c| c.theirs == spi);
                                lost.extend(pair.map(|c| c.ours));
                            }
                        }
                        _ => {}
                    }
                }
                if !lost.is_empty() {
                    let spis: Vec<u8> = lost.iter().flat_map(|s| s.to_be_bytes()).collect();
                    body.put(wire::DELETE, &[&[wire::ESP, 4, 0, lost.len() as u8], &spis]);
                }
                lost.into_iter().for_each(|spi| self.retire(spi));
            }
            wire::CREATE_CHILD if old => {
                body.notify(wire::TEMPORARY_FAILURE, &[]);
            }
            wire::CREATE_CHILD => (body, new) = self.create(first, plain, now, entropy)?,
            _ => return Err(End::Protocol),
        }
        let sa = match &mut self.old {
            Some((sa, _)) if old => sa,
            _ => &mut self.sa,
        };
        let answer = sa
            .seal(h.exchange, wire::RESPONSE, h.id, body, entropy)
            .map_err(|_| End::Protocol)?;
        sa.answered = Some(answer.clone());
        self.events.push_back(Event::Send {
            floated: true,
            bytes: answer,
        });
        if let Some(new) = new {
            self.replace(new, now, entropy);
        }
        if old && gone {
            // It has been replaced, and this was its end.
            self.old = None;
        } else if gone || (matches!(self.phase, Phase::Up) && self.children.is_empty()) {
            return Err(End::Released);
        }
        Ok(())
    }

    /// CREATE_CHILD_SA of the ePDG: only a replacement of what exists. The
    /// result is the answer, and a new IKE SA if that was the subject.
    fn create(
        &mut self,
        first: u8,
        plain: &[u8],
        now: u64,
        entropy: &mut dyn Entropy,
    ) -> std::result::Result<(Body, Option<Sa>), End> {
        let refuse = |kind: u16, data: &[u8]| {
            let mut body = Body::new();
            body.notify(kind, data);
            Ok((body, None))
        };
        let c = Creation::parse(first, plain)?;
        // Of two replacements at the same time none may win by accident. The
        // ePDG completes ours, or both try again at different times.
        if !matches!(self.phase, Phase::Up)
            || self.old.is_some()
            || matches!(self.work, Work::Child(_) | Work::Sa(_)) && self.sa.pending.is_some()
        {
            return refuse(wire::TEMPORARY_FAILURE, &[]);
        }
        let (Some(sa), Some(theirs)) = (c.sa, c.nonce) else {
            return refuse(wire::INVALID_SYNTAX, &[]);
        };
        let ike = sa.get(5) == Some(&wire::ISAKMP);
        let pair = self.children.last().ok_or(End::Protocol)?;
        if !ike {
            match c.rekey {
                None => return refuse(wire::NO_ADDITIONAL_SAS, &[]),
                Some(spi) if spi != pair.theirs.to_be_bytes() => {
                    return refuse(wire::CHILD_NOT_FOUND, &[])
                }
                Some(_) => {}
            }
        }
        let protocol = if ike { wire::ISAKMP } else { wire::ESP };
        let Some(chosen) = wire::choose(sa, protocol, c.share, &self.settings.groups) else {
            return refuse(wire::NO_PROPOSAL, &[]);
        };
        let failed = |_| End::Protocol;
        let mine = nonce(entropy).map_err(failed)?;
        let mut answer = Body::new();
        let private = if let Some(group) = chosen.group {
            let private = Private::new(group, entropy).map_err(failed)?;
            // Its guess of the group was another one. It asks again.
            let Ok(shared) = c.agree(&private) else {
                return refuse(wire::INVALID_KE, &(group as u16).to_be_bytes());
            };
            Some((private, shared))
        } else {
            None
        };
        let shared = private.as_ref().map_or(&[][..], |p| &p.1[..]);
        let nonces = [theirs, &mine].concat();
        if ike {
            let peer = chosen.spi.try_into().map_or(0, u64::from_be_bytes);
            if peer == 0 {
                return refuse(wire::INVALID_SYNTAX, &[]);
            }
            let ours = entropy.word().map_err(failed)?.max(1);
            let mut new = Sa::new(ours, peer, false);
            let keys = self.next(chosen.suite, shared, &nonces, [peer, ours], false)?;
            new.protection = Some(Box::new(keys));
            answer
                .put(wire::SA, &[&chosen.answer(protocol, &ours.to_be_bytes())])
                .put(wire::NONCE, &[&mine]);
            if let Some((private, _)) = &private {
                answer.put(wire::KE, &[&private.share()]);
            }
            return Ok((answer, Some(new)));
        }
        let assignment = self.assignment.as_ref().ok_or(End::Protocol)?;
        // The ePDG asks here, so its own selector is the first one.
        let [Some(far), Some(near)] = c.selectors else {
            return refuse(wire::INVALID_SYNTAX, &[]);
        };
        if !granted(assignment, near, far).unwrap_or(false) {
            return refuse(wire::TS_UNACCEPTABLE, &[]);
        }
        let Ok(remote) = remote(chosen.spi) else {
            return refuse(wire::INVALID_SYNTAX, &[]);
        };
        let ours = child_spi(entropy).map_err(failed)?;
        let p = self.sa.protection.as_ref().ok_or(End::Protocol)?;
        let [seal, open] = p
            .child(chosen.suite, &[shared, &nonces], false)
            .map_err(|_| End::Agreement)?;
        answer
            .put(wire::SA, &[&chosen.answer(protocol, &ours.to_be_bytes())])
            .put(wire::NONCE, &[&mine]);
        if let Some((private, _)) = &private {
            answer.put(wire::KE, &[&private.share()]);
        }
        answer.put(wire::TSI, &[far]).put(wire::TSR, &[near]);
        self.children.push(Pair {
            ours,
            theirs: remote,
        });
        // It may not have our answer yet, so the old child still sends.
        let child = Box::new(Child::new(ours, remote, seal, open));
        self.events.push_back(Event::Child(child, false));
        self.renew_ns = soon(CHILD_LIFE_NS, now, entropy);
        Ok((answer, None))
    }
}

/// After a temporary refusal, at a time which the other side does not share.
fn again(now: u64, entropy: &mut dyn Entropy) -> Option<u64> {
    let part = entropy.word().unwrap_or(0) % (20_000 * MS);
    Some(now.saturating_add(10_000 * MS + part))
}

/// The payloads of CREATE_CHILD_SA, in either direction.
#[derive(Default)]
struct Creation<'a> {
    sa: Option<&'a [u8]>,
    nonce: Option<&'a [u8]>,
    share: Option<&'a [u8]>,
    selectors: [Option<&'a [u8]>; 2],
    /// The SPI of the child to replace.
    rekey: Option<&'a [u8]>,
    refused: Option<u16>,
}

impl<'a> Creation<'a> {
    fn parse(first: u8, plain: &'a [u8]) -> std::result::Result<Self, End> {
        let mut out = Self::default();
        for payload in Chain::new(first, plain) {
            match payload.map_err(|_| End::Protocol)? {
                (wire::SA, body) => out.sa = Some(body),
                (wire::NONCE, body) if (16..=256).contains(&body.len()) => out.nonce = Some(body),
                (wire::KE, body) => out.share = Some(body),
                (wire::TSI, body) => out.selectors[0] = Some(body),
                (wire::TSR, body) => out.selectors[1] = Some(body),
                (wire::NOTIFY, body) => {
                    let (kind, _) = wire::notification(body).map_err(|_| End::Protocol)?;
                    if kind == wire::REKEY_SA && body[..2] == [wire::ESP, 4] {
                        out.rekey = body.get(4..8);
                    } else if kind < 16384 {
                        out.refused = out.refused.or(Some(kind));
                    }
                }
                _ => {}
            }
        }
        Ok(out)
    }

    fn agree(&self, private: &Private) -> std::result::Result<Sensitive, End> {
        let share = self.share.ok_or(End::Protocol)?;
        private.agree(share).map_err(|_| End::Agreement)
    }
}

fn remote(spi: &[u8]) -> std::result::Result<u32, End> {
    match spi.try_into().map_or(0, u32::from_be_bytes) {
        0..256 => Err(End::Protocol),
        spi => Ok(spi),
    }
}

/// True if these selectors let the line reach each of its proxies.
fn granted(a: &Assignment, ours: &[u8], theirs: &[u8]) -> std::result::Result<bool, End> {
    let covers = |body, ip| wire::covers(body, ip).map_err(|_| End::Protocol);
    let mut all = covers(ours, a.local)?;
    for peer in &a.pcscf {
        all &= covers(theirs, *peer)?;
    }
    Ok(all)
}

/// One unicast address and at least one distinct P-CSCF of the same version.
fn assignment(body: &[u8], proxies: Option<(u16, u16)>) -> Result<Assignment> {
    let proxy = |kind| wire::proxy(kind) || proxies.is_some_and(|p| kind == p.0 || kind == p.1);
    let six = |ip: Ipv6Addr| {
        !(ip.is_unspecified()
            || ip.is_loopback()
            || ip.is_multicast()
            || ip.is_unicast_link_local()
            || ip.to_ipv4().is_some())
    };
    let four = |ip: Ipv4Addr| {
        !(ip.octets()[0] == 0
            || ip.is_loopback()
            || ip.is_multicast()
            || ip.is_link_local()
            || ip.octets()[0] >= 240)
    };
    // IPv6 first, then IPv4: the address of this line and its proxies.
    let mut found = [(None, Vec::new()), (None, Vec::new())];
    for attribute in wire::configuration(body)? {
        let (kind, value) = attribute?;
        let ip = match (kind, value) {
            (wire::IP6_ADDRESS, [ip @ .., 1..=128]) => (ip.len() == 16).then_some(ip),
            (wire::IP4_ADDRESS, ip) => (ip.len() == 4).then_some(ip),
            // Either version under one number, so the size decides.
            _ if proxy(kind) => Some(value),
            (wire::IP6_ADDRESS, _) => None,
            _ => continue,
        };
        let ip = ip.ok_or(Error::Refused)?;
        let (version, ip) = if let Ok(ip) = <[u8; 4]>::try_from(ip) {
            let ip = Ipv4Addr::from(ip);
            (1, four(ip).then(|| ip.to_ipv6_mapped()))
        } else {
            let ip = <[u8; 16]>::try_from(ip).map_err(|_| Error::Refused)?;
            (0, Some(Ipv6Addr::from(ip)).filter(|ip| six(*ip)))
        };
        // Some send 0.0.0.0 for the version which they do not have.
        let Some(ip) = ip else { continue };
        let (local, pcscf) = &mut found[version];
        if proxy(kind) {
            if !pcscf.contains(&ip) {
                pcscf.push(ip);
            }
        } else if local.replace(ip).is_some() {
            return Err(Error::Refused);
        }
    }
    let usable = |(local, pcscf): (Option<Ipv6Addr>, Vec<Ipv6Addr>)| {
        let local = local?;
        // An interface identifier of zero is a prefix, not an address.
        let prefix = local.octets()[8..] == [0; 8];
        let good = !prefix && (1..=PEERS).contains(&pcscf.len()) && !pcscf.contains(&local);
        good.then_some(Assignment {
            certified: false,
            local,
            pcscf,
        })
    };
    let [new, old] = found;
    usable(new).or_else(|| usable(old)).ok_or(Error::Refused)
}

/// The realm of the home network (TS 23.003 §19.2). home is MCC and MNC with
/// its exact length, from the SIM's own files.
fn realm(home: &str) -> Result<String> {
    if !matches!(home.len(), 5 | 6) || !home.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Error::Identity);
    }
    let (mcc, mnc) = home.split_at(3);
    Ok(format!("nai.epc.mnc{mnc:0>3}.mcc{mcc}.3gppnetwork.org"))
}

/// Names the network and nobody in it (RFC 7542 §2.4).
pub(super) fn anonymous(home: &str) -> Result<Sensitive> {
    Ok(format!("anonymous@{}", realm(home)?).into())
}

/// The permanent NAI of TS 23.003 §19.3.2 for EAP-AKA.
pub(super) fn permanent(home: &str, imsi: &str) -> Result<Sensitive> {
    let realm = realm(home)?;
    if !imsi.starts_with(home)
        || !(6..=15).contains(&imsi.len())
        || !imsi.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(Error::Identity);
    }
    Ok(format!("0{imsi}@{realm}").into())
}
