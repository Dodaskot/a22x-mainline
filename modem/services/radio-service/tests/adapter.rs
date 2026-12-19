mod common;
use a22x_radio_service::*;
use common::*;
use std::fs;
use std::os::unix::fs::symlink;

#[test]
fn flight_changes_both_generations_and_only_confirmed_primary_changes_the_marker() {
    let (stage, mut service, attempt) = Stage::pending();
    let marker = stage.0.join("a22x-radio-off");
    assert_eq!(service.pending(), Some(attempt));
    assert!(!marker.exists());
    assert_eq!(
        service.prepare(AUTH, A, 11, BLOCK, FLIGHT),
        Err(Error::InProgress)
    );
    let settled = service
        .complete(AUTH, attempt, BLOCK, Outcome::Confirmed, 2)
        .unwrap();
    assert_eq!(
        settled.action,
        Action::Settled {
            attempt,
            outcome: Outcome::Confirmed
        }
    );
    assert_eq!(settled.retire, [Some(A), Some(B)]);
    assert!(
        settled.clear_registration
            && settled.stop_receivers
            && settled.disconnect_data
            && settled.rescan
    );
    assert_eq!(
        settled.follow,
        Some(Due {
            edge: 10,
            at_ns: NOW + flight::FOLLOW_NS
        })
    );
    assert_eq!(settled.deadline_ns, Some(NOW + flight::FOLLOW_NS));
    assert_eq!(settled.snapshot.unwrap().radio, Power::Off);
    assert!(marker.is_file());
    assert_eq!(service.bind(AUTH, A), Err(Error::File(FileError::Stale)));
    service.bind(AUTH, A2).unwrap();
    service.bind(AUTH, B2).unwrap();
    assert_eq!(
        service.prepare(AUTH, B, 11, BLOCK, FOLLOW),
        Err(Error::Stale)
    );
    assert!(matches!(
        service.prepare(AUTH, B2, 11, BLOCK, FOLLOW).unwrap().action,
        Action::Wait { .. }
    ));
    let later = later(BLOCK, flight::FOLLOW_NS);
    let secondary = switch(service.prepare(AUTH, B2, 12, later, FOLLOW).unwrap());
    assert_eq!(secondary.reason, Reason::Follow);
    assert_eq!(secondary.owner, B2);
    assert_eq!(secondary.power, Power::Off);
    let done = service
        .complete(AUTH, secondary, later, Outcome::Confirmed, 0)
        .unwrap();
    assert!(done.rescan && done.clear_registration);
    assert!(done.retire.iter().all(Option::is_none));
    assert!(marker.is_file());
    assert_eq!(
        service.prepare(AUTH, B2, 13, later, FOLLOW),
        Err(Error::Policy(PolicyError::Stale))
    );
    let enabled = service.set_data(AUTH, A2, 3, later, true).unwrap();
    assert!(!enabled.disconnect_data);
    let restore = switch(service.prepare(AUTH, A2, 14, later, FLIGHT).unwrap());
    assert_eq!(restore.power, Power::On);
    assert!(marker.exists());
    let done = service
        .complete(AUTH, restore, later, Outcome::Confirmed, 4)
        .unwrap();
    assert_eq!(done.retire, [Some(A2), Some(B2)]);
    assert!(!done.disconnect_data && !marker.exists());
    assert_eq!(done.follow.unwrap().edge, 14);

    let a3 = Binding { generation: 3, ..A };
    let b3 = Binding { generation: 3, ..B };
    let owners = [Some(a3), Some(b3)];
    let wake = common::later(
        Observation {
            blocked: false,
            ..later
        },
        flight::FOLLOW_NS,
    );
    for owner in [a3, b3] {
        service.bind(AUTH, owner).unwrap();
        service.sample(AUTH, owner, wake).unwrap();
    }
    // Both lines see power on, but the paired callback is still due.
    assert_eq!(service.flight_sample(owners, wake), None);
    let request = Request::Follow {
        edge: 14,
        owns_name: true,
        port_ready: true,
    };
    let on = switch(service.prepare(AUTH, b3, 15, wake, request).unwrap());
    assert_eq!((on.owner, on.power), (b3, Power::On));
    assert_eq!(service.flight_sample(owners, wake), None);
    service
        .complete(AUTH, on, wake, Outcome::Confirmed, 0)
        .unwrap();
    let current = common::later(wake, 1);
    service.sample(AUTH, a3, current).unwrap();
    assert_eq!(service.flight_sample(owners, current), None);
    service.sample(AUTH, b3, current).unwrap();
    let read = service.flight_sample(owners, current).unwrap();
    assert_eq!(
        (read.radio, read.blocked, read.data_off),
        (Power::On, false, false)
    );
    assert_eq!(service.flight_sample([Some(A2), Some(B2)], current), None);
    assert_eq!(service.flight_sample(owners, wake), None);
    assert_eq!(
        service.flight_sample(
            owners,
            Observation {
                blocked: true,
                ..current
            }
        ),
        None
    );
    assert_eq!(
        service.prepare(AUTH, b3, 16, current, request),
        Err(Error::Policy(PolicyError::Stale))
    );
}

#[test]
fn incomplete_flight_confirmation_fences_both_lines_and_never_arms_follow() {
    for (journal_clear, token) in [(false, 2), (true, 0), (true, u64::MAX)] {
        let (stage, mut service, attempt) = Stage::pending();
        let auth = Authority {
            journal_clear,
            ..AUTH
        };
        let result = service
            .complete(auth, attempt, BLOCK, Outcome::Confirmed, token)
            .unwrap();
        assert!(result.uncertain.is_some());
        assert_eq!(result.retire, [Some(A), Some(B)]);
        assert!(result.follow.is_none() && result.snapshot.is_none());
        assert!(service.pending_follow().is_none());
        assert!(!stage.0.join("a22x-radio-off").exists());
        assert_eq!(
            service.complete(AUTH, attempt, BLOCK, Outcome::Confirmed, 2),
            Err(Error::Uncertain)
        );
        assert_eq!(
            service.prepare(AUTH, A, 11, BLOCK, FLIGHT),
            Err(Error::Uncertain)
        );
    }
}

#[test]
fn owner_epoch_and_authorization_guard_every_write_and_decision() {
    let (stage, mut s) = Stage::bound();
    let denied = Authority {
        authorized: false,
        ..AUTH
    };
    let other = Authority {
        epoch: AUTH.epoch + 1,
        owns_name: false,
        ..AUTH
    };
    let unclear = Authority {
        journal_clear: false,
        ..AUTH
    };
    assert_eq!(
        s.set_data(denied, A, 1, BLOCK, false),
        Err(Error::Unauthorized)
    );
    assert_eq!(s.set_data(other, A, 1, BLOCK, false), Err(Error::Stale));
    assert_eq!(
        s.set_data(unclear, A, 1, BLOCK, false),
        Err(Error::Uncertain)
    );
    assert_eq!(
        s.prepare(denied, A, 1, BLOCK, Request::Inserted),
        Err(Error::Unauthorized)
    );
    assert_eq!(
        s.prepare(unclear, A, 1, BLOCK, Request::Inserted),
        Err(Error::Uncertain)
    );
    assert_eq!(s.bind(AUTH, A2), Err(Error::Stale));
    assert_eq!(fs::read_dir(&stage.0).unwrap().count(), 0);
    let data = s.set_data(AUTH, Scope::Global, 1, BLOCK, false).unwrap();
    assert_eq!(data.snapshot.unwrap().change, DataChange::Disable);
    let attempt = switch(s.prepare(AUTH, A, 10, BLOCK, FLIGHT).unwrap());
    assert_eq!(
        s.complete(denied, attempt, BLOCK, Outcome::Confirmed, 2),
        Err(Error::Unauthorized)
    );
    assert_eq!(
        s.complete(
            AUTH,
            Attempt {
                serial: 11,
                ..attempt
            },
            BLOCK,
            Outcome::Confirmed,
            2
        ),
        Err(Error::Stale)
    );
    assert_eq!(s.pending(), Some(attempt));
    let dead = Authority {
        owns_name: false,
        ..AUTH
    };
    assert_eq!(
        s.complete(dead, attempt, BLOCK, Outcome::Confirmed, 2),
        Err(Error::OwnerLost)
    );
    assert_eq!(s.uncertain().unwrap().operation, Operation::Power(attempt));
    assert_eq!(s.prepare(AUTH, A, 11, BLOCK, FLIGHT), Err(Error::OwnerLost));
    assert!(!stage.0.join("a22x-radio-off").exists());
}

#[test]
fn independent_power_evidence_can_only_repair_the_local_marker_explicitly() {
    let (stage, mut s, attempt) = Stage::pending();
    let unknown = s
        .complete(AUTH, attempt, BLOCK, Outcome::Unknown, 2)
        .unwrap();
    let fence = unknown.uncertain.unwrap();
    assert_eq!(fence.cause, Cause::Unknown);
    assert_eq!(fence.operation, Operation::Power(attempt));
    assert_eq!(unknown.retire, [Some(A), Some(B)]);
    assert_eq!(s.deadline_ns(), None);
    assert_eq!(
        s.complete(AUTH, attempt, BLOCK, Outcome::Confirmed, 2),
        Err(Error::Uncertain)
    );
    s.bind(AUTH, A2).unwrap();
    assert_eq!(
        s.prepare(AUTH, A2, 11, BLOCK, FLIGHT),
        Err(Error::Uncertain)
    );
    assert_eq!(s.set_data(AUTH, A2, 3, BLOCK, true), Err(Error::Uncertain));
    let no_repair = Evidence::Power {
        actual: Power::Off,
        marker: None,
        repair_serial: None,
    };
    assert_eq!(
        s.reconcile(AUTH, Fence { epoch: 0, ..fence }, BLOCK, no_repair),
        Err(Error::Stale)
    );
    assert_eq!(
        s.reconcile(AUTH, fence, BLOCK, no_repair),
        Err(Error::Conflict)
    );
    assert_eq!(s.uncertain(), Some(fence));
    assert!(!stage.0.join("a22x-radio-off").exists());
    let proof = Evidence::Power {
        actual: Power::Off,
        marker: None,
        repair_serial: Some(3),
    };
    let released = s.reconcile(AUTH, fence, BLOCK, proof).unwrap();
    assert_eq!(
        released.action,
        Action::Reconciled {
            operation: Operation::Power(attempt),
            matched: true
        }
    );
    assert_eq!(released.follow, None);
    assert_eq!(s.uncertain(), None);
    assert!(stage.0.join("a22x-radio-off").is_file());
    assert_eq!(s.reconcile(AUTH, fence, BLOCK, proof), Err(Error::Stale));
}

#[test]
fn local_failure_after_confirmed_power_is_also_uncertain() {
    let (stage, mut s, attempt) = Stage::pending();
    let outcome = s
        .complete(AUTH, attempt, BLOCK, Outcome::Confirmed, 1)
        .unwrap();
    assert_eq!(
        outcome.uncertain.unwrap().cause,
        Cause::Marker(FileError::Stale)
    );
    assert_eq!(outcome.action, Action::None);
    assert!(!stage.0.join("a22x-radio-off").exists());
    assert_eq!(
        s.set_data(AUTH, Scope::Global, 2, BLOCK, true),
        Err(Error::Uncertain)
    );
}

#[test]
fn failed_snapshot_during_completion_cannot_claim_no_external_action() {
    let (stage, mut s, attempt) = Stage::pending();
    let marker = stage.0.join("a22x-radio-off");
    symlink(stage.0.join("a22x-data-off"), &marker).unwrap();
    let blocked = s
        .complete(AUTH, attempt, BLOCK, Outcome::Confirmed, 2)
        .unwrap();
    assert_eq!(
        blocked.uncertain.unwrap().cause,
        Cause::Observation(Error::File(FileError::Marker))
    );
    assert!(marker.is_symlink());
    assert!(blocked.retire.iter().all(Option::is_some));
}

#[test]
fn explicit_sleep_fences_a_pending_dispatch_and_rejects_late_confirmation() {
    let (stage, mut s, attempt) = Stage::pending();
    let sleep = s.suspend(AUTH, NOW).unwrap();
    assert!(sleep.suspended && sleep.clear_registration && sleep.stop_receivers && !sleep.rescan);
    let fence = sleep.uncertain.unwrap();
    assert_eq!(fence.cause, Cause::Interrupted);
    assert_eq!(
        s.complete(AUTH, attempt, BLOCK, Outcome::Confirmed, 2),
        Err(Error::Uncertain)
    );
    let wake = Observation {
        boot_ns: NOW + 60 * SECOND,
        ..BLOCK
    };
    let resume = s.resume(AUTH, wake).unwrap();
    assert!(resume.resumed && !resume.suspended && resume.rescan && resume.clear_registration);
    assert_eq!(resume.uncertain, Some(fence));
    let actual = Evidence::Power {
        actual: Power::On,
        marker: None,
        repair_serial: None,
    };
    let settled = s.reconcile(AUTH, fence, wake, actual).unwrap();
    assert_eq!(
        settled.action,
        Action::Reconciled {
            operation: Operation::Power(attempt),
            matched: false
        }
    );
    assert_eq!(settled.retire, [Some(A), Some(B)]);
    assert!(!stage.0.join("a22x-radio-off").exists());
    assert_eq!(
        s.complete(AUTH, attempt, wake, Outcome::Confirmed, 2),
        Err(Error::Stale)
    );
}

#[test]
fn implicit_sleep_boundary_wins_over_the_completion() {
    for gap in [flight::SLEEP_NS - 1, flight::SLEEP_NS] {
        let (stage, mut s, attempt) = Stage::pending();
        let wake = Observation {
            boot_ns: NOW + gap,
            ..BLOCK
        };
        let done = s
            .complete(AUTH, attempt, wake, Outcome::Confirmed, 2)
            .unwrap();
        let resumed = gap == flight::SLEEP_NS;
        assert_eq!(done.resumed, resumed);
        assert_eq!(done.uncertain.is_some(), resumed);
        assert_eq!(stage.0.join("a22x-radio-off").exists(), !resumed);
        if resumed {
            assert_eq!(done.action, Action::None);
            assert_eq!(s.pending(), None);
        }
    }
}

#[test]
fn restore_keeps_its_awake_delay_and_has_no_flight_side_effect() {
    let (stage, mut s) = Stage::bound();
    let attempt = switch(s.prepare(AUTH, A, 1, INITIAL, Request::Inserted).unwrap());
    assert_eq!(attempt.reason, Reason::Reselect);
    let scheduled = s
        .complete(AUTH, attempt, INITIAL, Outcome::Confirmed, 0)
        .unwrap();
    assert_eq!(
        scheduled.restore,
        Some(Due {
            edge: 1,
            at_ns: NOW + flight::RESELECT_NS
        })
    );
    assert!(!stage.0.join("a22x-radio-off").exists());
    assert!(s.suspend(AUTH, NOW).unwrap().suspended);
    assert_eq!(
        s.prepare(AUTH, A, 2, INITIAL, Request::Restore { edge: 1 }),
        Err(Error::Suspended)
    );
    let wake = Observation {
        boot_ns: NOW + 9 * SECOND,
        ..INITIAL
    };
    let resumed = s.resume(AUTH, wake).unwrap();
    let deadline = wake.boot_ns + flight::RESELECT_NS;
    assert_eq!(resumed.deadline_ns, Some(deadline));
    let request = Request::Restore { edge: 1 };
    assert_eq!(
        s.prepare(AUTH, A, 2, wake, request).unwrap().action,
        Action::Wait {
            owner: A,
            serial: 2,
            until_ns: deadline
        }
    );
    let due = later(wake, flight::RESELECT_NS);
    let restore = switch(s.prepare(AUTH, A, 3, due, request).unwrap());
    assert_eq!(restore.power, Power::On);
    assert_eq!(restore.reason, Reason::Restore);
    let done = s
        .complete(AUTH, restore, due, Outcome::Confirmed, 0)
        .unwrap();
    assert!(done.rescan && done.clear_registration);
    assert_eq!(done.deadline_ns, None);
    assert_eq!(
        s.prepare(AUTH, A, 4, due, request),
        Err(Error::Policy(PolicyError::Stale))
    );
    assert_eq!(fs::read_dir(&stage.0).unwrap().count(), 0);
}

#[test]
fn flight_follow_is_lost_on_sleep_or_a_replacement_before_the_first_sample() {
    for sleep in [true, false] {
        let (_stage, mut s, attempt) = Stage::pending();
        assert!(s
            .complete(AUTH, attempt, BLOCK, Outcome::Confirmed, 2)
            .unwrap()
            .follow
            .is_some());
        if sleep {
            assert!(s.suspend(AUTH, NOW).unwrap().suspended);
            assert!(s.resume(AUTH, BLOCK).unwrap().resumed);
        } else {
            s.bind(AUTH, B2).unwrap();
            assert!(s.interrupt(B2).unwrap().clear_registration);
        }
        assert_eq!(s.deadline_ns(), None);
        let replacement = Binding { generation: 3, ..B };
        s.bind(AUTH, replacement).unwrap();
        assert_eq!(
            s.prepare(
                AUTH,
                replacement,
                11,
                later(BLOCK, flight::FOLLOW_NS),
                FOLLOW
            ),
            Err(Error::Policy(PolicyError::Stale))
        );
    }
}

#[test]
fn a_preexisting_soft_block_does_not_make_an_ordinary_data_change_a_flight_edge() {
    let (stage, mut s) = Stage::new();
    s.bind(AUTH, A).unwrap();
    let data = s.set_data(AUTH, A, 1, BLOCK, false).unwrap();
    assert!(data.disconnect_data);
    assert_eq!(
        s.prepare(AUTH, A, 1, BLOCK, FLIGHT).unwrap().action,
        Action::None
    );
    assert!(!stage.0.join("a22x-radio-off").exists());
}

#[test]
fn a_conflicting_flight_witness_cannot_set_the_marker_or_arm_a_follow() {
    use std::os::unix::fs::OpenOptionsExt;
    for conflict in 0..3 {
        let (stage, mut service) = Stage::bound();
        let marker = |name: &str| {
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(stage.0.join(name))
                .unwrap();
        };
        marker("a22x-radio-off");
        let attempt = switch(service.prepare(AUTH, A, 1, INITIAL, FLIGHT).unwrap());
        assert_eq!(attempt.power, Power::On);
        service.check_handoff(AUTH, attempt, INITIAL).unwrap();
        assert_eq!(
            service.check_handoff(AUTH, attempt, INITIAL),
            Err(Error::Stale)
        );
        if conflict == 0 {
            marker("a22x-data-off");
        } else {
            // Both switch states look unchanged again at completion.
            service.sample(AUTH, B, BLOCK).unwrap();
        }
        let outcome = if conflict == 2 {
            Outcome::Rejected
        } else {
            Outcome::Confirmed
        };
        let done = service
            .complete(AUTH, attempt, INITIAL, outcome, 2)
            .unwrap();
        assert!(stage.0.join("a22x-radio-off").is_file());
        assert!(done.follow.is_none() && service.pending_follow().is_none());
        if outcome == Outcome::Rejected {
            assert_eq!(done.action, Action::Settled { attempt, outcome });
            assert!(done.uncertain.is_none());
        } else {
            assert_eq!(done.uncertain.unwrap().cause, Cause::MarkerChanged);
            assert!(done.snapshot.is_none());
            assert_eq!(
                service.complete(AUTH, attempt, INITIAL, outcome, 3),
                Err(Error::Uncertain)
            );
        }
    }
}

#[test]
fn ims_grace_is_one_shot_and_rejection_does_not_set_the_marker() {
    let (stage, mut s) = Stage::bound();
    assert!(
        s.set_data(AUTH, A, 1, BLOCK, false)
            .unwrap()
            .disconnect_data
    );
    let request = Request::Flight {
        ims: Ims::Running,
        automatic_second: true,
    };
    let until_ns = NOW + flight::IMS_GRACE_NS;
    assert_eq!(
        s.prepare(AUTH, A, 1, BLOCK, request).unwrap().action,
        Action::StopIms {
            owner: A,
            serial: 1,
            until_ns
        }
    );
    assert_eq!(s.prepare(AUTH, A, 1, BLOCK, request), Err(Error::Stale));
    assert_eq!(
        s.prepare(AUTH, A, 2, later(BLOCK, SECOND), request)
            .unwrap()
            .action,
        Action::Wait {
            owner: A,
            serial: 2,
            until_ns
        }
    );
    let due = later(BLOCK, flight::IMS_GRACE_NS);
    let attempt = switch(s.prepare(AUTH, A, 3, due, request).unwrap());
    let rejected = s
        .complete(AUTH, attempt, due, Outcome::Rejected, 0)
        .unwrap();
    assert_eq!(
        rejected.action,
        Action::Settled {
            attempt,
            outcome: Outcome::Rejected
        }
    );
    assert_eq!(rejected.follow, None);
    assert_eq!(rejected.uncertain, None);
    assert!(!stage.0.join("a22x-radio-off").exists());
    assert_eq!(s.binding(Slot::Two), Some(B));
}

#[test]
fn replacing_a_line_cannot_transfer_an_outstanding_power_request() {
    let (_stage, mut s, attempt) = Stage::pending();
    let interrupted = s.interrupt(A).unwrap();
    assert_eq!(interrupted.retire, [Some(A), None]);
    assert_eq!(
        interrupted.uncertain.unwrap().operation,
        Operation::Power(attempt)
    );
    s.bind(AUTH, A2).unwrap();
    assert_eq!(
        s.complete(AUTH, attempt, BLOCK, Outcome::Rejected, 0),
        Err(Error::Uncertain)
    );
    assert_eq!(
        s.prepare(AUTH, A2, 11, BLOCK, FLIGHT),
        Err(Error::Uncertain)
    );
    assert_eq!(s.interrupt(A), Err(Error::Stale));
    assert_eq!(s.binding(Slot::One), Some(A2));
}

#[test]
fn neither_a_stale_clock_nor_an_uncleared_journal_can_authorize_marker_repair() {
    let (stage, mut s, attempt) = Stage::pending();
    let fence = s
        .complete(AUTH, attempt, BLOCK, Outcome::Unknown, 2)
        .unwrap()
        .uncertain
        .unwrap();
    s.bind(AUTH, A2).unwrap();
    let proof = Evidence::Power {
        actual: Power::Off,
        marker: None,
        repair_serial: Some(2),
    };
    let stale = Observation {
        boot_ns: NOW - 1,
        ..BLOCK
    };
    assert_eq!(s.reconcile(AUTH, fence, stale, proof), Err(Error::Clock));
    let blocked = Authority {
        journal_clear: false,
        ..AUTH
    };
    assert_eq!(
        s.reconcile(blocked, fence, BLOCK, proof),
        Err(Error::Uncertain)
    );
    assert_eq!(s.uncertain(), Some(fence));
    assert!(!stage.0.join("a22x-radio-off").exists());
    assert!(s
        .reconcile(AUTH, fence, BLOCK, proof)
        .unwrap()
        .uncertain
        .is_none());
}

#[test]
fn a_new_request_after_an_unreported_sleep_first_returns_rescan_effects() {
    let (stage, mut s) = Stage::bound();
    assert_eq!(s.blocked(), Some(false));
    let delayed = Observation {
        boot_ns: NOW + SECOND,
        ..BLOCK
    };
    let boundary = s.set_data(AUTH, A, 1, delayed, false).unwrap();
    assert!(boundary.resumed && boundary.rescan && boundary.clear_registration);
    assert_eq!(boundary.action, Action::None);
    assert!(!stage.0.join("a22x-data-off").exists());
    assert_eq!(s.blocked(), Some(true));
    let suspended = s.suspend(AUTH, delayed.boot_ns).unwrap();
    assert!(suspended.suspended);
    assert_eq!(s.blocked(), None);
    assert!(s.resume(AUTH, delayed).unwrap().resumed);
}

#[test]
fn secondary_probe_requires_fresh_idle_and_quiet_evidence_after_resume() {
    let (_stage, mut s) = Stage::bound();
    assert!(!s.can_probe(AUTH, B, NOW, SECOND, true).unwrap());
    let ready = later(INITIAL, 2 * SECOND);
    assert!(!s.sample(AUTH, B, ready).unwrap().resumed);
    assert!(s.can_probe(AUTH, B, ready.boot_ns, SECOND, true).unwrap());
    assert!(!s.can_probe(AUTH, B, ready.boot_ns, SECOND, false).unwrap());
    let wake = Observation {
        boot_ns: ready.boot_ns + SECOND,
        ..ready
    };
    assert!(s.sample(AUTH, B, wake).unwrap().resumed);
    assert!(!s.can_probe(AUTH, B, wake.boot_ns, SECOND, true).unwrap());
    let busy = Observation {
        idle: false,
        ..later(wake, 2 * SECOND)
    };
    assert!(!s.sample(AUTH, B, busy).unwrap().snapshot.unwrap().idle);
    assert!(!s.can_probe(AUTH, B, busy.boot_ns, SECOND, true).unwrap());
}
