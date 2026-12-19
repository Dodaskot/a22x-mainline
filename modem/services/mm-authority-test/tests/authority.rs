mod common;
use a22x_mm_authority_test::*;
use a22x_telephony::{
    subscription::{
        LineState,
        Slot::{One, Two},
    },
    Error,
};
use common::*;

#[test]
fn visibility_requires_all_owner_and_sim_evidence() {
    let ready = sample(Two, 1);
    for unavailable in [
        Availability {
            owns_name: false,
            ..AVAILABLE
        },
        Availability {
            present: false,
            ..AVAILABLE
        },
        Availability {
            blocked: true,
            ..AVAILABLE
        },
        Availability {
            per_sim: false,
            ..AVAILABLE
        },
    ] {
        assert_eq!(ready.visible_token(Two, unavailable), None);
    }
    for line in [
        Observation {
            exported: false,
            ..ready
        },
        Observation {
            sim_matches: false,
            ..ready
        },
        Observation {
            sim_active: false,
            ..ready
        },
        Observation {
            witness: None,
            ..ready
        },
        Observation {
            witness: sample(Two, 2).witness,
            ..ready
        },
        Observation {
            witness: sample(One, 1).witness,
            ..ready
        },
        sample(One, 1),
        sample(Two, 0),
    ] {
        assert_eq!(line.visible_token(Two, AVAILABLE), None);
    }
    for unlock in 0..=7 {
        let line = Observation { unlock, ..ready };
        assert_eq!(
            line.visible_token(Two, AVAILABLE).is_some(),
            matches!(unlock, 1 | 3 | 5)
        );
    }
    let mut line = sample(One, 9);
    line.exported = false;
    line.line.state = LineState::Searching;
    assert_eq!(line.visible_token(One, AVAILABLE), line.witness);
    for state in [
        LineState::Absent,
        LineState::Pin,
        LineState::Puk,
        LineState::Offline,
    ] {
        line.line.state = state;
        assert_eq!(line.visible_token(One, AVAILABLE), None);
    }
}

#[test]
fn withdrawal_revokes_children_even_on_immediate_republication() {
    let lines = initial();
    let mut auth = Authority::default();
    let first = lines[0].line.owner;
    let child = ChildId(8);
    assert!(!auth.refresh(AVAILABLE, lines).unwrap());
    auth.bind(child, first, Kind::Sms).unwrap();
    auth.pending(child, first, true).unwrap();
    assert!(auth.withdraw(One, true));
    assert!(!auth.withdraw(One, true));
    let snap = auth
        .snapshot(AVAILABLE, lines, Activity::default())
        .unwrap();
    assert!(snap.changed);
    assert_eq!(snap.line(One), Some((2, 71)));
    assert_eq!(snap.line(Two), Some((1, 71)));
    assert_eq!(snap.child(child), None);
    assert_eq!(auth.pending(child, first, false), Err(Error::Stale));
    assert_eq!(auth.bind(child, first, Kind::Sms), Err(Error::WrongState));
    assert!(!auth.withdraw(Two, false));
    assert!(!auth.withdraw(Two, true));
}

#[test]
fn stale_witness_cannot_restore_previous_owner() {
    let mut lines = initial();
    let mut auth = Authority::default();
    let old = lines[0].line.owner;
    auth.bind(ChildId(1), old, Kind::Call).unwrap();
    let initial_view = auth
        .snapshot(AVAILABLE, lines, Activity::default())
        .unwrap();
    assert_eq!(initial_view.child(ChildId(1)), None);
    lines[0] = sample(One, 9);
    assert!(auth.refresh(AVAILABLE, lines).unwrap());
    let stale = auth
        .snapshot(AVAILABLE, initial(), Activity::default())
        .unwrap();
    assert!(stale.changed);
    assert_eq!(stale.line(One), None);
    assert_eq!(stale.line(Two), Some((1, 71)));
    let view = auth
        .snapshot(AVAILABLE, lines, Activity::default())
        .unwrap();
    assert_eq!(view.line(One), Some((3, 71)));
    let mut request = request(One, Method::CreateCall);
    for serial in [0, 1, 2, 9, u64::MAX] {
        request.serial = serial;
        assert_eq!(
            view.invoke(request, |_| unreachable!(), |_| Ok(())),
            Err(Error::WrongState)
        );
    }
    request.serial = 3;
    assert_eq!(
        view.invoke(request, |_| Some(old), |_| Ok(())),
        Err(Error::WrongState)
    );
    assert_eq!(
        view.invoke(request, |_| lines[0].witness, Ok),
        Ok(lines[0].line.owner)
    );
}

#[test]
fn submitted_sms_live_call_and_dialogue_are_lane_specific() {
    let lines = initial();
    let mut auth = Authority::default();
    let [a, b] = lines.map(|s| s.line.owner);
    let activity = Activity {
        dialogue: Some(b),
        uncertain: [true, false],
        ..Activity::default()
    };
    auth.refresh(AVAILABLE, lines).unwrap();
    auth.bind(ChildId(1), a, Kind::Sms).unwrap();
    auth.bind(ChildId(2), b, Kind::Call).unwrap();
    auth.pending(ChildId(1), a, true).unwrap();
    auth.pending(ChildId(2), b, true).unwrap();
    let view = auth.snapshot(AVAILABLE, lines, activity).unwrap();
    assert!(!view.changed);
    assert_eq!(view.child(ChildId(1)), Some((One, 1, true)));
    assert_eq!(view.child(ChildId(2)), Some((Two, 1, true)));
    assert_eq!(view.line(One), Some((1, 119)));
    assert_eq!(view.line(Two), Some((1, 79)));
    for method in [Method::Respond, Method::Cancel] {
        assert_eq!(
            view.invoke(request(One, method), |_| unreachable!(), Ok),
            Err(Error::WrongState)
        );
        assert_eq!(view.invoke(request(Two, method), |_| Some(b), Ok), Ok(b));
    }
    auth.pending(ChildId(1), a, false).unwrap();
    let refreshed = auth
        .snapshot(AVAILABLE, [lines[0], sample(Two, 4)], activity)
        .unwrap();
    assert_eq!(refreshed.line(One), Some((1, 103)));
    assert_eq!(refreshed.line(Two), Some((2, 71)));
    assert_eq!(refreshed.child(ChildId(2)), None);
}

#[test]
fn missing_foreign_and_mistyped_targets_never_dispatch() {
    let lines = initial();
    let mut auth = Authority::default();
    let [a, b] = lines.map(|s| s.line.owner);
    auth.refresh(AVAILABLE, lines).unwrap();
    auth.bind(ChildId(1), a, Kind::Sms).unwrap();
    auth.bind(ChildId(2), b, Kind::Call).unwrap();
    let view = auth
        .snapshot(AVAILABLE, lines, Activity::default())
        .unwrap();
    for (target, method, error) in [
        (Target::Modem(Two), Method::Initiate, Error::InvalidArgs),
        (
            Target::Child(ChildId(1)),
            Method::Create,
            Error::InvalidArgs,
        ),
        (Target::Child(ChildId(2)), Method::Start, Error::WrongState),
        (
            Target::Child(ChildId(1)),
            Method::Accept,
            Error::InvalidArgs,
        ),
        (Target::Child(ChildId(3)), Method::Hangup, Error::NotFound),
        (Target::Modem(One), Method::Send, Error::NotFound),
    ] {
        let r = Request {
            target,
            ..request(One, method)
        };
        assert_eq!(view.invoke(r, |_| unreachable!(), |_| Ok(())), Err(error));
    }
    let send = Request {
        target: Target::Child(ChildId(1)),
        ..request(One, Method::Send)
    };
    assert_eq!(view.invoke(send, |_| Some(a), Ok), Ok(a));
    for method in [Method::Start, Method::Accept, Method::Hangup] {
        let call = Request {
            target: Target::Child(ChildId(2)),
            ..request(Two, method)
        };
        assert_eq!(view.invoke(call, |_| Some(b), Ok), Ok(b));
    }
    auth.remove(ChildId(1));
    let view = auth
        .snapshot(AVAILABLE, lines, Activity::default())
        .unwrap();
    assert_eq!(
        view.invoke(send, |_| unreachable!(), Ok),
        Err(Error::NotFound)
    );
}

#[test]
fn legacy_properties_disable_explicit_sms_and_no_other_route() {
    let lines = initial();
    let mut auth = Authority::default();
    for (legacy_send, legacy_sms) in [(true, false), (false, true), (true, true)] {
        let activity = Activity {
            legacy_send,
            legacy_sms,
            ..Activity::default()
        };
        let view = auth.snapshot(AVAILABLE, lines, activity).unwrap();
        for line in lines {
            let slot = line.line.owner.slot;
            assert_eq!(view.line(slot), Some((1, 69)));
            assert_eq!(
                view.invoke(request(slot, Method::Create), |_| unreachable!(), Ok),
                Err(Error::Unsupported)
            );
            assert_eq!(
                view.invoke(request(slot, Method::Initiate), |_| line.witness, Ok),
                Ok(line.line.owner)
            );
        }
    }
}

#[test]
fn guard_resets_on_freshness_failure_inner_error_and_unwind() {
    let lines = initial();
    let mut auth = Authority::default();
    let view = auth
        .snapshot(AVAILABLE, lines, Activity::default())
        .unwrap();
    let create = request(One, Method::Create);
    let fresh = |_| lines[0].witness;
    assert_eq!(view.invoke(create, |_| None, Ok), Err(Error::WrongState));
    assert_eq!(
        view.invoke(create, fresh, |_| view.invoke(
            request(Two, Method::CreateCall),
            |_| unreachable!(),
            Ok
        )),
        Err(Error::InProgress)
    );
    assert_eq!(
        view.invoke::<()>(create, fresh, |_| Err(Error::Rejected)),
        Err(Error::Rejected)
    );
    let interrupted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        view.invoke::<()>(create, fresh, |_| panic!("synthetic unwind"))
    }));
    assert!(interrupted.is_err());
    assert_eq!(view.invoke(create, fresh, Ok), Ok(lines[0].line.owner));
}
