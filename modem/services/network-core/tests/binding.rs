mod support;
use a22x_network_core::*;
use support::*;

const S: u64 = 1_000_000_000;

fn active() -> Fixture {
    Fixture::new(Slot::One)
}
fn inactive(reason: u32) -> Fixture {
    Fixture {
        state: 30,
        reason,
        ip: "",
        ..active()
    }
}
fn preparing() -> Fixture {
    Fixture::new(Slot::Two)
}

#[test]
fn original_deadline_applies_to_wait_confirmation_and_final_read() {
    let op = Operation {
        binding: TWO,
        serial: 9,
    };
    for stop in 0..=4 {
        let mut p = Preparation::default();
        let end = 101 * S;
        // The asynchronous peer read already took 200 ms.
        let began = S + 200_000_000;
        p.begin_until(op, began, end, OWNER, OWNER, false).unwrap();
        assert_eq!(p.retained().unwrap().expires_ns, end);
        assert_eq!(p.deadline_ns(), Some(began + READ_BUDGET_NS));
        if stop == 0 {
            assert_eq!(preparing().checked(&mut p, op, end), Err(Error::Timeout));
        } else {
            preparing().checked(&mut p, op, 2 * S).unwrap();
            assert_eq!(p.deadline_ns(), Some(end));
            let other = Operation {
                serial: op.serial + 1,
                ..op
            };
            assert_eq!(p.repeat(other, end), Err(Error::Stale));
            assert_eq!(p.retained().unwrap().op, op);
            match stop {
                1 => assert_eq!(p.repeat(op, end), Err(Error::Timeout)),
                2 => {
                    p.repeat(op, end - 3).unwrap();
                    assert_eq!(p.deadline_ns(), Some(end));
                    assert_eq!(preparing().checked(&mut p, op, end), Err(Error::Timeout));
                }
                _ => {
                    p.repeat(op, end - 3).unwrap();
                    preparing().checked(&mut p, op, end - 2).unwrap();
                    if stop == 3 {
                        assert_eq!(p.start_recheck(op, end), Err(Error::Timeout));
                    } else {
                        p.start_recheck(op, end - 1).unwrap();
                        assert_eq!(p.deadline_ns(), Some(end));
                        assert_eq!(preparing().finish(&mut p, op, end), Err(Error::Timeout));
                    }
                }
            }
        }
        assert!(p.retained().is_none());
        assert_eq!(
            p.begin_until(op, end, end + S, OWNER, OWNER, false),
            Err(Error::Stale)
        );
    }
}

#[test]
fn clock_regression_invalidates_the_exact_receipt_without_replay() {
    let mut p = Preparation::default();
    let op = Operation {
        binding: TWO,
        serial: 3,
    };
    assert_eq!(
        p.begin_until(op, S, S, OWNER, OWNER, false),
        Err(Error::Timeout)
    );
    p.begin_until(op, S, u64::MAX, OWNER, OWNER, false).unwrap();
    assert_eq!(p.retained().unwrap().expires_ns, 101 * S);
    preparing().checked(&mut p, op, 2 * S).unwrap();
    assert_eq!(p.repeat(op, 2 * S - 1), Err(Error::Stale));
    assert_eq!(p.repeat(op, 2 * S), Err(Error::Stale));
    assert_eq!(p.retained(), None);
}

fn start() -> (Preparation, Operation) {
    let mut p = Preparation::default();
    let op = p.begin(TWO, 9, 0, OWNER, OWNER, false).unwrap();
    assert_eq!(p.deadline_ns(), Some(5 * S));
    assert_eq!(preparing().checked(&mut p, op, S), Ok(9));
    p.repeat(op, 10 * S).unwrap();
    (p, op)
}

fn validated() -> (Preparation, Operation) {
    let (mut p, op) = start();
    assert_eq!(preparing().checked(&mut p, op, 11 * S), Ok(9));
    p.start_recheck(op, 12 * S).unwrap();
    (p, op)
}

#[test]
fn pending_activation_retains_one_original_request_through_both_reads() {
    let (mut p, op) = validated();
    assert_eq!(
        p.begin(TWO, 10, 12 * S, OWNER, OWNER, false),
        Err(Error::InProgress)
    );
    assert_eq!(
        preparing().finish(&mut p, op, 12 * S + CALL_BUDGET_NS - 1),
        Ok(9)
    );
    assert_eq!(preparing().finish(&mut p, op, 12 * S), Err(Error::Stale));
    assert!(p.begin(TWO, 9, 12 * S, OWNER, OWNER, false).is_err());
    assert!(p.begin(TWO, 10, 12 * S, ":1.66", OWNER, false).is_err());
}

#[test]
fn a_connection_of_gnome_or_without_a_port_is_the_same_line() {
    let f = preparing();
    for own in [
        Fixture {
            sim: "a22x-slot2",
            ..f
        },
        Fixture {
            profile_port: "",
            ..f
        },
    ] {
        let (mut p, op) = start();
        assert_eq!(own.checked(&mut p, op, 11 * S), Ok(9));
    }
}

#[test]
fn edited_profile_wrong_slot_and_unmanaged_device_cancel_activation() {
    let f = preparing();
    for edit in [
        Fixture {
            version: 3,
            rechecked: 3,
            ..f
        },
        Fixture { rechecked: 3, ..f },
        Fixture {
            owner: ":1.99",
            ..f
        },
        Fixture {
            sim: "a22x-slot1",
            ..f
        },
        Fixture {
            sim: "foreign",
            ..f
        },
        Fixture {
            profile_device: "",
            ..f
        },
        Fixture {
            profile_device: DEVICE_IDS[0],
            ..f
        },
        Fixture {
            profile_port: PORTS[0],
            ..f
        },
        Fixture {
            port: PORTS[0],
            ..f
        },
        Fixture {
            udi: MODEMS[0],
            ..f
        },
        Fixture { state: 30, ..f },
        Fixture { stage: 2, ..f },
        Fixture {
            id: "different",
            ..f
        },
        Fixture { uuid: "bad", ..f },
        Fixture {
            managed: false,
            ..f
        },
        Fixture { online: false, ..f },
        Fixture { auto: false, ..f },
        Fixture {
            home_only: true,
            ..f
        },
    ] {
        let (mut p, op) = start();
        assert!(edit.checked(&mut p, op, 11 * S).is_err());
        assert_eq!(f.checked(&mut p, op, 11 * S), Err(Error::Stale));
    }
    let mut p = Preparation::default();
    let op = p.begin(TWO, 9, 0, OWNER, OWNER, true).unwrap();
    assert_eq!(
        Fixture {
            home_only: true,
            ..f
        }
        .checked(&mut p, op, S),
        Ok(9)
    );
}

#[test]
fn final_recheck_detects_late_change_owner_loss_generation_and_deadline() {
    let f = preparing();
    for edit in [
        Fixture { version: 3, ..f },
        Fixture {
            owner: ":1.77",
            ..f
        },
        Fixture { stage: 3, ..f },
        Fixture { state: 30, ..f },
        Fixture {
            managed: false,
            ..f
        },
        Fixture { online: false, ..f },
        Fixture {
            udi: MODEMS[0],
            ..f
        },
    ] {
        let (mut p, op) = validated();
        assert!(edit.finish(&mut p, op, 12 * S).is_err());
    }
    let (mut p, op) = validated();
    assert_eq!(
        f.finish(&mut p, op, 12 * S + CALL_BUDGET_NS),
        Err(Error::Timeout)
    );
    let (mut p, op) = start();
    assert_eq!(p.owner_changed(), Some(op));
    assert_eq!(f.checked(&mut p, op, 11 * S), Err(Error::Stale));
    let (mut p, op) = start();
    p.interrupt(TWO);
    assert_eq!(f.checked(&mut p, op, 11 * S), Err(Error::Stale));
    assert!(p.begin(TWO, 10, 11 * S, OWNER, OWNER, false).is_err());
}

fn watched() -> Recovery {
    let mut r = Recovery::default();
    assert_eq!(active().recover(&mut r, 1, 0, Mode::Watch, 10), Ok("watch"));
    r
}

fn released() -> Recovery {
    let mut r = watched();
    assert_eq!(active().recover(&mut r, 2, S, Mode::Down, 11), Ok("down"));
    let ack = r
        .observe(
            ONE,
            2 * S,
            Event {
                serial: 2,
                outcome: Outcome::Confirmed,
            },
        )
        .unwrap();
    assert_eq!(ack.poll_after_ns, None);
    r
}

#[test]
fn activation_requires_witness_owner_and_adjacent_revision_and_is_spent_once() {
    let mut state = Recovery::default();
    assert_eq!(
        inactive(0).recover(&mut state, 1, 0, Mode::Up, 11),
        Err(Error::WrongState)
    );
    let mut state = watched();
    assert_eq!(
        inactive(0).recover(&mut state, 2, S, Mode::Up, 12),
        Err(Error::Stale)
    );
    assert!(Fixture {
        owner: ":1.77",
        ..inactive(0)
    }
    .recover(&mut state, 3, 2 * S, Mode::Up, 11)
    .is_err());
    assert_eq!(
        inactive(25).recover(&mut state, 4, 3 * S, Mode::Up, 11),
        Ok("up")
    );
    assert_eq!(
        inactive(25).recover(&mut state, 5, 3 * S, Mode::Up, 11),
        Err(Error::InProgress)
    );
    let update = state
        .observe(
            ONE,
            4 * S,
            Event {
                serial: 4,
                outcome: Outcome::Confirmed,
            },
        )
        .unwrap();
    assert_eq!(update.outcome, Outcome::Confirmed);
    assert_eq!(
        inactive(25).recover(&mut state, 6, 5 * S, Mode::Up, 11),
        Err(Error::WrongState)
    );
}

#[test]
fn only_acknowledged_local_release_qualifies_for_reason_39() {
    assert_eq!(
        inactive(39).recover(&mut watched(), 2, S, Mode::Up, 11),
        Err(Error::Rejected)
    );
    assert_eq!(
        inactive(39).recover(&mut released(), 3, 62 * S - 1, Mode::Up, 11),
        Ok("up")
    );
    assert_eq!(
        inactive(39).recover(&mut released(), 3, 62 * S, Mode::Up, 11),
        Err(Error::Stale)
    );
    let mut r = released();
    assert_eq!(
        active().recover(&mut r, 3, 3 * S, Mode::Down, 11),
        Err(Error::Stale)
    );
    assert!(r.note_close(Close {
        sender: OWNER,
        connected: false,
        path: MODEMS[0],
        interface: "org.freedesktop.ModemManager1.Modem.Simple",
        method: "Disconnect",
        argument: "/",
        revision: 11,
    }));
    assert_eq!(
        inactive(39).recover(&mut r, 4, 4 * S, Mode::Up, 12),
        Ok("up")
    );
    let mut r = released();
    assert!(!r.note_close(Close {
        sender: ":1.88",
        connected: false,
        path: MODEMS[0],
        interface: "org.freedesktop.ModemManager1.Modem.Simple",
        method: "Disconnect",
        argument: "/",
        revision: 11,
    }));
    assert_eq!(
        inactive(0).recover(&mut r, 3, 3 * S, Mode::Up, 11),
        Err(Error::WrongState)
    );
}

#[test]
fn unknown_dispatch_has_no_implicit_retry_or_resume() {
    let mut r = watched();
    assert_eq!(active().recover(&mut r, 2, S, Mode::Up, 11), Ok("down"));
    assert_eq!(r.deadline_ns(), Some(3 * S));
    let late = r
        .observe(
            ONE,
            3 * S,
            Event {
                serial: 2,
                outcome: Outcome::Confirmed,
            },
        )
        .unwrap();
    assert_eq!(late.outcome, Outcome::Unknown);
    assert_eq!(r.uncertain(), Some(late.op));
    assert_eq!(
        active().recover(&mut r, 3, 90 * S, Mode::Watch, 11),
        Err(Error::InProgress)
    );
    r.reconciled(late.op, Outcome::Confirmed).unwrap();
    assert_eq!(
        inactive(0).recover(&mut r, 4, 91 * S, Mode::Up, 11),
        Err(Error::WrongState)
    );
    let mut r = watched();
    assert_eq!(active().recover(&mut r, 2, S, Mode::Up, 11), Ok("down"));
    r.interrupt(ONE);
    assert_eq!(
        r.uncertain(),
        Some(Operation {
            binding: ONE,
            serial: 2
        })
    );
    assert!(r
        .observe(
            ONE,
            S,
            Event {
                serial: 2,
                outcome: Outcome::Confirmed
            }
        )
        .is_err());
}

#[test]
fn home_only_version_pinning_and_mm_evidence_gates() {
    let f = active();
    assert_eq!(
        Fixture { second: true, ..f }.recover(&mut Recovery::default(), 1, 0, Mode::Watch, 10),
        Ok("watch")
    );
    for edit in [
        Fixture {
            profile_device: "",
            second: true,
            ..f
        },
        Fixture { id: "other", ..f },
        Fixture {
            port: PORTS[1],
            ..f
        },
        Fixture {
            udi: MODEMS[1],
            ..f
        },
        Fixture { version: 0, ..f },
        Fixture { reason: 25, ..f },
        Fixture { state: 40, ..f },
        Fixture { ip: "other", ..f },
        Fixture { stage: 1, ..f },
        Fixture { auto: false, ..f },
    ] {
        assert!(edit
            .recover(&mut Recovery::default(), 1, 0, Mode::Watch, 10)
            .is_err());
    }
    let mut ev = f.evidence(Mode::Watch, 10);
    ev.status.state = Some(6);
    let mut r = Recovery::default();
    let op = r.prepare(ONE, 1, 0, Mode::Watch, ev).unwrap();
    Fixture {
        home_only: true,
        ..f
    }
    .read(|read| {
        assert!(matches!(
            r.checked(op, 1, f.survey(read, read, ev)),
            Err(Error::Rejected)
        ));
    });
    let base = f.evidence(Mode::Watch, 10);
    for ev in [
        Evidence {
            owns_name: false,
            ..base
        },
        Evidence {
            internet_held: true,
            ..base
        },
        Evidence {
            ready: false,
            ..base
        },
        Evidence {
            radio_off: true,
            ..base
        },
        Evidence {
            sim_slots: &[],
            ..base
        },
        Evidence {
            sim_slots: &["/", "/org/freedesktop/ModemManager1/SIM/0"],
            ..base
        },
        Evidence {
            sim_slots: &[
                "/org/freedesktop/ModemManager1/SIM/0",
                "/org/freedesktop/ModemManager1/SIM/1",
            ],
            ..base
        },
        Evidence {
            bearers: &[],
            ..base
        },
        Evidence {
            alias_exists: false,
            ..base
        },
        Evidence {
            cards: "SIM1 READY events=03 latest=READY query=READY\n",
            ..base
        },
        Evidence {
            cards: "SIM1 READY events=3 latest=READY query=READY",
            ..base
        },
        Evidence {
            cards: "SIM1 READY events=4294967296 latest=READY query=READY\n",
            ..base
        },
        Evidence {
            other: Some(OtherModem {
                port: PORTS[1],
                has_bearers: true,
                simple: true,
            }),
            ..base
        },
        Evidence {
            plane: Some(Plane {
                selected: Some(Slot::Two),
                ..base.plane.unwrap()
            }),
            ..base
        },
    ] {
        assert!(Recovery::default()
            .prepare(ONE, 1, 0, Mode::Watch, ev)
            .is_err());
    }
}

#[test]
fn two_matching_walks_and_final_local_observation_required() {
    let mut r = Recovery::default();
    let f = active();
    let ev = f.evidence(Mode::Watch, 10);
    // Both holders listed, the second one empty, is the same evidence.
    let both = Evidence {
        sim_slots: &["/org/freedesktop/ModemManager1/SIM/0", "/"],
        ..ev
    };
    assert!(Recovery::default()
        .prepare(ONE, 1, 0, Mode::Watch, both)
        .is_ok());
    let op = r.prepare(ONE, 1, 0, Mode::Watch, ev).unwrap();
    f.read(|first| {
        Fixture { version: 9, ..f }.read(|second| {
            assert!(r.checked(op, S, f.survey(first, second, ev)).is_err());
        })
    });
    let op = r.prepare(ONE, 2, S, Mode::Watch, ev).unwrap();
    f.read(|read| {
        let mut survey = f.survey(read, read, ev);
        survey.end.version += 1;
        assert!(r.checked(op, S, survey).is_err());
    });
    let op = r.prepare(ONE, 3, S, Mode::Watch, ev).unwrap();
    f.read(|read| {
        assert!(r
            .checked(op, S, f.survey(read, read, Evidence { revision: 11, ..ev }))
            .is_err());
    });
    assert_eq!(
        r.prepare(ONE, 4, 2 * S, Mode::Watch, ev),
        Err(Error::WrongState)
    );
    assert_eq!(f.recover(&mut r, 5, 3 * S, Mode::Watch, 11), Ok("watch"));
    let f = inactive(0);
    let ev = f.evidence(Mode::Up, 12);
    let op = r.prepare(ONE, 6, 4 * S, Mode::Up, ev).unwrap();
    f.read(|read| {
        let changed = Evidence {
            addresses: b"another-alias",
            ..ev
        };
        assert!(r.checked(op, 4 * S, f.survey(read, read, changed)).is_err());
    });
}

#[test]
fn same_paths_from_a_new_sender_cannot_satisfy_the_second_walk() {
    let mut r = Recovery::default();
    let f = active();
    let ev = f.evidence(Mode::Watch, 10);
    let op = r.prepare(ONE, 1, 0, Mode::Watch, ev).unwrap();
    f.read(|first| {
        Fixture {
            owner: ":1.41",
            ..f
        }
        .read(|second| {
            assert!(r.checked(op, S, f.survey(first, second, ev)).is_err());
        })
    });
}
