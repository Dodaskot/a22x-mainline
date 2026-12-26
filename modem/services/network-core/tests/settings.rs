use a22x_network_core::{
    nm::{Value::*, *},
    *,
};

const B: Binding = Binding {
    slot: Slot::One,
    generation: 3,
};
const FIRST: &str = "/org/freedesktop/NetworkManager/Settings/12";
const SECOND: &str = "/org/freedesktop/NetworkManager/Settings/2";
const THIRD: &str = "/org/freedesktop/NetworkManager/Settings/3";
const OWNER: &str = ":1.19";
const S: u64 = 1_000_000_000;

fn entry<'a>(path: &'a str, sections: Sections<'a>) -> Connection<'a> {
    Connection {
        path,
        sections,
        version: 2,
        rechecked: Some(2),
    }
}

fn choices(slot: Slot) -> Choice<'static> {
    const ONE: Sections<'static> = &[
        (
            "connection",
            &[("type", Text("gsm")), ("interface-name", Text(PORTS[0]))],
        ),
        ("gsm", &[("device-id", Text(DEVICE_IDS[0]))]),
        (
            "ipv4",
            &[("method", Text("auto")), ("route-metric", I64(1040))],
        ),
    ];
    const TWO: Sections<'static> = &[
        (
            "connection",
            &[("type", Text("gsm")), ("interface-name", Text(PORTS[1]))],
        ),
        ("gsm", &[("device-id", Text(DEVICE_IDS[1]))]),
        (
            "ipv4",
            &[("method", Text("auto")), ("route-metric", I64(1040))],
        ),
    ];
    nm_choice(
        OWNER,
        &[entry(FIRST, if slot == Slot::One { ONE } else { TWO })],
        OWNER,
    )
    .unwrap()
}

#[test]
fn choice_uses_metric_by_slot_and_lexical_first_enabled_path() {
    let high: Sections<'_> = &[
        (
            "connection",
            &[("type", Text("gsm")), ("interface-name", Text(PORTS[1]))],
        ),
        ("gsm", &[("device-id", Text(DEVICE_IDS[1]))]),
        (
            "ipv4",
            &[("method", Text("auto")), ("route-metric", I64(1040))],
        ),
    ];
    let off: Sections<'_> = &[
        (
            "connection",
            &[
                ("type", Text("gsm")),
                ("autoconnect", Bool(false)),
                ("interface-name", Text(PORTS[0])),
            ],
        ),
        ("gsm", &[("device-id", Text(DEVICE_IDS[0]))]),
        (
            "ipv4",
            &[("method", Text("auto")), ("route-metric", I64(1050))],
        ),
    ];
    let mut list = [entry(SECOND, high), entry(THIRD, off), entry(FIRST, high)];
    let choice = nm_choice(OWNER, &list, OWNER).unwrap();
    assert_eq!(choice.selected(), Some(Slot::Two));
    assert_eq!(choice.enabled(), [Some(false), Some(true)]);
    assert_eq!(choice.paths(), [None, Some(FIRST)]);
    // A switched off profile with a stale preference cannot veto an enabled
    // one. Two enabled profiles of different SIMs remain a conflict.
    let stale: Sections<'_> = &[off[0], off[1], high[2]];
    list[1].sections = stale;
    assert_eq!(
        nm_choice(OWNER, &list, OWNER).unwrap().selected(),
        Some(Slot::Two)
    );
    let on = [("type", Text("gsm")), ("interface-name", Text(PORTS[0]))];
    let tied: Sections<'_> = &[("connection", &on), off[1], high[2]];
    list[1].sections = tied;
    assert_eq!(nm_choice(OWNER, &list, OWNER).unwrap().selected(), None);
    list[1].sections = stale;
    assert_eq!(
        nm_choice(OWNER, &list[1..2], OWNER).unwrap().selected(),
        Some(Slot::One)
    );
    assert_eq!(
        nm_choice(OWNER, &[], OWNER).unwrap().enabled(),
        [None, None]
    );
    let mut settings = Settings::new(Setting::Missing);
    let op = settings.poll(B, 1, 0, true).unwrap().unwrap();
    let store = settings
        .complete(op, 0, Ok(choice), Setting::Missing)
        .unwrap()
        .unwrap();
    assert_eq!(store.content(), b"2\n");
    assert!(settings.reconnect_target(Slot::One).is_none());
    assert_eq!(
        settings.reconnect_target(Slot::Two).unwrap().path,
        Some(FIRST)
    );
}

#[test]
fn version_missing_owner_drift_duplicate_wrong_type_invalidate_entire_read() {
    let fields: Sections<'_> = &[
        (
            "connection",
            &[("type", Text("gsm")), ("interface-name", Text(PORTS[0]))],
        ),
        ("gsm", &[("device-id", Text(DEVICE_IDS[0]))]),
    ];
    let row = entry(FIRST, fields);
    for changed in [None, Some(3)] {
        assert!(nm_choice(
            OWNER,
            &[Connection {
                rechecked: changed,
                ..row
            }],
            OWNER
        )
        .is_err());
    }
    assert!(nm_choice(OWNER, &[row], ":1.20").is_err());
    assert!(nm_choice("named", &[row], "named").is_err());
    assert!(nm_choice(OWNER, &[row, row], OWNER).is_err());
    assert!(nm_choice(OWNER, &[row; 257], OWNER).is_err());
    assert!(nm_choice(OWNER, &[entry("/Settings/3", fields)], OWNER).is_err());
    for sections in [
        &[fields[0], fields[0]][..],
        &[
            fields[0],
            fields[1],
            (
                "ipv4",
                &[("method", Text("auto")), ("route-metric", U32(1040))],
            ),
        ],
        &[(
            "connection",
            &[("type", Text("gsm")), ("type", Text("gsm"))],
        )],
        &[("connection", &[("type", Object("gsm"))])],
    ] {
        assert!(nm_choice(OWNER, &[entry(FIRST, sections)], OWNER).is_err());
    }
    let irrelevant = Connection {
        sections: &[("connection", &[("type", Text("wifi"))])],
        rechecked: None,
        ..row
    };
    assert_eq!(
        nm_choice(OWNER, &[irrelevant], OWNER).unwrap().selected(),
        None
    );
    assert_eq!(version_id(&[("VersionId", U64(9))]), Ok(9));
    assert_eq!(version_id(&[("VersionId", U32(9))]), Err(Error::Protocol));
}

#[test]
fn quiet_coalescing_periodic_reads_and_manual_file_edges() {
    let mut state = Settings::new(Setting::Text("1\n"));
    let first = state.poll(B, 1, 0, true).unwrap().unwrap();
    state.changed(S);
    state.changed(2 * S);
    assert_eq!(state.deadline_ns(), Some(2_500_000_000));
    assert_eq!(state.poll(B, 2, 3 * S, true), Ok(None));
    let choice = choices(Slot::One);
    assert_eq!(
        state.complete(first, 3 * S, Ok(choice), Setting::Text("2")),
        Ok(None)
    );
    let second = state.poll(B, 2, 3 * S, true).unwrap().unwrap();
    assert_eq!(
        state.complete(first, 3 * S, Ok(choice), Setting::Text("1")),
        Err(Error::Stale)
    );
    assert_eq!(
        state.complete(second, 3 * S, Ok(choices(Slot::Two)), Setting::Text("2")),
        Ok(None)
    );
    assert_eq!(state.derived(), Some(Slot::Two));
    assert_eq!(state.poll(B, 3, 33 * S - 1, true), Ok(None));
    let third = state.poll(B, 3, 33 * S, true).unwrap().unwrap();
    assert_eq!(
        state.complete(third, 38 * S, Ok(choice), Setting::Missing),
        Err(Error::Timeout)
    );
    assert_eq!(state.enabled(), [None, Some(true)]);
    state.owner_changed();
    assert_eq!(state.reconnect_target(Slot::Two).unwrap().path, None);
    assert!(state.poll(B, 4, 38 * S, true).unwrap().is_some());
}

#[test]
fn a_store_must_be_confirmed_and_cannot_replay_unknown() {
    let mut state = Settings::new(Setting::Missing);
    let op = state.poll(B, 1, 0, true).unwrap().unwrap();
    let store = state
        .complete(op, 0, Ok(choices(Slot::One)), Setting::Missing)
        .unwrap()
        .unwrap();
    assert_eq!(state.derived(), None);
    state.stored(op, Outcome::Unknown).unwrap();
    assert_eq!(state.uncertain(), Some(store));
    assert_eq!(state.poll(B, 2, 31 * S, true), Ok(None));
    assert_eq!(
        state.reconciled(op, Setting::Invalid),
        Err(Error::WrongState)
    );
    state.reconciled(op, Setting::Text("1")).unwrap();
    assert_eq!(state.derived(), Some(Slot::One));
    let op = state.poll(B, 2, 32 * S, true).unwrap().unwrap();
    let store = state
        .complete(op, 32 * S, Ok(choices(Slot::Two)), Setting::Text("1"))
        .unwrap()
        .unwrap();
    state.interrupt(B);
    assert_eq!(state.stored(op, Outcome::Confirmed), Err(Error::Stale));
    assert_eq!(state.uncertain(), Some(store));
    state.reconciled(op, Setting::Text("1")).unwrap();
    assert_eq!(state.derived(), Some(Slot::One));
}

#[test]
fn peer_unknown_or_still_cleaning_is_busy() {
    let root = [(
        "Devices",
        Paths(&["/org/freedesktop/NetworkManager/Devices/9"]),
    )];
    assert!(!peer_idle(Slot::Two, &root, &[]));
    for (state, idle) in [
        (0, true),
        (39, true),
        (40, false),
        (80, false),
        (120, false),
        (121, true),
    ] {
        let props = [("Udi", Text(MODEMS[1])), ("State", U32(state))];
        let devices = [Device {
            path: "/org/freedesktop/NetworkManager/Devices/9",
            props: &props,
            modem: &[],
        }];
        assert_eq!(peer_idle(Slot::Two, &root, &devices), idle);
        assert!(peer_idle(Slot::One, &root, &devices));
    }
}

#[test]
fn retiring_either_line_cancels_the_shared_walk_and_invalidates_its_cache() {
    let mut state = Settings::new(Setting::Text("2"));
    let peer = Binding {
        slot: Slot::Two,
        generation: 11,
    };
    let polling = Binding {
        slot: Slot::One,
        generation: 10,
    };
    let file = Setting::Text("2");
    let op = state.poll(polling, 1, 0, true).unwrap().unwrap();
    state.complete(op, 0, Ok(choices(Slot::Two)), file).unwrap();
    assert_eq!(state.reconnect_target(Slot::Two).unwrap().path, Some(FIRST));
    let pending = state.poll(polling, 2, 31 * S, true).unwrap().unwrap();
    state.interrupt(peer);
    assert_eq!(state.reconnect_target(Slot::Two).unwrap().path, None);
    assert_eq!(state.enabled()[1], None);
    assert_eq!(
        state.complete(pending, 31 * S, Ok(choices(Slot::Two)), file),
        Err(Error::Stale)
    );
    let fresh = state.poll(polling, 3, 31 * S, true).unwrap().unwrap();
    state.interrupt(peer);
    state
        .complete(fresh, 31 * S, Ok(choices(Slot::One)), file)
        .unwrap();
    assert_eq!(state.reconnect_target(Slot::One).unwrap().path, Some(FIRST));
}

#[test]
fn retiring_selected_peer_during_store_holds_the_original_token() {
    let mut state = Settings::new(Setting::Text("1"));
    let poll = Binding {
        slot: Slot::One,
        generation: 4,
    };
    let op = state.poll(poll, 1, 0, true).unwrap().unwrap();
    let action = state
        .complete(op, 0, Ok(choices(Slot::Two)), Setting::Text("1"))
        .unwrap()
        .unwrap();
    state.interrupt(Binding {
        slot: Slot::Two,
        generation: 1,
    });
    assert_eq!(state.uncertain(), Some(action));
    assert_eq!(state.stored(op, Outcome::Confirmed), Err(Error::Stale));
}

/// GNOME Settings gives the chosen data profile metric 1040 and the others
/// 1050. After the data moved, the chosen one is activated, also when
/// another enabled profile of the same SIM sorts before it.
#[test]
fn the_chosen_profile_is_the_target_before_an_earlier_enabled_one() {
    let low: Sections<'_> = &[
        (
            "connection",
            &[("type", Text("gsm")), ("interface-name", Text(PORTS[1]))],
        ),
        ("gsm", &[("device-id", Text(DEVICE_IDS[1]))]),
        (
            "ipv4",
            &[("method", Text("auto")), ("route-metric", I64(1050))],
        ),
    ];
    let high: Sections<'_> = &[
        low[0],
        low[1],
        (
            "ipv4",
            &[("method", Text("auto")), ("route-metric", I64(1040))],
        ),
    ];
    // FIRST (".../12") sorts before SECOND (".../2").
    let list = [entry(SECOND, high), entry(FIRST, low)];
    let choice = nm_choice(OWNER, &list, OWNER).unwrap();
    assert_eq!(choice.selected(), Some(Slot::Two));
    assert_eq!(choice.paths(), [None, Some(SECOND)]);
    // Without a chosen one the first enabled profile stays the target.
    let list = [entry(SECOND, low), entry(FIRST, low)];
    assert_eq!(
        nm_choice(OWNER, &list, OWNER).unwrap().paths(),
        [None, Some(FIRST)]
    );
}

#[test]
fn only_a_watched_stable_explicit_choice_can_delay_the_fallback() {
    let file = Setting::Text("1");
    let choice = choices(Slot::One);
    for watched in [false, true] {
        let mut state = if watched {
            Settings::watched(file)
        } else {
            Settings::new(file)
        };
        let mut at = 0;
        let mut reads = 0;
        while at < 600 * S {
            reads += 1;
            let op = state.poll(B, reads, at, true).unwrap().unwrap();
            assert_eq!(state.complete(op, at, Ok(choice), file), Ok(None));
            at = state.deadline_ns().unwrap();
        }
        // 0, 30 and 330 seconds when watched. 0, 30, ... 570 otherwise.
        assert_eq!(reads, if watched { 3 } else { 20 });
        if !watched {
            continue;
        }
        let now = 590 * S;
        state.changed(now);
        assert!(state.unsettled());
        let next = now + S + S / 2;
        assert_eq!(state.deadline_ns(), Some(next));
        let op = state.poll(B, reads + 1, next, true).unwrap().unwrap();
        assert_eq!(state.complete(op, next, Ok(choice), file), Ok(None));
        // Even a same-value edit breaks the pair of observations.
        assert_eq!(state.deadline_ns(), Some(next + 30 * S));
    }
}

#[test]
fn loss_timeout_version_change_and_ambiguity_do_not_extend_the_read_interval() {
    let file = Setting::Text("1");
    let good = choices(Slot::One);
    for case in 0..8 {
        let mut state = Settings::watched(file);
        for i in [0, 1] {
            let at = i * 30 * S;
            let op = state.poll(B, i + 1, at, true).unwrap().unwrap();
            assert_eq!(state.complete(op, at, Ok(good), file), Ok(None));
        }
        assert_eq!(state.deadline_ns(), Some(330 * S));
        let mut when = 330 * S;
        match case {
            0 => {
                state.owner_changed();
                when = 40 * S;
            }
            1 => {
                state.interrupt(Binding {
                    slot: Slot::Two,
                    generation: 1,
                });
                when = 40 * S;
            }
            _ => {}
        }
        let op = state.poll(B, 3, when, true).unwrap().unwrap();
        let con = [
            (
                "connection",
                &[("type", Text("gsm")), ("interface-name", Text(PORTS[0]))][..],
            ),
            ("gsm", &[("device-id", Text(DEVICE_IDS[0]))][..]),
            (
                "ipv4",
                &[("method", Text("auto")), ("route-metric", I64(1040))][..],
            ),
        ];
        let result = match case {
            2 => Err(Error::Protocol),
            3 => nm_choice(OWNER, &[entry(FIRST, &con), entry(SECOND, &con)], OWNER),
            4 => nm_choice(
                OWNER,
                &[Connection {
                    version: 3,
                    rechecked: Some(3),
                    ..entry(FIRST, &con)
                }],
                OWNER,
            ),
            5 => nm_choice(OWNER, &[entry(SECOND, &con)], OWNER),
            _ => Ok(good),
        };
        let at = if case == 6 {
            when + READ_BUDGET_NS
        } else {
            when
        };
        let observed = if case == 7 { Setting::Missing } else { file };
        let moved = state.complete(op, at, result, observed);
        assert_eq!(moved.is_err(), matches!(case, 2 | 6));
        assert_eq!(state.deadline_ns(), Some(when + 30 * S), "case {case}");
    }
}

#[test]
fn the_chosen_sim_bound_profile_survives_restart_without_overriding_home_only() {
    // Two enabled profiles on SIM1 as seen after installation. Higher
    // autoconnect priority on the other one is not a roaming permission.
    let con = [
        ("type", Text("gsm")),
        ("uuid", Text("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee")),
        ("autoconnect", Bool(true)),
    ];
    let device = [
        ("device-id", Text(DEVICE_IDS[0])),
        ("home-only", Bool(true)),
    ];
    let card = [("sim-id", Text(SIM_IDS[0])), ("home-only", Bool(false))];
    let modem = Modem {
        device_id: DEVICE_IDS[0],
        sim_id: "",
        sim_operator: "",
        network: "",
    };
    let high = [("method", Text("auto")), ("route-metric", I64(1040))];
    let low = [("method", Text("auto")), ("route-metric", I64(1050))];
    for home_selected in [false, true] {
        let home: Sections<'_> = &[
            ("connection", &con),
            ("gsm", &device),
            ("ipv4", if home_selected { &high } else { &low }),
        ];
        let allowed: Sections<'_> = &[
            ("connection", &con),
            ("gsm", &card),
            ("ipv4", if home_selected { &low } else { &high }),
        ];
        let rows = [entry(FIRST, home), entry(SECOND, allowed)];
        let choice = nm_choice(OWNER, &rows, OWNER).unwrap();
        let file = Setting::Text("1");
        // Fresh process: no in-memory profile, one persisted SIM preference.
        let mut settings = Settings::watched(file);
        let op = settings.poll(B, 1, S, true).unwrap().unwrap();
        assert_eq!(settings.complete(op, S, Ok(choice), file), Ok(None));
        let target = settings.reconnect_target(Slot::One).unwrap().path.unwrap();
        let selected = rows[usize::from(!home_selected)];
        assert_eq!(target, selected.path);
        assert!(profile(selected, modem, Slot::One, true, false, true)
            .unwrap()
            .is_some());
        assert_eq!(
            profile(selected, modem, Slot::One, true, true, true)
                .unwrap()
                .is_some(),
            !home_selected
        );
    }
}

#[test]
fn only_a_watched_periodic_survey_yields_to_an_open_edit_window() {
    let file = Setting::Text("1");
    for watched in [true, false] {
        let mut s = if watched {
            Settings::watched(file)
        } else {
            Settings::new(file)
        };
        let op = s.poll(B, 1, 0, true).unwrap().unwrap();
        s.complete(op, 0, Ok(choices(Slot::One)), file).unwrap();
        s.changed(29 * S);
        s.changed(30 * S);
        let due = if watched { 30 * S + S / 2 } else { 30 * S };
        assert_eq!(s.deadline_ns(), Some(due));
        assert_eq!(s.poll(B, 2, due - 1, true), Ok(None));
        let op = s.poll(B, 2, due, true).unwrap().unwrap();
        s.owner_changed();
        assert_eq!(
            s.complete(op, due, Ok(choices(Slot::Two)), file),
            Err(Error::Stale)
        );
        s.changed(due);
        assert_eq!(s.deadline_ns(), Some(0));
        assert!(s.poll(B, 3, due, true).unwrap().is_some());
    }

    let mut s = Settings::watched(file);
    s.changed(0);
    assert_eq!(s.deadline_ns(), Some(0));
    assert!(s.poll(B, 1, 0, true).unwrap().is_some());
    s.owner_changed();
    let op = s.poll(B, 2, S, true).unwrap().unwrap();
    let expires = s.deadline_ns().unwrap();
    s.changed(expires - 1);
    assert_eq!(s.deadline_ns(), Some(expires));
    assert_eq!(s.poll(B, 3, expires, true), Ok(None));
    assert_eq!(
        s.complete(op, expires, Ok(choices(Slot::Two)), file),
        Err(Error::Stale)
    );
    assert_eq!(s.deadline_ns(), Some(expires - 1 + S + S / 2));
}

fn paired_choice(selected: Slot, other_path: &'static str) -> Choice<'static> {
    const ONE: Sections<'static> = &[
        ("connection", &[("type", Text("gsm"))]),
        ("gsm", &[("device-id", Text(DEVICE_IDS[0]))]),
        (
            "ipv4",
            &[("method", Text("auto")), ("route-metric", I64(1040))],
        ),
    ];
    const TWO: Sections<'static> = &[
        ("connection", &[("type", Text("gsm"))]),
        ("gsm", &[("device-id", Text(DEVICE_IDS[1]))]),
        (
            "ipv4",
            &[("method", Text("auto")), ("route-metric", I64(1040))],
        ),
    ];
    // Both sides of a completed Settings edit have explicit metrics.
    const LOW: Properties<'static> = &[("method", Text("auto")), ("route-metric", I64(1050))];
    const LOW_ONE: Sections<'static> = &[ONE[0], ONE[1], ("ipv4", LOW)];
    const LOW_TWO: Sections<'static> = &[TWO[0], TWO[1], ("ipv4", LOW)];
    let rows = match selected {
        Slot::One => [entry(FIRST, ONE), entry(other_path, LOW_TWO)],
        Slot::Two => [entry(FIRST, LOW_ONE), entry(other_path, TWO)],
    };
    nm_choice(OWNER, &rows, OWNER).unwrap()
}

fn stable(from: Slot, watched: bool) -> (Settings, Binding, Setting<'static>) {
    let file = if from == Slot::One {
        Setting::Text("1")
    } else {
        Setting::Text("2")
    };
    let mut s = if watched {
        Settings::watched(file)
    } else {
        Settings::new(file)
    };
    let binding = Binding { slot: from, ..B };
    let op = s.poll(binding, 1, 0, true).unwrap().unwrap();
    assert_eq!(
        s.complete(op, 0, Ok(paired_choice(from, SECOND)), file),
        Ok(None)
    );
    (s, binding, file)
}

const UPDATED_AT: u64 = S + 18_000_000;
const COALESCED: u64 = S + S + S / 2;

#[test]
fn paired_updates_start_only_the_full_walk_and_keep_a_single_store_in_both_directions() {
    for from in Slot::ALL {
        let to = Slot::ALL[1 - from as usize];
        for (one, two) in [(FIRST, SECOND), (SECOND, FIRST)] {
            let (mut s, b, file) = stable(from, true);
            let lane = State::default();
            assert_eq!(s.edit_state(Some(one)), "stable");
            assert_eq!(s.edit_state(Some(THIRD)), "unmatched");
            assert_eq!(s.edit_state(None), "indirect");
            lane.settings_updated(&mut s, S, Some(one));
            assert_eq!(s.edit_state(Some(one)), "first");
            assert_eq!(s.paired_deadline_ns(), None);
            assert_eq!(s.deadline_ns(), Some(COALESCED));
            lane.settings_updated(&mut s, UPDATED_AT, Some(two));
            assert_eq!(s.edit_state(Some(two)), "ready");
            assert_eq!(s.paired_deadline_ns(), Some(UPDATED_AT));
            assert_eq!(s.deadline_ns(), Some(UPDATED_AT));
            assert_eq!(s.derived(), Some(from));
            let op = s.poll(b, 2, UPDATED_AT, true).unwrap().unwrap();
            assert_eq!(s.paired_deadline_ns(), None);
            assert!(s.unsettled());
            assert_eq!(s.derived(), Some(from));
            let result = Ok(paired_choice(to, SECOND));
            let store = s
                .complete(op, UPDATED_AT + 1, result, file)
                .unwrap()
                .unwrap();
            assert_eq!(store.selected, to);
            assert_eq!(s.derived(), Some(from));
            assert_eq!(s.deadline_ns(), None);
            s.stored(op, Outcome::Confirmed).unwrap();
            assert_eq!(s.derived(), Some(to));
            assert_eq!(s.poll(b, 3, COALESCED, true), Ok(None));
        }
    }
}

#[test]
fn partial_unwatched_duplicate_or_other_updates_preserve_the_first_deadline() {
    for (watched, a, b, extra) in [
        (false, Some(FIRST), Some(SECOND), false),
        (true, Some(FIRST), Some(FIRST), false),
        (true, Some(FIRST), Some(THIRD), false),
        (true, None, Some(SECOND), false),
        (true, Some(FIRST), None, false),
        (true, Some(FIRST), Some(SECOND), true),
    ] {
        let (mut s, binding, _) = stable(Slot::One, watched);
        s.changed_profile(S, a);
        s.changed_profile(UPDATED_AT, b);
        if extra {
            s.changed(UPDATED_AT + 1);
        }
        assert_eq!(s.deadline_ns(), Some(COALESCED));
        assert_eq!(s.paired_deadline_ns(), None);
        assert_eq!(s.poll(binding, 2, COALESCED - 1, true), Ok(None));
    }
    for late in [COALESCED, COALESCED + 1, u64::MAX] {
        let (mut s, _, _) = stable(Slot::Two, true);
        s.changed_profile(S, Some(SECOND));
        s.changed_profile(late, Some(FIRST));
        assert_eq!(s.paired_deadline_ns(), None);
        assert_eq!(s.deadline_ns(), Some(COALESCED));
    }
}

#[test]
fn inconclusive_paired_walk_preserves_fallback_and_never_uses_an_old_owner() {
    for case in [
        "error",
        "unchanged",
        "missing",
        "changed",
        "file",
        "third",
        "retired",
        "owner",
        "unknown",
    ] {
        let (mut s, binding, file) = stable(Slot::One, true);
        s.changed_profile(S, Some(SECOND));
        s.changed_profile(UPDATED_AT, Some(FIRST));
        let op = s.poll(binding, 2, UPDATED_AT, true).unwrap().unwrap();
        let choice = Ok(paired_choice(Slot::Two, SECOND));
        let now = UPDATED_AT + 1;
        if case == "unknown" {
            s.complete(op, now, choice, file).unwrap().unwrap();
            s.stored(op, Outcome::Unknown).unwrap();
            assert_eq!(s.uncertain().unwrap().op, op);
            assert_eq!(s.deadline_ns(), None);
            assert_eq!(s.poll(binding, 3, 60 * S, true), Ok(None));
            continue;
        }
        if case == "retired" || case == "owner" {
            if case == "owner" {
                s.owner_changed();
            } else {
                s.interrupt(Binding {
                    slot: Slot::Two,
                    ..binding
                });
            }
            assert_eq!(s.complete(op, now, choice, file), Err(Error::Stale));
            assert_eq!(s.deadline_ns(), Some(0));
            continue;
        }
        let result = match case {
            "error" => s.complete(op, now, Err(Error::Stale), file),
            "unchanged" => s.complete(op, now, Ok(paired_choice(Slot::One, SECOND)), file),
            "missing" => s.complete(op, now, Ok(choices(Slot::Two)), file),
            "changed" => s.complete(op, now, Ok(paired_choice(Slot::Two, THIRD)), file),
            "file" => s.complete(op, now, choice, Setting::Missing),
            "third" => {
                s.changed(now);
                s.complete(op, now, choice, file)
            }
            _ => unreachable!(),
        };
        assert_eq!(
            result,
            if case == "error" {
                Err(Error::Stale)
            } else {
                Ok(None)
            }
        );
        assert_eq!(s.deadline_ns(), Some(COALESCED), "{case}");
        assert_eq!(s.derived(), Some(Slot::One));
        let retry = s.poll(binding, 3, COALESCED, true).unwrap().unwrap();
        assert_eq!(
            s.complete(retry, COALESCED, choice, file)
                .unwrap()
                .unwrap()
                .selected,
            Slot::Two
        );
    }
}

#[test]
fn the_early_survey_cannot_outlive_a_timeout_or_lose_the_regular_read() {
    let (mut s, b, file) = stable(Slot::One, true);
    s.changed_profile(S, Some(FIRST));
    s.changed_profile(UPDATED_AT, Some(SECOND));
    let early = s.poll(b, 2, UPDATED_AT, true).unwrap().unwrap();
    let timeout = UPDATED_AT + READ_BUDGET_NS;
    assert_eq!(s.deadline_ns(), Some(timeout));
    assert_eq!(s.poll(b, 3, COALESCED.min(timeout - 1), true), Ok(None));
    let op = s.poll(b, 3, timeout.max(COALESCED), true).unwrap().unwrap();
    let choice = Ok(paired_choice(Slot::Two, SECOND));
    assert_eq!(s.complete(early, timeout, choice, file), Err(Error::Stale));
    assert_eq!(
        s.complete(op, timeout.max(COALESCED), choice, file)
            .unwrap()
            .unwrap()
            .selected,
        Slot::Two
    );
}

#[test]
fn confirmed_edit_can_advance_only_a_distinct_watched_pair_before_fallback() {
    for case in [
        "return",
        "periodic",
        "rejected",
        "unknown",
        "edited",
        "single",
        "duplicate",
        "foreign",
        "ambiguous",
        "owner",
        "retired",
    ] {
        let (mut s, from, file) = stable(Slot::One, true);
        let to = Binding {
            slot: Slot::Two,
            ..B
        };
        s.changed_profile(S, Some(FIRST));
        s.changed_profile(UPDATED_AT, Some(SECOND));
        let op = s.poll(from, 2, UPDATED_AT, true).unwrap().unwrap();
        let choice = Ok(paired_choice(Slot::Two, SECOND));
        s.complete(op, UPDATED_AT, choice, file).unwrap().unwrap();
        if case == "edited" {
            s.changed(UPDATED_AT + 1);
        }
        let outcome = match case {
            "unknown" => Outcome::Unknown,
            "rejected" => Outcome::Rejected,
            _ => Outcome::Confirmed,
        };
        s.stored(op, outcome).unwrap();
        let selected = Setting::Text("2");
        if case == "periodic" {
            // A confirmed change must not count as a second clean survey.
            let at = UPDATED_AT + 30 * S;
            assert_eq!(s.deadline_ns(), Some(at));
            let read = s.poll(to, 3, at, true).unwrap().unwrap();
            assert_eq!(s.complete(read, at, choice, selected), Ok(None));
            assert_eq!(s.deadline_ns(), Some(at + 30 * S));
            continue;
        }
        match case {
            "retired" => s.interrupt(from),
            "owner" => s.owner_changed(),
            _ => {}
        }
        let at = 2 * S;
        let due = at + S + S / 2;
        s.changed_profile(at, Some(SECOND));
        if case != "single" {
            let path = match case {
                "duplicate" => SECOND,
                "foreign" => THIRD,
                _ => FIRST,
            };
            s.changed_profile(at + 1, Some(path));
        }
        match case {
            "unknown" => {
                assert_eq!(s.uncertain().unwrap().op, op);
                assert_eq!(s.deadline_ns(), None);
            }
            "retired" | "owner" => {
                assert_eq!(s.deadline_ns(), Some(0));
                assert_eq!(s.reconnect_target(from.slot).unwrap().path, None);
            }
            "edited" => assert_eq!(s.deadline_ns(), Some(UPDATED_AT + 1 + S + S / 2)),
            "return" | "ambiguous" => {
                let read = s.poll(to, 3, at + 1, true).unwrap().unwrap();
                let result = if case == "return" {
                    Ok(paired_choice(Slot::One, SECOND))
                } else {
                    Ok(choices(Slot::One))
                };
                let store = s.complete(read, at + 2, result, selected).unwrap();
                assert_eq!(store.is_some(), case == "return");
                assert_eq!(s.derived(), Some(Slot::Two));
                assert_eq!(s.deadline_ns(), (case == "ambiguous").then_some(due));
            }
            _ => assert_eq!(s.deadline_ns(), Some(due), "{case}"),
        }
    }
}

const THREE: [&str; 3] = [FIRST, SECOND, THIRD];

// FIRST is another auto profile for SIM1. After its ordinary profile
// drops to 1050, FIRST sorts first, even though it was not edited.
fn metric_walk(
    settings: &mut Settings,
    op: Operation,
    at: u64,
    file: Setting<'_>,
    high: usize,
    versions: [u64; 3],
    case: &str,
) -> Result<Option<Store>, Error> {
    let ids = [SIM_IDS[0], SIM_IDS[0], SIM_IDS[1]];
    let rows = [0, 1, 2];
    let con = rows.map(|i| {
        [
            ("type", Text("gsm")),
            (
                "autoconnect",
                Bool(!(case.starts_with("manual") && i == high)),
            ),
        ]
    });
    let gsm = rows.map(|i| {
        [(
            "sim-id",
            Text(if case == "rebound" && i == 0 {
                SIM_IDS[1]
            } else {
                ids[i]
            }),
        )]
    });
    let ip = rows.map(|i| {
        [
            ("method", Text("auto")),
            (
                "route-metric",
                I64(if i == high || case == "tie" && i == 0 {
                    1040
                } else {
                    1050
                }),
            ),
        ]
    });
    let fields = rows.map(|i| {
        [
            ("connection", &con[i][..]),
            ("gsm", &gsm[i][..]),
            ("ipv4", &ip[i][..]),
        ]
    });
    let entries = rows.map(|i| Connection {
        path: if case == "replaced" && i == 0 {
            "/org/freedesktop/NetworkManager/Settings/14"
        } else {
            THREE[i]
        },
        version: versions[i],
        rechecked: Some(versions[i] + u64::from(case == "drift" && i == 0)),
        sections: &fields[i],
    });
    if case.starts_with("manual") {
        assert!(nm_choice(OWNER, &entries, OWNER)
            .unwrap()
            .unique_high()
            .is_none());
    }
    settings.complete_profiles(op, at, file, OWNER, &entries, OWNER)
}

#[test]
fn the_two_edited_profiles_must_exchange_1040_with_the_third_1050_untouched() {
    for (old, new) in [(2, 1), (1, 2), (2, 0), (0, 2)] {
        for order in [[old, new], [new, old]] {
            let from = if old == 2 { Slot::Two } else { Slot::One };
            let to = Slot::ALL[1 - from as usize];
            let file = Setting::Text(if from == Slot::One { "1" } else { "2" });
            let binding = Binding { slot: from, ..B };
            let mut s = Settings::watched(file);
            let initial = s.poll(binding, 1, 0, true).unwrap().unwrap();
            let mut versions = [11, 2, 7];
            assert_eq!(
                metric_walk(&mut s, initial, 0, file, old, versions, ""),
                Ok(None)
            );
            for (at, i) in [S, UPDATED_AT].into_iter().zip(order) {
                s.changed_profile(at, Some(THREE[i]));
                versions[i] += 1;
            }
            assert_eq!(s.deadline_ns(), Some(UPDATED_AT));
            let op = s.poll(binding, 2, UPDATED_AT, true).unwrap().unwrap();
            let store = metric_walk(&mut s, op, UPDATED_AT, file, new, versions, "")
                .unwrap()
                .unwrap();
            assert_eq!(store, Store { op, selected: to });
            assert_eq!(s.derived(), Some(from));
            assert_eq!(s.reconnect_target(to).unwrap().path, Some(THREE[new]));
            s.stored(op, Outcome::Confirmed).unwrap();
            assert_eq!(s.derived(), Some(to));
            assert_eq!(s.poll(binding, 3, COALESCED, true), Ok(None));
            assert_eq!(s.stored(op, Outcome::Confirmed), Err(Error::Stale));
        }
    }
}

#[test]
fn no_early_store_on_extra_changes_wrong_profile_or_stale_versions() {
    for case in [
        "manual",
        "manual-alias",
        "tie",
        "other",
        "wrong",
        "drift",
        "rebound",
        "replaced",
        "old",
        "new",
        "backwards",
        "extra-edit",
        "duplicate",
        "same-slot",
        "owner",
        "retire",
    ] {
        let binding = Binding {
            slot: Slot::Two,
            ..B
        };
        let file = Setting::Text("2");
        let mut s = Settings::watched(file);
        let initial = s.poll(binding, 1, 0, true).unwrap().unwrap();
        assert_eq!(
            metric_walk(&mut s, initial, 0, file, 2, [11, 2, 7], ""),
            Ok(None)
        );
        s.changed_profile(S, Some(if case == "same-slot" { FIRST } else { THIRD }));
        s.changed_profile(
            UPDATED_AT,
            Some(match case {
                "duplicate" => THIRD,
                "manual-alias" => FIRST,
                _ => SECOND,
            }),
        );
        if matches!(case, "duplicate" | "same-slot") {
            assert_eq!(s.deadline_ns(), Some(COALESCED));
            assert_eq!(s.poll(binding, 2, UPDATED_AT, true), Ok(None));
            continue;
        }
        let op = s.poll(binding, 2, UPDATED_AT, true).unwrap().unwrap();
        let mut versions = [11, 3, 8];
        match case {
            "manual-alias" => versions = [12, 2, 8],
            "other" => versions[0] += 1,
            "old" => versions[2] = 7,
            "new" => versions[1] = 2,
            "backwards" => versions[1] = 1,
            "extra-edit" => s.changed_profile(UPDATED_AT, Some(FIRST)),
            "owner" => s.owner_changed(),
            "retire" => s.interrupt(B),
            _ => (),
        }
        let result = metric_walk(
            &mut s,
            op,
            UPDATED_AT,
            file,
            usize::from(!matches!(case, "wrong" | "manual-alias")),
            versions,
            case,
        );
        assert!(
            matches!(result, Err(Error::Stale | Error::Protocol) | Ok(None)),
            "{case}"
        );
        assert_eq!(s.derived(), Some(Slot::Two));
        if !matches!(case, "owner" | "retire") {
            assert_eq!(s.deadline_ns(), Some(COALESCED), "{case}");
            if case.starts_with("manual") {
                // A manual profile can still indicate the preferred SIM.
                // Neither the early read nor fallback can grant its activation.
                let regular = s.poll(binding, 3, COALESCED, true).unwrap().unwrap();
                let high = usize::from(case == "manual");
                let stored = metric_walk(&mut s, regular, COALESCED, file, high, versions, case)
                    .unwrap()
                    .unwrap();
                assert_eq!(stored.selected, Slot::One);
                s.stored(regular, Outcome::Confirmed).unwrap();
                assert_ne!(
                    s.reconnect_target(Slot::One).unwrap().path,
                    Some(THREE[high])
                );
                assert_ne!(s.edit_state(Some(THREE[1 - high])), "persisted");
            }
        }
    }
}

#[test]
fn the_whole_explicit_set_must_be_stable_up_to_the_existing_nm_limit() {
    fn is_copy<T: Copy>() {}
    is_copy::<Choice<'_>>();
    const LOW: &[(&str, Value<'_>)] = &[("method", Text("auto")), ("route-metric", I64(1050))];
    const HIGH: &[(&str, Value<'_>)] = &[("method", Text("auto")), ("route-metric", I64(1040))];
    for count in [2, 3, 4, 16, 255, 256, 257] {
        let names: Vec<_> = (0..count)
            .map(|i| format!("/org/freedesktop/NetworkManager/Settings/{}", 1000 + i))
            .collect();
        let con = [("type", Text("gsm"))];
        let ids = SIM_IDS.map(|s| [("sim-id", Text(s))]);
        let mut rows = Vec::new();
        for gsm in &ids {
            for metric in [LOW, HIGH, &[]] {
                rows.push([
                    ("connection", &con[..]),
                    ("gsm", &gsm[..]),
                    ("ipv4", metric),
                ]);
            }
        }
        let old = count - 2;
        let new = count - 1;
        let from = Slot::ALL[old % 2];
        let binding = Binding { slot: from, ..B };
        let file = Setting::Text(if from == Slot::One { "1" } else { "2" });
        for variant in ["switch", "stale-spare", "implicit"] {
            if count == 2 && variant == "stale-spare" {
                continue;
            }
            let mut list: Vec<_> = names
                .iter()
                .enumerate()
                .map(|(i, path)| {
                    let metric = if i == old {
                        1
                    } else if variant == "implicit" && (i == 0 || count == 2) {
                        2
                    } else {
                        0
                    };
                    entry(path, &rows[3 * (i % 2) + metric])
                })
                .collect();
            let mut s = Settings::watched(file);
            let initial = s.poll(binding, 1, 0, true).unwrap().unwrap();
            let first = s.complete_profiles(initial, 0, file, OWNER, &list, OWNER);
            if count > 256 {
                assert!(first.is_err());
                continue;
            }
            if variant == "implicit" {
                assert_eq!(first, Err(Error::Protocol));
            } else {
                assert_eq!(first, Ok(None));
            }
            s.changed_profile(S, Some(&names[old]));
            s.changed_profile(UPDATED_AT, Some(&names[new]));
            // No early commit from an incomplete snapshot, even with
            // just two profiles. Verify a fresh complete walk can recover.
            let at = if variant == "implicit" {
                assert_eq!(s.deadline_ns(), Some(COALESCED));
                assert_eq!(s.poll(binding, 2, UPDATED_AT, true), Ok(None));
                if count > 2 {
                    list[0].sections = &rows[0];
                    list[0].version += 1;
                    list[0].rechecked = Some(list[0].version);
                }
                COALESCED
            } else {
                UPDATED_AT
            };
            let op = s.poll(binding, 3, at, true).unwrap().unwrap();
            for i in [old, new] {
                let metric = usize::from(i == new);
                list[i].sections = &rows[3 * (i % 2) + metric];
                if count > 2 {
                    list[i].version += 1;
                    list[i].rechecked = Some(list[i].version);
                }
            }
            if variant == "stale-spare" {
                list[0].version += 1;
                list[0].rechecked = Some(list[0].version);
            }
            list.reverse();
            let stored = s
                .complete_profiles(op, at, file, OWNER, &list, OWNER)
                .unwrap();
            if variant == "stale-spare" {
                assert!(stored.is_none());
                assert_eq!(s.deadline_ns(), Some(COALESCED));
            } else {
                assert_eq!(
                    stored,
                    Some(Store {
                        op,
                        selected: Slot::ALL[new % 2]
                    })
                );
            }
        }
    }
}
