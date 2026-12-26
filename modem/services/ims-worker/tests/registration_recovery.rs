mod common;
use a22x_ims_worker::{
    marker::Bound,
    registration::{Action, Kind, Lease, ResultOf, State},
    Error, SECOND,
};
use common::*;

#[test]
fn refusal_reopens_on_a_new_ticket_and_unknown_keeps_the_same_bearer_fenced() {
    for owner in [ONE, TWO] {
        for result in [ResultOf::Refused, ResultOf::Unknown] {
            let mut s = State::new(owner, at(0), Memory::default()).unwrap();
            let mut out = Vec::new();
            s.sample(owner, at(0), network(true, 1, 2)).unwrap();
            s.tick(owner, at(0), false, &mut out).unwrap();
            let first = s.pending().unwrap();
            assert!(
                matches!(out.as_slice(), [Action::ApplicationStart, Action::ClearRegistered, Action::Exchange { ticket, .. }] if *ticket == first)
            );
            out.clear();
            s.complete(first, at(24), result, &mut out).unwrap();
            let withdrawal = s.pending().unwrap();
            assert_eq!(withdrawal.kind, Kind::Withdraw);
            s.complete(withdrawal, at(24), ResultOf::Withdrawn, &mut out)
                .unwrap();
            out.clear();
            s.tick(owner, at(53), false, &mut out).unwrap();
            assert!(s.pending().is_none() && out.is_empty());
            s.tick(owner, at(54), false, &mut out).unwrap();
            if matches!(result, ResultOf::Unknown) {
                s.tick(owner, at(3600), false, &mut out).unwrap();
                assert!(s.pending().is_none() && out.is_empty() && !s.usable());
                continue;
            }
            let next = s.pending().unwrap();
            assert_eq!(next.kind, Kind::Initial);
            assert!(next.serial > withdrawal.serial && withdrawal.serial > first.serial);
            assert!(
                matches!(out.as_slice(), [Action::ClearRegistered, Action::Exchange { ticket, .. }] if *ticket == next)
            );
            out.clear();
            assert_eq!(
                s.complete(first, at(54), grant(600), &mut out),
                Err(Error::Stale)
            );
            s.complete(next, at(54), grant(600), &mut out).unwrap();
            assert!(!s.usable());
            let confirm = s.pending().unwrap();
            assert_eq!(confirm.kind, Kind::Confirm);
            out.clear();
            s.complete(confirm, at(55), ResultOf::Confirmed, &mut out)
                .unwrap();
            assert!(
                matches!(out.as_slice(), [Action::Registered { epoch }] if *epoch == next.serial)
            );
            assert!(s.usable());
        }
    }
}

/// 24.12. at 00:40:20: our own service refused the renewal of SIM2, and a
/// registration with an hour left was given up.
#[test]
fn a_renewal_put_off_by_this_phone_keeps_the_registration() {
    for owner in [ONE, TWO] {
        let mut s = State::new(owner, at(0), Memory::default()).unwrap();
        online(&mut s, at(0), 7190);
        let mut now = s.alarm_ns().unwrap() / SECOND;
        let mut out = Vec::new();
        let mut pauses = Vec::new();
        for round in 0..3 {
            for _ in 0..7 {
                if s.pending().is_none() {
                    s.tick(owner, at(now), false, &mut out).unwrap();
                }
                let ticket = s.pending().unwrap();
                assert_eq!(ticket.kind, Kind::Refresh);
                out.clear();
                s.complete(ticket, at(now), ResultOf::Later, &mut out)
                    .unwrap();
                assert!(matches!(out.as_slice(), [Action::Lease(Lease::Release)]));
                assert!(s.usable() && s.pending().is_none());
                assert_eq!(s.marker().current(), Bound::Until(s.valid_until().unwrap()));
                // The phone is not woken for this short pause.
                let left = s.valid_until().unwrap() / SECOND - now;
                assert!(s.alarm_ns().unwrap() / SECOND >= now + left / 2 - 1);
                let mut next = now;
                while s.pending().is_none() {
                    next += 1;
                    out.clear();
                    s.tick(owner, at(next), false, &mut out).unwrap();
                }
                pauses.push(next - now);
                now = next;
            }
            assert_eq!(pauses, [1, 2, 4, 8, 16, 32, 32], "round {round}");
            pauses.clear();
            s.complete(s.pending().unwrap(), at(now), grant(7190), &mut out)
                .unwrap();
            out.clear();
            now = s.alarm_ns().unwrap() / SECOND;
        }
        // It ends with the time of its grant, and not later.
        let end = s.valid_until().unwrap() / SECOND;
        while now < end {
            s.tick(owner, at(now), false, &mut out).unwrap();
            if let Some(ticket) = s.pending() {
                s.complete(ticket, at(now), ResultOf::Later, &mut out)
                    .unwrap();
            }
            now += 1;
        }
        assert!(s.usable());
        s.tick(owner, at(end), false, &mut out).unwrap();
        assert!(!s.usable() && !s.online());
    }
}

/// Only a renewal has something to go back to.
#[test]
fn a_new_registration_which_is_put_off_takes_its_usual_pause() {
    let mut s = State::new(TWO, at(0), Memory::default()).unwrap();
    let mut out = Vec::new();
    s.sample(TWO, at(0), network(true, 1, 2)).unwrap();
    s.tick(TWO, at(0), false, &mut out).unwrap();
    s.complete(s.pending().unwrap(), at(1), ResultOf::Later, &mut out)
        .unwrap();
    assert!(!s.online());
}

/// Asleep from the first "not now" on: only the alarm wakes the phone, and
/// each time this phone puts the renewal off again.
#[test]
fn a_renewal_put_off_wakes_a_sleeping_phone_a_few_times_only() {
    let mut s = State::new(TWO, at(0), Memory::default()).unwrap();
    online(&mut s, at(0), 7190);
    let mut out = Vec::new();
    let mut wakes = 0;
    while let Some(alarm) = s.alarm_ns() {
        s.tick(TWO, at(alarm.div_ceil(SECOND)), false, &mut out)
            .unwrap();
        let ticket = s.pending().unwrap();
        s.complete(
            ticket,
            at(alarm.div_ceil(SECOND)),
            ResultOf::Later,
            &mut out,
        )
        .unwrap();
        wakes += 1;
    }
    assert!((2..=7).contains(&wakes), "{wakes}");
    assert!(s.usable());
}
