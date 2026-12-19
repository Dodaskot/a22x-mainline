// SPDX-License-Identifier: GPL-2.0-or-later
//! A complete turn reads several hundred small files of the kernel, sysfs and
//! the settings. Seven of them per second took 40 % of a CPU on an idle phone.
//! While the modem reports nothing and no work is open, one turn per second
//! is enough for the signal bars and the switches. Any event of the modem,
//! any request and any timer still gets its turn at once.
use crate::{source::Mark, Result};
use a22x_n084_io::clock;
use std::time::Duration;

const TURN_NS: u64 = 1_000_000_000;
/// The network repeats its registration reports every few seconds. Work that
/// an event starts is open and keeps the full pace by itself.
const ACTIVE_NS: u64 = 2_000_000_000;

#[derive(Default)]
pub(crate) struct Calm {
    mark: Option<Mark>,
    active_until: u64,
    turn_at: u64,
}

impl Calm {
    /// Whether this turn can be left out. quiet: no message and no packet.
    pub(crate) fn skip(
        &mut self,
        quiet: bool,
        rest: impl FnOnce() -> Option<Duration>,
        mark: impl FnOnce() -> Option<Mark>,
    ) -> Result<bool> {
        let now = clock().map_err(|_| "MM wait clock")?.boot_ns;
        Ok(self.decide(now, quiet, rest, mark))
    }

    fn decide(
        &mut self,
        now: u64,
        quiet: bool,
        rest: impl FnOnce() -> Option<Duration>,
        mark: impl FnOnce() -> Option<Mark>,
    ) -> bool {
        // A request alone is answered without a turn and changes no pace.
        if !quiet {
            return false;
        }
        let open = rest().is_none_or(|left| left < Duration::from_millis(150));
        let mark = mark();
        if mark.is_none() || mark != self.mark {
            self.mark = mark;
            self.active_until = now.saturating_add(ACTIVE_NS);
        }
        if open || now < self.active_until || now >= self.turn_at {
            self.turn_at = now.saturating_add(TURN_NS);
            return false;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;

    fn mark(calls: u32) -> Option<Mark> {
        Some(Mark::fixture(calls))
    }

    #[test]
    fn one_turn_per_second_only_while_nothing_happens() {
        let mut calm = Calm::default();
        let long = || Some(Duration::from_secs(60));
        let mut turns = 0;
        // The first sample counts as an event.
        for step in 0..200 {
            turns += u32::from(!calm.decide(step * 150 * MS, true, long, || mark(0)));
        }
        // 14 turns in the first 2 s, then every seventh sample.
        assert_eq!(turns, 14 + 26);
        let now = 200 * 150 * MS;
        assert!(calm.decide(now, true, long, || mark(0)));
        // A request runs its own course and does not end the quiet period.
        assert!(!calm.decide(now, false, || panic!(), || panic!()));
        assert!(calm.decide(now, true, long, || mark(0)));
        // An incoming call gets a turn at once and full pace afterwards.
        assert!(!calm.decide(now, true, long, || mark(1)));
        assert!(!calm.decide(now + 150 * MS, true, long, || mark(1)));
        assert!(!calm.decide(now + ACTIVE_NS + 300 * MS, true, long, || mark(1)));
        assert!(calm.decide(now + ACTIVE_NS + 450 * MS, true, long, || mark(1)));
    }

    #[test]
    fn open_work_timers_and_an_unreadable_state_always_get_a_turn() {
        let mut calm = Calm::default();
        let long = || Some(Duration::from_secs(60));
        calm.decide(0, true, long, || mark(0));
        let now = ACTIVE_NS + 10 * MS;
        assert!(!calm.decide(now, true, long, || mark(0)));
        assert!(calm.decide(now + MS, true, long, || mark(0)));
        assert!(!calm.decide(now + MS, true, || None, || mark(0)));
        let soon = || Some(Duration::from_millis(149));
        assert!(!calm.decide(now + MS, true, soon, || mark(0)));
        for _ in 0..3 {
            assert!(!calm.decide(now + MS, true, long, || None));
        }
    }

    /// The service loop of an idle phone with a registered VoLTE client, as
    /// serve() schedules it: a quiet wake at the latest after 150 ms, a full
    /// turn when Calm allows one, and each turn samples the client again
    /// 150 ms later. `sample` says whether that sample counts in rest().
    fn idle_turns(seconds: u64, sample: bool) -> (u32, u32) {
        const PERIOD: u64 = 150 * MS;
        let mut calm = Calm::default();
        let (mut now, mut wakes, mut turns) = (0, 0, 0);
        let mut next_sample: u64 = 0;
        while now < seconds * 1_000_000_000 {
            wakes += 1;
            let rest = || {
                let left = if sample {
                    next_sample.saturating_sub(now)
                } else {
                    3_600_000_000_000
                };
                Some(Duration::from_nanos(left))
            };
            if !calm.decide(now, true, rest, || mark(0)) {
                turns += 1;
                next_sample = now + PERIOD;
            }
            now += PERIOD;
        }
        (wakes, turns)
    }

    #[test]
    fn a_registered_client_no_longer_keeps_the_full_pace() {
        // Before: the client's sample was always due within 150 ms, so
        // every wake became a full turn, seven per second.
        assert_eq!(idle_turns(60, true), (400, 400));
        // After: 14 turns in the first 2 s, then one per 1.05 s. The cheap
        // quiet wakes (one read of the state node) stay at 150 ms, which
        // keeps the latency of a call or message.
        let (wakes, turns) = idle_turns(60, false);
        assert_eq!(wakes, 400);
        assert_eq!(turns, 14 + 55);
    }
}
