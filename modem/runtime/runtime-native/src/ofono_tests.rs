// SPDX-License-Identifier: GPL-2.0-or-later
//! Pure fixtures. Nothing opens the bus or any local runtime path.
use super::*;
use std::collections::BTreeSet;

const ID: &str = "0123456789abcdef0123456789abcdef";
const RESTART: &str = "1123456789abcdef0123456789abcdef";
const PREPARE: &[&str] = &[
    "--prepare",
    "--bus-socket",
    BUS,
    "--mm-owner",
    ":1.55",
    "--mm-pid",
    "905",
    "--client-uid",
    "1234",
];
const RETIRE: &[&str] = &["--retire", "--bus-socket", BUS, "--acknowledge-quiescent"];

fn fields(id: &str) -> [String; 10] {
    [
        UNIT, "loaded", "active", "running", "905", "0", id, "0", "no", "success",
    ]
    .map(str::to_owned)
}

#[test]
fn exact_manager_must_still_be_running() {
    assert_eq!(
        Manager::parse(fields(ID)).unwrap().ticket(),
        "a22x-ofono-prepare.0123456789abcdef0123456789abcdef"
    );
    for (i, bad) in [
        (0, "ModemManager.service"),
        (1, "masked"),
        (2, "deactivating"),
        (3, "exited"),
        (4, "1"),
        (4, "0905"),
        (4, "4294967295"),
        (5, "12"),
        (6, ""),
        (6, "../outside"),
        (6, "00000000000000000000000000000000"),
        (6, "0123456789Abcdef0123456789abcdef"),
        (6, "0123456789abcdef0123456789abcdef0"),
        (6, "0123456789abcdef0123456789abcde/"),
        (6, "0123456789abcdef0123456789abcde"),
        (7, "-1"),
        (8, "yes"),
        (9, "failed"),
    ] {
        let mut f = fields(ID);
        f[i] = bad.into();
        assert!(Manager::parse(f).is_err());
    }
}

#[test]
fn only_one_of_the_729_guard_states_is_admissible_for_each_action() {
    use Mark::{Absent, Present, Unknown};
    for phase in [Action::Prepare, Action::Retire] {
        let mut accepted = 0;
        for mut word in 0..729 {
            let mut next = || {
                let v = [Absent, Present, Unknown][word % 3];
                word /= 3;
                v
            };
            let marks = Guards {
                mm_pending: next(),
                inbox_entry: next(),
                confirming: next(),
                archive_pending: next(),
                prepared: next(),
                active: next(),
            };
            if phase.guards(marks).is_ok() {
                accepted += 1;
                assert_eq!(
                    [
                        marks.mm_pending,
                        marks.inbox_entry,
                        marks.confirming,
                        marks.archive_pending,
                        marks.prepared
                    ],
                    [Absent; 5]
                );
                assert_eq!(
                    marks.active,
                    if phase == Action::Retire {
                        Present
                    } else {
                        Absent
                    }
                );
            }
        }
        assert_eq!(accepted, 1);
    }
}

#[test]
fn retire_or_failed_exec_does_not_restore_waiting() {
    let mm = Manager::parse(fields(ID)).unwrap();
    // Same PID is possible, only a new verified InvocationID can spend a new ticket.
    let restart = Manager::parse(fields(RESTART)).unwrap();
    let mut tickets = BTreeSet::<String>::new();
    let mut prepare = |instance: &Manager| {
        authorize::<()>(
            Action::Prepare,
            instance,
            instance,
            None,
            None,
            PREPARE,
            || need(tickets.insert(instance.ticket()), "ofono-prepare-spent"),
        )
    };
    prepare(&mm).unwrap();
    // Failed or indeterminate delivery cannot reopen admission either.
    assert_eq!(prepare(&mm), Err("ofono-prepare-spent"));
    authorize(
        Action::Retire,
        &mm,
        &mm,
        Some((5, 7)),
        Some((5, 7)),
        RETIRE,
        || panic!(),
    )
    .unwrap();
    assert_eq!(prepare(&mm), Err("ofono-prepare-spent"));
    prepare(&restart).unwrap();
    assert_eq!(tickets.len(), 2);
}

#[test]
fn mismatched_owner_or_lifetime_cannot_create_a_ticket() {
    let mm = Manager::parse(fields(ID)).unwrap();
    let mut f = fields(ID);
    f[4] = "906".into();
    let changed_pid = Manager::parse(f).unwrap();
    let fresh = Manager::parse(fields(RESTART)).unwrap();
    for (first, last) in [
        (&mm, &changed_pid),
        (&mm, &fresh),
        (&changed_pid, &changed_pid),
    ] {
        assert!(
            authorize::<()>(
                Action::Prepare,
                first,
                last,
                None,
                None,
                PREPARE,
                || panic!()
            )
            .is_err()
        );
    }
    assert!(authorize::<()>(Action::Prepare, &mm, &mm, None, None, RETIRE, || panic!()).is_err());
    assert!(
        authorize(
            Action::Prepare,
            &mm,
            &mm,
            Some(1),
            Some(1),
            PREPARE,
            || panic!()
        )
        .is_err()
    );
}

#[test]
fn retire_requires_both_original_records_and_unchanged_mm() {
    let mm = Manager::parse(fields(ID)).unwrap();
    let other = Manager::parse(fields(RESTART)).unwrap();
    let both = Some((11u64, 12u64));
    for (before, after, last, args) in [
        (None, None, &mm, RETIRE),
        (both, None, &mm, RETIRE),
        (None, both, &mm, RETIRE),
        (both, Some((111, 12)), &mm, RETIRE),
        (both, Some((11, 112)), &mm, RETIRE),
        (both, both, &other, RETIRE),
        (both, both, &mm, PREPARE),
    ] {
        assert!(authorize(Action::Retire, &mm, last, before, after, args, || panic!()).is_err());
    }
}
