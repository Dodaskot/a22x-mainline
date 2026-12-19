use super::*;

const LINE: Binding = Binding {
    slot: Slot::One,
    generation: 4,
};
const SECOND: Binding = Binding {
    slot: Slot::Two,
    ..LINE
};
const NEXT: Binding = Binding {
    generation: 5,
    ..LINE
};
const SETUP: Setup<'static> = Setup {
    switch: Some(" on\n"),
    alias: Some("a p -"),
    owns_voice: false,
    pending_end: false,
    current_call: false,
};
const ROW: &str = "20010db8000000000000000000000001 03 40 00 80 a22x1";
const CLEANUP: Cleanup<'static> = Cleanup {
    worker: false,
    persistent_service: false,
    standalone_running: false,
    mark: Mark::Present { modified_ns: S },
    if_inet6: Some(ROW),
    wall_ns: S + REG_LIFE,
};

fn submit(result: Result<Decision, Error>, expected: Action) -> Intent {
    let Decision::Submit(intent) = result.unwrap() else {
        panic!("missing intent")
    };
    assert_eq!(intent.binding, LINE);
    assert_eq!(intent.action, expected);
    intent
}

#[test]
fn global_scope_requires_primary_name_and_complete_rows() {
    for s in [
        None,
        Some(""),
        Some("a b c 00 d a22x2"),
        Some("a b c 20 d a22x1"),
        Some("a b c 00 d a22x10"),
        Some("a b c 00 d\na b c 00 d a22x1"),
        Some("short\na b c 00 d a22x1"),
    ] {
        assert!(!volte_address(s));
    }
    assert!(volte_address(Some("a b c 20\na b c 00 d a22x1\nshort")));
    assert!(volte_address(Some(ROW)));
}

#[test]
fn persistent_verification_never_reuses_a_result_or_expires_a_mark() {
    let mut m = Persistent::default();
    let skip = || -> Result<u8, Unavailable> { panic!("not eligible") };
    let mut at = S;
    for delay in [5, 10, 20, 40, 80, 160, 300, 300] {
        assert_eq!(
            m.verify(LINE, at, Snapshot::Same, || Err::<u8, _>(
                Unavailable::Dependency
            )),
            Ok(None)
        );
        at += delay * S;
        assert_eq!(m.verify(LINE, at - 1, Snapshot::Same, skip), Ok(None));
    }
    assert_eq!(m.verify(LINE, at, Snapshot::Same, || Ok(1)), Ok(Some(1)));
    assert_eq!(m.verify(LINE, at, Snapshot::Missing, skip), Ok(None));
    for delay in [60, 120, 240, 480, 960, 1800, 1800, 1800, 1800] {
        assert_eq!(
            m.verify(LINE, at, Snapshot::Same, || Err::<u8, _>(
                Unavailable::Reconcile
            )),
            Ok(None)
        );
        at += delay * S;
        assert_eq!(m.verify(LINE, at - 1, Snapshot::Changed, skip), Ok(None));
    }
    assert!(at > REG_LIFE);
    assert_eq!(m.verify(LINE, at, Snapshot::Same, || Ok(2)), Ok(Some(2)));
    assert_eq!(
        m.verify(LINE, at, Snapshot::Same, || Err::<u8, _>(
            Unavailable::Reconcile
        )),
        Ok(None)
    );
    assert_eq!(
        m.verify(LINE, at + 60 * S, Snapshot::Same, || Ok(3)),
        Ok(Some(3))
    );
}

#[test]
fn missing_snapshot_still_revokes_the_previous_generation() {
    let mut m = Persistent::default();
    let skip = || -> Result<(), Unavailable> { panic!("no fresh observation") };
    for binding in [
        SECOND,
        Binding {
            generation: 0,
            ..LINE
        },
        Binding {
            generation: u64::MAX,
            ..LINE
        },
    ] {
        assert_eq!(
            m.verify(binding, 1, Snapshot::Same, skip),
            Err(Error::InvalidArgs)
        );
    }
    assert_eq!(m.verify(NEXT, 3, Snapshot::Missing, skip), Ok(None));
    assert_eq!(
        m.verify(LINE, 4, Snapshot::Changed, skip),
        Err(Error::Stale)
    );
    assert_eq!(
        m.verify(NEXT, 2, Snapshot::Changed, skip),
        Err(Error::Stale)
    );
    assert_eq!(m.verify(NEXT, 3, Snapshot::Same, || Ok(())), Ok(Some(())));
}

#[test]
fn setup_delays_double_only_on_known_failure_and_reset_on_success() {
    let mut m = Primary::new(LINE).unwrap();
    let mut at = 0;
    for delay in [5, 10, 20, 40, 80, 160, 300, 300] {
        let i = submit(m.volte_iface(LINE, at, SETUP), Action::Configure);
        assert_eq!(m.volte_iface(LINE, at + S, SETUP), Ok(Decision::Blocked));
        m.complete(i, at + S, Outcome::Rejected).unwrap();
        at += (delay + 1) * S;
        assert_eq!(m.volte_iface(LINE, at - 1, SETUP), Ok(Decision::Until(at)));
    }
    let i = submit(m.volte_iface(LINE, at, SETUP), Action::Configure);
    m.complete(i, at, Outcome::Confirmed).unwrap();
    assert_eq!(m.volte_iface(LINE, at + S, SETUP), Ok(Decision::Idle));
    let proxy = Setup {
        alias: Some("a p q"),
        ..SETUP
    };
    let i = submit(m.volte_iface(LINE, at + S, proxy), Action::Configure);
    m.complete(i, at + S, Outcome::Rejected).unwrap();
    assert_eq!(
        m.volte_iface(LINE, at + S, proxy),
        Ok(Decision::Until(at + 6 * S))
    );
}

#[test]
fn changing_only_proxy_keeps_address_and_new_local_requires_fresh_turn() {
    let mut m = Primary::new(LINE).unwrap();
    let i = submit(m.volte_iface(LINE, 0, SETUP), Action::Configure);
    m.complete(i, 0, Outcome::Confirmed).unwrap();
    for skip in [
        Setup {
            switch: Some("off"),
            alias: None,
            ..SETUP
        },
        Setup {
            alias: Some("b p"),
            ..SETUP
        },
        Setup {
            alias: Some("b p - extra"),
            ..SETUP
        },
        Setup {
            alias: Some(" a   p\t- "),
            ..SETUP
        },
    ] {
        assert_eq!(m.volte_iface(LINE, 1, skip), Ok(Decision::Idle));
    }
    let proxy = Setup {
        alias: Some("a q -"),
        ..SETUP
    };
    let i = submit(m.volte_iface(LINE, 1, proxy), Action::Configure);
    m.complete(i, 1, Outcome::Rejected).unwrap();
    let local = Setup {
        alias: Some("b q -"),
        ..SETUP
    };
    let blocked = [
        Setup {
            owns_voice: true,
            ..local
        },
        Setup {
            pending_end: true,
            ..local
        },
        Setup {
            current_call: true,
            ..local
        },
    ];
    for skip in blocked {
        assert_eq!(m.volte_iface(LINE, 1, skip), Ok(Decision::Idle));
    }
    let i = submit(m.volte_iface(LINE, 1, local), Action::FlushGlobal);
    m.complete(i, 2, Outcome::Confirmed).unwrap();
    for skip in blocked {
        assert_eq!(m.volte_iface(LINE, 2, skip), Ok(Decision::Idle));
    }
    let i = submit(m.volte_iface(LINE, 2, local), Action::Configure);
    m.complete(i, 2, Outcome::Confirmed).unwrap();
    for skip in [
        Setup {
            switch: None,
            ..SETUP
        },
        Setup {
            alias: None,
            ..SETUP
        },
    ] {
        assert_eq!(m.volte_iface(LINE, 3, skip), Ok(Decision::Idle));
        let i = submit(m.volte_iface(LINE, 3, local), Action::Configure);
        m.complete(i, 3, Outcome::Confirmed).unwrap();
    }
}

#[test]
fn standalone_cleanup_separates_wall_age_and_backoff() {
    let mut m = Primary::new(LINE).unwrap();
    for skip in [
        Cleanup {
            worker: true,
            ..CLEANUP
        },
        Cleanup {
            persistent_service: true,
            ..CLEANUP
        },
        Cleanup {
            standalone_running: true,
            ..CLEANUP
        },
        Cleanup {
            mark: Mark::Absent,
            ..CLEANUP
        },
        Cleanup {
            mark: Mark::Unreadable,
            ..CLEANUP
        },
        Cleanup {
            if_inet6: None,
            ..CLEANUP
        },
    ] {
        assert_eq!(m.volte_cleanup(LINE, 0, skip), Ok(Decision::Idle));
    }
    let mut at = 0;
    let deregister = Action::Deregister { modified_ns: S };
    for delay in [120, 240, 480, 960, 1800, 1800] {
        let i = submit(m.volte_cleanup(LINE, at, CLEANUP), deregister);
        assert_eq!(m.volte_cleanup(LINE, at, CLEANUP), Ok(Decision::Blocked));
        m.complete(i, at, Outcome::Rejected).unwrap();
        at += delay * S;
        assert_eq!(
            m.volte_cleanup(LINE, at - 1, CLEANUP),
            Ok(Decision::Until(at))
        );
    }
    let i = submit(
        m.volte_cleanup(
            LINE,
            at,
            Cleanup {
                wall_ns: 0,
                ..CLEANUP
            },
        ),
        deregister,
    );
    m.complete(i, at, Outcome::Confirmed).unwrap();
    let expired = Cleanup {
        wall_ns: CLEANUP.wall_ns + 1,
        ..CLEANUP
    };
    let i = submit(
        m.volte_cleanup(LINE, at, expired),
        Action::ExpireMark { modified_ns: S },
    );
    m.complete(i, at, Outcome::Rejected).unwrap();
    assert_eq!(
        m.volte_cleanup(LINE, at, CLEANUP),
        Ok(Decision::Until(at + 60 * S))
    );
}

#[test]
fn uncertain_receipt_freezes_both_paths_until_exact_reconciliation_and_new_line() {
    assert!(matches!(Primary::new(SECOND), Err(Error::InvalidArgs)));
    for cleanup in [false, true] {
        let mut m = Primary::new(LINE).unwrap();
        let i = if cleanup {
            submit(
                m.volte_cleanup(LINE, 1, CLEANUP),
                Action::Deregister { modified_ns: S },
            )
        } else {
            submit(m.volte_iface(LINE, 1, SETUP), Action::Configure)
        };
        let other = Intent {
            binding: SECOND,
            ..i
        };
        assert_eq!(m.complete(other, 1, Outcome::Rejected), Err(Error::Stale));
        assert_eq!(m.complete(i, 0, Outcome::Confirmed), Err(Error::Stale));
        m.complete(i, 2, Outcome::Unknown).unwrap();
        assert_eq!(m.uncertain(), Some(i));
        assert_eq!(m.complete(i, 2, Outcome::Confirmed), Err(Error::Stale));
        assert_eq!(m.volte_iface(LINE, REG_LIFE, SETUP), Ok(Decision::Blocked));
        assert_eq!(
            m.volte_cleanup(LINE, REG_LIFE, CLEANUP),
            Ok(Decision::Blocked)
        );
        m.interrupt(LINE).unwrap();
        assert_eq!(m.rebind(NEXT), Err(Error::InProgress));
        assert_eq!(m.reconcile(other, Outcome::Confirmed), Err(Error::Stale));
        assert_eq!(m.reconcile(i, Outcome::Unknown), Err(Error::InvalidArgs));
        m.reconcile(i, Outcome::Confirmed).unwrap();
        assert_eq!(m.volte_iface(LINE, REG_LIFE, SETUP), Ok(Decision::Blocked));
        assert_eq!(m.rebind(LINE), Err(Error::Stale));
        m.rebind(NEXT).unwrap();
        assert_eq!(m.volte_iface(LINE, REG_LIFE, SETUP), Err(Error::Stale));
        assert_eq!(m.volte_iface(NEXT, 1, SETUP), Err(Error::Stale));
        let Decision::Submit(next) = m.volte_iface(NEXT, REG_LIFE, SETUP).unwrap() else {
            panic!()
        };
        assert_eq!(next.binding, NEXT);
        assert!(next.serial > i.serial);
    }
}
