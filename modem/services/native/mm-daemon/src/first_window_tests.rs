// SPDX-License-Identifier: GPL-2.0-or-later
//! The real pacing of the service loop with the times of real starts.
use super::*;
use crate::{
    calm::{Calm, Step},
    source::Mark,
};
use std::time::Duration;

const MS: u64 = 1_000_000;
const TURN: u64 = 150 * MS;

/// Milliseconds: first command, registration, answer to the home lookup.
struct Start(&'static str, u64, u64, u64);

/// gn3 and q125-4 from records, the others from the journal within 0.2 s.
const STARTS: [Start; 6] = [
    Start("gn3", 9_914, 14_041, 570),
    Start("q114", 9_650, 13_450, 550),
    Start("q125-1", 9_620, 13_250, 210),
    Start("q125-2", 9_620, 13_400, 360),
    Start("q125-3", 9_652, 13_430, 570),
    Start("q125-4", 9_625, 13_449, 350),
];

/// When the service hands over the profile. The worst case: no work is open
/// apart from the window itself (SIM2 often has some at a start), and nothing is reported after the registration: the
/// session is closed. The lookup may start 6 s after the first command.
fn staged(start: &Start, window: bool) -> Option<u64> {
    let (run, registered, answer) = (start.1 * MS, start.2 * MS, start.3 * MS);
    let mut calm = Calm::default();
    let mut first = FirstWindow::default();
    let (mut now, mut asked) = (run + 2_000 * MS, None);
    while now < registered + 60_000 * MS {
        let open = window && first.open(now);
        let events = u32::from(now >= registered);
        let rest = || (!open).then_some(Duration::from_secs(3_600));
        match calm.decide(now, true, rest, || Some(Mark::fixture(events))) {
            Step::Rest(sleep) => now += sleep.as_nanos() as u64,
            Step::Turn => {
                first.seen(run, now >= registered, now);
                if now >= registered && now >= run + 6_000 * MS {
                    let at = *asked.get_or_insert(now);
                    if now >= at + answer {
                        return Some(now / MS);
                    }
                }
                now += TURN;
            }
        }
    }
    None
}

#[test]
fn a_quiet_modem_cannot_sleep_through_the_window() {
    for start in &STARTS {
        // The module opens the session at the latest then.
        let limit = (start.1 + 8_500).max(start.2 + 3_000);
        let before = staged(start, false).unwrap();
        let after = staged(start, true).unwrap();
        eprintln!(
            "{}: profile without the pace {before} ms, with it {after} ms, limit {limit} ms",
            start.0
        );
        assert!(before > limit, "{}", start.0);
        assert!(after + 1_000 < limit, "{}", start.0);
    }
    // A late one is seen with the next sample of the idle service, up to a
    // second later. The module waits 3 s for it.
    for registered in (16_000..60_000).step_by(1_370) {
        let start = Start("late", 9_625, registered, 550);
        assert!(staged(&start, true).unwrap() < registered + 2_000);
    }
}

#[test]
fn the_pace_ends_with_the_window() {
    let mut w = FirstWindow::default();
    assert!(!w.open(0));
    let run = 9_625 * MS;
    // No network at all: the pace of a start is not kept for ever.
    for t in (run..run + 60_000 * MS).step_by(TURN as usize) {
        w.seen(run, false, t);
        assert_eq!(w.open(t), t < run + 9_000 * MS);
    }
    let at = run + 60_000 * MS;
    w.seen(run, true, at);
    assert!(w.open(at + 3_499 * MS));
    w.seen(run, true, at + 3_500 * MS);
    assert!(!w.open(at + 3_500 * MS));
    w.seen(run, false, at + 4_000 * MS);
    w.seen(run, true, at + 5_000 * MS);
    assert!(w.open(at + 5_000 * MS));
    w.close();
    assert!(!w.open(at + 5_000 * MS));
}

#[test]
fn only_a_settled_reason_releases_and_only_once() {
    let mut w = FirstWindow::default();
    for i in 0..100 {
        assert!(!w.release(i % 2 == 0, i * TURN));
    }
    assert!(!w.release(true, 200 * TURN));
    assert!(!w.release(true, 201 * TURN));
    assert!(w.release(true, 202 * TURN));
    assert!(w.released());
    assert!(!w.release(true, 203 * TURN));
    assert!(!w.release(false, 204 * TURN));
    assert!((205..300).all(|i| !w.release(true, i * TURN)));
}
