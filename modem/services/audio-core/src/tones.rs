//! A CS tone always gets its matching stop, even if its call ended meanwhile.
//! An IMS tone is one self-terminating event. Never replay a disputed start.
use super::{Bearer, Call, Error, Id, Outcome};
use std::collections::VecDeque;

pub const MAX_TONES: usize = 4096;
pub const ON_NS: u64 = 150_000_000;
pub const GAP_NS: u64 = 100_000_000;
const KEYS: &[u8; 16] = b"0123456789*#ABCD";

/// No Debug implementation. Keypad sequences can contain private information.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Signal {
    CsStart { ascii: u8 },
    CsStop,
    Ims { event: u8 },
}

impl Signal {
    /// N084's typed IMS command takes a keypad character. Reject events
    /// outside the fixed RFC 4733 keypad before handing it to that encoder.
    pub fn ims_key(event: u8) -> Result<u8, Error> {
        KEYS.get(usize::from(event))
            .copied()
            .ok_or(Error::InvalidArgs)
    }

    /// Binary body accepted by the owning dispatcher's raw encoder.
    pub fn encode(self, out: &mut [u8; 7]) -> &[u8] {
        let n = match self {
            Self::CsStart { ascii } => {
                out[..5].copy_from_slice(&[0x02, 0x08, 0x03, 1, ascii]);
                5
            }
            Self::CsStop => {
                out[..5].copy_from_slice(&[0x02, 0x08, 0x03, 2, 0]);
                5
            }
            Self::Ims { event } => {
                *out = [0x16, 0x04, 0x01, 0, event, 0, 0];
                7
            }
        };
        &out[..n]
    }
}

#[derive(Default)]
pub(crate) struct Tones {
    keys: VecDeque<(u8, u64)>,
    target: Option<(Id, Bearer)>,
    playing: Option<(Id, Signal, u64)>,
    deadline: Option<u64>,
}

impl Tones {
    pub fn on(&self) -> bool {
        self.playing.is_some()
    }

    pub fn deadline(&self) -> Option<u64> {
        self.deadline
    }

    pub fn enqueue(
        &mut self,
        call: Call,
        keys: &str,
        serial: u64,
    ) -> Result<Option<(Signal, u64)>, Error> {
        let target = (call.id, call.bearer);
        let same_call = self.target == Some(target);
        let retained = if same_call { self.keys.len() } else { 0 };
        if keys.len() > MAX_TONES.saturating_sub(retained) {
            return Err(Error::TooMany);
        }
        if keys.is_empty() || !keys.bytes().all(|k| KEYS.contains(&k.to_ascii_uppercase())) {
            return Err(Error::InvalidArgs);
        }
        if !same_call {
            self.cancel();
        }
        self.target = Some(target);
        self.keys
            .extend(keys.bytes().map(|k| (k.to_ascii_uppercase(), serial)));
        if self.playing.is_none() && self.deadline.is_none() {
            Ok(self.next(call))
        } else {
            Ok(None)
        }
    }

    fn next(&mut self, call: Call) -> Option<(Signal, u64)> {
        let (key, serial) = self.keys.pop_front()?;
        let signal = if call.bearer == Bearer::Cs {
            Signal::CsStart { ascii: key }
        } else {
            Signal::Ims {
                event: KEYS.iter().position(|k| *k == key)? as u8,
            }
        };
        Some((signal, serial))
    }

    pub fn check(&mut self, active: Option<Call>, switching: bool) {
        if switching || self.target != active.map(|c| (c.id, c.bearer)) {
            self.cancel();
        }
    }

    pub fn cancel_for(&mut self, call: Id) {
        if self.target.is_some_and(|(id, _)| id == call) {
            self.cancel();
        }
    }

    pub fn cancel(&mut self) {
        self.keys.clear();
        self.target = None;
        if self.playing.is_none() {
            self.deadline = None;
        }
    }

    pub fn due(&mut self, now: u64, active: Option<Call>) -> Option<(Id, Signal, u64)> {
        if now < self.deadline? {
            return None;
        }
        self.deadline = None;
        match self.playing {
            Some((call, Signal::CsStart { .. }, serial)) => {
                return Some((call, Signal::CsStop, serial))
            }
            Some(_) => self.finish(now),
            None => {
                let call = active.filter(|c| self.target == Some((c.id, c.bearer)))?;
                return self.next(call).map(|(s, serial)| (call.id, s, serial));
            }
        }
        None
    }

    pub fn interrupt(&mut self) -> Option<(Id, Signal, u64)> {
        self.cancel();
        self.deadline = None;
        if let Some((id, Signal::CsStart { .. }, serial)) = self.playing.take() {
            return Some((id, Signal::CsStop, serial));
        }
        None
    }

    fn finish(&mut self, now: u64) {
        self.playing = None;
        if self.keys.is_empty() {
            self.target = None;
            self.deadline = None;
        } else {
            self.deadline = Some(now.saturating_add(GAP_NS));
        }
    }

    pub fn complete(&mut self, now: u64, call: Id, signal: Signal, serial: u64, outcome: Outcome) {
        if outcome != Outcome::Confirmed {
            self.cancel();
        }
        match (signal, outcome) {
            (Signal::CsStop, _) => self.finish(now),
            (_, Outcome::Rejected) => (),
            // A write with unknown delivery may have started a continuous
            // CS tone. End it once, without replaying the original write.
            _ => {
                self.playing = Some((call, signal, serial));
                self.deadline = Some(now.saturating_add(ON_NS));
            }
        }
    }
}
