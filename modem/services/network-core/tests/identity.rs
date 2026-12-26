use a22x_network_core::{
    nm::{self, Connection, Modem, Sections, Value::*},
    *,
};

const PATH: &str = "/org/freedesktop/NetworkManager/Settings/8";
const UUID: &str = "00000000-0000-0000-0000-000000000033";
const OWNER: &str = ":1.9";

fn modem(slot: Slot) -> Modem<'static> {
    Modem {
        device_id: DEVICE_IDS[slot as usize],
        sim_id: "",
        sim_operator: "",
        network: "",
    }
}

fn entry<'a>(sections: Sections<'a>) -> Connection<'a> {
    Connection {
        path: PATH,
        version: 4,
        rechecked: Some(4),
        sections,
    }
}

/// Every present name votes for its slot. A port alone does not bind.
fn elected(device: &str, port: &str, id: &str) -> Option<Slot> {
    let vote = |name: &str, names: [&str; 2]| match name {
        "" => Ok(None),
        n if n == names[0] => Ok(Some(Slot::One)),
        n if n == names[1] => Ok(Some(Slot::Two)),
        _ => Err(()),
    };
    let device = vote(device, ["a22x-modem", "a22x-slot2"]).ok()?;
    let id = vote(id, ["a22x-slot1", "a22x-slot2"]).ok()?;
    let port = vote(port, ["a22x-sim1", "a22x-sim2"]).ok()?;
    let slot = device.or(id)?;
    [device, id, port]
        .into_iter()
        .flatten()
        .all(|other| other == slot)
        .then_some(slot)
}

#[test]
fn enumeration_and_activation_accept_only_agreeing_names() {
    let mut matched = 0;
    for device in ["", DEVICE_IDS[0], DEVICE_IDS[1], "unknown", "A22X-MODEM"] {
        for port in ["", PORTS[0], PORTS[1], IFACE, "unknown", "a22x-sim1 "] {
            for id in ["", "a22x-slot1", "a22x-slot2", "foreign"] {
                let expected = elected(device, port, id);
                assert_eq!(profile_slot(device, port, id), expected);
                let sections: Sections<'_> = &[
                    (
                        "connection",
                        &[
                            ("type", Text("gsm")),
                            ("uuid", Text(UUID)),
                            ("interface-name", Text(port)),
                        ],
                    ),
                    ("gsm", &[("device-id", Text(device)), ("sim-id", Text(id))]),
                    (
                        "ipv4",
                        &[("method", Text("auto")), ("route-metric", I64(1040))],
                    ),
                ];
                let profile = entry(sections);
                let choice = nm_choice(OWNER, &[profile], OWNER).unwrap();
                assert_eq!(choice.selected(), expected);
                for slot in Slot::ALL {
                    let k = slot as usize;
                    let valid = Some(slot) == expected;
                    assert_eq!(choice.paths()[k], valid.then_some(PATH));
                    assert_eq!(choice.enabled()[k], valid.then_some(true));
                    for mandatory in [false, true] {
                        let found = nm::profile(profile, modem(slot), slot, true, false, mandatory)
                            .unwrap();
                        assert_eq!(found.is_some_and(|p| p.enabled && p.pinned), valid);
                    }
                    matched += usize::from(valid);
                }
            }
        }
    }
    // Two slots, six agreeing spellings, each checked in both port modes.
    assert_eq!(matched, 2 * 6);
}

#[test]
fn boot_rejects_mismatched_public_identities() {
    let sections: Sections<'_> = &[
        (
            "connection",
            &[
                ("type", Text("gsm")),
                ("uuid", Text(UUID)),
                ("interface-name", Text(PORTS[1])),
            ],
        ),
        ("gsm", &[("device-id", Text(DEVICE_IDS[1]))]),
    ];
    let profile = entry(sections);
    let base = modem(Slot::Two);
    for other in [
        modem(Slot::One),
        Modem {
            sim_id: "a22x-slot1",
            ..base
        },
        Modem {
            device_id: "",
            ..base
        },
        Modem {
            sim_id: "foreign",
            ..base
        },
    ] {
        assert!(!other.matches_slot(Slot::Two));
        assert!(nm::profile(profile, other, Slot::Two, true, false, true)
            .unwrap()
            .is_none());
    }
    for sim_id in ["", "a22x-slot2"] {
        let own = Modem { sim_id, ..base };
        assert!(nm::profile(profile, own, Slot::Two, true, false, true)
            .unwrap()
            .is_some());
    }
}

#[test]
fn shared_interface_needs_the_explicit_physical_device() {
    for slot in Slot::ALL {
        let device = DEVICE_IDS[slot as usize];
        let sections: Sections<'_> = &[
            (
                "connection",
                &[
                    ("type", Text("gsm")),
                    ("uuid", Text(UUID)),
                    ("interface-name", Text(IFACE)),
                ],
            ),
            ("gsm", &[("device-id", Text(device))]),
        ];
        let profile = entry(sections);
        assert_eq!(
            nm_choice(OWNER, &[profile], OWNER).unwrap().selected(),
            None
        );
        for requested in Slot::ALL {
            let found =
                nm::profile(profile, modem(requested), requested, false, false, false).unwrap();
            assert_eq!(found.is_some(), requested == slot);
        }
        assert!(nm::profile(profile, modem(slot), slot, false, false, true)
            .unwrap()
            .is_none());
    }
}

#[test]
fn malformed_binding_or_zero_version_cannot_authorize_choice() {
    let con: &[(&str, nm::Value)] = &[("type", Text("gsm")), ("interface-name", Text(PORTS[0]))];
    let gsm: &[(&str, nm::Value)] = &[("device-id", Text(DEVICE_IDS[0]))];
    let sections: Sections<'_> = &[("connection", con), ("gsm", gsm)];
    let bad = Connection {
        version: 0,
        rechecked: Some(0),
        ..entry(sections)
    };
    assert!(nm_choice(OWNER, &[bad], OWNER).is_err());
    for gs in [
        &[("device-id", Object("/"))][..],
        &[gsm[0], gsm[0]],
        &[gsm[0], ("sim-id", Bool(false))],
    ] {
        let fields: Sections<'_> = &[("connection", con), ("gsm", gs)];
        assert!(nm_choice(OWNER, &[entry(fields)], OWNER).is_err());
    }
}
