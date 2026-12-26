// SPDX-License-Identifier: GPL-2.0-or-later
//! A complete turn reads several hundred small files of the kernel, sysfs and
//! the settings. Seven of them per second took 40 % of a CPU on an idle
//! phone, and one per second with a sample of the state node every 150 ms
//! still kept the service at 12 % and fifty wakeups a second.
//!
//! While the modem reports nothing and no work is open, the service now
//! sleeps: one read of the state node per second (calls and messages of the
//! modem move its counters), one complete turn every ten seconds for what
//! the counters leave out (signal bars), and every real timer at its time.
//! A request, an IMS packet and any open work are not paced here at all.
//! The kernel module offers no readiness on its debugfs nodes, so the
//! state node is the one remaining poll.
use crate::{source::Mark, Result};
use a22x_n084_io::clock;
use std::time::Duration;

/// A timer this near keeps the full pace of the service.
const NEAR_NS: u64 = 150_000_000;
/// Keep both the wait to a sample and a full lead for every other timer.
pub(crate) const TWO_WINDOWS: Duration = Duration::from_nanos(2 * NEAR_NS);
/// After a change of the counters: the turn of the event and two more,
/// for the records that arrive with it. Work that an event starts is open
/// and keeps the full pace by itself. The network repeats its registration
/// reports every few seconds, so a longer window kept the full pace.
const FOLLOW_NS: u64 = 450_000_000;
/// A complete turn while nothing happens.
const TURN_NS: u64 = 10_000_000_000;
/// One read of the state node: the delay of a call or message of the modem.
const SAMPLE_NS: u64 = 1_000_000_000;

/// What the service does at a wake.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// A complete turn, at the pace of the work.
    Turn,
    /// Nothing to do: sleep this long unless a message or packet comes.
    Rest(Duration),
}

/// An idle line's next poll is an absolute BOOTTIME target. Charging the
/// marker and admission checks to the wait budget must not move that target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pause {
    Relative(Duration),
    Until(u64),
}

#[derive(Default)]
pub(crate) struct Calm {
    mark: Option<Mark>,
    active_until: u64,
    registration: bool,
    candidate: Option<u32>,
    turn_at: u64,
}

impl Calm {
    /// quiet: no message and no packet.
    pub(crate) fn step(
        &mut self,
        quiet: bool,
        rest: impl FnOnce() -> Option<Duration>,
        source: &mut crate::source::Source,
        idle_sample: impl FnOnce(&crate::source::Source) -> Option<u64>,
    ) -> Result<Option<Pause>> {
        let now = clock().map_err(|_| "MM wait clock")?.boot_ns;
        let left = quiet.then(rest).flatten();
        let mark = quiet.then(|| source.mark().ok()).flatten();
        Ok(self.pause(now, quiet, || left, || mark, || idle_sample(source)))
    }

    fn pause(
        &mut self,
        now: u64,
        quiet: bool,
        rest: impl FnOnce() -> Option<Duration>,
        mark: impl FnOnce() -> Option<Mark>,
        idle_sample: impl FnOnce() -> Option<u64>,
    ) -> Option<Pause> {
        let regular = self.turn_at;
        let left = quiet.then(rest).flatten();
        if let Step::Rest(sleep) = self.decide(now, quiet, || left, mark) {
            return Some(Pause::Relative(sleep));
        }
        // Keep the marker check at the start of the 150 ms window. Only
        // an unchanged complete mark, no follow-up, and a still-future
        // inactive IMS poll can excuse its otherwise empty advance turn.
        // On expiry or any veto the normal full turn goes ahead now.
        if now < self.active_until
            || now >= regular
            || left.is_none_or(|d| d.is_zero() || d >= Duration::from_nanos(NEAR_NS))
        {
            return None;
        }
        let at = idle_sample()?;
        if at <= now || at - now > NEAR_NS || at > regular {
            return None;
        }
        self.turn_at = regular;
        Some(Pause::Until(at))
    }

    /// Only after the event's full publication and scan. Leave the old
    /// full-speed window intact unless that scan consumed exactly the
    /// expected registration and nothing else.
    pub(crate) fn scanned(&mut self, registration: Option<u32>) {
        self.registration = self
            .candidate
            .take()
            .is_some_and(|seq| registration == Some(seq));
    }

    pub(crate) fn decide(
        &mut self,
        now: u64,
        quiet: bool,
        rest: impl FnOnce() -> Option<Duration>,
        mark: impl FnOnce() -> Option<Mark>,
    ) -> Step {
        self.candidate = None;
        if !quiet {
            self.registration = false;
            return Step::Turn;
        }
        let left = rest().map(|d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
        let open = left.is_none_or(|left| left < NEAR_NS);
        // Keep the original full pace when a timer will enter its
        // protected interval by the next marker check.
        if left.is_none_or(|ns| ns <= 2 * NEAR_NS) || now >= self.active_until {
            self.registration = false;
        }
        let mark = mark();
        if mark.is_none() || mark != self.mark {
            if !open && (now >= self.active_until || self.registration) {
                self.candidate = mark
                    .as_ref()
                    .zip(self.mark.as_ref())
                    .and_then(|(new, before)| new.secondary_after(before));
            }
            self.registration = false;
            self.mark = mark;
            self.active_until = now.saturating_add(FOLLOW_NS);
        }
        if open || now < self.active_until || now >= self.turn_at {
            // Keep the exact original deadline calculation on every
            // follow-up, including a marker-only check. Shifting the
            // regular turn changes the phase of subsequent call checks.
            let due = now >= self.turn_at;
            self.turn_at = now.saturating_add(TURN_NS);
            if !self.registration || due {
                return Step::Turn;
            }
        }
        // Wake for the next sample, the next regular turn, or when a timer
        // comes near, whichever is first.
        // Still check the complete mark at every 150 ms follow-up,
        // including the end of the original window.
        let sample = if self.registration {
            (self.active_until - now).min(NEAR_NS)
        } else {
            SAMPLE_NS
        };
        let sleep = [
            sample,
            self.turn_at - now,
            left.map_or(u64::MAX, |l| l - NEAR_NS),
        ]
        .into_iter()
        .min()
        .unwrap_or(SAMPLE_NS)
        .max(1_000_000);
        Step::Rest(Duration::from_nanos(sleep))
    }
}

/// serve() as the scheduler sees it, for the tests: the wakes and complete
/// turns of `seconds`, with `event` saying at which wakes the counters move
/// and `rest` what the service reports. After a turn the service samples
/// again after `period` (Manager::wait()).
#[cfg(test)]
pub(crate) fn simulate(
    seconds: u64,
    period: u64,
    mut rest: impl FnMut(u64) -> Option<Duration>,
    mut event: impl FnMut(u64) -> u32,
) -> (u32, u32) {
    let mut calm = Calm::default();
    let (mut now, mut wakes, mut turns) = (0u64, 0u32, 0u32);
    while now < seconds * 1_000_000_000 {
        wakes += 1;
        let counters = event(now);
        match calm.decide(now, true, || rest(now), || Some(Mark::fixture(counters))) {
            Step::Turn => {
                turns += 1;
                now += period;
            }
            Step::Rest(sleep) => now += u64::try_from(sleep.as_nanos()).unwrap(),
        }
    }
    (wakes, turns)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;
    const S: u64 = 1_000_000_000;
    const PERIOD: u64 = 150 * MS;

    fn mark(calls: u32) -> Option<Mark> {
        Some(Mark::fixture(calls))
    }

    fn long(_: u64) -> Option<Duration> {
        Some(Duration::from_secs(3600))
    }

    #[test]
    fn a_settled_phone_reads_one_node_a_second_and_turns_every_ten() {
        // Ten quiet minutes, nothing open, the counters never move.
        let (wakes, turns) = simulate(600, PERIOD, long, |_| 0);
        // The first sample counts as an event: three turns. Then one turn
        // every ten seconds, each followed by one sample after 150 ms.
        assert!(turns <= 3 + 60, "{turns} turns");
        assert!(wakes <= 2 + 600 + 60, "{wakes} wakes");
        // The budget of the owner: at most 2 wakes a second on average.
        assert!(wakes <= 2 * 600);
    }

    #[test]
    fn a_registration_report_every_five_seconds_costs_three_turns() {
        // Before: two seconds of the full pace per report, 14 turns each.
        let (wakes, turns) = simulate(600, PERIOD, long, |now| (now / (5 * S)) as u32);
        assert!(turns <= 3 * 121 + 60, "{turns} turns");
        assert!(wakes <= 2 * 600, "{wakes} wakes");
    }

    #[test]
    fn a_real_timer_gets_its_turn_on_time() {
        // A timer due at 42.5 s: the regular turns before it, then the
        // service wakes as the timer comes near and turns at once.
        let due = 42_500 * MS;
        let mut calm = Calm::default();
        let rest = |now: u64| Some(Duration::from_nanos(due.saturating_sub(now)));
        let (mut now, mut turns) = (0, vec![]);
        while now < due {
            match calm.decide(now, true, || rest(now), || mark(0)) {
                Step::Turn => {
                    turns.push(now);
                    now += PERIOD;
                }
                Step::Rest(sleep) => now += sleep.as_nanos() as u64,
            }
        }
        let late: Vec<_> = turns.iter().filter(|&&t| t >= S).map(|t| t / MS).collect();
        assert_eq!(late.len(), 5, "{late:?}");
        assert_eq!(&late[..4], [10_300, 20_300, 30_300, 40_300].as_slice());
        assert!((42_350..=42_500).contains(&late[4]), "{late:?}");
    }

    #[test]
    fn open_work_events_and_an_unreadable_state_always_get_a_turn() {
        let mut calm = Calm::default();
        let quiet = || Some(Duration::from_secs(60));
        assert_eq!(calm.decide(0, true, quiet, || mark(0)), Step::Turn);
        let now = FOLLOW_NS + 10 * MS;
        assert!(matches!(
            calm.decide(now, true, quiet, || mark(0)),
            Step::Rest(_)
        ));
        // A request runs its own course and does not end the quiet period.
        assert_eq!(
            calm.decide(now, false, || panic!(), || panic!()),
            Step::Turn
        );
        assert!(matches!(
            calm.decide(now, true, quiet, || mark(0)),
            Step::Rest(_)
        ));
        // Open work, a near timer, a moved counter, an unreadable node.
        assert_eq!(calm.decide(now, true, || None, || mark(0)), Step::Turn);
        let soon = || Some(Duration::from_millis(149));
        assert_eq!(calm.decide(now, true, soon, || mark(0)), Step::Turn);
        assert_eq!(calm.decide(now, true, quiet, || mark(1)), Step::Turn);
        assert_eq!(
            calm.decide(now + PERIOD, true, quiet, || mark(1)),
            Step::Turn
        );
        assert!(matches!(
            calm.decide(now + FOLLOW_NS, true, quiet, || mark(1)),
            Step::Rest(_)
        ));
        for _ in 0..3 {
            assert_eq!(calm.decide(now, true, quiet, || None), Step::Turn);
        }
    }

    #[test]
    fn the_sleep_never_passes_a_timer_or_the_next_turn() {
        let mut calm = Calm::default();
        calm.decide(0, true, || Some(Duration::from_secs(60)), || mark(0));
        let now = 9_700 * MS;
        // Next regular turn at 10 s.
        assert_eq!(
            calm.decide(now, true, || Some(Duration::from_secs(60)), || mark(0)),
            Step::Rest(Duration::from_millis(300))
        );
        // A timer 400 ms ahead: wake when it is 150 ms away.
        assert_eq!(
            calm.decide(now, true, || Some(Duration::from_millis(400)), || mark(0)),
            Step::Rest(Duration::from_millis(250))
        );
    }

    fn settled() -> Calm {
        let mut c = Calm::default();
        assert_eq!(
            c.decide(0, true, || long(0), || Some(Mark::report(40))),
            Step::Turn
        );
        c
    }

    fn moved(proof: Option<u32>) -> Calm {
        let mut c = settled();
        assert_eq!(
            c.decide(S, true, || long(S), || Some(Mark::report(41))),
            Step::Turn
        );
        c.scanned(proof);
        c
    }

    #[test]
    fn only_a_matching_completed_scan_can_replace_turns_with_the_same_marker_checks() {
        for proof in [None, Some(40), Some(41), Some(42)] {
            let mut c = moved(proof);
            for offset in [PERIOD, 2 * PERIOD] {
                let now = S + offset;
                let step = c.decide(now, true, || long(now), || Some(Mark::report(41)));
                assert_eq!(
                    step,
                    if proof == Some(41) {
                        Step::Rest(Duration::from_nanos(PERIOD))
                    } else {
                        Step::Turn
                    }
                );
            }
            assert_eq!(
                c.decide(S + FOLLOW_NS, true, || long(S), || Some(Mark::report(41))),
                Step::Rest(Duration::from_secs(1))
            );
        }
        // An event without a publication during its full turn cannot
        // borrow evidence from the next turn.
        let mut c = settled();
        assert_eq!(
            c.decide(S, true, || long(S), || Some(Mark::report(41))),
            Step::Turn
        );
        assert_eq!(
            c.decide(S + PERIOD, true, || long(S), || Some(Mark::report(41))),
            Step::Turn
        );
        c.scanned(Some(41));
        assert_eq!(
            c.decide(S + 2 * PERIOD, true, || long(S), || Some(Mark::report(41))),
            Step::Turn
        );
    }

    #[test]
    fn calls_sms_unreadable_marks_and_open_work_get_the_original_wake_and_follow_up() {
        for at in [1, 2, 3] {
            for event in ["incoming", "unreadable", "packet", "open", "timer"] {
                let mut c = moved(Some(41));
                for n in 1..at {
                    let step =
                        c.decide(S + n * PERIOD, true, || long(S), || Some(Mark::report(41)));
                    assert_eq!(step, Step::Rest(Duration::from_nanos(PERIOD)));
                }
                let now = S + at * PERIOD;
                let deadlines = || match event {
                    "timer" => Some(Duration::from_millis(149)),
                    "open" => None,
                    _ => long(now),
                };
                let read = || match event {
                    "incoming" => mark(1),
                    "unreadable" => None,
                    _ => Some(Mark::report(41)),
                };
                assert_eq!(
                    c.decide(now, event != "packet", deadlines, read),
                    Step::Turn,
                    "{event}"
                );
                if matches!(event, "incoming" | "unreadable") {
                    for n in 1..=2 {
                        assert_eq!(
                            c.decide(now + n * PERIOD, true, || long(now), read),
                            Step::Turn
                        );
                    }
                } else if at == 1 {
                    assert_eq!(c.decide(now + PERIOD, true, || long(now), read), Step::Turn);
                }
            }
        }
        // A known registration arriving during another event's protected
        // window does not shorten it, even with a matching row.
        let mut c = settled();
        assert_eq!(
            c.decide(PERIOD, true, || long(0), || Some(Mark::report(41))),
            Step::Turn
        );
        c.scanned(Some(41));
        for n in [2, 3] {
            assert_eq!(
                c.decide(n * PERIOD, true, || long(0), || Some(Mark::report(41))),
                Step::Turn
            );
        }
    }

    #[test]
    fn a_verified_registration_never_defers_a_timer_or_another_registration() {
        let mut c = moved(Some(41));
        assert_eq!(
            c.decide(
                S + PERIOD,
                true,
                || Some(Duration::from_millis(190)),
                || Some(Mark::report(41))
            ),
            Step::Turn
        );
        let mut c = moved(Some(41));
        assert_eq!(
            c.decide(
                S + PERIOD + 40 * MS,
                true,
                || long(S),
                || Some(Mark::report(42))
            ),
            Step::Turn
        );
        c.scanned(Some(42));
        assert_eq!(
            c.decide(
                S + PERIOD + 190 * MS,
                true,
                || long(S),
                || Some(Mark::report(42))
            ),
            Step::Rest(Duration::from_nanos(PERIOD))
        );
    }

    #[test]
    fn first_call_turn_matches_the_unmodified_schedule_at_every_arrival_offset() {
        let registration = Mark::report(41);
        let incoming = Mark::fixture(1);
        let before = moved(None);
        let after = moved(Some(41));
        let answer = |policy: &Calm, at: u64| {
            let mut c = Calm {
                mark: policy.mark.clone(),
                active_until: policy.active_until,
                registration: policy.registration,
                turn_at: policy.turn_at,
                candidate: None,
            };
            let mut now = S + PERIOD;
            loop {
                let seen = now >= at;
                let step = c.decide(
                    now,
                    true,
                    || long(now),
                    || {
                        Some(if seen {
                            incoming.clone()
                        } else {
                            registration.clone()
                        })
                    },
                );
                if seen {
                    assert_eq!(step, Step::Turn);
                    return now;
                }
                now += match step {
                    Step::Turn => PERIOD,
                    Step::Rest(d) => d.as_nanos() as u64,
                };
            }
        };
        // Include the end of the follow-up, all one-second checks, the
        // next ten-second turn and the check immediately following it.
        for ms in 1..=11_000 {
            let at = S + ms * MS;
            assert_eq!(answer(&before, at), answer(&after, at), "offset {ms}");
        }
    }

    #[test]
    fn registration_model_counts_completed_turns_separately_from_marker_checks() {
        for seconds in [0, 5, 10, 20] {
            let replay = |allow: bool| {
                let mut now = 0;
                let mut c = Calm::default();
                let mut checks = Vec::new();
                let mut turns = 0;
                let end = if seconds == 0 { 78 * S } else { 600 * S };
                while now < end {
                    let seq = 40
                        + if seconds == 0 {
                            [20_000, 20_200, 33_000]
                                .into_iter()
                                .filter(|ms| now >= ms * MS)
                                .count() as u32
                        } else {
                            (now / (seconds * S)) as u32
                        };
                    let report = if seconds == 0 && now >= 56_600 * MS {
                        Mark::fixture(u32::from(now >= 56_800 * MS))
                    } else {
                        Mark::report(seq)
                    };
                    checks.push(now);
                    match c.decide(now, true, || long(now), || Some(report)) {
                        Step::Turn => {
                            turns += 1;
                            c.scanned(allow.then_some(seq));
                            now += PERIOD;
                        }
                        Step::Rest(d) => now += d.as_nanos() as u64,
                    }
                }
                (checks, turns)
            };
            let old = replay(false);
            let new = replay(true);
            assert_eq!(old.0, new.0, "marker times differ for {seconds}");
            eprintln!(
                "interval={seconds} checks={} turns={}->{}",
                old.0.len(),
                old.1,
                new.1
            );
            assert!(new.1 < old.1);
        }
    }

    #[test]
    fn only_a_future_idle_sample_can_skip_the_advance_turn() {
        let now = 5 * S;
        let fresh = || Calm {
            mark: mark(0),
            turn_at: now + 7 * S,
            ..Default::default()
        };
        let left = || Some(Duration::from_millis(145));
        let sample = || Some(now + 145 * MS);
        let mut c = fresh();
        assert_eq!(
            c.pause(now, true, left, || mark(0), sample),
            Some(Pause::Until(now + 145 * MS))
        );
        assert_eq!(c.turn_at, now + 7 * S);
        assert_eq!(
            c.pause(
                now + 145 * MS,
                true,
                || Some(Duration::ZERO),
                || mark(0),
                || panic!()
            ),
            None
        );
        for at in [
            None,
            Some(now),
            Some(now - 1),
            Some(now + PERIOD + 1),
            Some(u64::MAX),
        ] {
            assert_eq!(fresh().pause(now, true, left, || mark(0), || at), None);
        }
        let mut c = fresh();
        c.turn_at = now + MS;
        assert_eq!(c.pause(now, true, left, || mark(0), sample), None);
        let mut c = fresh();
        c.active_until = now + MS;
        assert_eq!(c.pause(now, true, left, || mark(0), || panic!()), None);
        // Busy work, messages, packets, missing or changed counters all take
        // their ordinary complete turn. The original follow-up still holds.
        assert_eq!(
            fresh().pause(now, true, || None, || mark(0), || panic!()),
            None
        );
        assert_eq!(
            fresh().pause(now, false, || panic!(), || panic!(), || panic!()),
            None
        );
        for changed in [None, mark(1)] {
            let mut c = fresh();
            assert_eq!(c.pause(now, true, left, || changed, || panic!()), None);
            assert_eq!(c.active_until, now + FOLLOW_NS);
        }
    }

    #[test]
    fn an_idle_ims_poll_keeps_all_marker_and_sample_times() {
        // Start after the initial event window. The idle line does no work
        // before its one-second poll. Its registered peer has no pending IO.
        // Vary both the time to reach the poll and the wait overshoot.
        for cost in [0, MS, 25 * MS, 85 * MS] {
            for late in [0, 1, MS, 12 * MS] {
                let run = |merge: bool| {
                    let mut c = Calm {
                        mark: mark(0),
                        turn_at: TURN_NS,
                        ..Default::default()
                    };
                    let mut now = PERIOD;
                    let mut at = S;
                    let mut ticks = Vec::new();
                    let mut polls = Vec::new();
                    let mut turns = 0;
                    while now < 60 * S {
                        let pause = c.pause(
                            now,
                            true,
                            || Some(Duration::from_nanos(at.saturating_sub(now))),
                            || {
                                ticks.push(now);
                                mark(0)
                            },
                            || merge.then_some(at),
                        );
                        match pause {
                            None => {
                                turns += 1;
                                if now + cost >= at {
                                    polls.push(now + cost);
                                    at = now + cost + S;
                                }
                                now = (now + PERIOD).min(at);
                            }
                            Some(Pause::Relative(d)) => now += d.as_nanos() as u64,
                            Some(Pause::Until(deadline)) => now = deadline,
                        }
                        now += late;
                    }
                    (ticks, polls, turns)
                };
                let (ticks, polls, before) = run(false);
                let (checks, samples, after) = run(true);
                // Equal complete marker schedules imply equal detection
                // times for a call or SMS arriving at any offset.
                assert_eq!(ticks, checks);
                assert_eq!(polls, samples);
                assert!(after > 0 && after * 2 <= before + 1);
            }
        }
    }
}
