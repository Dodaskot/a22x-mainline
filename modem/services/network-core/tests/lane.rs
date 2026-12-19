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
            lte: false,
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
