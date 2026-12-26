// SPDX-License-Identifier: GPL-2.0-or-later
//! Reports about the media (RFC 3550 §6). The other side uses them to see
//! that this one still lives, also while the call is on hold.
use crate::SECOND;

const SENDER: u8 = 200;
const RECEIVER: u8 = 201;
const DESCRIPTION: u8 = 202;
const GOODBYE: u8 = 203;
/// §6.2: the least mean interval, and its half for the first report.
const INTERVAL_NS: u64 = 5 * SECOND;

/// What was received since the last report (§6.4.1).
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct Block {
    pub source: u32,
    /// In 1/256.
    pub fraction: u8,
    pub lost: i32,
    pub highest: u32,
    pub jitter: u32,
    /// The middle of the last sender report, and the delay since then in
    /// units of 1/65536 s.
    pub last: u32,
    pub delay: u32,
}

/// The media clock and the wall clock of one moment, and what was sent.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Sent {
    pub ntp: u64,
    pub timestamp: u32,
    pub packets: u32,
    pub octets: u32,
}

fn chunk(out: &mut Vec<u8>, count: usize, kind: u8, body: &[u8]) {
    out.extend([0x80 | count as u8, kind]);
    out.extend(((body.len() / 4) as u16).to_be_bytes());
    out.extend(body);
}

/// A compound packet. name is the CNAME, and leaving adds a BYE.
pub fn write(
    own: u32,
    sent: Option<Sent>,
    block: Option<Block>,
    name: &str,
    leaving: bool,
) -> Vec<u8> {
    let mut body = own.to_be_bytes().to_vec();
    if let Some(s) = sent {
        body.extend(s.ntp.to_be_bytes());
        for word in [s.timestamp, s.packets, s.octets] {
            body.extend(word.to_be_bytes());
        }
    }
    if let Some(b) = block {
        body.extend(b.source.to_be_bytes());
        let lost = b.lost.clamp(-0x80_0000, 0x7f_ffff) as u32 & 0xff_ffff;
        body.extend((u32::from(b.fraction) << 24 | lost).to_be_bytes());
        for word in [b.highest, b.jitter, b.last, b.delay] {
            body.extend(word.to_be_bytes());
        }
    }
    let mut out = Vec::new();
    let kind = if sent.is_some() { SENDER } else { RECEIVER };
    chunk(&mut out, block.is_some().into(), kind, &body);
    let name = &name.as_bytes()[..name.len().min(255)];
    let mut body = own.to_be_bytes().to_vec();
    body.extend([1, name.len() as u8]);
    body.extend(name);
    // At least one zero ends the list.
    body.resize((body.len() + 1).next_multiple_of(4), 0);
    chunk(&mut out, 1, DESCRIPTION, &body);
    if leaving {
        chunk(&mut out, 1, GOODBYE, &own.to_be_bytes());
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct Report {
    pub source: u32,
    /// The middle 32 bits of the time in a sender report.
    pub time: Option<u32>,
    /// What the other side says about our packets.
    pub about: Option<Block>,
    pub goodbye: bool,
}

/// None: no valid compound packet (§A.2). own is our source.
pub fn read(bytes: &[u8], own: u32) -> Option<Report> {
    let mut out = Report::default();
    let mut rest = bytes;
    let mut first = true;
    while !rest.is_empty() {
        let (&[head, kind, high, low], _) = rest.split_first_chunk()?;
        let size = 4 * (usize::from(u16::from_be_bytes([high, low])) + 1);
        let (one, next) = rest.split_at_checked(size)?;
        let reports = matches!(kind, SENDER | RECEIVER);
        if head >> 6 != 2 || first && (!reports || head & 0x20 != 0) {
            return None;
        }
        rest = next;
        let word = |at: usize| {
            let bytes = one.get(at..at + 4)?;
            Some(u32::from_be_bytes(bytes.try_into().ok()?))
        };
        if first {
            out.source = word(4)?;
        }
        first = false;
        let start = match kind {
            SENDER => {
                out.time = Some(word(8)? << 16 | word(12)? >> 16);
                word(24)?;
                28
            }
            RECEIVER => 8,
            GOODBYE => {
                out.goodbye = true;
                continue;
            }
            _ => continue,
        };
        for i in 0..usize::from(head & 31) {
            let at = start + 24 * i;
            let (source, lost) = (word(at)?, word(at + 4)?);
            let block = Block {
                source,
                fraction: (lost >> 24) as u8,
                lost: (lost << 8) as i32 >> 8,
                highest: word(at + 8)?,
                jitter: word(at + 12)?,
                last: word(at + 16)?,
                delay: word(at + 20)?,
            };
            if source == own {
                out.about = Some(block);
            }
        }
    }
    (!first).then_some(out)
}

/// When the next report is due (§6.3.1, two members). random is uniform.
pub fn pause(first: bool, random: u32) -> u64 {
    let mean = if first { INTERVAL_NS / 2 } else { INTERVAL_NS };
    // 0.5 to 1.5 times the mean, divided by e - 3/2.
    let part = (u128::from(mean) * (u128::from(random) + (1 << 31))) >> 32;
    (part * 100_000 / 121_828) as u64
}
