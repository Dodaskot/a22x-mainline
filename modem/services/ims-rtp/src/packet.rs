// SPDX-License-Identifier: GPL-2.0-or-later
//! One RTP packet (RFC 3550 §5.1).

pub const HEADER: usize = 12;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Header {
    /// The payload type, 0 to 127.
    pub kind: u8,
    /// The first packet after a silence.
    pub marker: bool,
    pub sequence: u16,
    pub timestamp: u32,
    pub source: u32,
}

impl Header {
    pub fn write(&self, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER + payload.len());
        out.extend([0x80, u8::from(self.marker) << 7 | self.kind & 0x7f]);
        out.extend(self.sequence.to_be_bytes());
        out.extend(self.timestamp.to_be_bytes());
        out.extend(self.source.to_be_bytes());
        out.extend(payload);
        out
    }

    /// The payload comes without contributing sources, extension and padding.
    pub fn read(bytes: &[u8]) -> Option<(Self, &[u8])> {
        let (head, mut rest) = bytes.split_first_chunk::<HEADER>()?;
        let [first, second, s0, s1, t0, t1, t2, t3, r0, r1, r2, r3] = *head;
        if first >> 6 != 2 {
            return None;
        }
        rest = rest.get(4 * usize::from(first & 15)..)?;
        if first & 0x10 != 0 {
            let size = u16::from_be_bytes([*rest.get(2)?, *rest.get(3)?]);
            rest = rest.get(4 + 4 * usize::from(size)..)?;
        }
        if first & 0x20 != 0 {
            let pad = usize::from(*rest.last()?);
            let size = rest.len().checked_sub(pad)?;
            rest = rest.get(..size).filter(|_| pad != 0)?;
        }
        let header = Self {
            kind: second & 0x7f,
            marker: second & 0x80 != 0,
            sequence: u16::from_be_bytes([s0, s1]),
            timestamp: u32::from_be_bytes([t0, t1, t2, t3]),
            source: u32::from_be_bytes([r0, r1, r2, r3]),
        };
        Some((header, rest))
    }
}
