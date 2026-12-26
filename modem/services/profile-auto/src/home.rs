use crate::{Error, Observation, Status};
use std::num::NonZeroU64;

/// Home PLMN only. No Debug, logging or subscriber identity.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Home {
    digits: [u8; 6],
    len: u8,
}

impl Home {
    pub fn new(value: &str) -> Result<Self, Error> {
        if !matches!(value.len(), 5 | 6) || !value.bytes().all(|d| d.is_ascii_digit()) {
            return Err(Error::InvalidArgs);
        }
        let mut digits = [0; 6];
        digits[..value.len()].copy_from_slice(value.as_bytes());
        Ok(Self {
            digits,
            len: value.len() as u8,
        })
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.digits[..usize::from(self.len)]).expect("ASCII digits")
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Card {
    pub epoch: u64,
    pub boundary: u64,
    pub card_event: u64,
    pub card_ns: u64,
    pub status: u8,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Receipt {
    pub serial: u64,
    pub phase: u8,
    pub event: u32,
}

/// A cut from the independently validated home reader. This layer checks
/// its identity against the currently tracked secondary registration.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Cut {
    pub run: u64,
    pub source: u64,
    pub control: u32,
    pub head: u32,
    pub cards: [Card; 2],
    pub receipts: [Receipt; 2],
    pub ps: u8,
    pub ps_event: u64,
}

impl Cut {
    pub fn matches(self, current: Observation) -> bool {
        let sample = current.sample();
        let key = sample.key();
        let card = self.cards[1];
        self.run == key.run_ns
            && card.epoch == key.epoch
            && card.boundary == current.boundary()
            && card.card_event == key.card_event
            && card.status == 2
            && sample.status() == Status::Ready
            && sample
                .ps()
                .is_some_and(|p| p.code == self.ps && p.event == self.ps_event)
    }

    pub(crate) fn valid(&self) -> bool {
        self.run != 0
            && self.source != 0
            && !matches!(self.control, 0 | u32::MAX)
            && self.head < u32::MAX
            && self.cards.iter().all(|c| {
                c.epoch != 0
                    && c.epoch <= c.boundary
                    && c.boundary <= c.card_event
                    && c.card_ns >= self.run
                    && matches!(c.status, 2 | 3 | 5)
            })
            && self.receipts.iter().all(|r| {
                matches!(r.phase, 0 | 2 | 3 | 4)
                    && r.serial < u64::MAX
                    && (r.serial == 0) == (r.phase == 0)
                    && (r.phase == 3) == (r.event > 0)
                    && r.event <= self.head
            })
    }

    /// The kernel has accepted no SIM2 lookup in this modem run. A request
    /// it refused, or one that never reached it, has certainly not been sent.
    pub fn untouched(&self) -> bool {
        self.receipts[1].serial == 0 && self.receipts[1].phase == 0 && self.receipts[1].event == 0
    }

    pub fn can_start(&self) -> bool {
        self.head < u32::MAX - 1
            && self
                .receipts
                .iter()
                .all(|r| r.serial < u64::MAX - 1 && r.phase != 2)
    }

    /// Before dispatch only. A complete new observation of both cards
    /// may move the lower event bound forward within the eight-entry ring.
    /// A pending request, a prior answer or any other changed field must
    /// never obtain a new start through this comparison.
    pub fn same_secondary_start(self, newer: Self) -> bool {
        self.valid()
            && self.can_start()
            && newer.valid()
            && newer.can_start()
            && (self.head == newer.head
                || (matches!(self.receipts[1].phase, 0 | 4)
                    && matches!(newer.head.checked_sub(self.head), Some(1..=8))))
            && Self {
                head: newer.head,
                ..self
            } == newer
    }

    /// The answer of SIM2 to the request made at `first`. What SIM1 does in
    /// the meantime, even another card there, has no part in it.
    pub(crate) fn follows(self, first: Self) -> bool {
        let current = self.receipts[1];
        self.valid()
            && self.run == first.run
            && self.source == first.source
            && self.control == first.control
            && self.cards[1] == first.cards[1]
            && (self.ps == first.ps || !matches!(first.ps, 2 | 6))
            && self.ps_event >= first.ps_event
            && self.head >= first.head
            && self.head - first.head <= 8
            && current.phase == 3
            && Some(current.serial) == first.receipts[1].serial.checked_add(1)
            && current.event > first.head
    }
}

/// Non-personal ring ordinals and generation witnesses. No PLMN in a marker.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Pair {
    pub serial: u64,
    pub event: u32,
    pub source: u64,
    pub control: u32,
}

impl Pair {
    pub fn encode(self) -> [u8; 32] {
        let mut bytes = [0; 32];
        let values = [
            self.serial,
            self.event.into(),
            self.source,
            self.control.into(),
        ];
        for (dst, value) in bytes.as_chunks_mut::<8>().0.iter_mut().zip(values) {
            dst.copy_from_slice(&value.to_le_bytes());
        }
        bytes
    }

    /// The caller attests to the no-follow open and descriptor identity.
    pub fn decode(bytes: &[u8], meta: MarkerMetadata) -> Result<Self, Error> {
        if meta.uid != 0
            || !meta.regular
            || meta.links != 1
            || meta.mode != 0o600
            || bytes.len() != 32
        {
            return Err(Error::Protocol);
        }
        let mut values = [0u64; 4];
        for (dst, src) in values.iter_mut().zip(bytes.as_chunks::<8>().0) {
            *dst = u64::from_le_bytes(*src);
        }
        Ok(Self {
            serial: values[0],
            event: values[1].try_into().map_err(|_| Error::Protocol)?,
            source: values[2],
            control: values[3].try_into().map_err(|_| Error::Protocol)?,
        })
    }

    pub fn matches(self, first: Cut) -> bool {
        let receipt = first.receipts[1];
        receipt.serial == self.serial
            && ((receipt.phase == 3 && receipt.event == self.event)
                || (receipt.phase == 4 && receipt.event == 0))
            && first.source == self.source
            && first.control == self.control
            && self.event > 0
            && self.event <= first.head
            && first.head - self.event < 8
    }

    pub(crate) fn from_cut(cut: Cut) -> Self {
        let receipt = cut.receipts[1];
        Self {
            serial: receipt.serial,
            event: receipt.event,
            source: cut.source,
            control: cut.control,
        }
    }
}

#[derive(Clone, Copy, Default)]
pub struct MarkerMetadata {
    pub uid: u32,
    pub regular: bool,
    pub links: u64,
    /// Permission/special bits only (S_IMODE).
    pub mode: u32,
}

/// Opaque handle to an immutable anonymous profile retained by the adapter.
/// The state machine never keeps the APN or a copy of the encoded buffer.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Profile(NonZeroU64);

impl Profile {
    pub fn new(token: u64, body: &[u8]) -> Result<Self, Error> {
        if body.len() != 320
            || body[..4] != [1, 1, 0, 0]
            || body[105..111] != [21, 0, 0, 0, 6, 2]
            || body[111..].iter().any(|b| *b != 0)
        {
            return Err(Error::Protocol);
        }
        Ok(Self(NonZeroU64::new(token).ok_or(Error::InvalidArgs)?))
    }

    pub fn token(self) -> u64 {
        self.0.get()
    }
}
