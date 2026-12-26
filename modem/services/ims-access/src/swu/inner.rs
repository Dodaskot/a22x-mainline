// SPDX-License-Identifier: GPL-2.0-or-later
//! IP between the assigned address and one peer inside the tunnel. The
//! kernel does this for a cellular bearer. Here it never sees the packets.
//! An IPv4 address is written as ::ffff:a.b.c.d, as everywhere in this
//! stack, and only the packet itself has its short form.
use crate::esp::checksum;
use std::{
    collections::VecDeque,
    net::{Ipv4Addr, Ipv6Addr},
};

/// The minimum of IPv6. With ESP, UDP and an outer IPv6 header it needs 1385
/// octets, so no usual access network has to fragment the outer packet.
pub(super) const MTU: usize = 1280;
const HEADER: usize = 40;
const OLD_HEADER: usize = 20;
const FRAGMENT: u8 = 44;
const MORE: u16 = 0x2000;
/// Larger than any SIP message of this stack.
const MAX: usize = 32 << 10;
const PARTIAL: usize = 4;
const PARTIAL_NS: u64 = 30_000_000_000;

pub(super) type Ends = (Ipv6Addr, Ipv6Addr);

fn packet((from, to): Ends, next: u8, parts: &[&[u8]]) -> Vec<u8> {
    let size: usize = parts.iter().map(|p| p.len()).sum();
    let mut out = Vec::with_capacity(HEADER + size);
    out.extend_from_slice(&[0x60, 0, 0, 0]);
    out.extend_from_slice(&(size as u16).to_be_bytes());
    out.extend_from_slice(&[next, 64]);
    out.extend_from_slice(&from.octets());
    out.extend_from_slice(&to.octets());
    for part in parts {
        out.extend_from_slice(part);
    }
    out
}

/// RFC 791 §3.1.
fn old_packet(
    (from, to): (Ipv4Addr, Ipv4Addr),
    next: u8,
    id: u16,
    place: u16,
    data: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(OLD_HEADER + data.len());
    out.extend_from_slice(&[0x45, 0]);
    for word in [(OLD_HEADER + data.len()) as u16, id, place] {
        out.extend_from_slice(&word.to_be_bytes());
    }
    out.extend_from_slice(&[64, next, 0, 0]);
    out.extend_from_slice(&from.octets());
    out.extend_from_slice(&to.octets());
    let sum = checksum(&[&out]).to_be_bytes();
    out[10..12].copy_from_slice(&sum);
    out.extend_from_slice(data);
    out
}

/// One packet, or its fragments (RFC 8200 §4.5). Empty if it is too large,
/// or between two versions.
pub(super) fn build(ends: Ends, next: u8, payload: &[u8], id: u32) -> Vec<Vec<u8>> {
    let old = match (ends.0.to_ipv4_mapped(), ends.1.to_ipv4_mapped()) {
        (Some(from), Some(to)) => Some((from, to)),
        (None, None) => None,
        _ => return Vec::new(),
    };
    let room = MTU - if old.is_some() { OLD_HEADER } else { HEADER };
    if payload.len() <= room {
        return vec![match old {
            Some(old) => old_packet(old, next, id as u16, 0, payload),
            None => packet(ends, next, &[payload]),
        }];
    }
    if payload.len() > MAX {
        return Vec::new();
    }
    let size = if old.is_some() { room } else { room - 8 } & !7;
    let last = (payload.len() - 1) / size;
    let chunks = payload.chunks(size).enumerate();
    chunks
        .map(|(i, chunk)| {
            let (place, more) = ((i * size) as u16, i < last);
            if let Some(old) = old {
                let place = (place / 8) | if more { MORE } else { 0 };
                return old_packet(old, next, id as u16, place, chunk);
            }
            let place = (place | u16::from(more)).to_be_bytes();
            let id = id.to_be_bytes();
            packet(ends, FRAGMENT, &[&[next, 0], &place, &id, chunk])
        })
        .collect()
}

/// A packet or one fragment, of either version.
struct Part<'a> {
    ends: Ends,
    next: u8,
    /// ID, offset and whether more follows.
    fragment: Option<(u32, usize, bool)>,
    data: &'a [u8],
}

fn part(bytes: &[u8]) -> Option<Part<'_>> {
    if bytes.first()? >> 4 == 4 {
        let size = 4 * usize::from(bytes[0] & 15);
        let (head, data) = bytes.split_at_checked(size)?;
        let fixed = head.first_chunk::<OLD_HEADER>()?;
        if checksum(&[head]) != 0 {
            return None;
        }
        let word = |at: usize| u16::from_be_bytes([fixed[at], fixed[at + 1]]);
        let address = |at: usize| {
            let four = fixed[at..].first_chunk::<4>()?;
            Some(Ipv4Addr::from(*four).to_ipv6_mapped())
        };
        let (more, at) = (word(6) & MORE != 0, 8 * usize::from(word(6) & 0x1fff));
        return Some(Part {
            ends: (address(12)?, address(16)?),
            next: fixed[9],
            fragment: (more || at != 0).then_some((word(4).into(), at, more)),
            data,
        });
    }
    let (head, payload) = bytes.split_first_chunk::<HEADER>()?;
    let address = |at: usize| head[at..].first_chunk::<16>().map(|b| Ipv6Addr::from(*b));
    let ends = (address(8)?, address(24)?);
    if head[6] != FRAGMENT {
        return Some(Part {
            ends,
            next: head[6],
            fragment: None,
            data: payload,
        });
    }
    let (h, data) = payload.split_first_chunk::<8>()?;
    let place = u16::from_be_bytes([h[2], h[3]]);
    let id = u32::from_be_bytes([h[4], h[5], h[6], h[7]]);
    Some(Part {
        ends,
        next: h[0],
        fragment: Some((id, usize::from(place & !7), place & 1 != 0)),
        data,
    })
}

struct Partial {
    ends: Ends,
    id: u32,
    next: u8,
    until_ns: u64,
    size: Option<usize>,
    /// Sorted, without gaps or overlap only once complete.
    parts: Vec<(usize, Vec<u8>)>,
}

/// Bounded reassembly. Everything arrives through the authenticated tunnel.
#[derive(Default)]
pub(super) struct Reader(VecDeque<Partial>);

pub(super) struct Datagram {
    pub(super) from: Ipv6Addr,
    pub(super) to: Ipv6Addr,
    pub(super) next: u8,
    pub(super) payload: Vec<u8>,
}

impl Reader {
    pub(super) fn read(&mut self, bytes: &[u8], now: u64) -> Option<Datagram> {
        let Part {
            ends,
            next,
            fragment,
            data: chunk,
        } = part(bytes)?;
        let (from, to) = ends;
        let Some((id, at, more)) = fragment else {
            return Some(Datagram {
                from,
                to,
                next,
                payload: chunk.to_vec(),
            });
        };
        let end = at + chunk.len();
        if chunk.is_empty() || end > MAX || more && !chunk.len().is_multiple_of(8) {
            return None;
        }
        self.0.retain(|p| p.until_ns > now);
        let i = match self
            .0
            .iter()
            .position(|p| p.ends == (from, to) && p.id == id)
        {
            Some(i) => i,
            None => {
                if self.0.len() == PARTIAL {
                    self.0.pop_front();
                }
                self.0.push_back(Partial {
                    ends: (from, to),
                    id,
                    next,
                    until_ns: now.saturating_add(PARTIAL_NS),
                    size: None,
                    parts: Vec::new(),
                });
                self.0.len() - 1
            }
        };
        let p = &mut self.0[i];
        let spot = p.parts.partition_point(|x| x.0 < at);
        // RFC 5722: any overlap discards the whole datagram.
        let free = p.parts.get(spot).is_none_or(|x| end <= x.0)
            && spot
                .checked_sub(1)
                .and_then(|before| p.parts.get(before))
                .is_none_or(|x| x.0 + x.1.len() <= at);
        let fits = p.size.is_none_or(|size| more && end <= size)
            && (more || p.parts.last().is_none_or(|x| x.0 < at));
        if !free || !fits {
            self.0.remove(i);
            return None;
        }
        if !more {
            p.size = Some(end);
        }
        p.parts.insert(spot, (at, chunk.to_vec()));
        if p.size != Some(p.parts.iter().map(|x| x.1.len()).sum()) {
            return None;
        }
        let p = self.0.remove(i)?;
        Some(Datagram {
            from,
            to,
            next: p.next,
            payload: p.parts.into_iter().flat_map(|x| x.1).collect(),
        })
    }
}
