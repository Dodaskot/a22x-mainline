mod common;
use a22x_ims_worker::{
    marker::Bound,
    registration::{Action, Kind, Reason, ResultOf, State},
    Clock, Error, SECOND,
};
use common::*;

#[test]
fn positive_durable_grant_arms_only_the_alarm_while_waiting_for_cp() {
    for owner in [ONE, TWO] {
        let start = at(1);
        let mut s = State::new(owner, start, Memory::default()).unwrap();
        let mut out = vec![];
        s.sample(owner, start, network(true, 1, 2)).unwrap();
        s.tick(owner, start, false, &mut out).unwrap();
        assert_eq!(s.alarm_ns(), None);
        out.clear();
        s.complete(s.pending().unwrap(), at(2), grant(11), &mut out)
            .unwrap();
        assert!(matches!(
            out.as_slice(),
            [Action::Subscribe { .. }, Action::Confirm { .. }]
        ));
        let confirm = s.pending().unwrap();
        assert_eq!(confirm.kind, Kind::Confirm);
        assert_eq!(s.marker().current(), Bound::Until(13 * SECOND));
        assert_eq!(s.alarm_ns(), Some(7 * SECOND + SECOND / 2));
        assert!(!s.online() && !s.usable());
        assert_eq!(s.valid_until(), None);
        out.clear();
        s.tick(
            owner,
            Clock {
                boot_ns: 7 * SECOND + SECOND / 2,
                mono_ns: 2 * SECOND,
            },
            false,
            &mut out,
        )
        .unwrap();
        assert_eq!(s.alarm_ns(), None);
        assert_eq!(s.pending(), Some(confirm));
        assert!(out.is_empty() && !s.online() && !s.usable());
        s.complete(confirm, at(8), ResultOf::Confirmed, &mut out)
            .unwrap();
        assert!(s.online() && s.usable());
        assert!(matches!(out.as_slice(), [Action::Registered { .. }]));
        out.clear();
        s.tick(owner, at(8), false, &mut out).unwrap();
        assert_eq!(s.pending().unwrap().kind, Kind::Refresh);
        assert_eq!(s.alarm_ns(), None);
    }
}

#[test]
fn shutdown_network_loss_or_expiry_during_confirmation_revokes_the_alarm() {
    for owner in [ONE, TWO] {
        for mode in [
            "stop",
            "no-lte",
            "no-session",
            "expiry",
            "reject",
            "timeout",
            "removed",
        ] {
            let mut s = State::new(owner, at(0), Memory::default()).unwrap();
            let mut out = vec![];
            s.sample(owner, at(0), network(true, 1, 2)).unwrap();
            s.tick(owner, at(0), false, &mut out).unwrap();
            let life = if mode == "timeout" { 120 } else { 8 };
            s.complete(s.pending().unwrap(), at(0), grant(life), &mut out)
                .unwrap();
            let confirm = s.pending().unwrap();
            assert!(s.alarm_ns().is_some());
            out.clear();
            let time = at(match mode {
                "expiry" => 8,
                "timeout" => 32,
                _ => 1,
            });
            match mode {
                "stop" => s.stop(owner, time, &mut out).unwrap(),
                "no-lte" | "no-session" => {
                    s.sample(
                        owner,
                        time,
                        if mode == "no-lte" {
                            network(false, 1, 2)
                        } else {
                            Default::default()
                        },
                    )
                    .unwrap();
                    s.tick(owner, time, false, &mut out).unwrap();
                }
                "expiry" | "timeout" => s.tick(owner, time, false, &mut out).unwrap(),
                "reject" => s
                    .complete(confirm, time, ResultOf::Refused, &mut out)
                    .unwrap(),
                "removed" => s
                    .removed(
                        owner,
                        s.epoch(),
                        time,
                        a22x_ims_worker::registration::Loss::Rejected,
                        true,
                        &mut out,
                    )
                    .unwrap(),
                _ => unreachable!(),
            }
            assert_eq!(s.alarm_ns(), None);
            assert!(!s.online() && !s.usable());
            assert!(out.iter().all(|a| !matches!(a, Action::Registered { .. })));
            assert!(out.iter().any(|a| matches!(a, Action::Unregistered { .. })));
            if matches!(mode, "no-lte" | "no-session") {
                assert!(out.iter().any(|a| matches!(
                    a,
                    Action::Unregistered {
                        reason: Reason::SessionChanged,
                        ..
                    }
                )));
            }
            let n = out.len();
            assert_eq!(
                s.complete(confirm, time, ResultOf::Confirmed, &mut out),
                Err(Error::Stale)
            );
            assert_eq!(out.len(), n);
        }
    }
}
