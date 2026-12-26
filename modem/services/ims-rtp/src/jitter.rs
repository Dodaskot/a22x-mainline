// SPDX-License-Identifier: GPL-2.0-or-later
//! The playout buffer. Packets come when the Wi-Fi lets them, the speaker
//! wants one frame every 20 ms. The delay between both follows what the
//! network has done lately. It shrinks only while nobody speaks, and grows
//! also in a word, but then only where a frame is missing anyway.
use crate::{
    amr::{Codec, Frame},
    units, FRAME_NS,
};
use std::collections::{BTreeMap, VecDeque};

/// The delay in frames: never without a reserve, never above 300 ms.
const LEAST: u32 = 2;
const MOST: u32 = 15;
/// So many packets decide about the delay, 5 s of speech.
const HISTORY: usize = 250;
/// Frames ahead of the playout which are kept at all.
const CAPACITY: i32 = 50;
/// Nothing at all for so long, 600 ms, is no jitter either.
const DEAD_NS: u64 = 2 * MOST as u64 * FRAME_NS;
/// So many late frames in a row are no jitter, but another clock.
const LATE: u32 = 25;

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Play {
    Frame(Frame),
    /// Nothing arrived where speech should be. The decoder covers it.
    Lost,
    /// The other side is quiet: comfort noise goes on.
    Quiet,
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct Counts {
    pub played: u32,
    pub lost: u32,
    /// Arrived, but after their time.
    pub late: u32,
    /// Changes of the delay by one frame.
    pub moved: u32,
}

pub struct Buffer {
    codec: Codec,
    /// By frames since the first timestamp.
    frames: BTreeMap<i32, Frame>,
    /// The timestamp of frame number zero.
    zero: Option<u32>,
    /// The frame which is played next, once playout has begun.
    next: Option<i32>,
    /// When the first packet before the playout arrived, and the last one.
    began_ns: u64,
    last_ns: u64,
    /// Arrival minus timestamp of the last packets, in timestamp units.
    transit: VecDeque<i64>,
    /// The last frame played was speech, so the next one is missed.
    speech: bool,
    late: u32,
    counts: Counts,
}

impl Buffer {
    pub fn new(codec: Codec) -> Self {
        Self {
            codec,
            frames: BTreeMap::new(),
            zero: None,
            next: None,
            began_ns: 0,
            last_ns: 0,
            transit: VecDeque::new(),
            speech: false,
            late: 0,
            counts: Counts::default(),
        }
    }

    pub fn counts(&self) -> Counts {
        self.counts
    }

    /// Another source, or its clock was set. The counters go on.
    pub fn restart(&mut self) {
        *self = Self {
            counts: self.counts,
            ..Self::new(self.codec)
        };
    }

    /// The wanted delay in frames: the spread of the arrival times.
    pub fn target(&self) -> u32 {
        let mut all: Vec<i64> = self.transit.iter().copied().collect();
        all.sort_unstable();
        let (Some(first), Some(last)) = (all.first(), all.get(all.len() * 98 / 100)) else {
            return LEAST;
        };
        let step = i64::from(self.codec.step());
        let spread = ((last - first) as u64).div_ceil(step as u64);
        (spread as u32).saturating_add(1).clamp(LEAST, MOST)
    }

    /// The frames of one packet, of which the first has this timestamp.
    pub fn push(&mut self, timestamp: u32, frames: Vec<Frame>, now_ns: u64) {
        let step = self.codec.step();
        let zero = *self.zero.get_or_insert(timestamp);
        let units = units(now_ns, self.codec.rate());
        let away = timestamp.wrapping_sub(zero) as i32;
        let number = away.div_euclid(step as i32);
        if let Some(next) = self.next {
            let ahead = number.saturating_sub(next);
            if ahead < 0 {
                self.late += 1;
            } else {
                self.late = 0;
            }
            if self.late > LATE || ahead > CAPACITY {
                self.restart();
                return self.push(timestamp, frames, now_ns);
            }
        } else if self.frames.is_empty() {
            self.began_ns = now_ns;
        }
        self.last_ns = now_ns;
        if self.transit.len() == HISTORY {
            self.transit.pop_front();
        }
        self.transit.push_back(units as i64 - i64::from(away));
        for (i, frame) in (number..).zip(frames) {
            if self.next.is_some_and(|next| i < next) {
                self.counts.late += u32::from(frame.some());
            } else if frame.some() {
                self.frames.entry(i).or_insert(frame);
            }
        }
    }

    /// Exactly once per 20 ms of the sound card.
    pub fn pull(&mut self, now_ns: u64) -> Play {
        let target = self.target();
        let Some(next) = self.next else {
            let Some((&first, _)) = self.frames.first_key_value() else {
                return Play::Quiet;
            };
            let wait = u64::from(target) * FRAME_NS;
            if now_ns < self.began_ns.saturating_add(wait) {
                return Play::Quiet;
            }
            self.next = Some(first);
            return self.pull(now_ns);
        };
        let delay = self.delay(next, now_ns);
        let found = self.frames.get(&next).cloned();
        let quiet = found.as_ref().map_or(!self.speech, |f| f.quiet(self.codec));
        if quiet {
            // Between two words nobody hears a frame more or less.
            let spare = delay - i64::from(target) - 1;
            if found.is_none() && spare > 0 {
                // After a stop of the sound card this can be a lot.
                let there = self.frames.range(next..).next();
                let empty = there.map_or(i64::MAX, |(i, _)| i64::from(i - next));
                let skip = spare.min(empty).min(i32::MAX.into()) as i32;
                self.counts.moved += skip as u32;
                self.next = Some(next.saturating_add(skip));
                return self.pull(now_ns);
            }
            if delay < i64::from(target) {
                self.counts.moved += 1;
                return Play::Quiet;
            }
        } else if found.is_none() {
            // Speech which ends without a word about it: a dead line.
            if now_ns.saturating_sub(self.last_ns) > DEAD_NS {
                self.restart();
                return Play::Quiet;
            }
            // It may still come, and so may the ones behind it.
            if delay < i64::from(target) {
                self.counts.moved += 1;
                return Play::Lost;
            }
        }
        self.frames.remove(&next);
        self.next = Some(next + 1);
        match found {
            Some(frame) => {
                self.speech = frame.speech(self.codec);
                self.counts.played += 1;
                Play::Frame(frame)
            }
            None if self.speech => {
                self.counts.lost += 1;
                Play::Lost
            }
            None => Play::Quiet,
        }
    }

    /// Frames between the arrival of this one, had it come as fast as the
    /// fastest, and now.
    fn delay(&self, number: i32, now_ns: u64) -> i64 {
        let step = i64::from(self.codec.step());
        let fastest = self.transit.iter().min().copied().unwrap_or(0);
        let arrival = fastest + i64::from(number) * step;
        (units(now_ns, self.codec.rate()) as i64 - arrival).div_euclid(step)
    }
}
