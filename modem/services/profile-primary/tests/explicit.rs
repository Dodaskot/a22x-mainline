mod common;
use a22x_profile_primary::*;
use common::*;
use std::sync::{Arc, Weak};

fn policy(revision: &Arc<()>) -> Inputs<'_> {
    Inputs {
        override_exists: true,
        initial: File::ObservedInitial {
            bytes: None,
            revision,
        },
        ..POLICY
    }
}

fn choice(revision: &Weak<()>) -> Explicit<'_> {
    Explicit {
        policy: (6, "data.test", revision),
        owner: OWNER,
        run_ns: SEC,
        revision: 8,
    }
}

fn request(
    svc: &mut Service,
    s: Snapshot,
    time: Clocks,
    check: Recheck<'_>,
    explicit: Explicit<'_>,
) -> Option<Ticket> {
    let t = svc.observe(OWNER, time, s).unwrap().ticket?;
    assert_eq!(t.effect(), Effect::Build);
    let next = svc
        .build_explicit(t, time, s, check, explicit)
        .unwrap()
        .ticket;
    assert!(next.is_none_or(|t| t.effect() == Effect::Set));
    next
}

#[test]
fn automatic_and_explicit_share_the_line_clock_but_only_auto_can_arm_initial() {
    let revision = Arc::new(());
    let weak = Arc::downgrade(&revision);
    let manual = choice(&weak);
    let inputs = policy(&revision);
    let mut svc = start();
    let mut s = active();
    let t = build(&mut svc, s, now(SEC), POLICY, OLD).unwrap();
    let _ = svc.authorize(t, now(SEC), s, recheck(POLICY, OLD)).unwrap();
    let _ = svc
        .complete(t, now(SEC), Completion::Set(Outcome::Confirmed), s)
        .unwrap();
    assert!(svc.initial_pending());

    // Suspending advances BOOTTIME only. The line clock is MONOTONIC.
    let mut c = Clocks {
        boottime_ns: 150 * SEC,
        monotonic_ns: 61 * SEC - 1,
    };
    assert!(request(&mut svc, s, c, recheck(inputs, OLD), manual).is_none());
    assert_eq!(svc.deadline_ns(), Some(c.boottime_ns + 1));
    assert!(!svc.initial_pending());
    s.session = true;
    let t = request(&mut svc, s, c, recheck(inputs, OLD), manual).unwrap();
    let mut approved = 0;
    let permit = svc
        .authorize_explicit(
            t,
            c,
            s,
            recheck(inputs, OLD),
            manual,
            |token, set, apn, reopen| {
                approved += 1;
                token == t && set == 8 && reopen && apn.fields() == ("ipv4v6", "data.test", None)
            },
        )
        .unwrap();
    assert!(matches!(permit, Permit::Set { reopen: true, .. }));
    assert_eq!(approved, 1);
    assert!(svc
        .authorize_explicit(t, c, s, recheck(inputs, OLD), manual, |_, _, _, _| panic!())
        .is_err());
    let _ = svc
        .complete(t, c, Completion::Set(Outcome::Rejected), s)
        .unwrap();
    c.boottime_ns += 60 * SEC - 1;
    c.monotonic_ns += 60 * SEC - 1;
    assert!(request(&mut svc, s, c, recheck(inputs, OLD), manual).is_none());
    c.boottime_ns += 1;
    c.monotonic_ns += 1;
    let t = request(&mut svc, s, c, recheck(inputs, OLD), manual).unwrap();
    let _ = svc
        .authorize_explicit(t, c, s, recheck(inputs, OLD), manual, |_, _, _, r| r)
        .unwrap();
    let _ = svc
        .complete(t, c, Completion::Set(Outcome::Confirmed), s)
        .unwrap();
    assert!(!svc.initial_pending());
    let current = Explicit {
        revision: 9,
        ..manual
    };
    assert!(request(&mut svc, s, c, recheck(inputs, NEW), current).is_none());
    let changed_case = Explicit {
        policy: (6, "Data.test", &weak),
        ..current
    };
    // The file reader preserves case, but n084 cannot represent that Set.
    assert!(request(&mut svc, s, c, recheck(inputs, NEW), changed_case).is_none());
    let distinct = Explicit {
        policy: (5, "data.test", &weak),
        ..current
    };
    assert!(request(&mut svc, s, c, recheck(inputs, NEW), distinct).is_some());
}

#[test]
fn stale_input_or_missing_grant_consumes_the_exact_attempt_before_dispatch() {
    let first = Arc::new(());
    let restored = Arc::new(());
    let weak = Arc::downgrade(&first);
    let replacement = Arc::downgrade(&restored);
    let inputs = policy(&first);
    let manual = choice(&weak);
    let at = now(2 * SEC);
    for case in 0..15 {
        let mut svc = start();
        let mut s = active();
        let t = request(&mut svc, s, at, recheck(inputs, OLD), manual).unwrap();
        let mut next = manual;
        let mut check = recheck(inputs, OLD);
        match case {
            0 => (), // the owner refuses even a Set without reopen
            1 => next.owner.slot = Slot::Two,
            2 => next.owner.generation += 1,
            3 => next.run_ns += 1,
            4 => next.revision += 1,
            5 => {
                next.revision += 1;
                check = recheck(inputs, &OLD.replace("set=8", "set=9"));
            }
            6 => next.policy.1 = "different.test",
            7 => next.policy.2 = &replacement,
            8 => {
                next.policy.2 = &replacement;
                check.inputs = policy(&restored);
            }
            9 => s.session = true,
            10 => s.idle.owns_bus_name = false,
            11 => s.card_event += 1,
            12 => check.inputs.override_exists = false,
            13 => check = recheck(inputs, &OLD.replace("old.test", "other.test")),
            _ => s.idle.no_call = false,
        }
        let mut approvals = 0;
        assert!(svc
            .authorize_explicit(t, at, s, check, next, |_, _, _, _| {
                approvals += 1;
                false
            })
            .is_err());
        assert_eq!(approvals, usize::from(case == 0));
        assert!(svc.pending().is_none() && !svc.uncertain());
        assert!(svc
            .authorize_explicit(
                t,
                at,
                active(),
                recheck(inputs, OLD),
                manual,
                |_, _, _, _| panic!()
            )
            .is_err());
    }
}

#[test]
fn identical_lines_cannot_exchange_their_authorization_paths() {
    let revision = Arc::new(());
    let weak = Arc::downgrade(&revision);
    let manual = Explicit {
        policy: (2, "data.test", &weak),
        ..choice(&weak)
    };
    let inputs = policy(&revision);
    // Same exact owner, policy token, APN, control, reopen bit and no
    // Initial body. Only the source and its admission path differ.
    let automatic = Inputs {
        override_exists: false,
        data: File::Bytes(br#"{"data_profiles_v1":{"00101":["ip","data.test"]}}"#),
        ..inputs
    };
    let at = now(2 * SEC);
    let s = active();
    let mut svc = start();
    let t = request(&mut svc, s, at, recheck(inputs, OLD), manual).unwrap();
    assert!(svc.authorize(t, at, s, recheck(automatic, OLD)).is_err());
    let t = build(&mut svc, s, at, automatic, OLD).unwrap();
    assert!(svc
        .authorize_explicit(
            t,
            at,
            s,
            recheck(inputs, OLD),
            manual,
            |_, _, _, _| panic!()
        )
        .is_err());
    assert!(svc.pending().is_none() && !svc.uncertain());
}

#[test]
fn invalid_or_busy_control_cannot_start_a_set_or_fall_back() {
    let rev = Arc::new(());
    let weak = Arc::downgrade(&rev);
    let inputs = policy(&rev);
    let at = now(2 * SEC);
    for (from, to, set) in [
        ("pending=0", "pending=1", 8),
        ("reopen=0", "reopen=1", 8),
        ("auth=0x00", "auth=0x01", 8),
        ("old.test", "bad..test", 8),
        ("old.test", "Old.test", 8),
        ("set=8", "set=08", 8),
        ("set=8", "set=4294967295", u32::MAX),
        ("set=8", "set=8 epoch=1", 8),
    ] {
        let mut svc = start();
        let explicit = Explicit {
            revision: set,
            ..choice(&weak)
        };
        let check = recheck(inputs, &OLD.replace(from, to));
        assert!(request(&mut svc, active(), at, check, explicit).is_none());
        assert!(svc.pending().is_none() && !svc.initial_pending());
    }
    for row in [("bad..test", 6), ("bad test", 6), ("valid.test", 7)] {
        let explicit = Explicit {
            policy: (row.1, row.0, &weak),
            ..choice(&weak)
        };
        assert!(request(&mut start(), active(), at, recheck(inputs, OLD), explicit).is_none());
    }
}

#[test]
fn blank_boot_template_still_needs_approval_and_unknown_survives_rebind() {
    let rev = Arc::new(());
    let weak = Arc::downgrade(&rev);
    let inputs = policy(&rev);
    let manual = Explicit {
        revision: 0,
        ..choice(&weak)
    };
    let blank = OLD
        .replace("0x02", "0x00")
        .replace("old.test", "")
        .replace("set=8", "set=0");
    let mut svc = start();
    let mut s = active();
    let at = now(2 * SEC);
    let t = request(&mut svc, s, at, recheck(inputs, &blank), manual).unwrap();
    let _ = svc
        .authorize_explicit(
            t,
            at,
            s,
            recheck(inputs, &blank),
            manual,
            |ticket, revision, _, reopen| ticket == t && revision == 0 && !reopen,
        )
        .unwrap();
    let _ = svc
        .complete(t, at, Completion::Set(Outcome::Unknown), s)
        .unwrap();
    assert!(svc.unresolved() == Some(t));
    assert!(svc
        .complete(t, at, Completion::Set(Outcome::Confirmed), s)
        .is_err());
    let new_owner = Binding {
        generation: 2,
        ..OWNER
    };
    s.card_event += 1;
    let _ = svc.bind(new_owner, SEC, s.card_event).unwrap();
    assert!(svc
        .observe(new_owner, now(120 * SEC), s)
        .unwrap()
        .ticket
        .is_none());
    assert!(svc.unresolved() == Some(t) && !svc.initial_pending());
}
