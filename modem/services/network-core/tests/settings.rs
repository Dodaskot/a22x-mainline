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
        ("ipv4", &[("route-metric", I64(1040))]),
    ];
    const TWO: Sections<'static> = &[
        (
            "connection",
            &[("type", Text("gsm")), ("interface-name", Text(PORTS[1]))],
        ),
        ("gsm", &[("device-id", Text(DEVICE_IDS[1]))]),
        ("ipv4", &[("route-metric", I64(1040))]),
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
        ("ipv4", &[("route-metric", I64(1040))]),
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
        ("ipv4", &[("route-metric", I64(1050))]),
    ];
    let mut list = [entry(SECOND, high), entry(THIRD, off), entry(FIRST, high)];
    let choice = nm_choice(OWNER, &list, OWNER).unwrap();
    assert_eq!(choice.selected(), Some(Slot::Two));
    assert_eq!(choice.enabled(), [Some(false), Some(true)]);
    assert_eq!(choice.paths(), [None, Some(FIRST)]);
    let tied: Sections<'_> = &[off[0], off[1], high[2]];
    list[1].sections = tied;
    assert_eq!(nm_choice(OWNER, &list, OWNER).unwrap().selected(), None);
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
            ("ipv4", &[("route-metric", U32(1040))]),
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
