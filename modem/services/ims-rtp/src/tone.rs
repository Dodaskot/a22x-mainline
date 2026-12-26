// SPDX-License-Identifier: GPL-2.0-or-later
//! Dialled digits during a call (RFC 4733). They go beside the speech, as no
//! speech codec carries the tones themselves.

/// The end of an event is sent this often (§2.5.1.4).
const ENDS: u8 = 3;
/// -10 dBm0.
const VOLUME: u8 = 10;
/// TS 23.014: at least 65 ms, and as much silence behind it.
const SHORTEST: u8 = 4;
const GAP: u8 = 4;
const QUEUE: usize = 32;

/// The event of a key, if it has one.
pub fn event(key: char) -> Option<u8> {
    Some(match key {
        '0'..='9' => key as u8 - b'0',
        '*' => 10,
        '#' => 11,
        'A'..='D' => key as u8 - b'A' + 12,
        _ => return None,
    })
}

#[derive(Clone, Copy)]
enum Phase {
    /// Frames since its begin.
    Sounding(u8),
    Ending(u8),
    Gap(u8),
}

/// One packet instead of speech.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Event {
    /// The digit began this many frames ago. All its packets have the
    /// timestamp of that moment, and only the first one has the marker.
    pub age: u8,
    pub payload: [u8; 4],
}

/// The keypad. One call of next() is one frame of 20 ms.
pub struct Keys {
    frames: u8,
    queue: std::collections::VecDeque<u8>,
    now: Option<(u8, Phase)>,
}

impl Keys {
    /// Every digit sounds this many frames.
    pub fn new(frames: u8) -> Self {
        Self {
            frames: frames.clamp(SHORTEST, 100),
            queue: Default::default(),
            now: None,
        }
    }

    /// False: no such key, or too many are waiting.
    pub fn press(&mut self, key: char) -> bool {
        match event(key) {
            Some(event) if self.queue.len() < QUEUE => {
                self.queue.push_back(event);
                true
            }
            _ => false,
        }
    }

    /// While true, the microphone is not sent.
    pub fn busy(&self) -> bool {
        self.now.is_some() || !self.queue.is_empty()
    }

    /// step is the frame in units of the clock of telephone-event, which is
    /// the one of the speech codec.
    pub fn next(&mut self, step: u32) -> Option<Event> {
        let (key, phase) = match self.now {
            Some(now) => now,
            None => (self.queue.pop_front()?, Phase::Sounding(0)),
        };
        let packet = |age: u8, frames: u8, end: bool| {
            let time = (u32::from(frames) * step).min(0xffff) as u16;
            let [high, low] = time.to_be_bytes();
            Some(Event {
                age,
                payload: [key, u8::from(end) << 7 | VOLUME, high, low],
            })
        };
        let last = self.frames;
        let (next, out) = match phase {
            Phase::Sounding(n) if n + 1 < last => (Phase::Sounding(n + 1), packet(n, n + 1, false)),
            Phase::Sounding(n) => (Phase::Ending(1), packet(n, last, true)),
            Phase::Ending(n) if n + 1 < ENDS => {
                (Phase::Ending(n + 1), packet(last - 1 + n, last, true))
            }
            Phase::Ending(n) => (Phase::Gap(1), packet(last - 1 + n, last, true)),
            Phase::Gap(n) => (Phase::Gap(n + 1), None),
        };
        self.now = match next {
            Phase::Gap(n) if n > GAP => None,
            _ => Some((key, next)),
        };
        out
    }
}
