// SPDX-License-Identifier: GPL-2.0-or-later
//! ESP in transport mode (RFC 4303, TS 33.203 Annex H), with AES-CBC or
//! without encryption.
//! The kernel of this phone has no ESP, so the security associations of a
//! registration live here. No socket, clock or entropy is used.
use crate::{
    aes::{Aes, BLOCK},
    hash::{hmac, Md5, Sha1},
    secret::Secret,
};
use std::{borrow::Cow, collections::HashMap, net::Ipv6Addr};

pub(crate) const TCP: u8 = 6;
pub(crate) const UDP: u8 = 17;
const ICV: usize = 12;
const WINDOW: u32 = 64;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Integrity {
    Sha1,
    Md5,
}

pub(crate) fn checksum(parts: &[&[u8]]) -> u16 {
    let (mut sum, mut high) = (0u64, true);
    for &b in parts.iter().copied().flatten() {
        sum += u64::from(b) << if high { 8 } else { 0 };
        high = !high;
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// One UDP datagram with its pseudo header checksum. The one of IPv4 is the
/// same: a mapped address only adds 0xffff, which is zero in this sum.
pub(crate) fn udp(
    from: Ipv6Addr,
    to: Ipv6Addr,
    ports: (u16, u16),
    payload: &[u8],
) -> Option<Vec<u8>> {
    let length = u16::try_from(8 + payload.len()).ok()?;
    let mut out = Vec::with_capacity(usize::from(length));
    for v in [ports.0, ports.1, length, 0] {
        out.extend_from_slice(&v.to_be_bytes());
    }
    let next = [0, 0, length.to_be_bytes()[0], length.to_be_bytes()[1]];
    let sum = match checksum(&[
        &from.octets(),
        &to.octets(),
        &next,
        &[0, 0, 0, UDP],
        &out,
        payload,
    ]) {
        0 => 0xffff,
        sum => sum,
    };
    out[6..8].copy_from_slice(&sum.to_be_bytes());
    out.extend_from_slice(payload);
    Some(out)
}

/// RFC 4303 §3.4.3 anti-replay window of one inbound association.
#[derive(Clone, Copy, Default)]
pub(crate) struct Window {
    highest: u32,
    seen: u64,
}

impl Window {
    pub(crate) fn accept(&mut self, sequence: u32) -> bool {
        if sequence > self.highest {
            let shift = sequence - self.highest;
            self.seen = self.seen.checked_shl(shift).unwrap_or(0) | 1;
            self.highest = sequence;
            return true;
        }
        let distance = self.highest - sequence;
        if sequence == 0 || distance >= WINDOW || self.seen & (1 << distance) != 0 {
            return false;
        }
        self.seen |= 1 << distance;
        true
    }
}

/// A verified payload. Nothing outside the integrity check is exposed.
pub(crate) enum Payload<'a> {
    Udp(Cow<'a, [u8]>),
    Tcp(Cow<'a, [u8]>),
}

/// All associations of one registration share the integrity key. Inbound
/// SPIs are ours, outbound ones belong to the P-CSCF.
pub(crate) struct Esp {
    integrity: Integrity,
    key: Secret<20>,
    cipher: Option<Aes>,
    inbound: [(u32, Window); 2],
    sent: HashMap<u32, u32>,
}

impl Esp {
    /// IK_ESP is IK for HMAC-MD5-96 and IK with 32 zero bits for
    /// HMAC-SHA-1-96 (TS 33.203 Annex I).
    pub(crate) fn new(integrity: Integrity, ik: &[u8; 16], inbound: [u32; 2]) -> Self {
        let mut key = [0; 20];
        key[..16].copy_from_slice(ik);
        let this = Self {
            integrity,
            key: Secret::new(&key),
            cipher: None,
            inbound: inbound.map(|spi| (spi, Window::default())),
            sent: HashMap::new(),
        };
        crate::secret::wipe(&mut key);
        this
    }

    /// AES-CBC with CK as its key (TS 33.203 Annex I).
    pub(crate) fn encrypted(mut self, ck: &[u8; 16]) -> Self {
        self.cipher = Aes::new(ck);
        self
    }

    fn tag(&self, data: &[u8]) -> [u8; ICV] {
        let full = match self.integrity {
            Integrity::Sha1 => hmac::<Sha1>(&self.key[..], &[data]),
            Integrity::Md5 => hmac::<Md5>(&self.key[..16], &[data]),
        };
        let mut out = [0; ICV];
        out.copy_from_slice(&full[..ICV]);
        out
    }

    pub(crate) fn owns(&self, packet: &[u8]) -> bool {
        packet
            .first_chunk::<4>()
            .is_some_and(|b| self.inbound.iter().any(|s| s.0 == u32::from_be_bytes(*b)))
    }

    /// None only after 2^32 - 1 packets. A sequence number never repeats.
    pub(crate) fn seal(&mut self, spi: u32, protocol: u8, inner: &[u8]) -> Option<Vec<u8>> {
        let sequence = self.sent.entry(spi).or_default();
        *sequence = sequence.checked_add(1)?;
        let align = if self.cipher.is_some() { BLOCK } else { 4 };
        let pad = (inner.len() + 2).wrapping_neg() % align;
        let mut out = Vec::with_capacity(8 + BLOCK + inner.len() + pad + 2 + ICV);
        out.extend_from_slice(&spi.to_be_bytes());
        out.extend_from_slice(&sequence.to_be_bytes());
        let mut iv = [0; BLOCK];
        if let Some(aes) = &self.cipher {
            // Unpredictable and never repeated: the encrypted number of the
            // packet (NIST SP 800-38A, appendix C).
            iv[..8].copy_from_slice(&out);
            aes.seal(&[0; BLOCK], &mut iv);
            out.extend_from_slice(&iv);
        }
        let start = out.len();
        out.extend_from_slice(inner);
        out.extend((1..=pad).map(|n| n as u8));
        out.extend_from_slice(&[pad as u8, protocol]);
        if let Some(aes) = &self.cipher {
            aes.seal(&iv, &mut out[start..]);
        }
        let tag = self.tag(&out);
        out.extend_from_slice(&tag);
        Some(out)
    }

    /// Verify, then consume the sequence number only for a payload that is
    /// actually usable. TCP is admitted by the caller's own tuple check.
    pub(crate) fn open<'a>(
        &mut self,
        packet: &'a [u8],
        tcp: impl FnOnce(u32, &[u8]) -> bool,
    ) -> Option<Payload<'a>> {
        if packet.len() < 30 || !self.owns(packet) {
            return None;
        }
        let spi = u32::from_be_bytes(*packet.first_chunk()?);
        let sequence = u32::from_be_bytes(packet[4..8].try_into().ok()?);
        let (body, tag) = packet.split_at(packet.len() - ICV);
        let differs = self
            .tag(body)
            .iter()
            .zip(tag)
            .fold(0, |d, (a, b)| d | a ^ b);
        if std::hint::black_box(differs) != 0 {
            return None;
        }
        let body = match &self.cipher {
            None => Cow::Borrowed(&body[8..]),
            Some(aes) => {
                let (iv, text) = body[8..].split_first_chunk::<BLOCK>()?;
                if text.is_empty() || text.len() % BLOCK != 0 {
                    return None;
                }
                let mut text = text.to_vec();
                aes.open(iv, &mut text);
                Cow::Owned(text)
            }
        };
        let (pad, protocol) = (usize::from(body[body.len() - 2]), body[body.len() - 1]);
        let end = (body.len() - 2).checked_sub(pad)?;
        if end < 8
            || !body[end..body.len() - 2]
                .iter()
                .zip(1..)
                .all(|(&b, n)| b == n)
        {
            return None;
        }
        let payload = match protocol {
            UDP if usize::from(u16::from_be_bytes([body[4], body[5]])) == end => {
                Payload::Udp(part(body, 8..end))
            }
            TCP if tcp(spi, &body[..end]) => Payload::Tcp(part(body, 0..end)),
            _ => return None,
        };
        let window = self.inbound.iter_mut().find(|s| s.0 == spi)?;
        window.1.accept(sequence).then_some(payload)
    }
}

fn part(body: Cow<'_, [u8]>, range: std::ops::Range<usize>) -> Cow<'_, [u8]> {
    match body {
        Cow::Borrowed(b) => Cow::Borrowed(&b[range]),
        Cow::Owned(b) => Cow::Owned(b[range].to_vec()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IK: [u8; 16] = *b"synthetic-ik-001";

    fn any(_: u32, _: &[u8]) -> bool {
        true
    }

    #[test]
    fn encrypted_packets_open_only_with_both_keys_and_unchanged() {
        const CK: [u8; 16] = *b"synthetic-ck-001";
        let new = |ck: &[u8; 16], spi| Esp::new(Integrity::Sha1, &IK, spi).encrypted(ck);
        let (mut ours, mut peer) = (new(&CK, [10, 20]), new(&CK, [30, 40]));
        let ip = "2001:db8::1".parse().unwrap();
        let mut ivs = std::collections::HashSet::new();
        for n in 0..40 {
            let payload = vec![b'x'; n];
            let inner = udp(ip, ip, (5, 6), &payload).unwrap();
            let packet = peer.seal(20, UDP, &inner).unwrap();
            // SPI, number, IV, whole blocks, ICV; and nothing in the clear.
            assert_eq!((packet.len() - 8 - ICV) % BLOCK, 0);
            assert!(!packet.windows(inner.len()).any(|w| w == inner));
            assert!(ivs.insert(packet[8..24].to_vec()));
            for i in 0..packet.len() {
                let mut bad = packet.clone();
                bad[i] ^= 1;
                assert!(ours.open(&bad, any).is_none());
                assert!(ours.open(&packet[..i], any).is_none());
            }
            // Another CK gives no valid padding, null no valid header.
            assert!(new(&IK, [10, 20]).open(&packet, any).is_none());
            let mut null = Esp::new(Integrity::Sha1, &IK, [10, 20]);
            assert!(null.open(&packet, any).is_none());
            assert!(matches!(ours.open(&packet, any), Some(Payload::Udp(p)) if p == payload));
            assert!(ours.open(&packet, any).is_none());
        }
    }

    #[test]
    fn window_matches_the_python_model() {
        // The reference keeps (highest, 64-bit map) exactly like ims.py.
        fn model(state: &mut (i64, u64), sequence: i64) -> bool {
            let distance = state.0 - sequence;
            if sequence == 0 || distance >= 64 {
                return false;
            }
            if distance < 0 {
                let seen = if distance <= -64 {
                    0
                } else {
                    state.1 << -distance
                };
                *state = (sequence, seen | 1);
            } else {
                if state.1 & 1 << distance != 0 {
                    return false;
                }
                state.1 |= 1 << distance;
            }
            true
        }
        let mut random = 7u64;
        for _ in 0..200 {
            let (mut w, mut m) = (Window::default(), (0, 0));
            for _ in 0..500 {
                random = random
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                let n = (random >> 33) % 300;
                assert_eq!(w.accept(n as u32), model(&mut m, n as i64));
            }
        }
        let mut w = Window::default();
        assert!(w.accept(u32::MAX) && !w.accept(u32::MAX) && w.accept(u32::MAX - 63));
        assert!(!w.accept(u32::MAX - 64) && !w.accept(0));
    }

    #[test]
    fn both_integrity_algorithms_reject_any_changed_bit_and_replay() {
        for alg in [Integrity::Sha1, Integrity::Md5] {
            let mut ours = Esp::new(alg, &IK, [10, 20]);
            let mut peer = Esp::new(alg, &IK, [30, 40]);
            let (a, b) = ("2001:db8::1", "2001:db8::2");
            for n in 0..9 {
                let payload = vec![b'x'; n];
                let inner = udp(a.parse().unwrap(), b.parse().unwrap(), (5, 6), &payload).unwrap();
                let packet = peer.seal(20, UDP, &inner).unwrap();
                assert!(packet.len().is_multiple_of(4));
                for i in 0..packet.len() {
                    let mut bad = packet.clone();
                    bad[i] ^= 1;
                    assert!(ours.open(&bad, any).is_none());
                }
                assert!(matches!(ours.open(&packet, any), Some(Payload::Udp(p)) if p == payload));
                assert!(ours.open(&packet, any).is_none());
            }
            // A lost packet leaves a gap which can still be filled once.
            let inner = udp(a.parse().unwrap(), b.parse().unwrap(), (5, 6), b"1").unwrap();
            let late = peer.seal(10, UDP, &inner).unwrap();
            let next = peer.seal(10, UDP, &inner).unwrap();
            assert!(ours.open(&next, any).is_some());
            assert!(ours.open(&late, any).is_some());
            assert!(ours.open(&late, any).is_none());
            // The other algorithm and a foreign SPI are never accepted.
            let other = peer.seal(11, UDP, &inner).unwrap();
            assert!(ours.open(&other, any).is_none());
            let wrong = if alg == Integrity::Sha1 {
                Integrity::Md5
            } else {
                Integrity::Sha1
            };
            let foreign = Esp::new(wrong, &IK, [1, 2]).seal(20, UDP, &inner).unwrap();
            assert!(ours.open(&foreign, any).is_none());
        }
    }

    #[test]
    fn a_refused_stream_segment_does_not_consume_its_sequence() {
        let mut ours = Esp::new(Integrity::Sha1, &IK, [10, 20]);
        let mut peer = Esp::new(Integrity::Sha1, &IK, [30, 40]);
        let packet = peer.seal(20, TCP, &[0; 20]).unwrap();
        assert!(ours.open(&packet, |_, _| false).is_none());
        assert!(matches!(
            ours.open(&packet, |spi, s| spi == 20 && s.len() == 20),
            Some(Payload::Tcp(_))
        ));
        assert!(ours.open(&packet, any).is_none());
    }

    #[test]
    fn a_mapped_address_gives_the_checksum_of_ipv4() {
        let (a, b) = ([192, 0, 2, 1], [198, 51, 100, 7]);
        let ip = |v: [u8; 4]| std::net::Ipv4Addr::from(v).to_ipv6_mapped();
        for payload in [&b""[..], b"x", b"REGISTER", &[0xff; 1199]] {
            let inner = udp(ip(a), ip(b), (5061, 5062), payload).unwrap();
            // RFC 768: the pseudo header, then the datagram with its sum.
            let length = (inner.len() as u16).to_be_bytes();
            assert_eq!(checksum(&[&a, &b, &[0, UDP], &length, &inner]), 0);
        }
    }

    #[test]
    fn udp_length_and_sequence_exhaustion_are_refused() {
        let local = "2001:db8::1".parse().unwrap();
        assert!(udp(local, local, (1, 2), &[0; 65_528]).is_none());
        let mut esp = Esp::new(Integrity::Sha1, &IK, [1, 2]);
        esp.sent.insert(9, u32::MAX);
        assert!(esp.seal(9, UDP, b"").is_none());
    }
}
