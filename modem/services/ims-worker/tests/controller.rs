mod common;
use a22x_ims_worker::{
    marker::{Bound, Marker},
    registration::{
        Action, Kind, Lease, Loss, Reason, ResultOf, State, READY_RADIO_RECHECK, RETRY,
        UNKNOWN_CARD,
    },
    session::Network,
    Binding, Clock, Error, Slot, SECOND,
};
use common::*;

#[test]
fn late_refresh_and_timeout_agree_on_expiry_and_cancel_the_same_ticket() {
    for owner in [ONE, TWO] {
        for (life, due, deadline, reason) in [
            (12, 6, 12, Reason::Expired),
            (64, 32, 64, Reason::Expired),
            (120, 60, 92, Reason::RefreshFailed),
        ] {
            for late in [0, 1] {
                for complete in [true, false] {
                    let mut s = State::new(owner, at(0), Memory::default()).unwrap();
                    online(&mut s, at(0), life);
                    let mut out = vec![];
                    s.tick(owner, at(due), false, &mut out).unwrap();
                    let ticket = s.pending().unwrap();
                    assert_eq!(ticket.kind, Kind::Refresh);
                    let now = at(deadline + late);
                    out.clear();
                    if complete {
                        s.complete(ticket, now, grant(600), &mut out).unwrap();
                    } else {
                        s.tick(owner, now, false, &mut out).unwrap();
                    }
                    assert!(matches!(out.as_slice(), [
                        Action::Lease(Lease::Release),
                        Action::Unregistered { reason: got, .. },
                        Action::CancelExchange { ticket: old },
                        Action::Exchange { ticket: next, .. }
                    ] if *got == reason && *old == ticket && next.kind == Kind::Withdraw));
                    assert_eq!(s.marker().current(), Bound::Unknown);
                    assert!(!s.usable());
                    out.clear();
                    assert_eq!(
                        s.complete(ticket, now, grant(600), &mut out),
                        Err(Error::Stale)
                    );
                    assert!(out.is_empty());
                }
            }
        }
    }
}

#[test]
fn marker_reboot_ceil_and_raced_withdrawal() {
    for record in [
        b"".as_slice(),
        b"unknown\n",
        b"ttl 0\n",
        b"ttl 001\n",
        b"ttl 1",
        b"ttl 10000000000\n",
        b"ttl 1\nextra",
    ] {
        assert_eq!(Bound::parse(record, 0), Bound::Unknown);
    }
    assert_eq!(Bound::parse(b"ttl 15\n", 7), Bound::Until(7 + 15 * SECOND));
    assert_eq!(
        Bound::Until(SECOND + 1).encode(0).as_deref(),
        Some("ttl 2\n")
    );
    assert_eq!(Bound::Until(4).encode(8).as_deref(), Some("ttl 1\n"));
    let store = Memory {
        prior: Bound::Until(20),
        ..Default::default()
    };
    let mut m = Marker::new(store, Slot::Two, 0).unwrap();
    m.begin(0).unwrap();
    m.confirmed(0, 10).unwrap();
    assert_eq!(
        m.store().writes.last(),
        Some(&(Slot::Two, Bound::Until(20)))
    );
    m.finish(1, true).unwrap();
    assert_eq!(m.prior(), Bound::Until(20));
    m.expire_prior(20).unwrap();
    assert_eq!(m.prior(), Bound::Clear);
    m.begin(20).unwrap();
    m.finish(21, true).unwrap();
    assert_eq!(m.prior(), Bound::Unknown);
    m.begin(22).unwrap();
    m.confirmed(23, 50).unwrap();
    assert_eq!(m.store().writes.last(), Some(&(Slot::Two, Bound::Unknown)));
}

#[test]
fn begin_requires_durable_marker() {
    let store = Memory {
        refuse: true,
        ..Default::default()
    };
    let mut s = State::new(ONE, at(0), store).unwrap();
    let mut out = Vec::new();
    s.sample(ONE, at(0), network(true, 1, 2)).unwrap();
    s.tick(ONE, at(0), false, &mut out).unwrap();
    assert!(s.pending().is_none());
    assert!(out.iter().any(|a| matches!(a, Action::MarkerFault)));
    assert!(!out.iter().any(|a| matches!(a, Action::Exchange { .. })));
}

#[test]
fn stale_binding_wrong_operation_and_expired_confirm() {
    for owner in [ONE, TWO] {
        let mut s = State::new(owner, at(0), Memory::default()).unwrap();
        let other = Binding {
            generation: owner.generation + 1,
            ..owner
        };
        let mut a = Vec::new();
        assert_eq!(
            s.sample(other, at(0), network(true, 1, 2)),
            Err(Error::Stale)
        );
        s.sample(owner, at(0), network(true, 1, 2)).unwrap();
        s.tick(owner, at(1), false, &mut a).unwrap();
        assert_eq!(s.tick(owner, at(0), false, &mut a), Err(Error::Stale));
        let id = s.pending().unwrap();
        let mut wrong = id;
        wrong.owner = other;
        assert_eq!(
            s.complete(wrong, at(1), grant(5), &mut a),
            Err(Error::Stale)
        );
        assert_eq!(
            s.complete(id, at(1), ResultOf::Confirmed, &mut a),
            Err(Error::Protocol)
        );
        s.complete(id, at(1), grant(5), &mut a).unwrap();
        assert_eq!(s.complete(id, at(1), grant(5), &mut a), Err(Error::Stale));
        s.complete(s.pending().unwrap(), at(6), ResultOf::Confirmed, &mut a)
            .unwrap();
        assert!(!s.online());
        assert_eq!(s.pending().unwrap().kind, Kind::Withdraw);
        assert!(a.iter().all(|e| !matches!(e, Action::Registered { .. })));
    }
}

#[test]
fn selected_proxy_survives_backup_rotation_but_not_address_change() {
    let mut s = State::new(ONE, at(0), Memory::default()).unwrap();
    online(&mut s, at(0), 7200);
    let mut a = Vec::new();
    let mut n = network(true, 1, 3);
    n.session = a22x_ims_worker::session::Session::new(peer(1), peer(3), Some(peer(2)));
    s.sample(ONE, at(10), n).unwrap();
    s.tick(ONE, at(10), false, &mut a).unwrap();
    assert!(s.usable() && a.is_empty());
    s.sample(ONE, at(20), network(true, 9, 2)).unwrap();
    s.tick(ONE, at(20), false, &mut a).unwrap();
    assert!(matches!(
        a.as_slice(),
        [
            Action::Unregistered {
                reason: Reason::SessionChanged,
                ..
            },
            Action::Close { .. }
        ]
    ));
    assert_eq!(s.marker().prior(), Bound::Until(7200 * SECOND));
    assert!(s.pending().is_none());
    s.tick(ONE, at(20), false, &mut a).unwrap();
    assert!(s.pending().is_none());
    assert_eq!(s.deadline_ns(false), Some(at(25).boot_ns));
    s.tick(ONE, at(25), false, &mut a).unwrap();
    assert_eq!(s.pending().unwrap().kind, Kind::Initial);
}

#[test]
fn radio_recheck_and_single_refresh_after_suspend() {
    let mut s = State::new(TWO, at(0), Memory::default()).unwrap();
    online(&mut s, at(0), 7200);
    assert_eq!(s.alarm_ns(), Some(3600 * SECOND));
    let now = Clock {
        boot_ns: 3600 * SECOND,
        mono_ns: 10 * SECOND,
    };
    let mut a = Vec::new();
    s.sample(TWO, now, network(false, 1, 2)).unwrap();
    s.tick(TWO, now, false, &mut a).unwrap();
    assert!(!s.usable() && s.online());
    assert!(matches!(a.as_slice(), [Action::Lease(Lease::Radio)]));
    s.tick(TWO, now, false, &mut a).unwrap();
    assert_eq!(a.len(), 1);
    assert!(!s.reader_ready(TWO, now).unwrap());
    assert_eq!(
        s.deadline_ns(false),
        Some(now.boot_ns + READY_RADIO_RECHECK)
    );
    let later = Clock {
        boot_ns: 3601 * SECOND,
        mono_ns: 11 * SECOND,
    };
    s.sample(TWO, later, network(true, 1, 2)).unwrap();
    assert!(s.reader_ready(TWO, later).unwrap());
    s.tick(TWO, later, false, &mut a).unwrap();
    assert_eq!(s.pending().unwrap().kind, Kind::Refresh);
    assert!(matches!(a.last(), Some(Action::Lease(Lease::Exchange))));
    a.clear();
    s.tick(TWO, later, false, &mut a).unwrap();
    assert!(a.is_empty() && s.usable());
    s.complete(s.pending().unwrap(), later, grant(121), &mut a)
        .unwrap();
    assert!(matches!(a.as_slice(), [Action::Lease(Lease::Release)]));
    assert_eq!(s.alarm_ns(), Some((3601 + 60) * SECOND));
    assert_eq!(s.valid_until(), Some((3601 + 121) * SECOND));
}

#[test]
fn grace_bound_and_ongoing_voice_loss() {
    for voice in [false, true] {
        let mut s = State::new(ONE, at(0), Memory::default()).unwrap();
        online(&mut s, at(0), 3600);
        let mut a = Vec::new();
        s.sample(ONE, at(10), network(false, 1, 2)).unwrap();
        s.tick(ONE, at(10), voice, &mut a).unwrap();
        if !voice {
            s.tick(ONE, at(54), false, &mut a).unwrap();
            assert!(s.online() && !s.usable());
            s.tick(ONE, at(55), false, &mut a).unwrap();
        }
        assert!(!s.online());
        assert_eq!(s.marker().prior(), Bound::Until(3600 * SECOND));
        assert!(s.pending().is_none());
    }
}

#[test]
fn ambiguous_notify_and_racing_refresh_preserve_unknown() {
    let mut s = State::new(TWO, at(0), Memory::default()).unwrap();
    online(&mut s, at(0), 100);
    let mut a = Vec::new();
    let epoch = s.epoch();
    s.removed(TWO, epoch, at(1), Loss::Rejected, false, &mut a)
        .unwrap();
    assert!(a.is_empty() && s.online());
    s.tick(TWO, at(50), false, &mut a).unwrap();
    let refresh = s.pending().unwrap();
    s.removed(TWO, epoch, at(51), Loss::Rejected, true, &mut a)
        .unwrap();
    assert_eq!(s.binding_loss(), Some(Loss::Rejected));
    assert_eq!(s.marker().prior(), Bound::Unknown);
    assert_eq!(
        s.complete(refresh, at(52), grant(120), &mut a),
        Err(Error::Stale)
    );
    a.clear();
    s.tick(TWO, at(83), true, &mut a).unwrap();
    assert!(a.is_empty());
    s.tick(TWO, at(84), false, &mut a).unwrap();
    assert!(matches!(a.as_slice(), [Action::Close { .. }]));
    s.tick(TWO, at(9000), false, &mut a).unwrap();
    assert!(s.pending().is_none());
    s.sample(TWO, at(9001), network(true, 3, 2)).unwrap();
    s.tick(TWO, at(9001), false, &mut a).unwrap();
    assert_eq!(s.pending().unwrap().kind, Kind::Initial);
}

#[test]
fn deactivation_drain_and_escalation() {
    let mut s = State::new(ONE, at(0), Memory::default()).unwrap();
    online(&mut s, at(0), 100);
    let mut a = Vec::new();
    for (time, delay) in [
        (0, 32),
        (32, 32),
        (64, 60),
        (124, 120),
        (244, 300),
        (544, 600),
        (1144, 900),
        (2044, 900),
    ] {
        s.removed(ONE, s.epoch(), at(time), Loss::Deactivated, true, &mut a)
            .unwrap();
        assert_eq!(s.binding_loss(), Some(Loss::Deactivated));
        s.tick(ONE, at(time + delay - 1), false, &mut a).unwrap();
        assert!(s.pending().is_none());
        s.tick(ONE, at(time + delay), false, &mut a).unwrap();
        assert_eq!(s.pending().unwrap().kind, Kind::Initial);
        s.complete(s.pending().unwrap(), at(time + delay), grant(100), &mut a)
            .unwrap();
        s.complete(
            s.pending().unwrap(),
            at(time + delay),
            ResultOf::Confirmed,
            &mut a,
        )
        .unwrap();
    }
}

#[test]
fn a_card_which_was_accepted_once_keeps_the_usual_pace() {
    let mut s = State::new(ONE, at(0), Memory::default()).unwrap();
    online(&mut s, at(0), 100);
    let mut a = Vec::new();
    s.removed(ONE, s.epoch(), at(0), Loss::Deactivated, true, &mut a)
        .unwrap();
    let mut time = 32;
    for delay in RETRY.into_iter().chain([900, 900]) {
        s.tick(ONE, at(time), false, &mut a).unwrap();
        s.complete(s.pending().unwrap(), at(time), ResultOf::Refused, &mut a)
            .unwrap();
        s.complete(s.pending().unwrap(), at(time), ResultOf::Withdrawn, &mut a)
            .unwrap();
        time += delay;
        s.tick(ONE, at(time - 1), false, &mut a).unwrap();
        assert!(s.pending().is_none(), "{delay}");
    }
    s.tick(ONE, at(time), false, &mut a).unwrap();
    assert!(s.pending().is_some());
}

#[test]
fn backoff_caps_for_definite_refusal_only() {
    let mut s = State::new(ONE, at(0), Memory::default()).unwrap();
    let mut a = Vec::new();
    s.sample(ONE, at(0), network(true, 1, 2)).unwrap();
    let mut time = 0;
    // Never accepted: some quick tries, then one an hour.
    for delay in RETRY.into_iter().chain([UNKNOWN_CARD, UNKNOWN_CARD]) {
        s.tick(ONE, at(time), false, &mut a).unwrap();
        s.complete(s.pending().unwrap(), at(time), ResultOf::Refused, &mut a)
            .unwrap();
        s.complete(s.pending().unwrap(), at(time), ResultOf::Withdrawn, &mut a)
            .unwrap();
        time += delay;
        s.tick(ONE, at(time - 1), false, &mut a).unwrap();
        assert!(s.pending().is_none());
    }
    s.tick(ONE, at(time), false, &mut a).unwrap();
    s.complete(s.pending().unwrap(), at(time), ResultOf::Unknown, &mut a)
        .unwrap();
    s.complete(s.pending().unwrap(), at(time), ResultOf::Withdrawn, &mut a)
        .unwrap();
    s.tick(ONE, at(time + 3600), false, &mut a).unwrap();
    assert!(s.pending().is_none());
    s.sample(ONE, at(time + 3601), Network::default()).unwrap();
    s.tick(ONE, at(time + 3601), false, &mut a).unwrap();
    s.sample(ONE, at(time + 3602), network(true, 1, 2)).unwrap();
    s.tick(ONE, at(time + 3602), false, &mut a).unwrap();
    assert!(s.pending().is_none());
    s.sample(ONE, at(time + 3603), network(true, 1, 7)).unwrap();
    s.tick(ONE, at(time + 3603), false, &mut a).unwrap();
    assert!(s.pending().is_none());
    s.sample(ONE, at(time + 3604), network(true, 9, 7)).unwrap();
    s.tick(ONE, at(time + 3604), false, &mut a).unwrap();
    assert_eq!(s.pending().unwrap().kind, Kind::Initial);
}

#[test]
fn refresh_loss_releases_and_unregisters_before_cancel_without_replay() {
    for owner in [ONE, TWO] {
        for case in ["stop", "fail", "expiry", "drain"] {
            let mut s = State::new(owner, at(0), Memory::default()).unwrap();
            online(&mut s, at(0), 2);
            let mut out = Vec::new();
            s.tick(owner, at(1), false, &mut out).unwrap();
            let pending = s.pending().unwrap();
            assert_eq!(pending.kind, Kind::Refresh);
            out.clear();
            let now = if case == "expiry" { at(2) } else { at(1) };
            match case {
                "stop" => s.stop(owner, now, &mut out).unwrap(),
                "fail" => s.fail(owner, now, &mut out).unwrap(),
                "expiry" => s.tick(owner, now, false, &mut out).unwrap(),
                "drain" => s
                    .removed(owner, s.epoch(), now, Loss::Rejected, true, &mut out)
                    .unwrap(),
                _ => unreachable!(),
            }
            assert!(matches!(
                out.as_slice(),
                [Action::Lease(Lease::Release), Action::Unregistered { .. },
                 Action::CancelExchange {ticket}, ..] if *ticket == pending
            ));
            if case == "drain" {
                assert_eq!(out.len(), 3);
            } else {
                assert_eq!(out.len(), 4);
                assert!(
                    matches!(out[3], Action::Exchange {ticket,..} if ticket.kind == Kind::Withdraw)
                );
            }
            out.clear();
            assert_eq!(
                s.complete(pending, now, grant(600), &mut out),
                Err(Error::Stale)
            );
            s.tick(owner, now, false, &mut out).unwrap();
            assert!(out.is_empty());
        }
    }
}

#[test]
fn session_change_observes_idle_check_on_both_slots_across_suspend() {
    for owner in [ONE, TWO] {
        let mut s = State::new(owner, at(0), Memory::default()).unwrap();
        online(&mut s, at(0), 7200);
        let mut out = Vec::new();
        s.sample(owner, at(10), network(true, 1, 4)).unwrap();
        s.tick(owner, at(10), false, &mut out).unwrap();
        assert!(!s.online());
        out.clear();
        let mut clock = Clock {
            boot_ns: 300 * SECOND,
            mono_ns: 15 * SECOND - 1,
        };
        s.tick(owner, clock, false, &mut out).unwrap();
        assert!(out.is_empty() && s.pending().is_none());
        assert_eq!(s.deadline_ns(false), Some(clock.boot_ns + 1));
        clock.boot_ns += 1;
        clock.mono_ns += 1;
        s.tick(owner, clock, false, &mut out).unwrap();
        let ticket = s.pending().unwrap();
        assert_eq!(ticket.kind, Kind::Initial);
        out.clear();
        s.tick(owner, clock, false, &mut out).unwrap();
        assert!(out.is_empty());
        assert_eq!(s.pending(), Some(ticket));
    }
}

#[test]
fn prior_cleanup_failure_defers_a_due_refresh_without_losing_expiry() {
    struct Prior {
        attempts: usize,
        persists: bool,
    }
    impl a22x_ims_worker::marker::Store for Prior {
        fn load(&self, _: Slot, _: u64) -> std::io::Result<Bound> {
            Ok(Bound::Until(60 * SECOND))
        }
        fn write(&mut self, _: Slot, _: u64, _: Bound) -> std::io::Result<()> {
            self.attempts += 1;
            if self.attempts == 3 || self.attempts > 3 && self.persists {
                Err(std::io::Error::other("synthetic"))
            } else {
                Ok(())
            }
        }
    }
    for owner in [ONE, TWO] {
        for persists in [false, true] {
            let mut s = State::new(
                owner,
                at(0),
                Prior {
                    attempts: 0,
                    persists,
                },
            )
            .unwrap();
            let mut out = vec![];
            s.sample(owner, at(0), network(true, 1, 2)).unwrap();
            s.tick(owner, at(0), false, &mut out).unwrap();
            s.complete(s.pending().unwrap(), at(0), grant(600), &mut out)
                .unwrap();
            s.complete(s.pending().unwrap(), at(0), ResultOf::Confirmed, &mut out)
                .unwrap();
            out.clear();
            s.tick(owner, at(60), false, &mut out).unwrap();
            assert!(matches!(out.as_slice(), [Action::MarkerFault]));
            assert!(s.online() && s.pending().is_none());
            assert_eq!(s.marker().current(), Bound::Until(600 * SECOND));
            assert_eq!(s.marker().prior(), Bound::Until(60 * SECOND));
            let when = 60 * SECOND + READY_RADIO_RECHECK;
            assert_eq!(s.deadline_ns(false), Some(when));
            out.clear();
            let early = Clock {
                boot_ns: when - 1,
                mono_ns: when - 1,
            };
            s.tick(owner, early, false, &mut out).unwrap();
            assert!(out.is_empty());
            assert_eq!(s.marker().store().attempts, 3);
            s.tick(
                owner,
                Clock {
                    boot_ns: when,
                    mono_ns: when,
                },
                false,
                &mut out,
            )
            .unwrap();
            if persists {
                assert!(matches!(out.as_slice(), [Action::MarkerFault]));
                out.clear();
                s.tick(owner, at(600), false, &mut out).unwrap();
                assert!(!s.online());
                assert_eq!(s.pending().unwrap().kind, Kind::Withdraw);
                assert!(out.iter().any(|a| matches!(
                    a,
                    Action::Unregistered {
                        reason: Reason::Expired,
                        ..
                    }
                )));
            } else {
                assert_eq!(s.marker().prior(), Bound::Clear);
                assert_eq!(s.pending().unwrap().kind, Kind::Refresh);
                assert!(matches!(
                    out.as_slice(),
                    [Action::Exchange { .. }, Action::Lease(Lease::Exchange)]
                ));
            }
        }
    }
}
