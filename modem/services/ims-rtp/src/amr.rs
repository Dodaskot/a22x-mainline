// SPDX-License-Identifier: GPL-2.0-or-later
//! The payload format of AMR and AMR-WB (RFC 4867), one channel, without
//! interleaving, CRC or robust sorting, which IMS does not use (TS 26.114).

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Codec {
    Narrow,
    Wide,
}

/// TS 26.101 and TS 26.201 table 1a: bits of the speech modes and of SID.
const NARROW: [u16; 9] = [95, 103, 118, 134, 148, 159, 204, 244, 39];
const WIDE: [u16; 10] = [132, 177, 253, 285, 317, 365, 397, 461, 477, 40];
const LOST: u8 = 14;
const NOTHING: u8 = 15;
/// 240 ms, the largest maxptime of TS 26.114.
pub const FRAMES: usize = 12;

impl Codec {
    pub fn rate(self) -> u32 {
        match self {
            Self::Narrow => 8000,
            Self::Wide => 16_000,
        }
    }
    /// RTP timestamp units of one frame.
    pub fn step(self) -> u32 {
        self.rate() / 50
    }
    /// The highest speech mode. The next frame type is comfort noise.
    pub fn best(self) -> u8 {
        self.sid() - 1
    }
    fn sid(self) -> u8 {
        match self {
            Self::Narrow => 8,
            Self::Wide => 9,
        }
    }
    fn bits(self, kind: u8) -> Option<usize> {
        let table: &[u16] = match self {
            Self::Narrow => &NARROW,
            Self::Wide => &WIDE,
        };
        match (self, kind) {
            (_, NOTHING) | (Self::Wide, LOST) => Some(0),
            _ => table.get(usize::from(kind)).map(|n| usize::from(*n)),
        }
    }
}

/// One frame of 20 ms in the storage format of RFC 4867 §5.3, which is also
/// what the usual codec libraries read and write.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Frame {
    kind: u8,
    good: bool,
    /// The first bit is the highest one, unused bits at the end are zero.
    bits: Vec<u8>,
}

impl Frame {
    /// None: another size than its type has, or an unknown type.
    pub fn stored(codec: Codec, bytes: &[u8]) -> Option<Self> {
        let (&head, data) = bytes.split_first()?;
        let kind = head >> 3 & 15;
        let count = codec.bits(kind)?;
        if head & 0x83 != 0 || data.len() != count.div_ceil(8) {
            return None;
        }
        let mut bits = data.to_vec();
        if let (Some(last), rest @ 1..) = (bits.last_mut(), count % 8) {
            *last &= 0xff << (8 - rest);
        }
        Some(Self {
            kind,
            good: head & 4 != 0,
            bits,
        })
    }

    pub fn store(&self) -> Vec<u8> {
        let head = self.kind << 3 | u8::from(self.good) << 2;
        [&[head], &self.bits[..]].concat()
    }

    pub fn speech(&self, codec: Codec) -> bool {
        self.kind < codec.sid()
    }

    /// Comfort noise parameters: silence begins or goes on.
    pub fn quiet(&self, codec: Codec) -> bool {
        self.kind == codec.sid()
    }

    /// There is something for the decoder in it.
    pub fn some(&self) -> bool {
        self.kind < LOST
    }
}

/// What the SDP answer has settled for this payload type.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Format {
    pub codec: Codec,
    /// octet-align=1.
    pub aligned: bool,
    /// mode-set as a bit mask. Zero is every mode.
    pub modes: u16,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Payload {
    /// The speech mode in which the other side wants to be sent to from now
    /// on. None: it does not say.
    pub request: Option<u8>,
    pub frames: Vec<Frame>,
}

/// Bits, the highest one of an octet first.
#[derive(Default)]
struct Writer(Vec<u8>, usize);

impl Writer {
    fn put(&mut self, value: u8, count: usize) {
        self.copy(&[value << (8 - count)], count);
    }
    fn copy(&mut self, bytes: &[u8], count: usize) {
        for i in 0..count {
            if self.1 == 8 * self.0.len() {
                self.0.push(0);
            }
            self.0[self.1 / 8] |= (bytes[i / 8] >> (7 - i % 8) & 1) << (7 - self.1 % 8);
            self.1 += 1;
        }
    }
    fn align(&mut self) {
        self.1 = 8 * self.0.len();
    }
}

struct Reader<'a>(&'a [u8], usize);

impl Reader<'_> {
    fn take(&mut self, count: usize) -> Option<Vec<u8>> {
        let end = self.1 + count;
        if end > 8 * self.0.len() {
            return None;
        }
        let mut out = Writer::default();
        for at in self.1..end {
            out.put(self.0[at / 8] >> (7 - at % 8) & 1, 1);
        }
        self.1 = end;
        Some(out.0)
    }
}

impl Format {
    /// Whether the operator allows this speech mode.
    pub fn allows(&self, mode: u8) -> bool {
        mode <= self.codec.best() && (self.modes == 0 || self.modes >> mode & 1 == 1)
    }

    /// The highest mode which is not above limit, else the lowest one.
    pub fn mode(&self, limit: u8) -> u8 {
        let mut all = (0..=self.codec.best()).filter(|m| self.allows(*m));
        let first = all.next().unwrap_or(0);
        all.take_while(|m| *m <= limit).last().unwrap_or(first)
    }

    /// request is the mode in which this side wants to receive.
    /// None: no frame, too many, or nothing in them.
    pub fn pack(&self, request: Option<u8>, frames: &[Frame]) -> Option<Vec<u8>> {
        if !(1..=FRAMES).contains(&frames.len()) || !frames.iter().any(Frame::some) {
            return None;
        }
        let mut out = Writer::default();
        let mut part = |bytes: &[u8], count| {
            out.copy(bytes, count);
            if self.aligned {
                out.align();
            }
        };
        let request = request.filter(|m| self.allows(*m)).unwrap_or(15);
        part(&[request << 4], 4);
        for (i, frame) in frames.iter().enumerate() {
            let more = u8::from(i + 1 < frames.len());
            part(
                &[more << 7 | frame.kind << 3 | u8::from(frame.good) << 2],
                6,
            );
        }
        for frame in frames {
            part(&frame.bits, self.codec.bits(frame.kind)?);
        }
        Some(out.0)
    }

    /// None drops the packet: after one unknown frame type or a wrong size
    /// nothing behind it has a known place (§4.3.2).
    pub fn unpack(&self, bytes: &[u8]) -> Option<Payload> {
        let mut from = Reader(bytes, 0);
        let mut part = |count: usize| {
            let out = from.take(count)?;
            if self.aligned {
                from.1 = from.1.next_multiple_of(8);
            }
            Some((out, from.1))
        };
        let request = Some(part(4)?.0[0] >> 4).filter(|m| self.allows(*m));
        let mut list = Vec::new();
        loop {
            let entry = part(6)?.0[0];
            let kind = entry >> 3 & 15;
            list.push((kind, entry & 4 != 0, self.codec.bits(kind)?));
            if entry & 0x80 == 0 {
                break;
            }
            if list.len() == FRAMES {
                return None;
            }
        }
        let mut frames = Vec::with_capacity(list.len());
        let mut end = 0;
        for (kind, good, count) in list {
            let (bits, at) = part(count)?;
            end = at;
            frames.push(Frame { kind, good, bits });
        }
        // At most the padding of one octet may be left.
        (end.div_ceil(8) == bytes.len()).then_some(Payload { request, frames })
    }
}
