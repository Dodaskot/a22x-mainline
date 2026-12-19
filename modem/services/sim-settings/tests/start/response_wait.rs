// SPDX-License-Identifier: GPL-2.0-or-later
use super::*;

#[test]
fn an_out_of_order_wake_cannot_be_followed_by_a_late_success() {
    for op in [3, 2, 1] {
        let (mut start, w) = advance(witness(), op);
        assert_eq!(start.read_due(clocks(w)), Err(Error::WrongState));
        dead(&mut start, w);

        let (mut start, w) = advance(witness(), op);
        let q = issue(&mut start, w, op);
        assert_eq!(start.read_due(clocks(w)), Err(Error::WrongState));
        assert_eq!(start.sent(w, q, true), Err(Error::WrongState));
        dead(&mut start, w);

        let (mut start, w) = advance(witness(), op);
        let q = submit(&mut start, w, op);
        let due = after(w, WAIT);
        start.before_read(due, q).unwrap();
        assert_eq!(start.read_due(clocks(due)), Err(Error::WrongState));
        assert!(matches!(
            start.receive(due, q, raw(q, IDLE, true).as_bytes()),
            Err(Error::WrongState)
        ));
        dead(&mut start, due);
    }

    let (mut done, w) = finish(witness(), IDLE, IDLE, false);
    assert_eq!(done.read_due(clocks(w)), Err(Error::WrongState));
    assert_eq!(done.enabled(), Some(false));
    assert!(done.proof(w).is_some());
}

#[test]
fn owner_turns_preserve_the_same_wake_and_absolute_deadline_after_pending() {
    for op in [3, 2, 1] {
        let (mut start, w) = advance(witness(), op);
        let q = submit(&mut start, w, op);
        let due = w.boot_ns + WAIT;
        for delta in [0, 1, WAIT - 1, WAIT] {
            assert_eq!(start.read_due(clocks(after(w, delta))), Ok(delta == WAIT));
            assert_eq!(start.wake_ns(), Some(due));
        }
        let first = after(w, WAIT);
        start.before_read(first, q).unwrap();
        let step = start.receive(first, q, pending(q).as_bytes()).unwrap();
        assert!(matches!(step, Step::Wait(next) if next == due + WAIT));
        assert_eq!(start.read_due(clocks(after(w, LIMIT - 1))), Ok(true));
        assert_eq!(start.read_due(clocks(after(w, LIMIT))), Err(Error::Timeout));
        assert_eq!(
            start.read_due(clocks(after(w, LIMIT + 1))),
            Err(Error::WrongState)
        );
        dead(&mut start, after(w, LIMIT));
    }
}

#[test]
fn an_early_wait_observation_cannot_be_rolled_back_before_the_read() {
    for op in [3, 2, 1] {
        for fault in 0..4 {
            let (mut start, w) = advance(witness(), op);
            let q = submit(&mut start, w, op);
            let early = after(w, WAIT - 1);
            assert_eq!(start.read_due(clocks(early)), Ok(false));
            let mut bad = early;
            match fault {
                0 => bad.boot_ns -= 1,
                1 => bad.monotonic_ns -= 1,
                2 => bad.boot_ns += 100_000_000,
                _ => {
                    // A due clock does not replace the card witness.
                    let due = after(w, WAIT);
                    assert_eq!(start.read_due(clocks(due)), Ok(true));
                    assert_eq!(start.before_read(alter(due, 7), q), Err(Error::Stale));
                    dead(&mut start, due);
                    continue;
                }
            }
            assert_eq!(start.read_due(clocks(bad)), Err(Error::Stale));
            assert!(start.before_read(after(w, WAIT), q).is_err());
            dead(&mut start, after(w, WAIT));
        }
    }
}
