use a22x_network_core::*;

const S: u64 = 1_000_000_000;
const ONE: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};
const TWO: Binding = Binding {
    slot: Slot::Two,
    generation: 2,
};
const LANE: Lane = Lane {
    slot: Slot::One,
    phase: 5,
    want: 0,
    step: 0,
    fail: 0,
    switches: 0,
};

fn request<'a>(target: Binding, lane: Lane) -> Request<'a> {
    let current = View {
        lane: Some(lane),
        selected: Some(target.slot),
        present: true,
        secondary: Some(Secondary {
            card: target,
            ready: true,
            packet_state: 6,
            rat: PacketRat::Other(0),
            profile: ProfileWork::Submitted(target),
        }),
        blocked: false,
    };
    Request {
        current,
        confirmed: Some(current),
        apn: Some(Apn::new(6, "example", "", "").unwrap()),
        session: true,
        ..Request::default()
    }
}

fn done(state: &mut State, op: Operation, now: u64, outcome: Outcome) -> Update {
    state
        .observe(
            op.binding,
            now,
            Event {
                serial: op.serial,
                outcome,
            },
        )
        .unwrap()
}

#[test]
fn preference_and_lane_are_independent() {
    assert_eq!(Setting::Missing.explicit(), None);
    assert_eq!(data_choice(Setting::Missing), Some(Slot::One));
    assert_eq!(data_choice(Setting::Invalid), None);
    assert_eq!(data_choice(Setting::Text("2\n")), Some(Slot::Two));
    for raw in ["", "0", "3", "2 1", "2\0"] {
        assert_eq!(data_choice(Setting::Text(raw)), None);
    }
    let raw = "step=0 lane=0 phase=5 want=0 fail=0 switches=0 unused=other";
    assert_eq!(Lane::parse(raw), Some(LANE));
    assert_eq!(
        Lane::parse(&raw.replace("switches=0", "switches=9999999999"))
            .unwrap()
            .switches,
        9_999_999_999
    );
    for bad in [
        "step=1 step=2",
        "step=-1",
        "step=+1",
        "step",
        "step=12345678901",
        "step=０",
        "",
    ] {
        assert_eq!(Lane::parse(&raw.replace("step=0", bad)), None);
    }
    assert_eq!(data_owner(None, Some(Slot::One)), None);
    assert_eq!(data_owner(Some(LANE), Some(Slot::Two)), None);
    assert_eq!(data_owner(Some(LANE), None), None);
    assert_eq!(data_owner(Some(LANE), Some(Slot::One)), Some(Slot::One));
    for lane in [
        Lane { want: 1, ..LANE },
        Lane { phase: 1, ..LANE },
        Lane { step: 1, ..LANE },
    ] {
        assert_eq!(data_owner(Some(lane), Some(Slot::One)), None);
    }
}

#[test]
fn apn_validation_and_source_binding() {
    assert_eq!(
        Apn::new(2, "example", "", "").unwrap().fields(),
        ("ip", "example", None)
    );
    assert_eq!(
        Apn::new(5, "example", "test", "").unwrap().fields(),
        ("ipv6", "example", Some(("test", "-")))
    );
    for invalid in ["", "space here", "x\n", "å", &"x".repeat(100)] {
        assert!(Apn::new(6, invalid, "", "").is_err());
    }
    assert!(Apn::new(4, "example", "", "").is_err());
    assert!(Apn::new(6, "example", "reopen", "").is_err());
    assert!(Apn::new(6, "example", "", "-").is_err());
    let mut stale = request(TWO, LANE);
    stale.current.secondary.as_mut().unwrap().profile = ProfileWork::Resolved(Binding {
        generation: 1,
        ..TWO
    });
    assert!(!stale.current.secondary.unwrap().eligible());
}

#[test]
fn cold_start_confirm_once_and_withdraw_before_reconnect() {
    let settings = Settings::new(Setting::Missing);
    let mut state = State::default();
    let mut test = |serial, t, slot| {
        let mut r = request(TWO, Lane { slot, ..LANE });
        r.settings = Some(&settings);
        state.prepare(TWO, serial, t, r)
    };
    assert!(matches!(test(1, 100 * S, Slot::One), Ok(Intent::Idle)));
    assert!(matches!(test(2, 110 * S - 1, Slot::One), Ok(Intent::Idle)));
    let Intent::Switch { op, from, apn } = test(3, 110 * S, Slot::One).unwrap() else {
        panic!()
    };
    assert_eq!(from, LANE);
    assert_eq!(apn.unwrap().fields(), ("ipv4v6", "example", None));
    assert!(matches!(
        test(4, 111 * S, Slot::One),
        Err(Error::InProgress)
    ));
    assert_eq!(
        state.observe(
            ONE,
            111 * S,
            Event {
                serial: op.serial,
                outcome: Outcome::Confirmed
            }
        ),
        Err(Error::Stale)
    );
    let update = done(&mut state, op, 111 * S, Outcome::Confirmed);
    assert_eq!(update.switched_from, Some(Slot::One));
    assert_eq!(state.deadline_ns(), Some(113 * S));
    let new = Lane {
        slot: Slot::Two,
        switches: 1,
        ..LANE
    };
    for (serial, time, expected) in [
        (4, 112, false),
        (5, 113, true),
        (6, 132, false),
        (7, 133, true),
        (8, 153, true),
        (9, 173, false),
    ] {
        let mut r = request(TWO, new);
        r.settings = Some(&settings);
        match state.prepare(TWO, serial, time * S, r).unwrap() {
            Intent::Connect { op, target } => {
                assert!(expected);
                assert_eq!(target.interface, PORTS[1]);
                assert!(target.path.is_none());
                done(&mut state, op, time * S, Outcome::Rejected);
            }
            Intent::Idle => assert!(!expected),
            _ => panic!(),
        }
    }
    assert_eq!(state.deadline_ns(), None);
}

#[test]
fn changed_card_missing_ps_and_confirmation_race_reset_dwell() {
    let mut state = State::default();
    let newer = Binding {
        generation: 3,
        ..TWO
    };
    for (i, t, card) in [
        (1, 100, TWO),
        (2, 109, newer),
        (3, 110, newer),
        (4, 119, newer),
        (5, 121, newer),
        (6, 131, newer),
        (7, 140, newer),
    ] {
        let mut r = request(card, LANE);
        if i == 4 {
            r.current.secondary.as_mut().unwrap().packet_state = 1;
        }
        if i == 6 {
            r.confirmed.as_mut().unwrap().selected = Some(Slot::One);
        }
        assert!(matches!(state.prepare(card, i, t * S, r), Ok(Intent::Idle)));
    }
    assert!(matches!(
        state.prepare(newer, 8, 150 * S, request(newer, LANE)),
        Ok(Intent::Switch { .. })
    ));
}

#[test]
fn unknown_is_a_barrier_for_both_slots_until_reconciliation() {
    let mut state = State::default();
    let other = Lane {
        slot: Slot::Two,
        ..LANE
    };
    let Intent::Switch { op, apn: None, .. } =
        state.prepare(ONE, 1, 0, request(ONE, other)).unwrap()
    else {
        panic!()
    };
    done(&mut state, op, S, Outcome::Unknown);
    assert_eq!(state.uncertain(), Some(op));
    assert!(matches!(
        state.prepare(ONE, 2, 200 * S, request(ONE, other)),
        Err(Error::InProgress)
    ));
    assert!(matches!(
        state.prepare(TWO, 3, 200 * S, request(TWO, LANE)),
        Err(Error::InProgress)
    ));
    assert_eq!(state.reconciled(op, Outcome::Unknown), Err(Error::Stale));
    state.reconciled(op, Outcome::Confirmed).unwrap();
    assert!(matches!(
        state.prepare(ONE, 4, 201 * S, request(ONE, LANE)),
        Ok(Intent::Idle)
    ));
    state.schedule_reconnect(ONE, 202 * S, 0).unwrap();
    let Intent::Connect { op, .. } = state.prepare(ONE, 5, 203 * S, request(ONE, LANE)).unwrap()
    else {
        panic!()
    };
    state.interrupt(ONE);
    assert_eq!(state.uncertain(), Some(op));
    assert!(matches!(
        state.prepare(ONE, 6, 204 * S, request(ONE, LANE)),
        Err(Error::Stale)
    ));
    assert_eq!(
        state.observe(
            ONE,
            205 * S,
            Event {
                serial: op.serial,
                outcome: Outcome::Confirmed
            }
        ),
        Err(Error::Stale)
    );
}

#[test]
fn switch_cooldown_and_no_fallback() {
    let mut state = State::default();
    let two = Lane {
        slot: Slot::Two,
        fail: 2,
        ..LANE
    };
    for i in [1, 2, 3] {
        let mut r = request(TWO, two);
        r.current.secondary = None;
        assert!(matches!(
            state.prepare(TWO, i, i * 100 * S, r),
            Ok(Intent::Idle)
        ));
    }
    let Intent::Switch { op, .. } = state.prepare(ONE, 4, 301 * S, request(ONE, two)).unwrap()
    else {
        panic!()
    };
    done(&mut state, op, 301 * S, Outcome::Rejected);
    assert!(matches!(
        state.prepare(ONE, 5, 421 * S - 1, request(ONE, two)),
        Ok(Intent::Idle)
    ));
    assert_eq!(state.deadline_ns(), Some(421 * S));
    assert!(matches!(
        state.prepare(ONE, 6, 421 * S, request(ONE, two)),
        Ok(Intent::Switch { .. })
    ));
}

#[test]
fn a_switch_that_was_never_sent_is_tried_again_after_a_second() {
    let mut state = State::default();
    state.prepare(TWO, 1, 0, request(TWO, LANE)).unwrap();
    let mut now = 10 * S;
    for i in 2..5 {
        let op = match state.prepare(TWO, 2 * i, now, request(TWO, LANE)) {
            Ok(Intent::Switch { op, .. }) => op,
            Ok(_) => panic!("{i}: idle until {:?}", state.deadline_ns()),
            Err(e) => panic!("{i}: {e:?}"),
        };
        done(&mut state, op, now, Outcome::Rejected);
        assert!(matches!(
            state.prepare(TWO, 2 * i + 1, now + S - 1, request(TWO, LANE)),
            Ok(Intent::Idle)
        ));
        now += S;
    }
}

#[test]
fn suppress_reconnect_when_original_prepare_is_retained() {
    let mut state = State::default();
    state.prepare(TWO, 1, 0, request(TWO, LANE)).unwrap();
    let mut r = request(TWO, LANE);
    r.preparing = Preparing::Validated;
    let Intent::Switch { op, .. } = state.prepare(TWO, 2, 10 * S, r).unwrap() else {
        panic!()
    };
    done(&mut state, op, 10 * S, Outcome::Confirmed);
    assert_eq!(state.deadline_ns(), None);
}

#[test]
fn primary_replacement_requires_later_complete_ordered_pdn() {
    let mut p = Primary::default();
    let raw = "t_first=0x64 t_def=5 t_act=7 t_cfg=8 t_up=9 stop=0 finished=0 error=0 blocked=0 pdn=5 registered=1 state=2";
    assert!(Status::parse(&format!("{raw} blocked=0")).is_err());
    let s = Status::parse(raw).unwrap();
    assert!(p.fresh(0, false, false, false, Status::default()));
    assert_eq!(p.removed_ms(), None);
    p.removed(105);
    p.removed(108);
    assert_eq!(p.removed_ms(), Some(105));
    assert!(!p.fresh(120, false, false, true, s));
    let newer = Status::parse(&raw.replace("t_def=5", "t_def=6")).unwrap();
    assert!(!p.fresh(109, false, false, true, newer));
    assert!(!p.fresh(110, false, false, false, newer));
    assert!(!p.fresh(110, true, false, true, newer));
    assert!(!p.fresh(110, false, true, true, newer));
    assert!(!p.fresh(1 << 32, false, false, true, newer));
    assert_eq!(p.removed_ms(), Some(105));
    assert!(p.fresh(110, false, false, true, newer));
    assert_eq!(p.removed_ms(), None);
    assert!(!p.session(0, true, false, false));
    assert!(!p.session(S - 1, true, false, false));
    assert!(p.session(S, true, false, false));
    assert!(p.session(S, true, true, false));
    assert_eq!(p.deadline_ns(), None);
    assert_eq!(primary_state(true, true, true, true), 3);
    assert_eq!(primary_state(false, false, true, true), 11);
    assert_eq!(primary_state(false, false, true, false), 7);
    assert_eq!(primary_state(false, true, false, false), 8);
}

#[test]
fn elapsed_timers_wait_for_real_events_instead_of_spinning() {
    let mut p = Primary::default();
    assert!(!p.session(0, true, false, false));
    assert_eq!(p.deadline_ns(), Some(S));
    assert!(p.session(S, true, false, false));
    assert_eq!(p.deadline_ns(), None);
    assert!(p.session(2 * S, true, false, false));
    let mut state = State::default();
    state.schedule_reconnect(ONE, 0, S).unwrap();
    let mut r = request(ONE, LANE);
    r.session = false;
    assert!(matches!(state.prepare(ONE, 1, S, r), Ok(Intent::Idle)));
    assert_eq!(state.deadline_ns(), None);
    let mut r = request(ONE, LANE);
    r.nm_busy = true;
    assert!(matches!(state.prepare(ONE, 2, 2 * S, r), Ok(Intent::Idle)));
    assert_eq!(state.deadline_ns(), None);
    assert!(matches!(
        state.prepare(ONE, 3, 3 * S, request(ONE, LANE)),
        Ok(Intent::Connect { .. })
    ));
}

#[test]
fn obsolete_generation_cannot_restart_a_dwell() {
    let mut state = State::default();
    let newer = Binding {
        generation: TWO.generation + 1,
        ..TWO
    };
    state.prepare(newer, 1, 0, request(newer, LANE)).unwrap();
    assert!(matches!(
        state.prepare(TWO, 2, S, request(TWO, LANE)),
        Err(Error::Stale)
    ));
    assert_eq!(state.deadline_ns(), Some(10 * S));
    state.interrupt(newer);
    assert_eq!(state.deadline_ns(), None);
}

#[test]
fn primary_recovery_only_polls_after_the_strict_interval() {
    let mut p = Primary::default();
    assert_eq!(p.recovery_mode(20 * S, true, false, true, false), None);
    assert_eq!(p.deadline_ns(), Some(20 * S + 1));
    assert_eq!(
        p.recovery_mode(20 * S + 1, true, false, true, false),
        Some(Mode::Up)
    );
    assert_eq!(p.deadline_ns(), Some(40 * S + 2));
    p.defer_recovery(21 * S, 4 * S);
    assert_eq!(p.recovery_mode(25 * S, true, false, true, false), None);
    assert_eq!(
        p.recovery_mode(25 * S + 1, true, false, true, false),
        Some(Mode::Up)
    );
    assert_eq!(
        p.recovery_mode(26 * S, true, true, true, false),
        Some(Mode::Watch)
    );
    assert_eq!(p.deadline_ns(), None);
    assert_eq!(
        p.recovery_mode(27 * S, false, true, true, false),
        Some(Mode::Down)
    );
    assert_eq!(p.recovery_mode(80 * S, true, false, true, true), None);
    assert_eq!(p.deadline_ns(), None);
}

fn finish_walk(
    settings: &mut Settings,
    op: Operation,
    at: u64,
    old: Setting<'_>,
    slot: Slot,
) -> Option<Store> {
    use nm::{Connection, Value::*};
    let row = Connection {
        path: "/org/freedesktop/NetworkManager/Settings/2",
        sections: &[
            ("connection", &[("type", Text("gsm"))]),
            ("gsm", &[("device-id", Text(DEVICE_IDS[slot as usize]))]),
            (
                "ipv4",
                &[("method", Text("auto")), ("route-metric", I64(1040))],
            ),
        ],
        version: 3,
        rechecked: Some(3),
    };
    let choice = nm_choice(":1.5", &[row], ":1.5").unwrap();
    settings.complete(op, at, Ok(choice), old).unwrap()
}

fn user_move(from: Binding, serial: u64, edited: bool, result: Outcome) -> Settings {
    let (old, slot) = match from.slot {
        Slot::One => (Setting::Text("1"), Slot::Two),
        Slot::Two => (Setting::Text("2"), Slot::One),
    };
    let mut settings = Settings::watched(old);
    if edited {
        settings.changed(S);
    }
    let at = 2 * S + S / 2;
    let op = settings.poll(from, serial, at, true).unwrap().unwrap();
    let store = finish_walk(&mut settings, op, at, old, slot).unwrap();
    assert_eq!(store.selected, slot);
    settings.stored(op, result).unwrap();
    settings
}

fn moved_to_two() -> (State, Lane) {
    let mut state = State::default();
    let mut start = request(TWO, LANE);
    start.current.secondary.as_mut().unwrap().rat = PacketRat::Lte;
    start.confirmed = Some(start.current);
    assert!(matches!(state.prepare(TWO, 1, 0, start), Ok(Intent::Idle)));
    let mut next = request(TWO, LANE);
    next.current.secondary.as_mut().unwrap().rat = PacketRat::Lte;
    next.confirmed = Some(next.current);
    let Intent::Switch { op, .. } = state.prepare(TWO, 2, S, next).unwrap() else {
        panic!()
    };
    done(&mut state, op, S, Outcome::Confirmed);
    (
        state,
        Lane {
            slot: Slot::Two,
            switches: 1,
            ..LANE
        },
    )
}

#[test]
fn explicit_return_after_a_settled_switch_keeps_the_three_second_pause_and_both_reads() {
    let (mut state, lane) = moved_to_two();
    let settings = user_move(TWO, 3, true, Outcome::Confirmed);
    let returning = || Request {
        settings: Some(&settings),
        ..request(ONE, lane)
    };
    assert!(matches!(
        state.prepare(ONE, 4, 4 * S - 1, returning()),
        Ok(Intent::Idle)
    ));
    assert_eq!(state.deadline_ns(), Some(4 * S));
    let mut stale = returning();
    stale
        .confirmed
        .as_mut()
        .unwrap()
        .lane
        .as_mut()
        .unwrap()
        .switches += 1;
    assert!(matches!(
        state.prepare(ONE, 5, 4 * S, stale),
        Ok(Intent::Idle)
    ));
    let Intent::Switch { op, from, .. } = state.prepare(ONE, 6, 4 * S, returning()).unwrap() else {
        panic!("settings return still blocked")
    };
    assert_eq!(from, lane);
    done(&mut state, op, 4 * S, Outcome::Confirmed);
    // A replay of this old read cannot speed up another switch.
    assert!(matches!(
        state.prepare(ONE, 7, 9 * S, returning()),
        Ok(Intent::Idle)
    ));
    assert_eq!(state.deadline_ns(), Some(34 * S));
}

#[test]
fn missing_changed_or_unconfirmed_evidence_keeps_the_original_cooldown() {
    for case in 0..13 {
        let (mut state, mut lane) = moved_to_two();
        let old = if case == 0 {
            Binding {
                generation: TWO.generation + 1,
                ..TWO
            }
        } else {
            TWO
        };
        let outcome = match case {
            1 => Outcome::Unknown,
            2 => Outcome::Rejected,
            _ => Outcome::Confirmed,
        };
        let mut settings = user_move(old, if case == 3 { 1 } else { 3 }, case != 4, outcome);
        match case {
            5 => settings.owner_changed(),
            6 => settings.changed(3 * S),
            7 => lane.fail = 1,
            8 => lane.fail = 2,
            9 => lane.phase = 4,
            10 => lane.step = 1,
            11 => lane.switches += 1,
            12 => state.interrupt(TWO),
            _ => {}
        }
        let mut r = request(ONE, lane);
        r.settings = Some(&settings);
        assert!(
            matches!(state.prepare(ONE, 4, 5 * S, r), Ok(Intent::Idle)),
            "case {case}"
        );
        let expected = if case == 8 { 121 * S } else { 31 * S };
        assert_eq!(state.deadline_ns(), Some(expected), "case {case}");
    }
}

#[test]
fn refused_store_needs_the_same_new_walk_and_original_deadline_before_activation() {
    use nm::{Connection, Value::*};
    const PATH: &str = "/org/freedesktop/NetworkManager/Settings/2";
    // The initial watched edit was read at 2.5 seconds. The owner was
    // busy for eleven Store attempts, each known not to have written.
    for case in ["same", "path", "version", "owner", "card", "expired"] {
        let mut settings = user_move(TWO, 3, true, Outcome::Rejected);
        let mut from = TWO;
        let mut at = 2 * S + S / 2;
        for i in 1..=11 {
            at += 2 * S;
            if i == 6 {
                match case {
                    "owner" => settings.owner_changed(),
                    "card" => from.generation += 1,
                    _ => {}
                }
            }
            let op = settings.poll(from, 3 + i, at, true).unwrap().unwrap();
            let version = if case == "version" && i == 6 { 4 } else { 3 };
            let row = Connection {
                path: if case == "path" && i == 6 {
                    "/org/freedesktop/NetworkManager/Settings/9"
                } else {
                    PATH
                },
                sections: &[
                    ("connection", &[("type", Text("gsm"))]),
                    ("gsm", &[("device-id", Text(DEVICE_IDS[0]))]),
                    (
                        "ipv4",
                        &[("method", Text("auto")), ("route-metric", I64(1040))],
                    ),
                ],
                version,
                rechecked: Some(version),
            };
            let choice = nm_choice(":1.5", &[row], ":1.5").unwrap();
            let store = settings
                .complete(op, at, Ok(choice), Setting::Text("2"))
                .unwrap()
                .unwrap();
            assert_eq!(store.selected, Slot::One);
            settings
                .stored(
                    op,
                    if i < 11 {
                        Outcome::Rejected
                    } else {
                        Outcome::Confirmed
                    },
                )
                .unwrap();
        }
        let mut state = State::default();
        let initial = Lane {
            slot: Slot::Two,
            ..LANE
        };
        let moved = Lane {
            switches: 1,
            ..LANE
        };
        let Intent::Switch { op, .. } = state
            .prepare(
                ONE,
                20,
                at,
                Request {
                    settings: Some(&settings),
                    ..request(ONE, initial)
                },
            )
            .unwrap()
        else {
            panic!()
        };
        done(&mut state, op, at, Outcome::Confirmed);
        let now = at + if case == "expired" { 8 * S } else { 3 * S };
        let Intent::Connect { op, .. } = state
            .prepare(
                ONE,
                21,
                now,
                Request {
                    settings: Some(&settings),
                    ..request(ONE, moved)
                },
            )
            .unwrap()
        else {
            panic!()
        };
        let allowed = state
            .take_selection(&mut settings, from, op, moved, now)
            .is_some_and(|proof| proof.matches(op, PATH, 3));
        assert_eq!(allowed, case == "same", "{case}");
    }
}

#[test]
fn an_edit_straddling_a_periodic_walk_keeps_the_first_directed_reconnect() {
    for (from, to) in [(ONE, TWO), (TWO, ONE)] {
        for due in [30 * S, 330 * S] {
            let file = |card: Binding| match card.slot {
                Slot::One => Setting::Text("1"),
                Slot::Two => Setting::Text("2"),
            };
            let mut active = from;
            let mut settings = Settings::watched(file(active));
            for (serial, at) in [(1, 0), (2, 30 * S)] {
                if at < due {
                    let op = settings.poll(active, serial, at, true).unwrap().unwrap();
                    assert_eq!(
                        finish_walk(&mut settings, op, at, file(active), from.slot),
                        None
                    );
                }
            }
            assert_eq!(settings.deadline_ns(), Some(due));
            settings.changed(due - S);
            let end = due + S / 2;
            let mut stores = Vec::new();
            for (serial, at) in [(3, due), (4, end)] {
                if at == end {
                    settings.changed(due + S / 4);
                }
                if let Some(op) = settings.poll(active, serial, at, true).unwrap() {
                    if let Some(store) = finish_walk(&mut settings, op, at, file(active), to.slot) {
                        assert_eq!(store.selected, to.slot);
                        settings.stored(op, Outcome::Confirmed).unwrap();
                        active = to;
                        stores.push(at);
                    }
                }
            }
            assert_eq!(active, to);
            let mut state = State::default();
            let lane = Lane {
                slot: from.slot,
                ..LANE
            };
            let start = || Request {
                settings: Some(&settings),
                ..request(to, lane)
            };
            let mut now = end;
            if to == TWO {
                assert!(matches!(
                    state.prepare(to, 5, now, start()),
                    Ok(Intent::Idle)
                ));
                now += 10 * S;
            }
            let Intent::Switch { op, .. } = state.prepare(to, 6, now, start()).unwrap() else {
                panic!()
            };
            done(&mut state, op, now, Outcome::Confirmed);
            now += 3 * S;
            let moved = Lane {
                slot: to.slot,
                switches: 1,
                ..lane
            };
            let reconnect = Request {
                settings: Some(&settings),
                ..request(to, moved)
            };
            let Intent::Connect { op, .. } = state.prepare(to, 7, now, reconnect).unwrap() else {
                panic!()
            };
            let path = "/org/freedesktop/NetworkManager/Settings/2";
            assert!(
                state
                    .take_selection(&mut settings, from, op, moved, now)
                    .is_some_and(|p| p.matches(op, path, 3)),
                "lost selection for {to:?}, stores at {stores:?}, edit due {end}"
            );
            assert_eq!(stores, [end]);
            assert!(state
                .take_selection(&mut settings, from, op, moved, now)
                .is_none());
        }
    }
}

fn inspected_move(from: Binding, target: Binding) -> (State, Settings, Lane, u64) {
    let settings = user_move(from, 1, true, Outcome::Confirmed);
    let mut state = State::default();
    let lane = Lane {
        slot: from.slot,
        ..LANE
    };
    let begin = 4 * S;
    let switch = || Request {
        settings: Some(&settings),
        ..request(target, lane)
    };
    let at = if target == TWO {
        assert!(matches!(
            state.prepare(target, 2, begin, switch()),
            Ok(Intent::Idle)
        ));
        begin + 10 * S
    } else {
        begin
    };
    let Intent::Switch { op, .. } = state.prepare(target, 3, at, switch()).unwrap() else {
        panic!()
    };
    done(&mut state, op, at, Outcome::Confirmed);
    (
        state,
        settings,
        Lane {
            slot: target.slot,
            switches: 1,
            ..lane
        },
        at,
    )
}

#[test]
fn ready_phase_five_can_inspect_the_explicit_target_before_auto_timeout_only_once() {
    for (from, to) in [(ONE, TWO), (TWO, ONE)] {
        for wait in [false, true] {
            let (mut state, mut settings, lane, at) = inspected_move(from, to);
            let now = at + 2 * S;
            let make = || Request {
                settings: Some(&settings),
                ..request(to, lane)
            };
            let Intent::Connect { op, .. } = state
                .prepare_with_inspection(to, 4, now, make(), Some(from))
                .unwrap()
            else {
                panic!("ready, explicit and auto disabled")
            };
            assert!(state.inspecting(op));
            if wait {
                assert!(state.defer_inspection(op));
                assert!(!state.defer_inspection(op));
                assert_eq!(state.deadline_ns(), Some(at + 3 * S));
                assert!(matches!(
                    state.prepare_with_inspection(to, 5, now + 1, make(), Some(from)),
                    Ok(Intent::Idle)
                ));
                let Intent::Connect { op, .. } = state
                    .prepare_with_inspection(to, 6, at + 3 * S, make(), Some(from))
                    .unwrap()
                else {
                    panic!()
                };
                assert!(!state.inspecting(op));
                assert!(state
                    .take_selection(&mut settings, from, op, lane, at + 3 * S)
                    .is_some());
                assert!(state
                    .take_selection(&mut settings, from, op, lane, at + 3 * S)
                    .is_none());
            } else {
                assert!(state
                    .take_selection(&mut settings, from, op, lane, now)
                    .is_some());
                assert!(!state.defer_inspection(op));
                done(&mut state, op, now, Outcome::Unknown);
                assert!(!state.defer_inspection(op));
                assert_eq!(state.uncertain(), Some(op));
                assert!(matches!(
                    state.prepare(to, 5, at + 60 * S, request(to, lane)),
                    Err(Error::InProgress)
                ));
            }
        }
    }
}

#[test]
fn a_timer_alone_cannot_bypass_a_missing_or_conflicting_confirmation() {
    for (from, to) in [(ONE, TWO), (TWO, ONE)] {
        for case in [
            "plain",
            "old",
            "manual",
            "new-edit",
            "owner",
            "connected",
            "held",
            "phase",
            "fail",
            "step",
            "want",
            "switches",
            "session",
            "preparing",
            "suspended",
        ] {
            let (mut state, mut settings, mut lane, at) = inspected_move(from, to);
            let now = at + 2 * S;
            let mut source = Some(from);
            match case {
                "plain" => source = None,
                "old" => {
                    source = Some(Binding {
                        generation: from.generation + 1,
                        ..from
                    })
                }
                "manual" => settings = user_move(from, 1, false, Outcome::Confirmed),
                "new-edit" => settings.changed(now),
                "owner" => settings.owner_changed(),
                "phase" => lane.phase = 3,
                "fail" => lane.fail = 1,
                "step" => lane.step = 1,
                "want" => lane.want = 1,
                "switches" => lane.switches = 2,
                _ => (),
            }
            let mut r = request(to, lane);
            r.settings = Some(&settings);
            match case {
                "connected" => r.connected[from.slot as usize] = true,
                "held" => r.nm_busy = true,
                "session" => r.session = false,
                "preparing" => r.preparing = Preparing::Checking,
                "suspended" => r.current.blocked = true,
                _ => (),
            }
            assert!(
                matches!(
                    state.prepare_with_inspection(to, 4, now, r, source),
                    Ok(Intent::Idle)
                ),
                "{case}"
            );
        }
    }
}

#[test]
fn confirmation_cannot_convert_a_mature_lte_dwell_to_a_different_packet_rat() {
    let mut state = State::default();
    let mut first = request(TWO, LANE);
    first.current.secondary.as_mut().unwrap().rat = PacketRat::Lte;
    first.confirmed = Some(first.current);
    assert!(matches!(state.prepare(TWO, 1, 0, first), Ok(Intent::Idle)));
    let mut switched = request(TWO, LANE);
    switched.current.secondary.as_mut().unwrap().rat = PacketRat::Lte;
    assert!(matches!(
        state.prepare(TWO, 2, S, switched),
        Ok(Intent::Idle)
    ));
}

#[test]
fn packet_rat_matches_every_final_check_even_before_the_old_dwell_matures() {
    use PacketRat::{Lte, Other, Standalone};
    for before in [Lte, Standalone, Other(2)] {
        for after in [Lte, Standalone, Other(2)] {
            if before == after {
                continue;
            }
            let mut s = State::default();
            let req = |a, b| {
                let mut r = request(TWO, LANE);
                r.current.secondary.as_mut().unwrap().rat = a;
                r.confirmed
                    .as_mut()
                    .unwrap()
                    .secondary
                    .as_mut()
                    .unwrap()
                    .rat = b;
                r
            };
            let _ = s.prepare(TWO, 1, 0, req(before, before)).unwrap();
            assert!(matches!(
                s.prepare(TWO, 2, S / 4, req(before, after)),
                Ok(Intent::Idle)
            ));
            assert!(matches!(
                s.prepare(TWO, 3, 11 * S, req(before, before)),
                Ok(Intent::Idle)
            ));
            let span = if before == Other(2) { 10 * S } else { S / 2 };
            assert_eq!(s.deadline_ns(), Some(11 * S + span));
            assert!(matches!(
                s.prepare(TWO, 4, 11 * S + span, req(before, before)),
                Ok(Intent::Switch { .. })
            ));
        }
    }
}

#[test]
fn a_changed_packet_rat_at_confirmation_starts_a_fresh_interval() {
    use PacketRat::{Lte, Other, Standalone};
    for before in [Lte, Standalone, Other(2)] {
        for after in [Lte, Standalone, Other(2)] {
            if before == after {
                continue;
            }
            let mut s = State::default();
            let req = |a, b| {
                let mut r = request(TWO, LANE);
                r.current.secondary.as_mut().unwrap().rat = a;
                r.confirmed
                    .as_mut()
                    .unwrap()
                    .secondary
                    .as_mut()
                    .unwrap()
                    .rat = b;
                r
            };
            let _ = s.prepare(TWO, 1, 0, req(before, before)).unwrap();
            let due = 11 * S + if after == Other(2) { 10 * S } else { S / 2 };
            assert!(matches!(
                s.prepare(TWO, 2, 11 * S, req(before, after)),
                Ok(Intent::Idle)
            ));
            assert_eq!(s.deadline_ns(), Some(due));
            assert!(matches!(
                s.prepare(TWO, 3, due - 1, req(after, after)),
                Ok(Intent::Idle)
            ));
            assert!(matches!(
                s.prepare(TWO, 4, due, req(after, after)),
                Ok(Intent::Switch { .. })
            ));
        }
    }
}

/// Both cards leave with the tray while SIM2 has the data. The module gives
/// the lane back to SIM1 then. The card which comes gets the lane with its own
/// access point, as at a start, and never keeps the one of the card before.
#[test]
fn another_card_in_the_slot_of_the_data_brings_its_own_access_point() {
    let settings = Settings::new(Setting::Text("2"));
    let mut state = State::default();
    let ask = |state: &mut State, card, serial, t, lane, name| {
        let mut r = request(card, lane);
        r.settings = Some(&settings);
        r.apn = Some(Apn::new(6, name, "", "").unwrap());
        for view in [Some(&mut r.current), r.confirmed.as_mut()] {
            view.unwrap().secondary.as_mut().unwrap().rat = PacketRat::Lte;
        }
        match state.prepare(card, serial, t, r).unwrap() {
            Intent::Switch { op, apn, .. } => Some((op, apn.unwrap().fields().1 == name)),
            _ => None,
        }
    };
    assert!(ask(&mut state, TWO, 1, 100 * S, LANE, "first").is_none());
    let (op, own) = ask(&mut state, TWO, 2, 101 * S, LANE, "first").unwrap();
    assert!(own);
    done(&mut state, op, 102 * S, Outcome::Confirmed);
    state.interrupt(TWO);
    let next = Binding {
        generation: 5,
        ..TWO
    };
    let back = Lane {
        phase: 0,
        switches: 2,
        ..LANE
    };
    assert!(ask(&mut state, next, 3, 200 * S, back, "second").is_none());
    let (op, own) = ask(&mut state, next, 4, 201 * S, back, "second").unwrap();
    assert!(own && op.binding == next);
}
