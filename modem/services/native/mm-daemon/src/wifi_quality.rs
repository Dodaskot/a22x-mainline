// SPDX-License-Identifier: GPL-2.0-or-later
//! How good the way of a call over Wi-Fi is, as one word for the user. The
//! words change slowly: a client shows a warning for them, and a single bad
//! second is not worth one. The limits are of this service. The firmware of
//! the phone has its own ones in a closed library.
use crate::wifi_sound::Health;
use std::collections::VecDeque;

const SECOND: u64 = 1_000_000_000;
/// Losses are counted over this many readings, one in a second.
const WINDOW: usize = 5;
/// Too few frames to say anything: the other side is quiet.
const FRAMES: u32 = 50;
/// In percent. The codec covers less without a word being lost.
const LOSING: u32 = 10;
const FINE: u32 = 4;
/// In percent of NetworkManager: about -88 and -82 dBm.
const WEAK: u8 = 25;
const STRONG: u8 = 36;
/// Seconds without sound and without a report of the other side.
const DEAD: u32 = 6;
const TURNS_IN: u32 = 3;
const TURNS_OUT: u32 = 10;

#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord)]
pub(super) enum Quality {
    Good,
    WeakWifi,
    Losing,
    Silent,
}

impl Quality {
    pub(super) fn word(self) -> &'static str {
        match self {
            Self::Good => "good",
            Self::WeakWifi => "weak-wifi",
            Self::Losing => "losing",
            Self::Silent => "silent",
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Bad {
    weak: bool,
    losing: bool,
    silent: bool,
}

impl Bad {
    fn worst(self) -> Quality {
        match self {
            Self { silent: true, .. } => Quality::Silent,
            Self { losing: true, .. } => Quality::Losing,
            Self { weak: true, .. } => Quality::WeakWifi,
            _ => Quality::Good,
        }
    }
}

#[derive(Default)]
pub(super) struct Meter {
    next_ns: u64,
    last: Option<Health>,
    /// Played and lost frames of each second.
    window: VecDeque<(u32, u32)>,
    word: Option<Quality>,
    /// Readings in a row whose window has too many losses.
    lossy: usize,
    /// Readings in a row which ask for another word.
    turns: u32,
}

impl Meter {
    /// The present word, without a new reading.
    pub(super) fn word(&self) -> Option<Quality> {
        self.word
    }

    /// None without a call over Wi-Fi. A new call starts from the beginning.
    pub(super) fn feed(
        &mut self,
        now: u64,
        call: bool,
        health: Option<Health>,
        strength: Option<u8>,
    ) -> Option<Quality> {
        if !call {
            *self = Self::default();
            return None;
        }
        if now < self.next_ns {
            return self.word;
        }
        self.next_ns = now + SECOND;
        if let Some(health) = health {
            let last = self.last.replace(health).unwrap_or(health);
            // The counts of a new stream begin at zero.
            let since = |new: u32, old: u32| new.checked_sub(old);
            match (
                since(health.played, last.played),
                since(health.lost, last.lost),
            ) {
                (Some(played), Some(lost)) => self.window.push_back((played, lost)),
                _ => self.window.clear(),
            }
            if self.window.len() > WINDOW {
                self.window.pop_front();
            }
        }
        let word = self.word.unwrap_or(Quality::Good);
        let (played, lost) = self
            .window
            .iter()
            .fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
        // One second alone would weigh too much in a call which has just begun.
        let share = (self.window.len() == WINDOW && played + lost >= FRAMES)
            .then(|| lost * 100 / (played + lost));
        // What has been told goes away only when it is clearly over.
        // One burst stays in the window for all its readings. More of them mean
        // two windows in a row, each with its own losses.
        self.lossy = if share.is_some_and(|s| s >= LOSING) {
            self.lossy + 1
        } else {
            0
        };
        let bad = Bad {
            weak: strength.is_some_and(|s| {
                s <= if word == Quality::WeakWifi {
                    STRONG
                } else {
                    WEAK
                }
            }),
            losing: if word == Quality::Losing {
                share.is_some_and(|s| s >= FINE)
            } else {
                self.lossy > WINDOW
            },
            silent: self.last.is_some_and(|h| h.deaf || h.dead >= DEAD),
        };
        let wanted = bad.worst();
        if wanted == word {
            self.turns = 0;
        } else {
            self.turns += 1;
            // Silence and losses were counted in seconds already.
            let enough = match wanted {
                Quality::Silent => 1,
                Quality::Losing if word != Quality::Silent => 1,
                worse if worse > word => TURNS_IN,
                _ => TURNS_OUT,
            };
            if self.turns >= enough {
                self.turns = 0;
                self.word = Some(wanted);
                return self.word;
            }
        }
        self.word = Some(word);
        self.word
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Call {
        meter: Meter,
        now: u64,
        health: Health,
        strength: Option<u8>,
    }

    impl Call {
        fn new() -> Self {
            Self {
                meter: Meter::default(),
                now: 7,
                health: Health::default(),
                strength: Some(80),
            }
        }

        /// Seconds until this word, with so many lost frames of 50.
        fn until(&mut self, word: Quality, lost: u32) -> u32 {
            for second in 0..60 {
                if self.step(lost) == Some(word) {
                    return second;
                }
            }
            panic!("never {word:?}")
        }

        fn step(&mut self, lost: u32) -> Option<Quality> {
            self.now += SECOND;
            self.health.played += 50 - lost;
            self.health.lost += lost;
            let read = |m: &mut Meter| m.feed(self.now, true, Some(self.health), self.strength);
            let word = read(&mut self.meter);
            // Between two readings nothing is counted twice.
            assert_eq!(read(&mut self.meter), word);
            word
        }
    }

    #[test]
    fn a_bad_second_is_no_warning_and_a_bad_way_is_one() {
        let mut c = Call::new();
        for lost in [0, 0, 20, 0, 1, 0, 2, 0, 0, 0] {
            assert_eq!(c.step(lost), Some(Quality::Good));
        }
        assert!((WINDOW as u32..=9).contains(&c.until(Quality::Losing, 10)));
        // A little better is not good yet.
        for _ in 0..30 {
            assert_eq!(c.step(3), Some(Quality::Losing));
        }
        assert!(c.until(Quality::Good, 0) >= TURNS_OUT);
    }

    #[test]
    fn a_burst_in_a_good_call_is_no_warning() {
        // A call which its user found good lost half a second at a time.
        for burst in [&[25][..], &[12, 13], &[50], &[30, 20]] {
            let mut c = Call::new();
            for _ in 0..3 {
                for lost in burst.iter().copied().chain([0; 9]) {
                    assert_eq!(c.step(lost), Some(Quality::Good), "{burst:?}");
                }
            }
            // The same losses again and again are a bad way.
            c.until(Quality::Losing, 10);
        }
    }

    #[test]
    fn a_weak_wifi_is_told_unless_something_worse_is() {
        let mut c = Call::new();
        c.step(0);
        c.strength = Some(20);
        assert_eq!(c.until(Quality::WeakWifi, 0), TURNS_IN - 1);
        c.strength = Some(30);
        for _ in 0..20 {
            assert_eq!(c.step(0), Some(Quality::WeakWifi));
        }
        c.until(Quality::Losing, 25);
        c.strength = Some(20);
        // The losses end, the weak Wi-Fi does not.
        c.until(Quality::WeakWifi, 0);
        c.strength = None;
        assert_eq!(c.until(Quality::Good, 0), TURNS_OUT - 1);
    }

    #[test]
    fn a_pause_of_the_other_side_is_not_silence() {
        let mut c = Call::new();
        c.step(0);
        // Quiet or held: reports still come.
        for silence in 1..40 {
            c.now += SECOND;
            c.health.silence = silence;
            let word = c.meter.feed(c.now, true, Some(c.health), c.strength);
            assert_eq!(word, Some(Quality::Good));
        }
        c.health.dead = DEAD;
        c.now += SECOND;
        let word = c.meter.feed(c.now, true, Some(c.health), c.strength);
        assert_eq!(word, Some(Quality::Silent));
        c.health.dead = 0;
        assert_eq!(c.until(Quality::Good, 0), TURNS_OUT - 1);
        // The next call has no history.
        c.until(Quality::Losing, 25);
        assert_eq!(c.meter.feed(c.now, false, None, None), None);
        c.health = Health::default();
        assert_eq!(c.step(0), Some(Quality::Good));
    }

    #[test]
    fn a_new_stream_in_one_call_is_no_loss() {
        let mut c = Call::new();
        for _ in 0..10 {
            c.step(1);
        }
        c.health = Health {
            lost: 3,
            ..Health::default()
        };
        for _ in 0..10 {
            assert_eq!(c.step(0), Some(Quality::Good));
        }
    }
}
