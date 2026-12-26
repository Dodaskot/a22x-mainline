use a22x_bearer_core::*;

const ONE: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};
const TWO: Binding = Binding {
    slot: Slot::Two,
    generation: 1,
};
const START: Request = Request::SimpleConnect(Options {
    roaming: Roaming::Any,
    family: None,
});
const NS: u64 = 1_000_000_000;

fn ready(binding: Binding) -> Snapshot {
    Snapshot {
        selected: Some(binding.slot),
        owner: Some(binding.slot),
        mobile_enabled: true,
        radio_on: true,
        visible: true,
        present: true,
        peer_idle: true,
        session: Some(Session::parse("test 2001:db8::1 v4=192.0.2.1 dns4=192.0.2.53").unwrap()),
        registration: Some(Registration {
            binding,
            advertised: 1,
            packet: 2,
        }),
        dns64: Dns64::parse(b"2001:db8::53"),
        ..Default::default()
    }
}

fn hold() -> Snapshot {
    Snapshot {
        owner: None,
        present: false,
        nm_caller: true,
        session: None,
        ..ready(TWO)
    }
}

fn snapshot(state: &mut State, binding: Binding, time: u64, data: Snapshot) -> Update {
    state.observe(binding, time, Event::Snapshot(data)).unwrap()
}

fn completed(serial: u64, snapshot: Snapshot, activation: Option<u64>) -> Event {
    Event::Completed {
        serial,
        outcome: Outcome::Confirmed,
        snapshot,
        activation,
    }
}

fn checked(check: Check, id: u64) -> Event {
    Event::Prepared {
        serial: 1,
        check,
        activation: Some(id),
    }
}

fn connect(
    state: &mut State,
    binding: Binding,
    now: u64,
    serial: u64,
    request: Request,
    data: Snapshot,
) {
    let _ = snapshot(state, binding, now, data);
    let intent = state.prepare(binding, serial, now, request).unwrap();
    assert_eq!(
        intent.action,
        Some(Action::Setup {
            binding,
            serial,
            activation: None
        })
    );
    let update = state
        .observe(binding, now, completed(serial, data, None))
        .unwrap();
    assert_eq!(
        update.reply,
        Some(Reply {
            serial,
            binding,
            result: Ok(if request == Request::BearerConnect {
                Success::Empty
            } else {
                Success::Path(path(binding.slot))
            })
        })
    );
    assert!(state.connected(binding.slot));
}

fn first(state: &mut State) {
    let _ = snapshot(state, TWO, 0, hold());
    let start = state.prepare(TWO, 1, 0, START).unwrap();
    assert_eq!(
        start.action,
        Some(Action::Check {
            binding: TWO,
            serial: 1,
            check: Check::Initial,
            roaming: Roaming::Any,
        })
    );
    assert_eq!(state.deadline_ns(), Some(PREPARE_NS));
}

#[test]
fn single_sim_never_uses_a_foreign_selection() {
    let mut device = State::single();
    let no_lane = Snapshot {
        owner: None,
        peer_idle: false,
        ..ready(ONE)
    };
    for choice in [None, Some(Slot::Two)] {
        let _ = snapshot(
            &mut device,
            ONE,
            0,
            Snapshot {
                selected: choice,
                ..no_lane
            },
        );
        assert!(!device.available(Slot::One));
    }
    assert_eq!(
        device.observe(TWO, 0, Event::Snapshot(ready(TWO))),
        Err(Error::Stale)
    );
    connect(&mut device, ONE, 1, 1, START, no_lane);
    let lost = snapshot(
        &mut device,
        ONE,
        2,
        Snapshot {
            held: true,
            ..no_lane
        },
    );
    assert_eq!(lost.withdrawn, Some(Slot::One));
    assert!(!device.available(Slot::One));
}

#[test]
fn mobile_radio_lane_and_peer_gates_are_fail_closed() {
    for b in [ONE, TWO] {
        let s = ready(b);
        for bad in [
            Snapshot {
                visible: false,
                ..s
            },
            Snapshot {
                present: false,
                ..s
            },
            Snapshot {
                mobile_enabled: false,
                ..s
            },
            Snapshot {
                radio_on: false,
                ..s
            },
            Snapshot { owner: None, ..s },
            Snapshot {
                selected: None,
                ..s
            },
            Snapshot {
                peer_idle: false,
                ..s
            },
            Snapshot { session: None, ..s },
            Snapshot {
                session: Some(Session::default()),
                ..s
            },
        ] {
            let mut state = State::default();
            let _ = snapshot(&mut state, b, 0, bad);
            assert!(!state.available(b.slot));
            assert_eq!(state.prepare(b, 1, 0, START), Err(Error::WrongState));
            assert_eq!(
                state.prepare(b, 2, 0, Request::BearerConnect),
                Err(Error::WrongState)
            );
            assert!(state.pending().is_none());
        }
    }
}

#[test]
fn sim2_prepare_carries_one_invocation_across_switch_and_settle() {
    let mut state = State::default();
    let _ = snapshot(&mut state, ONE, 0, ready(ONE));
    first(&mut state);
    assert_eq!(state.prepare(TWO, 2, NS, START), Err(Error::WrongState));
    let check = state.observe(TWO, NS, checked(Check::Initial, 7)).unwrap();
    assert_eq!(check.reconnect, Some(Reconnect::Cancel));
    assert!(check.action.is_none());
    let switched = state.observe(ONE, 2 * NS, Event::Switched).unwrap();
    assert!(switched.forget_primary);
    assert_eq!(state.deadline_ns(), Some(4 * NS));
    assert!(snapshot(&mut state, TWO, 4 * NS - 1, ready(TWO))
        .action
        .is_none());
    let update = snapshot(&mut state, TWO, 4 * NS, ready(TWO));
    assert_eq!(
        update.action,
        Some(Action::Check {
            binding: TWO,
            serial: 1,
            check: Check::Confirm,
            roaming: Roaming::Any,
        })
    );
    assert!(snapshot(&mut state, TWO, 5 * NS, ready(TWO))
        .action
        .is_none());
    assert_eq!(
        state.observe(TWO, 5 * NS, checked(Check::Initial, 7)),
        Err(Error::Stale)
    );
    let confirm = state
        .observe(TWO, 5 * NS, checked(Check::Confirm, 7))
        .unwrap();
    assert_eq!(
        confirm.action,
        Some(Action::Setup {
            binding: TWO,
            serial: 1,
            activation: Some(7)
        })
    );
    assert_eq!(
        state.observe(TWO, 5 * NS, checked(Check::Confirm, 7)),
        Err(Error::Stale)
    );
    let done = state
        .observe(TWO, 6 * NS, completed(1, ready(TWO), Some(7)))
        .unwrap();
    assert_eq!(done.published, Some(Slot::Two));
    assert_eq!(
        done.reply,
        Some(Reply {
            binding: TWO,
            serial: 1,
            result: Ok(Success::Path(BEARER2))
        })
    );
    assert_eq!(state.list_bearers(Slot::Two).collect::<Vec<_>>(), [BEARER2]);
    assert!(state.list_bearers(Slot::One).next().is_none());
    assert_eq!(
        state.observe(TWO, 6 * NS, completed(1, ready(TWO), Some(7))),
        Err(Error::Stale)
    );
    let _ = state
        .prepare(TWO, 3, 7 * NS, Request::BearerDisconnect)
        .unwrap();
    let _ = snapshot(&mut state, TWO, 8 * NS, hold());
    assert_eq!(state.prepare(TWO, 4, 8 * NS, START), Err(Error::WrongState));
}

#[test]
fn duplicate_or_replaced_nm_activation_never_reaches_publication() {
    for step in 0..3 {
        let mut state = State::default();
        first(&mut state);
        let mut result = state
            .observe(
                TWO,
                1,
                checked(Check::Initial, if step == 0 { 0 } else { 1 }),
            )
            .unwrap();
        if step >= 1 {
            let _ = snapshot(&mut state, TWO, 2, ready(TWO));
            result = state
                .observe(
                    TWO,
                    3,
                    checked(Check::Confirm, if step == 1 { 2 } else { 1 }),
                )
                .unwrap();
        }
        if step == 2 {
            result = state
                .observe(TWO, 4, completed(1, ready(TWO), Some(2)))
                .unwrap();
        }
        assert_eq!(result.reply.unwrap().result, Err(Error::WrongState));
        assert!(result.action.is_none() && state.pending().is_none());
        assert!(!state.connected(Slot::Two));
    }
}

#[test]
fn pending_disconnect_cancels_the_right_invocation_once() {
    let mut state = State::default();
    first(&mut state);
    let refused = state.prepare(TWO, 2, 1, Request::SimpleDisconnect(target(BEARER1)));
    assert_eq!(refused, Err(Error::InvalidArgs));
    assert_eq!(state.pending(), Some((TWO, 1)));
    let stop = state
        .prepare(TWO, 3, 2, Request::SimpleDisconnect(target("/")))
        .unwrap();
    assert_eq!(
        stop.cancelled,
        Some(Reply {
            binding: TWO,
            serial: 1,
            result: Err(Error::WrongState)
        })
    );
    assert_eq!(
        stop.reply,
        Some(Reply {
            binding: TWO,
            serial: 3,
            result: Ok(Success::Empty)
        })
    );
    assert_eq!(stop.reconnect, Some(Reconnect::Cancel));
    assert_eq!(
        state.observe(TWO, 3, checked(Check::Initial, 7)),
        Err(Error::Stale)
    );
    assert!(state.unresolved().is_none());
}

#[test]
fn expiry_generation_and_name_loss_are_terminal_for_the_held_call() {
    for event in [
        Event::Tick,
        Event::Cancel { serial: 1 },
        Event::Snapshot(Snapshot {
            radio_on: false,
            ..hold()
        }),
    ] {
        let mut state = State::default();
        first(&mut state);
        let t = if matches!(event, Event::Tick) {
            PREPARE_NS
        } else {
            1
        };
        let expired = state.observe(TWO, t, event).unwrap();
        assert_eq!(expired.reply.unwrap().result, Err(Error::WrongState));
        assert_eq!(state.deadline_ns(), None);
        assert!(state.unresolved().is_none());
    }
    let mut state = State::default();
    first(&mut state);
    let new = Binding {
        generation: 2,
        ..TWO
    };
    let retired = snapshot(&mut state, new, 1, ready(new));
    assert_eq!(retired.reply.unwrap().binding, TWO);
    assert_eq!(
        state.observe(TWO, 2, checked(Check::Initial, 7)),
        Err(Error::Stale)
    );
    assert_eq!(
        state.observe(TWO, 2, Event::Snapshot(ready(TWO))),
        Err(Error::Stale)
    );
    let _ = state.interrupt(new).unwrap();
    assert!(!state.visible(Slot::Two));
    assert_eq!(
        state.observe(new, 2, Event::Snapshot(ready(new))),
        Err(Error::Stale)
    );
}

#[test]
fn setup_timeout_or_retirement_blocks_both_lines_until_reconciled() {
    for retire in [false, true] {
        let mut state = State::default();
        let _ = snapshot(&mut state, ONE, 0, ready(ONE));
        let _ = state.prepare(ONE, 1, 0, START).unwrap();
        assert_eq!(state.deadline_ns(), Some(SETUP_NS));
        let end = if retire {
            state.interrupt_at(ONE, 1)
        } else {
            state.observe(ONE, SETUP_NS, Event::Tick)
        }
        .unwrap();
        assert!(end.reply.unwrap().result.is_err());
        assert_eq!(state.unresolved(), Some((ONE, 1)));
        assert_eq!(
            state.observe(ONE, SETUP_NS, completed(1, ready(ONE), None)),
            Err(Error::Stale)
        );
        let _ = snapshot(&mut state, TWO, SETUP_NS, ready(TWO));
        assert_eq!(
            state.prepare(TWO, 2, SETUP_NS, START),
            Err(Error::WrongState)
        );
        for (binding, serial, outcome) in [
            (ONE, 1, Outcome::Unknown),
            (TWO, 1, Outcome::Confirmed),
            (ONE, 2, Outcome::Rejected),
        ] {
            assert_eq!(
                state.observe(binding, SETUP_NS, Event::Reconciled { serial, outcome }),
                Err(Error::Stale)
            );
        }
        let update = state
            .observe(
                ONE,
                SETUP_NS,
                Event::Reconciled {
                    serial: 1,
                    outcome: Outcome::Rejected,
                },
            )
            .unwrap();
        assert_eq!(update, Update::default());
        connect(&mut state, TWO, SETUP_NS, 3, START, ready(TWO));
    }
}

#[test]
fn switched_lane_must_settle_even_when_the_old_bearer_was_down() {
    let mut state = State::default();
    let _ = snapshot(&mut state, ONE, 0, ready(ONE));
    let _ = state.observe(ONE, NS, Event::Switched).unwrap();
    let _ = snapshot(&mut state, TWO, 2 * NS, ready(TWO));
    assert_eq!(state.prepare(TWO, 1, 2 * NS, START), Err(Error::WrongState));
    let busy = Snapshot {
        peer_idle: false,
        ..ready(TWO)
    };
    assert!(snapshot(&mut state, TWO, 9 * NS - 1, busy)
        .peer_disconnect
        .is_none());
    let update = snapshot(&mut state, TWO, 9 * NS, busy);
    assert_eq!(update.peer_disconnect, Some(Slot::One));
    assert_eq!(
        update.reconnect,
        Some(Reconnect::Schedule {
            slot: Slot::Two,
            delay_ns: 3 * NS
        })
    );
    assert!(snapshot(&mut state, TWO, 10 * NS, busy)
        .peer_disconnect
        .is_none());
    connect(&mut state, TWO, 10 * NS, 2, START, ready(TWO));
}

#[test]
fn active_family_and_roaming_permission_are_sticky() {
    let restricted = Request::SimpleConnect(Options {
        family: Some(Family::Ipv6),
        roaming: Roaming::Home,
    });
    for b in [ONE, TWO] {
        let mut state = State::default();
        connect(&mut state, b, 0, 1, restricted, ready(b));
        let config = state.config(b.slot);
        assert!(config.ipv4.is_none());
        // The IPv4 resolvers of the dual session are out of reach here.
        let dns = config.ipv6.unwrap().dns;
        assert!(ready(b).session.unwrap().ipv4.is_some() && dns[0].is_some());
        connect(&mut state, b, 1, 2, Request::BearerConnect, ready(b));
        assert!(state.config(b.slot) == config);
        let ipv4 = Options {
            family: Some(Family::Ipv4),
            ..Options::default()
        };
        assert_eq!(
            state.prepare(b, 3, 2, Request::SimpleConnect(ipv4)),
            Err(Error::WrongState)
        );
        let away = Snapshot {
            registration: Some(Registration {
                binding: b,
                advertised: 5,
                packet: 6,
            }),
            ..ready(b)
        };
        let revoked = snapshot(&mut state, b, 3, away);
        assert_eq!(revoked.withdrawn, Some(b.slot));
        assert_eq!(revoked.reconnect, Some(Reconnect::Cancel));
        assert!(state.config(b.slot) == Config::default());
        connect(&mut state, b, 4, 4, START, away);
    }
}

#[test]
fn setup_rechecks_hidden_addresses_and_policy() {
    let restricted = Request::SimpleConnect(Options {
        family: Some(Family::Ipv6),
        roaming: Roaming::Home,
    });
    for b in [ONE, TWO] {
        let s = ready(b);
        for changed in [
            Snapshot {
                session: Some(Session::parse("test 2001:db8::1 v4=192.0.2.2").unwrap()),
                ..s
            },
            Snapshot { owner: None, ..s },
            Snapshot {
                selected: None,
                ..s
            },
            Snapshot {
                registration: None,
                ..s
            },
            Snapshot {
                registration: Some(Registration {
                    binding: Binding { generation: 2, ..b },
                    advertised: 1,
                    packet: 2,
                }),
                ..s
            },
            Snapshot {
                registration: Some(Registration {
                    binding: b,
                    advertised: 1,
                    packet: 6,
                }),
                ..s
            },
        ] {
            let mut state = State::default();
            let _ = snapshot(&mut state, b, 0, s);
            let _ = state.prepare(b, 1, 0, restricted).unwrap();
            let done = state.observe(b, 1, completed(1, changed, None)).unwrap();
            assert_eq!(done.reply.unwrap().result, Err(Error::WrongState));
            assert!(done.published.is_none());
            assert!(!state.connected(b.slot));
        }
    }
}

#[test]
fn foreign_bearers_and_mms_never_delete_the_default() {
    for b in [ONE, TWO] {
        let mut state = State::default();
        let data = Snapshot {
            mms_present: true,
            ..ready(b)
        };
        connect(&mut state, b, 0, 1, START, data);
        let foreign = if b == ONE { BEARER2 } else { BEARER1 };
        let expected = if b == ONE {
            vec![BEARER1, MMS_BEARER]
        } else {
            vec![BEARER2]
        };
        for (i, (request, error)) in [
            (Request::CreateBearer, Error::Unsupported),
            (
                Request::DeleteBearer(target(path(b.slot))),
                Error::Unsupported,
            ),
            (Request::DeleteBearer(target("/")), Error::InvalidArgs),
            (Request::DeleteBearer(target(foreign)), Error::InvalidArgs),
            (
                Request::SimpleDisconnect(target("/absent")),
                Error::InvalidArgs,
            ),
            (
                Request::SimpleDisconnect(target(foreign)),
                Error::InvalidArgs,
            ),
            (
                Request::SimpleDisconnect(target(MMS_BEARER)),
                if b == ONE {
                    Error::Unsupported
                } else {
                    Error::InvalidArgs
                },
            ),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(state.prepare(b, i as u64 + 2, 1, request), Err(error));
            assert_eq!(state.list_bearers(b.slot).collect::<Vec<_>>(), expected);
        }
        let stop = state
            .prepare(b, 10, 2, Request::SimpleDisconnect(target(path(b.slot))))
            .unwrap();
        assert_eq!(stop.withdrawn, Some(b.slot));
        assert_eq!(stop.reset_mms, b == ONE);
        assert!(state.list_bearers(b.slot).next().is_none());
        assert!(state.config(b.slot) == Config::default());
    }
}

#[test]
fn old_peer_timer_cannot_target_a_new_generation() {
    let mut state = State::default();
    let _ = snapshot(&mut state, ONE, 0, ready(ONE));
    let _ = state.observe(ONE, 1, Event::Switched).unwrap();
    let replacement = Binding {
        generation: 2,
        ..ONE
    };
    let _ = snapshot(&mut state, replacement, 2, ready(TWO));
    assert_eq!(state.deadline_ns(), None);
    let busy = Snapshot {
        peer_idle: false,
        ..ready(TWO)
    };
    let update = snapshot(&mut state, TWO, PEER_WAIT_NS + 1, busy);
    assert_eq!(update.peer_disconnect, None);
    assert_eq!(update.reconnect, None);
}

#[test]
fn pending_nm_check_survives_an_interleaved_peer_observation() {
    let mut state = State::default();
    first(&mut state);
    let _ = snapshot(&mut state, ONE, 1, ready(TWO));
    let verified = state.observe(TWO, 2, checked(Check::Initial, 7)).unwrap();
    assert!(verified.reply.is_none() && verified.action.is_none());
    let confirm = snapshot(&mut state, TWO, 3, ready(TWO));
    assert!(matches!(
        confirm.action,
        Some(Action::Check {
            check: Check::Confirm,
            ..
        })
    ));
}

#[test]
fn changed_pdn_after_unknown_setup_cannot_schedule_automatic_recovery() {
    for b in [ONE, TWO] {
        let mut state = State::default();
        connect(&mut state, b, 0, 1, START, ready(b));
        let _ = state.prepare(b, 2, 1, START).unwrap();
        let changed = Snapshot {
            session: Some(Session::parse("test 2001:db8::2").unwrap()),
            ..ready(b)
        };
        let unknown = Event::Completed {
            serial: 2,
            outcome: Outcome::Unknown,
            activation: None,
            snapshot: changed,
        };
        let result = state.observe(b, 2, unknown).unwrap();
        assert_eq!(result.reconnect, Some(Reconnect::Cancel));
        assert_eq!(result.withdrawn, Some(b.slot));
        let reconciled = Event::Reconciled {
            serial: 2,
            outcome: Outcome::Confirmed,
        };
        let _ = state.observe(b, 3, reconciled).unwrap();
        assert_eq!(snapshot(&mut state, b, 4, changed).reconnect, None);
    }
}

#[test]
fn real_pdn_change_or_visibility_loss_requests_only_one_rejoin() {
    for b in [ONE, TWO] {
        let mut state = State::default();
        connect(&mut state, b, 0, 1, START, ready(b));
        let changed = Snapshot {
            session: Some(Session::parse("test 2001:db8::2").unwrap()),
            ..ready(b)
        };
        let result = snapshot(&mut state, b, 1, changed);
        assert_eq!(result.withdrawn, Some(b.slot));
        assert_eq!(
            result.reconnect,
            Some(Reconnect::Schedule {
                slot: b.slot,
                delay_ns: if b == ONE { 4 * NS } else { 3 * NS }
            })
        );
        assert_eq!(snapshot(&mut state, b, 2, changed).reconnect, None);
    }
    let mut state = State::default();
    connect(&mut state, TWO, 0, 1, START, ready(TWO));
    let invisible = Snapshot {
        visible: false,
        ..ready(TWO)
    };
    assert_eq!(snapshot(&mut state, TWO, 1, invisible).reconnect, None);
    assert_eq!(
        snapshot(&mut state, TWO, 2, ready(TWO)).reconnect,
        Some(Reconnect::Schedule {
            slot: Slot::Two,
            delay_ns: 3 * NS
        })
    );
    assert_eq!(snapshot(&mut state, TWO, 3, ready(TWO)).reconnect, None);
}

const STAMPS: [Option<u64>; 5] = [Some(100), Some(2), Some(5), Some(8), Some(11)];

fn tracked(state: &mut State, b: Binding, now: u64, event: Event) -> Update {
    state.observe_pdn(b, now, event, STAMPS, Some(3)).unwrap()
}

fn established(b: Binding) -> State {
    let mut state = State::default();
    let _ = tracked(&mut state, b, 0, Event::Snapshot(ready(b)));
    let _ = state.prepare(b, 1, 0, START).unwrap();
    let up = tracked(&mut state, b, 1, completed(1, ready(b), None));
    assert_eq!(up.published, Some(b.slot));
    assert_eq!(
        state.list_bearers(b.slot).collect::<Vec<_>>(),
        [path(b.slot)]
    );
    state
}

#[test]
fn reused_addresses_do_not_prove_the_previous_establishment() {
    for b in [ONE, TWO] {
        for case in 0..8 {
            let mut state = established(b);
            let event = Event::Snapshot(ready(b));
            assert_eq!(tracked(&mut state, b, 2, event), Update::default());
            let mut stamps = STAMPS;
            let mut switches = Some(3);
            match case {
                0..=4 => stamps[case] = stamps[case].map(|n| n + 1),
                5 => stamps[0] = None,
                6 => switches = Some(5),
                _ => switches = None,
            }
            let change = state.observe_pdn(b, 3, event, stamps, switches).unwrap();
            assert_eq!(change.withdrawn, Some(b.slot));
            assert_eq!(change.reconnect, Some(Reconnect::Cancel));
            assert_eq!(change.forget_primary, b == ONE);
            assert!(change.action.is_none() && !change.reset_mms);
            assert!(!state.connected(b.slot) && state.visible(b.slot));
            assert!(state.config(b.slot) == Config::default());
            assert!(state.list_bearers(b.slot).next().is_none());
            assert_eq!(
                state.observe_pdn(b, 4, event, stamps, switches).unwrap(),
                Update::default()
            );
            assert_eq!(tracked(&mut state, b, 5, event), Update::default());
            assert!(!state.connected(b.slot));
        }
    }
}

#[test]
fn replaced_setup_keeps_rejection_uncertainty_and_stale_success_distinct() {
    for b in [ONE, TWO] {
        for (outcome, error) in [
            (Outcome::Rejected, Error::Rejected),
            (Outcome::Unknown, Error::Aborted),
            (Outcome::Confirmed, Error::WrongState),
        ] {
            let mut state = State::default();
            let _ = tracked(&mut state, b, 0, Event::Snapshot(ready(b)));
            let _ = state.prepare(b, 1, 1, START).unwrap();
            let event = Event::Completed {
                serial: 1,
                outcome,
                activation: None,
                snapshot: ready(b),
            };
            let refused = state.observe_pdn(b, 2, event, STAMPS, Some(5)).unwrap();
            assert_eq!(refused.reply.unwrap().result, Err(error));
            assert!(refused.published.is_none() && !state.connected(b.slot));
            assert_eq!(
                state.unresolved(),
                (outcome == Outcome::Unknown).then_some((b, 1))
            );
            assert_eq!(
                state.observe_pdn(b, 3, event, STAMPS, Some(5)),
                Err(Error::Stale)
            );
        }
        let mut state = State::default();
        let event = Event::Snapshot(ready(b));
        let _ = tracked(&mut state, b, 0, event);
        let _ = state.prepare(b, 1, 1, START).unwrap();
        let interrupted = state.observe_pdn(b, 2, event, STAMPS, Some(4)).unwrap();
        assert_eq!(interrupted.reply.unwrap().result, Err(Error::WrongState));
        assert_eq!(state.unresolved(), Some((b, 1)));
        assert_eq!(state.prepare(b, 2, 3, START), Err(Error::WrongState));
    }
}

#[test]
fn lane_change_retires_only_the_original_owner_in_both_directions() {
    for (old, next) in [(ONE, TWO), (TWO, ONE)] {
        let mut state = established(old);
        let waiting = Snapshot {
            owner: None,
            ..ready(next)
        };
        let gone = tracked(&mut state, next, 2, Event::Snapshot(waiting));
        assert_eq!(gone.withdrawn, Some(old.slot));
        assert!(Slot::ALL
            .into_iter()
            .all(|slot| state.list_bearers(slot).next().is_none()));
        assert_eq!(state.prepare(old, 2, 2, START), Err(Error::WrongState));
        let switched = state.observe(old, 3, Event::Switched).unwrap();
        assert!(switched.withdrawn.is_none());
        let next_cut = Event::Snapshot(ready(next));
        let _ = state
            .observe_pdn(next, 4, next_cut, STAMPS, Some(4))
            .unwrap();
        assert_eq!(
            state.prepare(next, 3, SETTLE_NS + 2, START),
            Err(Error::WrongState)
        );
        let now = SETTLE_NS + 3;
        let _ = state.prepare(next, 4, now, START).unwrap();
        let start = state
            .observe_pdn(next, now, completed(4, ready(next), None), STAMPS, Some(4))
            .unwrap();
        assert_eq!(start.published, Some(next.slot));
        let old_stop = state
            .prepare(old, 5, now, Request::BearerDisconnect)
            .unwrap();
        assert!(old_stop.withdrawn.is_none() && old_stop.reconnect.is_none());
        assert!(state.interrupt_at(old, now).unwrap().withdrawn.is_none());
        assert_eq!(
            state.list_bearers(next.slot).collect::<Vec<_>>(),
            [path(next.slot)]
        );
        assert_eq!(
            state.prepare(old, 6, now, Request::BearerDisconnect),
            Err(Error::Stale)
        );
        let replacement = Binding {
            generation: next.generation + 1,
            ..next
        };
        let removed = tracked(
            &mut state,
            replacement,
            now + 1,
            Event::Snapshot(ready(replacement)),
        );
        assert_eq!(removed.withdrawn, Some(next.slot));
        assert!(!state.connected(next.slot));
        assert!(state.config(next.slot) == Config::default());
        assert_eq!(
            state.observe_pdn(next, now + 2, next_cut, STAMPS, Some(4)),
            Err(Error::Stale)
        );
    }
}

#[test]
fn peer_owner_loss_fences_an_issued_setup_and_clears_an_obsolete_rejoin() {
    for (b, peer) in [(ONE, TWO), (TWO, ONE)] {
        let mut state = State::default();
        let _ = tracked(&mut state, b, 0, Event::Snapshot(ready(b)));
        let _ = state.prepare(b, 1, 1, START).unwrap();
        let lost = Snapshot {
            selected: Some(b.slot),
            owner: None,
            ..ready(peer)
        };
        let stop = tracked(&mut state, peer, 2, Event::Snapshot(lost));
        assert_eq!(stop.reply.unwrap().result, Err(Error::WrongState));
        assert_eq!(state.unresolved(), Some((b, 1)));
        assert_eq!(
            state.observe_pdn(b, 3, completed(1, ready(b), None), STAMPS, Some(3)),
            Err(Error::Stale)
        );
    }
    let mut state = established(TWO);
    let hidden = Snapshot {
        visible: false,
        ..ready(TWO)
    };
    let _ = tracked(&mut state, TWO, 2, Event::Snapshot(hidden));
    let _ = tracked(&mut state, ONE, 3, Event::Snapshot(ready(ONE)));
    assert_eq!(
        tracked(&mut state, TWO, 4, Event::Snapshot(ready(TWO))).reconnect,
        None
    );
}

#[test]
fn confirmation_stays_on_the_first_ready_physical_link() {
    for case in 0..5 {
        let mut state = State::default();
        first(&mut state);
        let _ = state.observe(TWO, 1, checked(Check::Initial, 7)).unwrap();
        let confirm = tracked(&mut state, TWO, 2, Event::Snapshot(ready(TWO)));
        assert!(matches!(
            confirm.action,
            Some(Action::Check {
                check: Check::Confirm,
                ..
            })
        ));
        let mut sample = ready(TWO);
        let mut stamps = STAMPS;
        let mut binding = TWO;
        match case {
            0 => (),
            1 => stamps[0] = Some(200),
            2 => sample.session = None,
            3 => sample.session = Some(Session::parse("test 2001:db8::8").unwrap()),
            _ => {
                binding = ONE;
                sample.owner = None;
            }
        }
        let change = state
            .observe_pdn(binding, 3, Event::Snapshot(sample), stamps, Some(3))
            .unwrap();
        let late = state.observe(TWO, 4, checked(Check::Confirm, 7));
        if case == 0 {
            assert_eq!(change, Update::default());
            assert!(matches!(late.unwrap().action, Some(Action::Setup { .. })));
        } else {
            assert_eq!(change.reply.unwrap().result, Err(Error::WrongState));
            assert_eq!(late, Err(Error::Stale));
            assert!(state.pending().is_none() && state.unresolved().is_none());
        }
    }
}

#[test]
fn an_old_peer_deadline_cannot_disconnect_a_new_activation_or_a_rebound_target() {
    for (old, target) in [(ONE, TWO), (TWO, ONE)] {
        for rebound in [true, false] {
            let mut state = State::default();
            let _ = snapshot(&mut state, old, 0, ready(old));
            let _ = snapshot(&mut state, target, 0, ready(target));
            let _ = state.observe(old, 1, Event::Switched).unwrap();
            let current = if rebound {
                Binding {
                    generation: 2,
                    ..target
                }
            } else {
                connect(&mut state, target, SETTLE_NS + 1, 1, START, ready(target));
                target
            };
            let busy = Snapshot {
                peer_idle: false,
                ..ready(current)
            };
            let delayed = snapshot(&mut state, current, PEER_WAIT_NS + 1, busy);
            assert!(delayed.peer_disconnect.is_none() && delayed.reconnect.is_none());
            assert_eq!(state.connected(current.slot), !rebound);
            assert_eq!(state.deadline_ns(), None);
        }
    }
}

// NM obtains a new static IP configuration even when the shared interface
// and address bytes stay the same. No resolver from the other owner survives.
#[test]
fn either_lane_replaces_the_resolver_set_without_a_second_default_bearer() {
    for (old, next) in [(ONE, TWO), (TWO, ONE)] {
        for family in [Family::Ipv4, Family::Dual, Family::Ipv6] {
            for empty in [true, false] {
                let mut state = State::default();
                let req = Request::SimpleConnect(Options {
                    family: Some(family),
                    roaming: Roaming::Any,
                });
                connect(&mut state, old, 0, 1, req, ready(old));
                let prior = state.config(old.slot);
                assert!(prior.connected() && !state.config(next.slot).connected());
                let mut incoming = ready(next);
                let session = incoming.session.as_mut().unwrap();
                session.dns4 = if empty {
                    [None; 3]
                } else {
                    [Some("192.0.2.54".parse().unwrap()), None, None]
                };
                incoming.dns64 = Dns64::parse(if empty { b"" } else { b"2001:db8::54" });
                let withdrawn = snapshot(
                    &mut state,
                    next,
                    1,
                    Snapshot {
                        owner: None,
                        session: None,
                        ..incoming
                    },
                );
                assert_eq!(withdrawn.withdrawn, Some(old.slot));
                assert!(Slot::ALL
                    .into_iter()
                    .all(|slot| state.config(slot) == Config::default()));
                let _ = state.observe(old, 2, Event::Switched).unwrap();
                connect(&mut state, next, 2 + SETTLE_NS, 2, req, incoming);
                let current = state.config(next.slot);
                assert!(current.connected() && state.config(old.slot) == Config::default());
                assert!(current != prior && current.interface == prior.interface);
                assert_eq!(current.family, Some(family));
                if family != Family::Ipv6 {
                    let v4 = current.ipv4.unwrap();
                    assert_eq!(v4.dns, incoming.session.unwrap().dns4);
                    assert_eq!(v4.address, prior.ipv4.unwrap().address);
                    assert_eq!((v4.prefix, v4.gateway), (32, None));
                    if family == Family::Dual {
                        assert_eq!(current.ipv6.unwrap().dns, [None; 2]);
                    } else {
                        assert!(current.ipv6.is_none());
                    }
                } else {
                    assert!(current.ipv4.is_none());
                    let v6 = current.ipv6.unwrap();
                    assert_eq!(v6.address, prior.ipv6.unwrap().address);
                    assert_eq!(
                        v6.dns.iter().flatten().copied().collect::<Vec<_>>(),
                        incoming.dns64.servers().collect::<Vec<_>>()
                    );
                }
            }
        }
    }
}
