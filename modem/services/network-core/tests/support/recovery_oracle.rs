//! Machine-readable results from the actual core. Only synthetic fixtures
//! reach this module. The Python oracle checks complete return values.
use super::*;
use crate::{
    nm::{profile, Connection, Profile, Value::*},
    preparation::{preparing, recheck, PrepareRead, StillPreparing},
    snapshot::{snapshot, Policy},
    *,
};
#[path = "mod.rs"]
#[allow(dead_code)]
mod support;
use support::*;

fn row(scope: &str, key: &str, result: Result<String, Error>) {
    let value = result.unwrap_or_else(|e| {
        if e == Error::Rejected {
            "refused"
        } else {
            "incomplete"
        }
        .into()
    });
    println!("NMROW\t{scope}\t{key}\t{value}");
}

fn prof(p: Profile<'_>) -> String {
    format!(
        "{},{},{},{},{}",
        p.path,
        p.uuid,
        p.version,
        u8::from(p.pinned),
        u8::from(p.enabled)
    )
}
fn link(v: Link<'_>) -> String {
    format!("{},{},{},{}", v.owner, v.device, prof(v.profile), v.active)
}
const DEVS: [&str; 4] = ["", DEVICE_IDS[0], DEVICE_IDS[1], "unknown"];
const PORT: [&str; 4] = ["", PORTS[0], PORTS[1], IFACE];
const IDS: [&str; 4] = ["", "a22x-slot1", "a22x-slot2", "unknown"];

fn choice(v: Choice<'_>) -> String {
    let b = |v: Option<bool>| v.map(|x| u8::from(x).to_string()).unwrap_or("-".into());
    let [a, c] = v.enabled().map(b);
    let [p, q] = v.paths().map(|p| p.unwrap_or("-"));
    let name = v
        .selected()
        .map_or_else(|| "-".into(), |s| s.number().to_string());
    format!("{name},{a},{c},{p},{q}")
}

#[test]
fn profiles_and_choice() {
    let mut matched = 0;
    for (d, dev) in DEVS.into_iter().enumerate() {
        for (i, port) in PORT.into_iter().enumerate() {
            for (s, id) in IDS.into_iter().enumerate() {
                for flags in 0..4 {
                    let enabled = flags & 1 != 0;
                    let high = flags & 2 != 0;
                    let con = [
                        ("type", Text("gsm")),
                        ("uuid", Text(UUID)),
                        ("interface-name", Text(port)),
                        ("autoconnect", Bool(enabled)),
                    ];
                    let gsm = [
                        ("device-id", Text(dev)),
                        ("sim-id", Text(id)),
                        ("home-only", Bool(high)),
                    ];
                    let ip = [
                        ("method", Text("auto")),
                        ("route-metric", I64(if high { 1040 } else { 1050 })),
                    ];
                    let entry = Connection {
                        path: PROFILE,
                        version: 2,
                        rechecked: Some(2),
                        sections: &[("connection", &con), ("gsm", &gsm), ("ipv4", &ip)],
                    };
                    let key = format!("{d}.{i}.{s}.{flags}");
                    row(
                        "choice",
                        &key,
                        nm_choice(OWNER, &[entry], OWNER).map(choice),
                    );
                    for slot in Slot::ALL {
                        for roaming in [false, true] {
                            let f = Fixture::new(slot);
                            let got =
                                profile(entry, f.modem(), slot, true, roaming, false).unwrap();
                            let expected =
                                profile_slot(dev, port, id) == Some(slot) && !(roaming && high);
                            assert_eq!(got.is_some(), expected);
                            matched += usize::from(got.is_some());
                            row(
                                "profile",
                                &format!("{}.{key}.{}", slot as usize, u8::from(roaming)),
                                Ok(got.map(prof).unwrap_or("-".into())),
                            );
                        }
                    }
                }
            }
        }
    }
    // Six agreeing spellings per slot, three of four home-only cases, twice.
    assert_eq!(matched, 6 * 12);
}

#[test]
fn profile_restrictions_and_types() {
    for slot in Slot::ALL {
        let i = slot as usize;
        for fault in [
            "default",
            "wifi",
            "uuid",
            "auto",
            "operator",
            "network",
            "both",
            "id",
            "legacy",
            "bad-port",
            "zero",
            "wrong-type",
            "legacy-open",
        ] {
            let per_sim = !fault.starts_with("legacy");
            let mut con = vec![
                ("type", Text(if fault == "wifi" { "wifi" } else { "gsm" })),
                ("uuid", Text(if fault == "uuid" { "bad" } else { UUID })),
                (
                    "interface-name",
                    Text(if per_sim { PORTS[i] } else { IFACE }),
                ),
            ];
            let mut gsm = vec![("device-id", Text(DEVICE_IDS[i]))];
            match fault {
                "auto" => con.push(("autoconnect", U32(1))),
                "operator" => gsm.push(("sim-operator-id", Text("foreign"))),
                "network" => gsm.push(("network-id", Text("foreign"))),
                "both" => {
                    gsm.push(("sim-operator-id", Text("test-home")));
                    gsm.push(("network-id", Text("test-network")));
                }
                "id" => gsm.push(("sim-id", U32(1))),
                "bad-port" => con[2].1 = U32(1),
                "wrong-type" => gsm.push(("home-only", Text("false"))),
                "legacy-open" => gsm.clear(),
                _ => (),
            }
            let entry = Connection {
                path: PROFILE,
                version: if fault == "zero" { 0 } else { 2 },
                rechecked: None,
                sections: &[("connection", &con), ("gsm", &gsm)],
            };
            let got = profile(
                entry,
                Fixture::new(slot).modem(),
                slot,
                per_sim,
                true,
                false,
            );
            row(
                "restrictions",
                &format!("{i}.{fault}"),
                got.map(|p| p.map(prof).unwrap_or("-".into())),
            );
        }
    }
}

const FAULTS: [&str; 20] = [
    "ok",
    "wwan",
    "managed",
    "auto",
    "version",
    "zero",
    "ip",
    "type",
    "stage",
    "uuid",
    "other",
    "none",
    "both",
    "unpinned",
    "home",
    "id",
    "port",
    "udi",
    "missing-port",
    "pseudo",
];

fn edit(mut f: Fixture, fault: &str) -> Fixture {
    match fault {
        "ok" => (),
        "wwan" => f.online = false,
        "managed" => f.managed = false,
        "auto" => f.auto = false,
        "version" => {
            f.version = 3;
            f.rechecked = 3;
        }
        "zero" => {
            f.version = 0;
            f.rechecked = 0;
        }
        "ip" => f.ip = "other",
        "type" => f.state = 20,
        "stage" => f.stage = 3,
        "uuid" => f.uuid = "bad",
        "other" => f.sim = "foreign",
        "none" => f.profile_device = "",
        "both" => f.second = true,
        "unpinned" => {
            f.profile_device = "";
            f.profile_port = "";
            f.second = true;
        }
        "home" => f.home_only = true,
        "id" => f.id = "test-different",
        "port" => f.port = "other",
        "udi" => f.udi = "other",
        "missing-port" => f.profile_port = "",
        "pseudo" => f.sim = IDS[1 + f.slot as usize],
        "owner" => f.owner = ":1.55",
        "during" => f.rechecked = 3,
        _ => panic!(),
    }
    f
}

#[test]
fn first_and_final_prepare() {
    let original = Fixture::new(Slot::Two);
    for home in [true, false] {
        let n = u8::from(home);
        for fault in FAULTS.into_iter().chain(["owner", "during"]) {
            let f = edit(original, fault);
            f.read(|read| {
                let mut modem = f.modem();
                if fault == "pseudo" {
                    modem.sim_id = IDS[2];
                }
                let run = || {
                    preparing(
                        OWNER,
                        PrepareRead {
                            owner: f.owner,
                            last_owner: f.owner,
                            modem,
                            read,
                        },
                        home,
                    )
                    .map(link)
                };
                let key = format!("{fault}.{n}");
                row("preparing", &key, run());
                if !matches!(
                    fault,
                    "pseudo" | "none" | "other" | "missing-port" | "unpinned"
                ) {
                    row("translated", &key, run());
                }
            });
        }
        original.read(|read| {
            let saved = preparing(
                OWNER,
                PrepareRead {
                    owner: OWNER,
                    last_owner: OWNER,
                    modem: original.modem(),
                    read,
                },
                home,
            )
            .unwrap();
            for fault in [
                "ok",
                "wwan",
                "owner",
                "version",
                "stage",
                "managed",
                "port",
                "udi",
                "radio",
                "auto",
                "available",
                "uuid",
                "type",
                "missing-device",
            ] {
                let f = edit(
                    original,
                    match fault {
                        "wwan" | "owner" | "version" | "stage" | "managed" | "port" | "udi" => {
                            fault
                        }
                        _ => "ok",
                    },
                );
                f.read(|last| {
                    let mut props = last.devices[0].props.to_vec();
                    let mut item = last.active[0].props.to_vec();
                    let mut root = last.root.to_vec();
                    let mut set =
                        |key, val| props.iter_mut().find(|(k, _)| *k == key).unwrap().1 = val;
                    match fault {
                        "radio" => set("DeviceType", U32(1)),
                        "auto" => set("Autoconnect", Bool(false)),
                        "available" => set("AvailableConnections", Paths(&[])),
                        "uuid" => {
                            item.iter_mut().find(|(k, _)| *k == "Uuid").unwrap().1 = Text("other")
                        }
                        "type" => {
                            item.iter_mut().find(|(k, _)| *k == "Type").unwrap().1 = Text("other")
                        }
                        "missing-device" => {
                            root.iter_mut().find(|(k, _)| *k == "Devices").unwrap().1 = Paths(&[])
                        }
                        _ => (),
                    }
                    let data = StillPreparing {
                        owner: f.owner,
                        root: &root,
                        path: PROFILE,
                        version: f.version,
                        active: ACTIVE,
                        active_props: &item,
                        device: DEVICE,
                        device_props: &props,
                    };
                    let result = recheck(saved, data).is_ok();
                    assert_eq!(result, fault == "ok");
                    row(
                        "still",
                        &format!("{fault}.{n}"),
                        Ok(u8::from(result).to_string()),
                    );
                });
            }
        });
    }
}

fn modes() -> [(&'static str, Mode); 3] {
    [
        ("watch", Mode::Watch),
        ("up", Mode::Up),
        ("down", Mode::Down),
    ]
}
fn configure(mode: Mode, reason: u32) -> Fixture {
    let mut f = Fixture::new(Slot::One);
    if mode == Mode::Up {
        f.state = 30;
        f.ip = "";
    }
    f.reason = reason;
    f
}
fn watched() -> Recovery {
    let mut r = Recovery::default();
    let got = Fixture::new(Slot::One).recover(&mut r, 1, 1, Mode::Watch, 10);
    assert_eq!(got, Ok("watch"));
    r
}
#[test]
fn single_snapshot() {
    let r = watched();
    let original = r.lease.as_ref().unwrap().saved.link();
    for (name, mode) in modes() {
        for reason in [0, 25, 39, 50] {
            for resumed in [false, true] {
                for fault in FAULTS.into_iter().chain(["during"]) {
                    let f = edit(configure(mode, reason), fault);
                    let policy = Policy {
                        owner: OWNER,
                        slot: Slot::One,
                        mode,
                        modem: f.modem(),
                        roaming: true,
                        per_sim: true,
                        previous: (mode != Mode::Watch).then_some(original),
                        resumed,
                    };
                    let value = f.read(|read| {
                        if fault == "ok" && reason == 0 {
                            let mut missing = read;
                            missing.connection.rechecked = None;
                            assert!(snapshot(missing, &policy).is_err());
                        }
                        snapshot(read, &policy).map(|s| {
                            format!(
                                "{};{};{};{};{}",
                                link(s.link),
                                s.devices.join(","),
                                s.active.join(","),
                                s.available.join(","),
                                s.reason
                            )
                        })
                    });
                    if fault == "ok" && reason == 0 {
                        assert!(value.is_ok())
                    }
                    row(
                        "snapshot",
                        &format!("{name}.{fault}.{reason}.{}", u8::from(resumed)),
                        value,
                    );
                }
            }
        }
    }
}

fn stamp_result(stamp: Stamp) -> String {
    let s = stamp.status;
    let list = |v: Option<u64>| v.map_or_else(|| "-".into(), |x| x.to_string());
    let data = s
        .stamps_ms
        .into_iter()
        .chain(s.faults)
        .chain([s.pdn, s.registered, s.state])
        .map(list)
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{},{},{},{},{},{},{data},{}",
        stamp.scope.first,
        stamp.scope.events,
        stamp.scope.device,
        u8::from(stamp.scope.per_sim),
        stamp.revision,
        u8::from(s.state == Some(6)),
        std::str::from_utf8(&stamp.addresses).unwrap()
    )
}
#[test]
fn stamp() {
    for (name, mode) in modes() {
        for fault in [
            "ok",
            "owner",
            "present",
            "held",
            "ready",
            "off",
            "radio",
            "session",
            "connected",
            "peer",
            "peer-port",
            "peer-bearer",
            "peer-active",
            "lane",
            "want",
            "choice",
            "sim",
            "slots",
            "primary",
            "port",
            "empty-id",
            "foreign-id",
            "pseudo",
            "bad-state",
            "blocked",
            "too-large",
            "error",
            "finished",
            "unlock",
            "active",
            "interface",
            "bearer",
            "mms",
            "card",
            "event",
            "query",
            "stopped",
            "first",
            "pdn",
            "reg",
            "roam",
            "alias",
            "addresses",
            "legacy",
            "legacy-peer",
            "legacy-simple",
            "counters",
        ] {
            let f = Fixture::new(Slot::One);
            let mut v = f.evidence(mode, 10);
            let peer = OtherModem {
                port: PORTS[1],
                has_bearers: false,
                simple: true,
            };
            match fault {
                "ok" => (),
                "owner" => v.owns_name = false,
                "present" => v.present = false,
                "held" => v.internet_held = true,
                "ready" => v.ready = false,
                "off" => v.data_off = true,
                "radio" => v.radio_off = true,
                "session" => v.session = !v.session,
                "connected" => v.connected = !v.connected,
                "peer" => v.other = Some(peer),
                "peer-port" => {
                    v.other = Some(OtherModem {
                        port: "bad",
                        ..peer
                    })
                }
                "peer-bearer" => {
                    v.other = Some(OtherModem {
                        has_bearers: true,
                        ..peer
                    })
                }
                "peer-active" => v.plane.as_mut().unwrap().connected = true,
                "lane" => v.plane.as_mut().unwrap().lane.slot = Slot::Two,
                "want" => v.plane.as_mut().unwrap().lane.want = 1,
                "choice" => v.plane.as_mut().unwrap().selected = Some(Slot::Two),
                "sim" => v.sim = "/",
                "slots" => v.sim_slots = &[],
                "primary" => v.primary_slot = 2,
                "port" => v.primary_port = PORTS[1],
                "empty-id" => v.modem.device_id = "",
                "foreign-id" => v.modem.device_id = DEVICE_IDS[1],
                "pseudo" => v.modem.sim_id = IDS[1],
                "bad-state" => v.status.state = Some(0),
                "blocked" => v.status.faults[3] = Some(1),
                "finished" => v.status.faults[1] = Some(1),
                "error" => v.status.faults[2] = Some(1),
                "too-large" => v.status.stamps_ms[0] = Some(1 << 32),
                "unlock" => v.unlocked = false,
                "active" => v.active_sim = false,
                "interface" => v.bearer_interface = "other",
                "bearer" => v.bearers = &[],
                "mms" => v.mms_busy = true,
                "card" => v.cards = "SIM1 LOCKED events=3 latest=READY query=READY\n",
                "event" => v.cards = "SIM1 READY events=0 latest=READY query=READY\n",
                "query" => v.cards = "SIM1 READY events=3 latest=READY\n",
                "stopped" => v.status.faults[0] = Some(1),
                "first" => v.status.stamps_ms[0] = Some(0),
                "pdn" => v.status.pdn = Some(if mode == Mode::Down { 5 } else { 0 }),
                "reg" => v.status.registered = Some(0),
                "roam" => v.status.state = Some(6),
                "alias" => v.alias_exists = false,
                "addresses" => v.addresses = b"",
                "legacy" | "legacy-peer" | "legacy-simple" => {
                    v.plane = None;
                    v.primary_port = IFACE;
                    if fault != "legacy" {
                        v.other = Some(OtherModem {
                            port: "",
                            simple: fault == "legacy-simple",
                            has_bearers: false,
                        });
                    }
                }
                "counters" => v.status.stamps_ms = [10, 20, 30, 40, 50].map(Some),
                _ => unreachable!(),
            }
            let result = v.stamp(mode).map(stamp_result);
            if fault == "ok" {
                assert!(result.is_ok());
            }
            row("stamp", &format!("{name}.{fault}"), result);
        }
    }
}

fn gsm(mode: Mode, fault: &str) -> Result<String, Error> {
    let mut state = if mode == Mode::Watch || fault == "unbound" {
        Recovery::default()
    } else {
        watched()
    };
    let f = configure(mode, 0);
    let revision = if fault == "revision" { 12 } else { 11 };
    let v = f.evidence(mode, revision);
    let op = state.prepare(ONE, 2, 2, mode, v)?;
    let Some(Flight {
        stage: Stage::Reading(stamp),
        ..
    }) = state.flight.as_ref()
    else {
        panic!()
    };
    assert_eq!(op.serial, 2);
    let other = edit(
        f,
        match fault {
            "second-version" => "version",
            "second-port" => "port",
            "second-radio" => "both",
            _ => "ok",
        },
    );
    let mut fresh = v;
    if fault == "local" {
        fresh.revision += 1;
    }
    f.read(|first| {
        other.read(|second| {
            let mut survey = f.survey(first, second, fresh);
            let mut props = second.devices[0].props.to_vec();
            let mut set = |key, val| props.iter_mut().find(|(k, _)| *k == key).unwrap().1 = val;
            match fault {
                "final-owner" => survey.end.owner = ":1.55",
                "final-version" => survey.end.version += 1,
                "final-udi" => set("Udi", Text("other")),
                "final-port" => set("Interface", Text(PORTS[1])),
                "final-auto" => set("Autoconnect", Bool(false)),
                "final-phase" => set("StateReason", Pair(f.state, 5)),
                "final-radio" => set("DeviceType", U32(1)),
                "final-ip" => set("IpInterface", Text("other")),
                _ => (),
            }
            survey.end.props = &props;
            state.verify(3, mode, stamp, survey).map(link)
        })
    })
}
#[test]
fn paired_link() {
    for (name, mode) in modes() {
        for fault in [
            "ok",
            "unbound",
            "revision",
            "second-version",
            "second-port",
            "second-radio",
            "final-owner",
            "final-version",
            "final-udi",
            "final-port",
            "final-auto",
            "final-phase",
            "final-radio",
            "final-ip",
            "local",
        ] {
            let value = gsm(mode, fault);
            assert_eq!(
                value.is_ok(),
                fault == "ok" || mode == Mode::Watch && matches!(fault, "revision" | "unbound")
            );
            row("gsm", &format!("{name}.{fault}"), value);
        }
    }
}

fn run(state: &mut Recovery, n: u64, mode: Mode, f: Fixture) -> Result<String, Error> {
    let now = 10_000_000_000;
    let v = f.evidence(mode, if mode == Mode::Watch { 10 } else { 11 });
    let op = state.prepare(ONE, n, now, mode, v)?;
    let action = f.read(|read| {
        let action = state.checked(op, now, f.survey(read, read, v))?;
        Ok(match action.action {
            Action::Remembered => "-".into(),
            Action::Activate {
                owner,
                path,
                device,
                ..
            } => format!("{owner},ActivateConnection,{path},{device},/"),
            Action::Deactivate { owner, active, .. } => {
                format!("{owner},DeactivateConnection,{active}")
            }
        })
    })?;
    let poll = if mode != Mode::Watch {
        state
            .observe(
                ONE,
                now,
                Event {
                    serial: n,
                    outcome: Outcome::Confirmed,
                },
            )?
            .poll_after_ns
            .unwrap_or_default()
    } else {
        0
    };
    let bound = state.lease.as_ref().map_or_else(
        || "-".into(),
        |l| {
            format!(
                "{},{},{},{},{}",
                l.scope.first,
                l.scope.events,
                l.scope.device,
                l.revision,
                link(l.saved.link())
            )
        },
    );
    let sent = state.lease.as_ref().is_some_and(|l| l.sent);
    let released = state
        .lease
        .as_ref()
        .and_then(|l| l.released_until)
        .unwrap_or_default();
    Ok(format!(
        "{action};{bound};{};{released};{poll}",
        u8::from(sent)
    ))
}

#[test]
fn transaction() {
    for (name, mode) in modes() {
        for fault in [
            "ok",
            "before-watch",
            "active-up",
            "resumed",
            "user",
            "carrier",
            "managed",
            "auto",
            "version",
            "wwan",
            "manual",
            "none",
            "pseudo",
        ] {
            let mut r = Recovery::default();
            if mode != Mode::Watch && fault != "before-watch" {
                run(&mut r, 1, Mode::Watch, configure(Mode::Watch, 0)).unwrap();
            }
            if mode == Mode::Up && fault == "resumed" {
                run(&mut r, 2, Mode::Down, configure(Mode::Down, 0)).unwrap();
            }
            let reason = match fault {
                "user" | "resumed" => 39,
                "carrier" => 25,
                "manual" => 50,
                _ => 0,
            };
            let f = configure(
                if mode == Mode::Up && fault == "active-up" {
                    Mode::Watch
                } else {
                    mode
                },
                reason,
            );
            let f = edit(
                f,
                match fault {
                    "managed" | "auto" | "version" | "wwan" | "none" | "pseudo" => fault,
                    _ => "ok",
                },
            );
            let result = run(&mut r, 3, mode, f);
            if fault == "ok" {
                assert!(result.is_ok());
            }
            row("run", &format!("{name}.{fault}"), result);
        }
    }
}
