use a22x_radio_core::{
    events::{Mode, Pending, Probe},
    flight::{FOLLOW_NS, IMS_GRACE_NS, RESELECT_NS, SLEEP_NS},
    *,
};

const SEC: u64 = 1_000_000_000;
const NOW: u64 = 30 * SEC;
const A: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};
const B: Binding = Binding {
    slot: Slot::Two,
    generation: 1,
};
const A2: Binding = Binding { generation: 2, ..A };
const B2: Binding = Binding { generation: 2, ..B };
const NORMAL: Snapshot = Snapshot {
    idle: true,
    monotonic_ns: NOW,
    data_off: false,
    change: DataChange::None,
    blocked: false,
    radio: Power::On,
};
const ENTER: Snapshot = Snapshot {
    data_off: true,
    change: DataChange::Disable,
    blocked: true,
    ..NORMAL
};
const OFF: Snapshot = Snapshot {
    radio: Power::Off,
    change: DataChange::None,
    ..ENTER
};
const FLIGHT: Request = Request::Flight {
    ims: Ims::Down,
    automatic_second: true,
};
const FOLLOW: Request = Request::Follow {
    edge: 1,
    owns_name: true,
    port_ready: true,
};
const OK: Event = Event::Result {
    serial: 1,
    outcome: Outcome::Confirmed,
};

fn starting() -> State {
    let mut state = State::default();
    state.observe(B, NOW, Event::Sample(NORMAL)).unwrap();
    state.observe(A, NOW, Event::Sample(ENTER)).unwrap();
    assert_eq!(state.blocked(), Some(true));
    assert_eq!(
        state.prepare(A, 1, NOW, FLIGHT),
        Ok(Intent::Switch {
            owner: A,
            serial: 1,
            power: Power::Off,
            reason: Reason::Flight
        })
    );
    state
}

fn at(mut snapshot: Snapshot, mono: u64) -> Event {
    snapshot.monotonic_ns = mono;
    Event::Sample(snapshot)
}

#[test]
fn flight_readback_requires_one_cycle_and_the_exact_current_pair() {
    let mut state = State::default();
    let both = [Some(A), Some(B)];
    state.observe(A, NOW, Event::Sample(NORMAL)).unwrap();
    assert_eq!(state.flight_sample([Some(A), None], NOW), Some(NORMAL));
    assert_eq!(state.flight_sample(both, NOW), None);
    state.observe(B, NOW, Event::Sample(NORMAL)).unwrap();
    assert_eq!(state.flight_sample(both, NOW), Some(NORMAL));
    for wrong in [
        [None, Some(B)],
        [Some(B), Some(A)],
        [Some(A), Some(A)],
        [Some(A), None],
        [Some(A), Some(B2)],
        [Some(A2), Some(B)],
    ] {
        assert_eq!(state.flight_sample(wrong, NOW), None);
    }
    state.observe(A, NOW + 1, at(NORMAL, NOW + 1)).unwrap();
    assert_eq!(state.flight_sample(both, NOW), None);
    assert_eq!(state.flight_sample(both, NOW + 1), None);
    for mismatch in [
        Snapshot {
            data_off: true,
            ..NORMAL
        },
        Snapshot {
            blocked: true,
            ..NORMAL
        },
        Snapshot {
            radio: Power::Off,
            ..NORMAL
        },
    ] {
        state.observe(B, NOW + 1, at(mismatch, NOW + 1)).unwrap();
        assert_eq!(state.flight_sample(both, NOW + 1), None);
    }
    state.observe(B, NOW + 1, at(NORMAL, NOW + 1)).unwrap();
    assert!(state.flight_sample(both, NOW + 1).is_some());
    state.interrupt(B).unwrap();
    assert_eq!(state.flight_sample(both, NOW + 1), None);
    state.observe(B2, NOW + 1, at(NORMAL, NOW + 1)).unwrap();
    assert!(state.flight_sample([Some(A), Some(B2)], NOW + 1).is_some());
    state.observe(A, NOW + 1, at(ENTER, NOW + 1)).unwrap();
    state
        .observe(
            B2,
            NOW + 1,
            at(
                Snapshot {
                    change: DataChange::None,
                    ..ENTER
                },
                NOW + 1,
            ),
        )
        .unwrap();
    assert_eq!(state.flight_sample([Some(A), Some(B2)], NOW + 1), None);
}

#[test]
fn confirmed_flight_ends_both_leases_and_allows_only_one_bound_follow() {
    let mut state = starting();
    assert_eq!(state.prepare(A, 2, NOW, FLIGHT), Err(Error::InProgress));
    assert_eq!(state.observe(B, NOW, OK), Err(Error::Stale));
    assert_eq!(
        state.observe(
            A,
            NOW,
            Event::Result {
                serial: 2,
                outcome: Outcome::Confirmed
            }
        ),
        Err(Error::Stale)
    );
    let due = NOW + FOLLOW_NS;
    assert_eq!(
        state.observe(A, NOW, OK),
        Ok(Update::FlightChanged {
            owner: A,
            serial: 1,
            power: Power::Off,
            follow_ns: Some(due)
        })
    );
    assert_eq!(state.deadline_ns(), Some(due));
    for owner in [A, B] {
        assert!(state.needs_generation(owner.slot));
        assert_eq!(
            state.observe(owner, NOW, Event::Sample(OFF)),
            Err(Error::Stale)
        );
    }
    state.observe(B2, NOW, Event::Sample(OFF)).unwrap();
    assert_eq!(
        state.prepare(B2, 2, NOW, FOLLOW),
        Ok(Intent::Wait {
            owner: B2,
            serial: 2,
            until_ns: due
        })
    );
    assert_eq!(state.prepare(B2, 2, due, FOLLOW), Err(Error::Stale));
    state.observe(B2, due, at(OFF, due)).unwrap();
    assert_eq!(
        state.prepare(B2, 2, due, FOLLOW),
        Ok(Intent::Switch {
            owner: B2,
            serial: 2,
            power: Power::Off,
            reason: Reason::Follow
        })
    );
    assert_eq!(
        state.observe(
            B2,
            due,
            Event::Result {
                serial: 2,
                outcome: Outcome::Confirmed
            }
        ),
        Ok(Update::Confirmed {
            owner: B2,
            serial: 2
        })
    );
    state.observe(B2, due, at(OFF, due)).unwrap();
    assert_eq!(state.prepare(B2, 3, due, FOLLOW), Err(Error::Stale));
    assert_eq!(state.deadline_ns(), None);
}

#[test]
fn ambiguous_dispatch_cannot_be_retried_or_reconciled_by_a_late_reply() {
    let mut state = starting();
    assert_eq!(
        state.observe(
            A,
            NOW,
            Event::Result {
                serial: 1,
                outcome: Outcome::Unknown
            }
        ),
        Ok(Update::Uncertain {
            owner: A,
            serial: 1
        })
    );
    assert_eq!(state.uncertain(), Some((A, 1)));
    assert_eq!(state.deadline_ns(), None);
    state.owner_lost();
    assert_eq!(state.blocked(), None);
    assert_eq!(state.observe(A, NOW, OK), Err(Error::Stale));
    state.observe(A2, NOW, Event::Sample(OFF)).unwrap();
    state.observe(B2, NOW, Event::Sample(OFF)).unwrap();
    assert_eq!(state.prepare(A2, 2, NOW, FLIGHT), Err(Error::InProgress));
    assert_eq!(state.prepare(B2, 2, NOW, FOLLOW), Err(Error::InProgress));
    let evidence = Event::Reconciled {
        serial: 1,
        actual: Power::Off,
    };
    assert_eq!(state.observe(B2, NOW, evidence), Err(Error::Stale));
    assert_eq!(
        state.observe(
            A2,
            NOW,
            Event::Reconciled {
                serial: 1,
                actual: Power::On
            }
        ),
        Err(Error::WrongState)
    );
    assert_eq!(
        state.observe(A2, NOW, evidence),
        Ok(Update::Reconciled {
            owner: A,
            serial: 1,
            matched: true
        })
    );
    assert_eq!(state.uncertain(), None);
    assert_eq!(state.prepare(B2, 2, NOW, FOLLOW), Err(Error::Stale));
    state.observe(A2, NOW, Event::Sample(OFF)).unwrap();
    assert_eq!(state.prepare(A2, 2, NOW, FLIGHT), Ok(Intent::Idle));
}

#[test]
fn rejection_or_reversal_never_emits_an_obsolete_follow() {
    let mut rejected = starting();
    assert_eq!(
        rejected.observe(
            A,
            NOW,
            Event::Result {
                serial: 1,
                outcome: Outcome::Rejected
            }
        ),
        Ok(Update::Rejected {
            owner: A,
            serial: 1
        })
    );
    assert!(!rejected.busy());
    assert_eq!(rejected.prepare(B, 2, NOW, FOLLOW), Err(Error::Stale));
    let mut state = starting();
    state.observe(A, NOW, OK).unwrap();
    state
        .observe(
            A2,
            NOW,
            Event::Sample(Snapshot {
                radio: Power::Off,
                change: DataChange::Enable,
                ..NORMAL
            }),
        )
        .unwrap();
    assert!(matches!(
        state.prepare(A2, 2, NOW, FLIGHT),
        Ok(Intent::Switch {
            power: Power::On,
            ..
        })
    ));
    state
        .observe(
            A2,
            NOW,
            Event::Result {
                serial: 2,
                outcome: Outcome::Confirmed,
            },
        )
        .unwrap();
    let due = NOW + FOLLOW_NS;
    state.observe(B2, due, at(NORMAL, due)).unwrap();
    assert_eq!(state.prepare(B2, 3, due, FOLLOW), Err(Error::Stale));
    let follow = Request::Follow {
        edge: 2,
        owns_name: true,
        port_ready: true,
    };
    assert!(matches!(
        state.prepare(B2, 3, due, follow),
        Ok(Intent::Switch {
            power: Power::On,
            ..
        })
    ));
}

#[test]
fn explicit_suspend_invalidates_observations_and_fences_dispatch() {
    let mut state = starting();
    state.observe(A, NOW, Event::Suspend).unwrap();
    assert_eq!(state.uncertain(), Some((A, 1)));
    assert_eq!(
        state.observe(A, NOW, Event::Sample(OFF)),
        Err(Error::WrongState)
    );
    assert_eq!(state.observe(A, NOW, OK), Err(Error::Stale));
    state.observe(A, NOW + SEC, Event::Resume).unwrap();
    assert_eq!(
        state.can_probe(B, NOW + SEC, 1, true),
        Err(Error::WrongState)
    );
    state.observe(A, NOW + SEC, Event::Sample(OFF)).unwrap();
    assert_eq!(
        state.prepare(A, 2, NOW + SEC, FLIGHT),
        Err(Error::InProgress)
    );
    state
        .observe(
            A,
            NOW + SEC,
            Event::Reconciled {
                serial: 1,
                actual: Power::Off,
            },
        )
        .unwrap();
    assert!(state.needs_generation(Slot::Two));
}

#[test]
fn sleep_mark_and_quiet_window_are_relative_to_the_initial_witness() {
    let mut state = State::default();
    state.observe(B, NOW, Event::Sample(NORMAL)).unwrap();
    let now = NOW + 2 * SEC;
    state.observe(B, now - 1, at(NORMAL, now - 1)).unwrap();
    assert!(!state.can_probe(B, now - 1, SEC, true).unwrap());
    state.observe(B, now, at(NORMAL, now)).unwrap();
    assert!(!state.can_probe(B, now, SEC, false).unwrap());
    assert!(!state.can_probe(B, now, now - 16 * SEC + 1, true).unwrap());
    assert!(state.can_probe(B, now, now - 16 * SEC, true).unwrap());
    state
        .observe(
            B,
            now,
            at(
                Snapshot {
                    idle: false,
                    ..NORMAL
                },
                now,
            ),
        )
        .unwrap();
    assert!(!state.can_probe(B, now, SEC, true).unwrap());
    let wake = now + SLEEP_NS;
    assert_eq!(
        state.observe(B, wake - 1, at(NORMAL, now)),
        Ok(Update::Observed {
            awake: true,
            resumed: false
        })
    );
    assert_eq!(
        state.observe(B, wake, at(NORMAL, now)),
        Ok(Update::Observed {
            awake: true,
            resumed: true
        })
    );
    assert!(!state.can_probe(B, wake, SEC, true).unwrap());
    state
        .observe(B, wake + 2 * SEC, at(NORMAL, now + 2 * SEC))
        .unwrap();
    assert!(state.can_probe(B, wake + 2 * SEC, SEC, true).unwrap());
}

#[test]
fn enabling_data_retires_the_previous_ims_grace_even_across_sleep() {
    let request = Request::Flight {
        ims: Ims::Running,
        automatic_second: true,
    };
    for gap in [0, SLEEP_NS] {
        let mut state = State::default();
        state.observe(A, NOW, Event::Sample(ENTER)).unwrap();
        assert!(matches!(
            state.prepare(A, 1, NOW, request),
            Ok(Intent::StopIms { .. })
        ));
        let now = NOW + 1 + gap;
        let on = Snapshot {
            blocked: true,
            change: DataChange::Enable,
            ..NORMAL
        };
        assert_eq!(
            state.observe(A, now, at(on, NOW + 1)),
            Ok(Update::Observed {
                awake: true,
                resumed: gap != 0
            })
        );
        assert_eq!(state.deadline_ns(), None);
        assert!(!state.busy());
        // A later pair has its own full grace period. It must not
        // inherit an expired stop timestamp or switch immediately.
        state.observe(A, now + 1, at(ENTER, NOW + 2)).unwrap();
        assert_eq!(
            state.prepare(A, 2, now + 1, request),
            Ok(Intent::StopIms {
                owner: A,
                serial: 2,
                until_ns: now + 1 + IMS_GRACE_NS
            })
        );
    }
}

#[test]
fn ims_grace_does_not_restart_or_count_sleep() {
    let mut state = State::default();
    let req = Request::Flight {
        ims: Ims::Running,
        automatic_second: false,
    };
    state.observe(A, NOW, Event::Sample(ENTER)).unwrap();
    assert_eq!(
        state.prepare(A, 1, NOW, req),
        Ok(Intent::StopIms {
            owner: A,
            serial: 1,
            until_ns: NOW + IMS_GRACE_NS
        })
    );
    let observation = Snapshot {
        change: DataChange::None,
        ..ENTER
    };
    let due = NOW + IMS_GRACE_NS + 10 * SEC;
    state
        .observe(A, due - 1, at(observation, NOW + IMS_GRACE_NS - 1))
        .unwrap();
    assert_eq!(
        state.prepare(A, 2, due - 1, req),
        Ok(Intent::Wait {
            owner: A,
            serial: 2,
            until_ns: due
        })
    );
    assert_eq!(state.deadline_ns(), Some(due));
    state
        .observe(A, due, at(observation, NOW + IMS_GRACE_NS))
        .unwrap();
    assert!(matches!(
        state.prepare(A, 3, due, req),
        Ok(Intent::Switch {
            power: Power::Off,
            ..
        })
    ));
    assert_eq!(
        state.observe(
            A,
            due,
            Event::Result {
                serial: 3,
                outcome: Outcome::Confirmed
            }
        ),
        Ok(Update::FlightChanged {
            owner: A,
            serial: 3,
            power: Power::Off,
            follow_ns: None
        })
    );
}

#[test]
fn tray_recovery_counts_awake_time_and_rechecks_flight() {
    for flight in [false, true] {
        let mut state = State::default();
        state.observe(A, NOW, Event::Sample(NORMAL)).unwrap();
        assert_eq!(
            state.prepare(A, 1, NOW, Request::Inserted),
            Ok(Intent::Switch {
                owner: A,
                serial: 1,
                power: Power::Off,
                reason: Reason::Reselect
            })
        );
        assert_eq!(
            state.observe(A, NOW, OK),
            Ok(Update::RestoreDue {
                owner: A,
                serial: 1,
                at_ns: NOW + RESELECT_NS
            })
        );
        state.observe(A, NOW, Event::Suspend).unwrap();
        let wake = NOW + 12 * SEC;
        state.observe(A, wake, Event::Resume).unwrap();
        assert_eq!(state.deadline_ns(), None);
        state.observe(A, wake, Event::Sample(NORMAL)).unwrap();
        let due = wake + RESELECT_NS;
        let req = Request::Restore { edge: 1 };
        assert_eq!(state.deadline_ns(), Some(due));
        assert_eq!(
            state.prepare(A, 2, wake, req),
            Ok(Intent::Wait {
                owner: A,
                serial: 2,
                until_ns: due
            })
        );
        assert_eq!(
            state.prepare(A, 2, wake, Request::Inserted),
            Err(Error::Stale)
        );
        state
            .observe(
                A,
                due,
                at(if flight { OFF } else { NORMAL }, NOW + RESELECT_NS),
            )
            .unwrap();
        let expected = if flight {
            Err(Error::WrongState)
        } else {
            Ok(Intent::Switch {
                owner: A,
                serial: 2,
                power: Power::On,
                reason: Reason::Restore,
            })
        };
        assert_eq!(state.prepare(A, 2, due, req), expected);
        assert!(state.prepare(A, 3, due, req).is_err());
    }
}

#[test]
fn invalid_inputs_and_late_callbacks_do_not_replace_current_observations() {
    let mut state = State::default();
    assert_eq!(
        state.observe(A, NOW - 1, Event::Sample(NORMAL)),
        Err(Error::InvalidArgs)
    );
    assert_eq!(
        state.observe(B, NOW, Event::Sample(ENTER)),
        Err(Error::InvalidArgs)
    );
    assert_eq!(
        state.observe(Binding { generation: 0, ..A }, NOW, Event::Sample(NORMAL)),
        Err(Error::Stale)
    );
    state.observe(A, NOW, Event::Sample(NORMAL)).unwrap();
    assert_eq!(
        state.observe(A, NOW + 1, at(NORMAL, NOW - 1)),
        Err(Error::Stale)
    );
    assert_eq!(state.prepare(A, 1, NOW, FLIGHT), Ok(Intent::Idle));
    state.interrupt(A).unwrap();
    assert_eq!(
        state.observe(A, NOW, Event::Sample(NORMAL)),
        Err(Error::Stale)
    );
    state.observe(A2, NOW, Event::Sample(NORMAL)).unwrap();
    assert_eq!(state.interrupt(A), Err(Error::Stale));
    assert_eq!(state.prepare(A2, 1, NOW, FLIGHT), Ok(Intent::Idle));
}

#[test]
fn a_dropped_scan_or_bad_token_never_leaves_a_hot_watch() {
    let mut reader = RadioEvents::default();
    drop(reader.check(Probe::Opened {
        token: b"v1\n",
        installed: true,
    }));
    assert_eq!(reader.mode(), Mode::Polling);
    assert!(reader.timer_armed());
    for token in [b"".as_slice(), b"v1", b"v1\n\n", b"v2\n"] {
        let mut invalid = RadioEvents::default();
        assert!(invalid
            .check(Probe::Opened {
                token,
                installed: true
            })
            .is_none());
        assert_eq!(invalid.mode(), Mode::Polling);
    }
    let mut old = RadioEvents::new(false);
    assert_eq!(old.mode(), Mode::Polling);
    old.tick(Pending::default())
        .unwrap()
        .finish(Pending::default(), false);
    assert!(old.timer_armed());
    old.stop();
    old.arm();
    assert!(!old.timer_armed());
}
