// SPDX-License-Identifier: GPL-2.0-or-later
//! IKEv2 payloads (RFC 7296 §3), only the ones of one initiator with one
//! CHILD_SA. Parsing never allocates by a length field of the peer.
use super::{
    ike::Versions,
    keys::{Hmac, Integrity},
    modp::Group,
};
use crate::{Error, Result};

pub(super) const HEADER: usize = 28;
pub(super) const SA: u8 = 33;
pub(super) const KE: u8 = 34;
pub(super) const IDI: u8 = 35;
pub(super) const IDR: u8 = 36;
pub(super) const CERT: u8 = 37;
pub(super) const CERTREQ: u8 = 38;
pub(super) const AUTH: u8 = 39;
pub(super) const NONCE: u8 = 40;
pub(super) const NOTIFY: u8 = 41;
pub(super) const DELETE: u8 = 42;
pub(super) const TSI: u8 = 44;
pub(super) const TSR: u8 = 45;
pub(super) const SK: u8 = 46;
pub(super) const CP: u8 = 47;
pub(super) const EAP: u8 = 48;
pub(super) const SKF: u8 = 53;

pub(super) const SA_INIT: u8 = 34;
pub(super) const IKE_AUTH: u8 = 35;
pub(super) const CREATE_CHILD: u8 = 36;
pub(super) const INFORMATIONAL: u8 = 37;

pub(super) const INITIATOR: u8 = 0x08;
pub(super) const RESPONSE: u8 = 0x20;

/// Certificate encoding: X.509, for signatures.
pub(super) const X509: u8 = 4;

pub(super) const INVALID_SYNTAX: u16 = 7;
pub(super) const NO_PROPOSAL: u16 = 14;
pub(super) const INVALID_KE: u16 = 17;
pub(super) const NO_ADDITIONAL_SAS: u16 = 35;
pub(super) const TS_UNACCEPTABLE: u16 = 38;
pub(super) const TEMPORARY_FAILURE: u16 = 43;
pub(super) const CHILD_NOT_FOUND: u16 = 44;
pub(super) const NAT_SOURCE: u16 = 16388;
pub(super) const NAT_DESTINATION: u16 = 16389;
pub(super) const COOKIE: u16 = 16390;
pub(super) const REKEY_SA: u16 = 16393;
/// RFC 5998: the EAP method may be the only proof of the ePDG.
pub(super) const EAP_ONLY: u16 = 16417;
pub(super) const FRAGMENTATION: u16 = 16430;
pub(super) const HASHES: u16 = 16431;

pub(super) const ISAKMP: u8 = 1;
pub(super) const ESP: u8 = 3;

pub(super) const IP4_ADDRESS: u16 = 1;
pub(super) const IP6_ADDRESS: u16 = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Header {
    pub(super) initiator: u64,
    pub(super) responder: u64,
    pub(super) next: u8,
    pub(super) exchange: u8,
    pub(super) flags: u8,
    pub(super) id: u32,
}

impl Header {
    pub(super) fn parse(packet: &[u8]) -> Option<Self> {
        let head = packet.first_chunk::<HEADER>()?;
        let word =
            |at: usize| u32::from_be_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
        let long = |at| u64::from(word(at)) << 32 | u64::from(word(at + 4));
        // Minor versions are ignored, a longer datagram is not.
        (head[17] >> 4 == 2 && word(24) as usize == packet.len()).then(|| Self {
            initiator: long(0),
            responder: long(8),
            next: head[16],
            exchange: head[18],
            flags: head[19],
            id: word(20),
        })
    }

    /// The length is written by [`finish`].
    pub(super) fn write(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(1024);
        out.extend_from_slice(&self.initiator.to_be_bytes());
        out.extend_from_slice(&self.responder.to_be_bytes());
        out.extend_from_slice(&[self.next, 0x20, self.exchange, self.flags]);
        out.extend_from_slice(&self.id.to_be_bytes());
        out.extend_from_slice(&[0; 4]);
        out
    }
}

pub(super) fn finish(message: &mut [u8], size: usize) {
    message[24..28].copy_from_slice(&(size as u32).to_be_bytes());
}

/// A payload chain with its generic headers.
pub(super) struct Body {
    pub(super) first: u8,
    last: Option<usize>,
    pub(super) bytes: Vec<u8>,
}

impl Body {
    pub(super) fn new() -> Self {
        Self {
            first: 0,
            last: None,
            // Identities are in here. Do not leave copies by growing.
            bytes: Vec::with_capacity(1500),
        }
    }
    pub(super) fn put(&mut self, kind: u8, parts: &[&[u8]]) -> &mut Self {
        match self.last {
            None => self.first = kind,
            Some(at) => self.bytes[at] = kind,
        }
        self.last = Some(self.bytes.len());
        let size = 4 + parts.iter().map(|p| p.len()).sum::<usize>();
        self.bytes.extend_from_slice(&[0, 0]);
        self.bytes.extend_from_slice(&(size as u16).to_be_bytes());
        for part in parts {
            self.bytes.extend_from_slice(part);
        }
        self
    }
    pub(super) fn notify(&mut self, kind: u16, data: &[u8]) -> &mut Self {
        self.put(NOTIFY, &[&[0, 0], &kind.to_be_bytes(), data])
    }
}

pub(super) struct Chain<'a> {
    next: u8,
    rest: &'a [u8],
}

impl<'a> Chain<'a> {
    pub(super) fn new(next: u8, rest: &'a [u8]) -> Self {
        Self { next, rest }
    }
}

impl<'a> Iterator for Chain<'a> {
    type Item = Result<(u8, &'a [u8])>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.next == 0 {
            return (!std::mem::take(&mut self.rest).is_empty()).then_some(Err(Error::Refused));
        }
        let kind = std::mem::take(&mut self.next);
        let Some((payload, rest)) = self.rest.first_chunk::<4>().and_then(|h| {
            let size = usize::from(u16::from_be_bytes([h[2], h[3]]));
            self.rest.split_at_checked(size).filter(|_| size >= 4)
        }) else {
            self.rest = &[];
            return Some(Err(Error::Refused));
        };
        // RFC 7296 §2.5: only an unknown critical payload is an error.
        if payload[1] & 0x80 != 0 && !matches!(kind, SA..=EAP | SKF) {
            self.rest = &[];
            return Some(Err(Error::Refused));
        }
        (self.next, self.rest) = (payload[0], rest);
        Some(Ok((kind, &payload[4..])))
    }
}

/// Type and data of a notification, whatever SPI it names.
pub(super) fn notification(body: &[u8]) -> Result<(u16, &[u8])> {
    let &[_, spi, high, low, ref rest @ ..] = body else {
        return Err(Error::Refused);
    };
    let data = rest.get(usize::from(spi)..).ok_or(Error::Refused)?;
    Ok((u16::from_be_bytes([high, low]), data))
}

/// Which payloads a message has, for the journal: their names, and the public
/// numbers which say of what kind they are. No value and no size.
pub(super) fn outline(first: u8, plain: &[u8]) -> String {
    const LIMIT: usize = 16;
    let mut out = Vec::new();
    for payload in Chain::new(first, plain).take(LIMIT) {
        let Ok((kind, body)) = payload else {
            out.push("damaged".into());
            break;
        };
        let at = |i: usize| body.get(i).copied().unwrap_or(0);
        out.push(match kind {
            IDR => format!("IDr({})", at(0)),
            CERT => format!("CERT({})", at(0)),
            CERTREQ => format!("CERTREQ({})", at(0)),
            AUTH => format!("AUTH({})", at(0)),
            // Code, method and the message of EAP-AKA.
            EAP if body.len() > 5 => format!("EAP({}/{}/{})", at(0), at(4), at(5)),
            EAP => format!("EAP({})", at(0)),
            NOTIFY => format!("N({})", notification(body).map_or(0, |n| n.0)),
            CP => "CP".into(),
            other => format!("payload({other})"),
        });
    }
    out.join(" ")
}

const ENCRYPTION: u8 = 1;
const PRF: u8 = 2;
const INTEGRITY: u8 = 3;
const GROUP: u8 = 4;
const SEQUENCE: u8 = 5;
const AES_CBC: u16 = 12;
const KEY_LENGTH: u16 = 0x800e;

/// What the peer selected. ESN is never offered.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Suite {
    /// AES key octets.
    pub(super) cipher: usize,
    pub(super) prf: Hmac,
    pub(super) integrity: Integrity,
}

/// One proposal with every combination (RFC 7296 §3.3), strongest first.
/// With groups it asks for a new key exchange, which an IKE SA always has.
pub(super) fn offer(protocol: u8, spi: &[u8], groups: &[Group]) -> Vec<u8> {
    let mut list = vec![
        (ENCRYPTION, AES_CBC, Some(256)),
        (ENCRYPTION, AES_CBC, Some(128)),
    ];
    list.extend(checks(protocol).iter().map(|c| (INTEGRITY, c.1, None)));
    if protocol == ISAKMP {
        list.extend(PRFS.map(|(_, id)| (PRF, id, None)));
    } else {
        list.push((SEQUENCE, 0, None));
    }
    list.extend(groups.iter().map(|g| (GROUP, *g as u16, None)));
    proposal(1, protocol, spi, &list)
}

type Transform = (u8, u16, Option<u16>);

/// With their numbers, in the order of our preference. AES-XCBC is all that
/// some operators set for ESP. It is not for the IKE SA.
const PRFS: [(Hmac, u16); 4] = [
    (Hmac::Sha256, 5),
    (Hmac::Sha512, 7),
    (Hmac::Sha384, 6),
    (Hmac::Sha1, 2),
];
const CHECKS: [(Integrity, u16); 5] = [
    (Integrity::Hmac(Hmac::Sha256), 12),
    (Integrity::Hmac(Hmac::Sha512), 14),
    (Integrity::Hmac(Hmac::Sha384), 13),
    (Integrity::Hmac(Hmac::Sha1), 2),
    (Integrity::Xcbc, 5),
];

fn checks(protocol: u8) -> &'static [(Integrity, u16)] {
    if protocol == ESP {
        &CHECKS
    } else {
        &CHECKS[..4]
    }
}

/// The place of a number in one of these lists.
fn place<T>(list: &[(T, u16)], id: u16) -> Option<usize> {
    list.iter().position(|(_, known)| *known == id)
}

fn number<T: PartialEq>(list: &[(T, u16)], of: T) -> u16 {
    list.iter().find(|(t, _)| *t == of).map_or(0, |(_, id)| *id)
}

fn proposal(number: u8, protocol: u8, spi: &[u8], list: &[Transform]) -> Vec<u8> {
    let count = list.len() as u8;
    let mut out = vec![0, 0, 0, 0, number, protocol, spi.len() as u8, count];
    out.extend_from_slice(spi);
    for (i, &(kind, id, bits)) in list.iter().enumerate() {
        let more = if i + 1 < list.len() { 3 } else { 0 };
        let size = if bits.is_some() { 12 } else { 8 };
        out.extend_from_slice(&[more, 0, 0, size, kind, 0]);
        out.extend_from_slice(&u16::to_be_bytes(id));
        if let Some(bits) = bits {
            out.extend_from_slice(&KEY_LENGTH.to_be_bytes());
            out.extend_from_slice(&u16::to_be_bytes(bits));
        }
    }
    let size = (out.len() as u16).to_be_bytes();
    out[2..4].copy_from_slice(&size);
    out
}

/// A proposal of the peer which we accept (RFC 7296 §2.7).
pub(super) struct Chosen<'a> {
    pub(super) suite: Suite,
    pub(super) group: Option<Group>,
    pub(super) spi: &'a [u8],
    number: u8,
}

impl Chosen<'_> {
    pub(super) fn answer(&self, protocol: u8, spi: &[u8]) -> Vec<u8> {
        let mut list = vec![
            (ENCRYPTION, AES_CBC, Some(8 * self.suite.cipher as u16)),
            (INTEGRITY, number(&CHECKS, self.suite.integrity), None),
        ];
        if protocol == ISAKMP {
            list.push((PRF, number(&PRFS, self.suite.prf), None));
        } else {
            list.push((SEQUENCE, 0, None));
        }
        list.extend(self.group.map(|g| (GROUP, g as u16, None)));
        proposal(self.number, protocol, spi, &list)
    }
}

/// The first proposal of a list in which we know one transform per type. The
/// best of these is taken, or the group of the key share which came along. A
/// type which we do not know is refused.
pub(super) fn choose<'a>(
    body: &'a [u8],
    protocol: u8,
    share: Option<&[u8]>,
    allowed: &[Group],
) -> Option<Chosen<'a>> {
    let guess = share.and_then(|s| Some(u16::from_be_bytes(*s.first_chunk()?)));
    let mut rest = body;
    while let &[_, _, high, low, number, proto, spi, count, ..] = rest {
        let size = usize::from(u16::from_be_bytes([high, low]));
        let (one, next) = rest.split_at_checked(size)?;
        rest = next;
        let (spi, mut list) = one.get(8..)?.split_at_checked(usize::from(spi))?;
        let (mut cipher, mut prf, mut integrity) = (None, None, None);
        // The group and the sequence kind: offered at all, and usable.
        let (mut groups, mut none) = (false, false);
        let mut group: Option<Group> = None;
        let (mut sequence, mut foreign) = (false, false);
        for _ in 0..count {
            let &[_, _, high, low, kind, _, a, b, ..] = list else {
                return None;
            };
            let size = usize::from(u16::from_be_bytes([high, low]));
            let (transform, next) = list.split_at_checked(size)?;
            list = next;
            let best = |old: Option<usize>, new| old.map_or(new, |old: usize| old.min(new));
            match (kind, u16::from_be_bytes([a, b]), transform.get(8..)?) {
                (ENCRYPTION, AES_CBC, &[0x80, 14, 1, 0]) => cipher = Some(32),
                (ENCRYPTION, AES_CBC, &[0x80, 14, 0, 128]) => cipher = cipher.or(Some(16)),
                (PRF, id, _) => {
                    prf = place(&PRFS, id).map(|new| best(prf, new)).or(prf);
                }
                (INTEGRITY, id, _) => {
                    let new = place(checks(protocol), id);
                    integrity = new.map(|new| best(integrity, new)).or(integrity);
                }
                (GROUP, 0, _) => none = true,
                (GROUP, id, _) => {
                    let place = |g: Group| allowed.iter().position(|a| *a == g);
                    let new = allowed.iter().copied().find(|g| *g as u16 == id);
                    groups = true;
                    group = match (group, new) {
                        (Some(old), Some(new))
                            if guess != Some(new as u16)
                                && (guess == Some(old as u16) || place(old) < place(new)) =>
                        {
                            Some(old)
                        }
                        (old, new) => new.or(old),
                    };
                }
                (SEQUENCE, 0, _) => sequence = true,
                (ENCRYPTION | SEQUENCE, ..) => {}
                _ => foreign = true,
            }
        }
        let ike = protocol == ISAKMP;
        if proto != protocol
            || foreign
            || !list.is_empty()
            || spi.len() != if ike { 8 } else { 4 }
            || prf.is_some() != ike
            || sequence == ike
            || (groups && group.is_none() && !none)
            || (ike && group.is_none())
        {
            continue;
        }
        if let (Some(cipher), Some(integrity)) = (cipher, integrity) {
            return Some(Chosen {
                suite: Suite {
                    cipher,
                    prf: PRFS[prf.unwrap_or(0)].0,
                    integrity: CHECKS[integrity].0,
                },
                group,
                spi,
                number,
            });
        }
    }
    None
}

/// Accept exactly one transform per type, and only what was offered. share is
/// the group of our key share, if there was one.
pub(super) fn select(body: &[u8], protocol: u8, share: Option<Group>) -> Result<(Suite, &[u8])> {
    let bad = Error::Agreement;
    let &[0, _, high, low, 1, proto, spi, count, ref rest @ ..] = body else {
        return Err(bad);
    };
    if usize::from(u16::from_be_bytes([high, low])) != body.len() || proto != protocol {
        return Err(bad);
    }
    let (spi, mut rest) = rest.split_at_checked(usize::from(spi)).ok_or(bad)?;
    let (mut cipher, mut prf, mut integrity) = (None, None, None);
    let (mut group, mut sequence) = (None, None);
    for left in (0..count).rev() {
        let &[more, _, high, low, kind, _, a, b, ..] = rest else {
            return Err(bad);
        };
        let size = usize::from(u16::from_be_bytes([high, low]));
        let (transform, next) = rest.split_at_checked(size).ok_or(bad)?;
        let attributes = transform.get(8..).ok_or(bad)?;
        rest = next;
        let id = u16::from_be_bytes([a, b]);
        let old = match (kind, id, attributes) {
            (ENCRYPTION, AES_CBC, &[0x80, 14, 1, 0]) => cipher.replace(32).is_some(),
            (ENCRYPTION, AES_CBC, &[0x80, 14, 0, 128]) => cipher.replace(16).is_some(),
            (PRF, id, []) => prf.replace(place(&PRFS, id).ok_or(bad)?).is_some(),
            (INTEGRITY, id, []) => {
                let new = place(checks(protocol), id).ok_or(bad)?;
                integrity.replace(new).is_some()
            }
            (GROUP, id, []) => group.replace(id).is_some(),
            (SEQUENCE, 0, []) => sequence.replace(()).is_some(),
            _ => true,
        };
        if old || (more == 0) != (left == 0) {
            return Err(bad);
        }
    }
    let ike = protocol == ISAKMP;
    if !rest.is_empty()
        || prf.is_some() != ike
        || group != share.map(|g| g as u16)
        || ike && sequence.is_some()
    {
        return Err(bad);
    }
    let suite = Suite {
        cipher: cipher.ok_or(bad)?,
        prf: PRFS[prf.unwrap_or(0)].0,
        integrity: CHECKS[integrity.ok_or(bad)?].0,
    };
    Ok((suite, spi))
}

/// P_CSCF_IP6_ADDRESS and P_CSCF_IP4_ADDRESS of RFC 7651, and the private
/// numbers which ePDGs from before it still use. Whoever does not know one
/// has to ignore it (RFC 7296 §3.15.1).
const PROXY6: [u16; 3] = [21, 16386, 16390];
const PROXY4: [u16; 3] = [20, 16384, 16389];

pub(super) fn proxy(kind: u16) -> bool {
    PROXY6.contains(&kind) || PROXY4.contains(&kind)
}

/// A CFG_REQUEST with empty addresses: of this line and of its P-CSCF.
pub(super) fn request(versions: Versions, proxies: Option<(u16, u16)>) -> Vec<u8> {
    let (old, new) = match proxies {
        Some((old, new)) => (vec![old], vec![new]),
        None => (PROXY4.to_vec(), PROXY6.to_vec()),
    };
    let mut kinds = Vec::new();
    if versions != Versions::Four {
        kinds.push(IP6_ADDRESS);
        kinds.extend(new);
    }
    if versions != Versions::Six {
        kinds.push(IP4_ADDRESS);
        kinds.extend(old);
    }
    let mut out = vec![1, 0, 0, 0];
    for kind in kinds {
        out.extend(kind.to_be_bytes());
        out.extend([0, 0]);
    }
    out
}

/// Selectors for everything of these versions.
pub(super) fn everything(versions: Versions) -> Vec<u8> {
    const OLD: [u8; 16] = [
        7, 0, 0, 16, 0, 0, 0xff, 0xff, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff,
    ];
    match versions {
        Versions::Six => EVERYTHING.to_vec(),
        Versions::Four => [&[1, 0, 0, 0], &OLD[..]].concat(),
        Versions::Both => [&[2, 0, 0, 0], &EVERYTHING[4..], &OLD].concat(),
    }
}

/// All of IPv6. The network narrows it to the assigned address.
pub(super) const EVERYTHING: [u8; 44] = {
    let mut out = [0; 44];
    (out[0], out[4], out[7]) = (1, 8, 40);
    (out[10], out[11]) = (0xff, 0xff);
    let mut i = 28;
    while i < 44 {
        out[i] = 0xff;
        i += 1;
    }
    out
};

/// True if one selector covers this address for every protocol and port.
pub(super) fn covers(body: &[u8], address: std::net::Ipv6Addr) -> Result<bool> {
    let &[count, _, _, _, ref rest @ ..] = body else {
        return Err(Error::Refused);
    };
    let (own, address) = match address.to_ipv4_mapped() {
        Some(old) => (7, old.octets().to_vec()),
        None => (8, address.octets().to_vec()),
    };
    let (mut rest, mut found) = (rest, false);
    for _ in 0..count {
        let &[kind, protocol, high, low, ..] = rest else {
            return Err(Error::Refused);
        };
        let size = usize::from(u16::from_be_bytes([high, low]));
        let (selector, next) = rest.split_at_checked(size).ok_or(Error::Refused)?;
        rest = next;
        if let ([_, _, _, _, 0, 0, 0xff, 0xff, range @ ..], 0) = (selector, protocol) {
            let (low, high) = range
                .split_at_checked(range.len() / 2)
                .ok_or(Error::Refused)?;
            let fits = kind == own && high.len() == address.len();
            found |= fits && (low..=high).contains(&&address[..]);
        }
    }
    if !rest.is_empty() {
        return Err(Error::Refused);
    }
    Ok(found)
}

/// Attributes of a CFG_REPLY.
pub(super) struct Attributes<'a>(&'a [u8]);

pub(super) fn configuration(body: &[u8]) -> Result<Attributes<'_>> {
    match body {
        [2, _, _, _, rest @ ..] => Ok(Attributes(rest)),
        _ => Err(Error::Refused),
    }
}

impl<'a> Iterator for Attributes<'a> {
    type Item = Result<(u16, &'a [u8])>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.0.is_empty() {
            return None;
        }
        let all = std::mem::take(&mut self.0);
        let Some((head, rest)) = all.split_first_chunk::<4>() else {
            return Some(Err(Error::Refused));
        };
        let size = usize::from(u16::from_be_bytes([head[2], head[3]]));
        let Some((value, rest)) = rest.split_at_checked(size) else {
            return Some(Err(Error::Refused));
        };
        self.0 = rest;
        Some(Ok((u16::from_be_bytes([head[0], head[1]]) & 0x7fff, value)))
    }
}
