//! Synthetic D-Bus messages only. No transport, service, time or user data.
use crate::{
    api::{Action, Goal, Scope},
    codec::{self, Props},
    policy::{DEVICE_IDS, IFACE, MODEMS, PORTS},
    walk::{Step, Work},
    Binding, Client, Completion, Error, Flight, Job, Manager, Notice, Operation, Outcome, Phase,
    Slot, Snapshot, BUS_PATH, DBUS, NM,
};
use dbus::{
    arg::{PropMap, RefArg, Variant},
    Message, Path,
};
use std::{collections::HashMap, sync::Arc};

const DEV: &str = "/org/freedesktop/NetworkManager/Devices/3";
const PEER: &str = "/org/freedesktop/NetworkManager/Devices/4";
const PATH: &str = "/org/freedesktop/NetworkManager/Settings/2";
const OTHER: &str = "/org/freedesktop/NetworkManager/Settings/3";
const ACTIVE: &str = "/org/freedesktop/NetworkManager/ActiveConnection/5";
const UUID: &str = "00000000-0000-0000-0000-000000000033";
const CHANGED: &str = "00000000-0000-0000-0000-000000000044";
static BUS: &str = ":1.31";
const OWNER: &str = ":1.32";
const OP: Operation = Operation {
    binding: Binding {
        slot: Slot::One,
        generation: 1,
    },
    serial: 1,
};

fn arg(v: impl RefArg + 'static) -> Variant<Box<dyn RefArg>> {
    Variant(Box::new(v))
}

fn text(value: &str) -> Variant<Box<dyn RefArg>> {
    arg(value.to_owned())
}

fn path(s: &'static str) -> Path<'static> {
    Path::new(s).unwrap()
}

fn packet() -> Message {
    Message::new_signal("/test", "org.example.Test", "Answer").unwrap()
}

fn active(fault: &str) -> Message {
    let devices = match fault {
        "peer" => vec![path(PEER)],
        "shared" => vec![path(DEV), path(PEER)],
        _ => vec![path(DEV)],
    };
    packet().append1(PropMap::from([
        (
            "State".into(),
            arg(if fault == "busy" { 1u32 } else { 2u32 }),
        ),
        (
            "Type".into(),
            text(if fault == "kind" { "vpn" } else { "gsm" }),
        ),
        ("Devices".into(), arg(devices)),
        (
            "Connection".into(),
            arg(path(if fault == "profile" { OTHER } else { PATH })),
        ),
        (
            "Uuid".into(),
            text(if fault == "uuid" { CHANGED } else { UUID }),
        ),
    ]))
}

fn answer(step: &Step, attached: bool, fault: &str) -> Message {
    let props = match step {
        Step::Root => PropMap::from([
            ("NetworkingEnabled".into(), arg(true)),
            ("WwanEnabled".into(), arg(true)),
            ("WwanHardwareEnabled".into(), arg(true)),
            ("Devices".into(), arg(vec![path(DEV)])),
            (
                "ActiveConnections".into(),
                arg(if attached || fault == "conflict" {
                    vec![path(ACTIVE)]
                } else {
                    vec![]
                }),
            ),
        ]),
        Step::Device(_) | Step::FinalDevice => {
            let state = if attached {
                100u32
            } else if fault == "pending" {
                50
            } else {
                30
            };
            let reason = match fault {
                "manual" => 39u32,
                "lost" => 25,
                _ => 0,
            };
            let available = if fault == "two" {
                vec![path(PATH), path(OTHER)]
            } else {
                vec![path(PATH)]
            };
            PropMap::from([
                (
                    "Interface".into(),
                    text(if fault == "port" { PORTS[1] } else { PORTS[0] }),
                ),
                ("Udi".into(), text(MODEMS[0])),
                ("DeviceType".into(), arg(8u32)),
                ("Managed".into(), arg(fault != "unmanaged")),
                ("Autoconnect".into(), arg(fault != "off")),
                ("State".into(), arg(state)),
                ("StateReason".into(), arg((state, reason))),
                (
                    "ActiveConnection".into(),
                    arg(path(if attached || fault == "replacement" {
                        ACTIVE
                    } else {
                        "/"
                    })),
                ),
                ("AvailableConnections".into(), arg(available)),
                (
                    "IpInterface".into(),
                    text(if fault == "foreign" { "other" } else { IFACE }),
                ),
            ])
        }
        Step::Radio(_) | Step::FinalRadio => PropMap::from([(
            "DeviceId".into(),
            text(DEVICE_IDS[usize::from(fault == "radio")]),
        )]),
        Step::Active(_) | Step::FinalActive => return active(fault),
        Step::Settings(_, _) => {
            let connection = PropMap::from([
                ("type".into(), text("gsm")),
                (
                    "uuid".into(),
                    text(if fault == "uuid" { CHANGED } else { UUID }),
                ),
                ("autoconnect".into(), arg(fault != "manual-only")),
                ("interface-name".into(), text(PORTS[0])),
            ]);
            let gsm = PropMap::from([(
                "device-id".into(),
                text(DEVICE_IDS[usize::from(fault == "reassigned")]),
            )]);
            return packet().append1(HashMap::from([("connection", connection), ("gsm", gsm)]));
        }
        Step::Version(_) | Step::RecheckVersion | Step::FinalVersion => {
            PropMap::from([("VersionId".into(), arg(9u64))])
        }
        _ => panic!("unexpected recovery request"),
    };
    packet().append1(props)
}

// Pass 1 and 2 are the independent walks, 3 is the final directed read.
// Use pass 0 for a condition that stays unchanged through all three.
fn survey(
    client: &mut Client,
    attached: bool,
    pass: usize,
    fault: &str,
) -> Result<Snapshot, Error> {
    let mut work = Work::new(Goal::Recovery {
        per_sim: true,
        previous: Some(PATH.into()),
    });
    let mut next = work.start();
    let mut turn = 0;
    let mut active_reads = 0;
    while let Some(step) = next {
        if matches!(step, Step::Root | Step::FinalVersion) {
            turn += 1;
        }
        let query = work.message(OWNER, &step)?;
        assert!(!query.get_auto_start());
        assert_eq!(query.destination().as_deref(), Some(OWNER));
        assert!(matches!(
            query.member().as_deref(),
            Some("GetAll" | "GetSettings")
        ));
        if matches!(step, Step::Active(_) | Step::FinalActive) {
            active_reads += 1;
            assert_eq!(query.path().as_deref(), Some(ACTIVE));
        }
        let reply = answer(
            &step,
            attached,
            if pass == 0 || pass == turn { fault } else { "" },
        );
        next = work.accept(step, &reply)?;
    }
    assert_eq!(turn, 3);
    if attached {
        assert_eq!(active_reads, 3);
    }
    client.owner = Some(OWNER.into());
    client.bus = Some(BUS.into());
    client.recovery = Some(Arc::new(()));
    Ok(Snapshot {
        work: Box::new(work),
        scope: Scope {
            mm: BUS.into(),
            op: OP,
            owner: OWNER.into(),
            epoch: client.epoch.clone(),
            recovery: client.recovery.as_ref().map(Arc::downgrade),
            sequence: 1,
            deadline: 100,
        },
    })
}

#[test]
fn inactive_watch_needs_one_matching_neutral_profile_at_every_check() {
    let c = &mut Client::new();
    for reason in ["", "lost"] {
        let s = survey(c, false, 0, reason).unwrap();
        assert_eq!(s.single_recovery_profile(), Some((PATH, 9, false)));
    }
    for pass in 1..=3 {
        for fault in [
            "manual",
            "pending",
            "unmanaged",
            "off",
            "foreign",
            "two",
            "radio",
            "port",
            "lost",
            "replacement",
            "conflict",
            "reassigned",
            "manual-only",
            "uuid",
        ] {
            if pass == 3 && matches!(fault, "conflict" | "reassigned" | "manual-only" | "uuid") {
                continue;
            }
            if let Ok(s) = survey(c, false, pass, fault) {
                assert!(s.single_recovery_profile().is_none(), "{pass} {fault}");
            }
        }
    }
    for fault in ["conflict", "manual", "reassigned", "manual-only"] {
        let s = survey(c, false, 0, fault).unwrap();
        assert!(s.single_recovery_profile().is_none());
    }
}

#[test]
fn no_release_of_a_reassigned_replaced_or_shared_active_object() {
    let c = &mut Client::new();
    let s = survey(c, true, 0, "").unwrap();
    assert_eq!(s.single_recovery_profile(), Some((PATH, 9, true)));
    let release = s.work.release().unwrap();
    for fault in ["busy", "kind", "peer", "shared", "profile", "uuid"] {
        for pass in 1..=3 {
            assert!(survey(c, true, pass, fault).is_err(), "{pass} {fault}");
        }
        let props = Props::from(&active(fault), codec::ACTIVE).unwrap();
        assert!(release.check(&props).is_err());
    }
    let call = Action::Deactivate(release).message(OWNER).unwrap();
    assert_eq!(call.member().as_deref(), Some("DeactivateConnection"));
    assert_eq!(call.destination().as_deref(), Some(OWNER));
    assert_eq!(call.read1::<Path<'_>>().unwrap(), path(ACTIVE));
    assert!(!call.get_auto_start());
}

// Use the very same two GetAll walks as the post-switch adapter. The
// other modem is present but disconnected and has its own permanent Udi.
fn switched(slot: Slot, epoch: &Arc<()>, target: bool, fault: &str) -> Result<Snapshot, Error> {
    let k = slot as usize;
    let mut op = OP;
    op.binding.slot = slot;
    let query = if target {
        crate::Query::Disconnect
    } else {
        crate::Query::Peer(slot)
    };
    let mut work = Work::new(query.goal(op, epoch)?);
    let mut next = work.start();
    let mut count = 0;
    let active = if fault == "new-active" {
        "/org/freedesktop/NetworkManager/ActiveConnection/19"
    } else {
        ACTIVE
    };
    while let Some(step) = next {
        let query = work.message(OWNER, &step)?;
        assert_eq!(query.member().as_deref(), Some("GetAll"));
        assert!(!query.get_auto_start());
        count += 1;
        let props = match &step {
            Step::Root => {
                let devices = if fault == "new-device" {
                    vec![
                        path("/org/freedesktop/NetworkManager/Devices/8"),
                        path("/org/freedesktop/NetworkManager/Devices/9"),
                    ]
                } else {
                    vec![path(DEV), path(PEER)]
                };
                let mut root = PropMap::from([("Devices".into(), arg(devices))]);
                if fault != "no-list" {
                    root.insert("ActiveConnections".into(), arg(vec![path(active)]));
                }
                root
            }
            Step::Device(_) | Step::FinalDevice => {
                let i = match &step {
                    Step::Device(i) => *i,
                    _ => k,
                };
                let mut p = PropMap::from([
                    ("Managed".into(), arg(true)),
                    ("DeviceType".into(), arg(8u32)),
                    ("Interface".into(), text(PORTS[i])),
                    ("Udi".into(), text(MODEMS[i])),
                ]);
                if i != k || fault != "no-state" {
                    let state = match (i == k, fault) {
                        (false, _) | (_, "idle") => 30u32,
                        (_, "new-state") => 40,
                        _ => 100,
                    };
                    p.insert("State".into(), arg(state));
                }
                if i != k || fault != "no-active" {
                    let link = match (i == k, fault) {
                        (_, "shared") => active,
                        (false, _) | (_, "root") => "/",
                        (_, "late") if matches!(step, Step::FinalDevice) => "/",
                        _ => active,
                    };
                    p.insert("ActiveConnection".into(), arg(path(link)));
                }
                p
            }
            Step::Radio(i) => PropMap::from([("DeviceId".into(), text(DEVICE_IDS[*i]))]),
            Step::FinalRadio => PropMap::from([(
                "DeviceId".into(),
                text(DEVICE_IDS[if fault == "foreign" { 1 - k } else { k }]),
            )]),
            _ => panic!("unexpected post-switch read"),
        };
        next = work.accept(step, &packet().append1(props))?;
    }
    assert_eq!(count, if target { 7 } else { 3 });
    Ok(Snapshot {
        work: Box::new(work),
        scope: Scope {
            mm: BUS.into(),
            op,
            owner: OWNER.into(),
            epoch: epoch.clone(),
            recovery: None,
            sequence: if target { 6 } else { 5 },
            deadline: if target { 200 } else { 100 },
        },
    })
}

#[test]
fn both_switch_directions_require_the_same_busy_device_and_activation() {
    for slot in Slot::ALL {
        let epoch = Arc::new(());
        let modem = crate::policy::nm::Modem {
            device_id: DEVICE_IDS[slot as usize],
            sim_id: "",
            sim_operator: "",
            network: "",
        };
        let read = |target, fault| switched(slot, &epoch, target, fault);
        let prior = || read(false, "").unwrap().old_peer().unwrap();
        let intent = read(true, "")
            .unwrap()
            .disconnect_peer(prior(), modem, 99)
            .unwrap();
        assert_eq!(intent.deadline_ns(), 100);
        assert_eq!(intent.operation().binding.slot, slot);
        let Action::Disconnect { device } = intent.action else {
            panic!("expected only a device disconnect");
        };
        assert_eq!(device.as_ref(), [DEV, PEER][slot as usize]);
        for fault in ["no-state", "no-active", "root", "no-list", "shared", "idle"] {
            assert!(read(false, fault).and_then(Snapshot::old_peer).is_err());
            assert!(read(true, fault)
                .and_then(|s| s.target(modem, false))
                .is_err());
        }
        for fault in ["new-active", "new-device", "new-state", "late", "foreign"] {
            assert!(read(true, fault)
                .and_then(|s| s.disconnect_peer(prior(), modem, 99))
                .is_err());
        }
        for drift in 0..6 {
            let mut s = read(true, "").unwrap();
            match drift {
                0 => s.scope.epoch = Arc::new(()),
                1 => s.scope.owner = ":1.43".into(),
                2 => s.scope.sequence += 1,
                3 => s.scope.op.binding.generation += 1,
                4 => s.scope.op.serial += 1,
                _ => s.scope.mm = ":1.44".into(),
            }
            assert!(s.disconnect_peer(prior(), modem, 99).is_err());
        }
        assert!(read(true, "")
            .unwrap()
            .disconnect_peer(prior(), modem, 100)
            .is_err());
    }
}

fn owner(old: &str, new: &str) -> Message {
    let mut message = Message::new_signal(BUS_PATH, DBUS, "NameOwnerChanged").unwrap();
    message.set_sender(Some(DBUS.into()));
    message.append3(NM, old, new)
}

#[test]
fn revoking_a_lane_preserves_the_watch_and_fences_only_dispatched_work() {
    for dispatched in [false, true] {
        let mut c = Client::new();
        let s = switched(Slot::One, &c.epoch, true, "").unwrap();
        c.owner = Some(OWNER.into());
        c.bus = Some(BUS.into());
        c.sequence = s.scope.sequence;
        c.wwan_event = Some(crate::WwanEvent::new(true));
        let marker = c.wwan_event();
        c.flight = Some(Flight {
            scope: s.scope,
            job: Job::Write(Action::Disconnect { device: DEV.into() }),
            phase: if dispatched {
                Phase::Write
            } else {
                Phase::FirstNm
            },
            serial: 11,
            sent_at: 4,
            due: 9,
            dispatched,
        });
        let other = Operation { serial: 2, ..OP };
        assert!(!c.release_dispatched(OP));
        assert!(matches!(c.revoke_target(other), Err(Error::Stale)));
        assert_eq!(c.reply_serial(), Some(11));
        let Completion::Applied { op, outcome } = c.revoke_target(OP).unwrap() else {
            panic!()
        };
        assert_eq!(op, OP);
        assert_eq!(
            outcome,
            if dispatched {
                Outcome::Unknown
            } else {
                Outcome::Rejected
            }
        );
        assert_eq!(c.uncertain(), dispatched.then_some(OP));
        assert_eq!(c.wwan_event(), marker);
        assert_eq!(c.owner(), Some(OWNER));
        assert!(c.reply_serial().is_none());
        assert!(matches!(c.revoke_target(OP), Err(Error::Stale)));
        assert!(matches!(
            c.signal(BUS, &owner(OWNER, "")),
            Some(Notice::OwnerChanged {
                cancelled: None,
                ..
            })
        ));
        assert!(c.wwan_event().is_none() && c.owner().is_none());
        assert_eq!(c.uncertain(), dispatched.then_some(OP));
    }

    let mut c = Client::new();
    let s = switched(Slot::One, &c.epoch, false, "").unwrap();
    c.flight = Some(Flight {
        scope: s.scope,
        job: Job::Read(s.work),
        phase: Phase::LastMm,
        serial: 7,
        sent_at: 4,
        due: 9,
        dispatched: false,
    });
    assert!(matches!(
        c.revoke_target(OP),
        Ok(Completion::Failed {
            error: Error::Stale,
            ..
        })
    ));
    assert!(c.uncertain().is_none() && c.reply_serial().is_none());
}

#[test]
fn reacquiring_the_same_name_never_restores_a_parked_watch_result() {
    for active in [false, true] {
        let c = &mut Client::new();
        let prior = survey(c, active, 0, "").unwrap();
        assert!(prior.single_recovery_profile().is_some());
        assert!(matches!(
            c.signal(BUS, &owner(OWNER, "")),
            Some(Notice::OwnerChanged {
                manager: Manager::Network,
                cancelled: None
            })
        ));
        assert!(c.signal(BUS, &owner("", OWNER)).is_none());
        assert!(prior.single_recovery_profile().is_none());
        let next = survey(c, active, 0, "").unwrap();
        assert!(next.single_recovery_profile().is_some());
        assert!(prior.single_recovery_profile().is_none());
        assert!(c
            .interrupt(Binding {
                slot: Slot::Two,
                generation: 1
            })
            .is_none());
        assert!(next.single_recovery_profile().is_none());
        let settings = survey(c, active, 0, "").unwrap();
        assert!(c.invalidate_settings().is_none());
        assert!(settings.single_recovery_profile().is_none());
    }
}

#[test]
fn release_preflight_is_not_a_write_but_post_dispatch_loss_stays_unknown() {
    for dispatched in [false, true] {
        let c = &mut Client::new();
        let s = survey(c, true, 0, "").unwrap();
        c.flight = Some(Flight {
            scope: s.scope,
            job: Job::Write(Action::Deactivate(s.work.release().unwrap())),
            phase: if dispatched {
                Phase::Write
            } else {
                Phase::ConfirmRelease
            },
            serial: 1,
            sent_at: 4,
            due: 9,
            dispatched,
        });
        assert_eq!(c.release_dispatched(OP), dispatched);
        assert!(!c.release_dispatched(Operation { serial: 2, ..OP }));
        let mut newer = OP;
        newer.binding.generation += 1;
        assert!(!c.release_dispatched(newer));
        let Some(Notice::OwnerChanged {
            cancelled: Some(Completion::Applied { op, outcome }),
            ..
        }) = c.signal(BUS, &owner(OWNER, ""))
        else {
            panic!()
        };
        assert!(!c.release_dispatched(OP));
        assert_eq!(op, OP);
        assert_eq!(
            outcome,
            if dispatched {
                Outcome::Unknown
            } else {
                Outcome::Rejected
            }
        );
        assert!(c.signal(BUS, &owner("", OWNER)).is_none());
        assert!(c.reset().is_none() && c.poll(100).is_none());
        assert_eq!(c.uncertain(), dispatched.then_some(OP));
        assert_eq!(c.reconciled(OP, Outcome::Unknown), Err(Error::Stale));
        assert_eq!(c.uncertain(), dispatched.then_some(OP));
    }
}

// Fully disconnected after the daemon released the previous data SIM.
// The device latch and the connection's own autoconnect policy differ.
fn disconnected(op: Operation, fault: &str) -> Result<Snapshot, Error> {
    let k = op.binding.slot as usize;
    let epoch = Arc::new(());
    let query = crate::Query::Reconnect(crate::policy::Target {
        interface: PORTS[k],
        path: Some(if fault == "new-path" { OTHER } else { PATH }),
    });
    let mut work = Work::new(query.goal(op, &epoch)?);
    let mut next = work.start();
    while let Some(step) = next {
        let request = work.message(OWNER, &step)?;
        assert!(!request.get_auto_start());
        assert_eq!(request.destination().as_deref(), Some(OWNER));
        let reply = match &step {
            Step::Root => packet().append1(PropMap::from([
                ("Devices".into(), arg(vec![path(DEV), path(PEER)])),
                ("ActiveConnections".into(), arg(Vec::<Path<'static>>::new())),
                ("NetworkingEnabled".into(), arg(true)),
                ("WwanEnabled".into(), arg(fault != "disabled")),
                ("WwanHardwareEnabled".into(), arg(true)),
            ])),
            Step::Device(_) | Step::FinalDevice => {
                let last = matches!(step, Step::FinalDevice);
                let i = match step {
                    Step::Device(i) => i,
                    _ => k,
                };
                let mut device = PropMap::from([
                    ("Interface".into(), text(PORTS[i])),
                    ("Udi".into(), text(MODEMS[i])),
                    ("DeviceType".into(), arg(8u32)),
                    ("Managed".into(), arg(fault != "unmanaged")),
                    (
                        "Autoconnect".into(),
                        arg(fault == "auto" || last && fault == "auto-late"),
                    ),
                    ("State".into(), arg(30u32)),
                    ("ActiveConnection".into(), arg(path("/"))),
                    (
                        "AvailableConnections".into(),
                        arg(vec![path(PATH), path(OTHER)]),
                    ),
                    (
                        "IpInterface".into(),
                        text(if fault == "foreign" { "other" } else { "" }),
                    ),
                ]);
                if fault != "no-reason" {
                    let reason = match fault {
                        "manual" => 39u32,
                        "late" if last => 39,
                        "lost" => 25,
                        _ => 0,
                    };
                    device.insert("StateReason".into(), arg((30u32, reason)));
                }
                packet().append1(device)
            }
            Step::Radio(_) | Step::FinalRadio => {
                let i = match step {
                    Step::Radio(i) => i,
                    _ if fault == "replaced" => 1 - k,
                    _ => k,
                };
                packet().append1(PropMap::from([("DeviceId".into(), text(DEVICE_IDS[i]))]))
            }
            Step::Settings(_, _) => {
                let connection = PropMap::from([
                    ("type".into(), text("gsm")),
                    ("uuid".into(), text(UUID)),
                    ("autoconnect".into(), arg(fault != "profile-off")),
                    ("interface-name".into(), text(PORTS[k])),
                ]);
                let gsm = PropMap::from([
                    ("device-id".into(), text(DEVICE_IDS[k])),
                    ("home-only".into(), arg(matches!(fault, "home" | "at-home"))),
                    (
                        "sim-operator-id".into(),
                        text(if fault == "operator" { "other" } else { "" }),
                    ),
                    (
                        "network-id".into(),
                        text(if fault == "restricted" { "other" } else { "" }),
                    ),
                ]);
                packet().append1(HashMap::from([("connection", connection), ("gsm", gsm)]))
            }
            Step::Version(_) | Step::RecheckVersion => {
                let changed = fault == "new-version"
                    || fault == "drift" && matches!(step, Step::RecheckVersion);
                packet().append1(PropMap::from([(
                    "VersionId".into(),
                    arg(if changed { 10u64 } else { 9 }),
                )]))
            }
            _ => panic!("unexpected target read"),
        };
        next = work.accept(step, &reply)?;
    }
    Ok(Snapshot {
        work: Box::new(work),
        scope: Scope {
            mm: BUS.into(),
            op,
            owner: OWNER.into(),
            epoch,
            recovery: None,
            sequence: 2,
            deadline: 100,
        },
    })
}

fn local_modem(slot: Slot) -> crate::policy::nm::Modem<'static> {
    crate::policy::nm::Modem {
        device_id: DEVICE_IDS[slot as usize],
        sim_id: "",
        sim_operator: "",
        network: "",
    }
}

#[test]
fn disconnected_device_latch_blocks_ordinary_reconnect_in_both_directions() {
    for slot in Slot::ALL {
        let mut op = OP;
        op.binding.slot = slot;
        let attempt = |fault| disconnected(op, fault)?.target(local_modem(slot), true);
        assert!(attempt("auto").is_ok());
        assert!(attempt("").is_err());
    }
}

#[test]
fn an_early_read_needs_the_same_neutral_device_latch_at_both_ends() {
    for slot in Slot::ALL {
        let mut op = OP;
        op.binding.slot = slot;
        for fault in [
            "",
            "auto",
            "auto-late",
            "manual",
            "late",
            "lost",
            "foreign",
            "no-reason",
        ] {
            let early = disconnected(op, fault).is_ok_and(|s| s.latched_idle());
            assert_eq!(early, fault.is_empty(), "{slot:?} {fault}");
        }
    }
}

// Keep the actual watched edit, Store, lane and directed read in one test.
// No bus, wall clock, APN credentials or hardware are involved.
fn selected_activation(slot: Slot, fault: &str) -> Result<crate::Intent, Error> {
    activation_at(slot, fault, false)
}

fn activation_at(slot: Slot, fault: &str, inspect: bool) -> Result<crate::Intent, Error> {
    use crate::policy::{
        self, Apn, Event, Lane, ProfileWork, Request, Secondary, Setting, Settings, State, View,
    };
    const S: u64 = 1_000_000_000;
    let target = Binding {
        slot,
        generation: 3,
    };
    let from = Binding {
        slot: Slot::ALL[1 - slot as usize],
        generation: 7,
    };
    let file = Setting::Text(if from.slot == Slot::One { "1" } else { "2" });
    let mut settings = Settings::watched(file);
    if fault != "periodic" {
        settings.changed(0);
    }
    let choice = settings.poll(from, 1, 2 * S, true)?.unwrap();
    let mut scan = Work::new(Goal::Choice);
    let mut next = scan.start();
    while let Some(step) = next {
        let reply = match step {
            Step::List => packet().append1(vec![path(PATH), path(OTHER)]),
            Step::ChoiceVersion(_) | Step::ChoiceAgain(_) => {
                packet().append1(PropMap::from([("VersionId".into(), arg(9u64))]))
            }
            Step::ChoiceSettings(i, _) => {
                let index = if i == 0 || fault == "ambiguous" {
                    slot
                } else {
                    from.slot
                } as usize;
                let metric = if index == slot as usize {
                    1040i64
                } else {
                    1050
                };
                packet().append1(HashMap::from([
                    (
                        "connection",
                        PropMap::from([
                            ("type".into(), text("gsm")),
                            ("interface-name".into(), text(PORTS[index])),
                            ("autoconnect".into(), arg(true)),
                        ]),
                    ),
                    (
                        "gsm",
                        PropMap::from([("device-id".into(), text(DEVICE_IDS[index]))]),
                    ),
                    (
                        "ipv4",
                        PropMap::from([
                            ("method".into(), arg("auto".to_string())),
                            ("route-metric".into(), arg(metric)),
                        ]),
                    ),
                ]))
            }
            _ => panic!("unexpected choice read"),
        };
        next = scan.accept(step, &reply)?;
    }
    let store = scan
        .with_choice(OWNER, |c| settings.complete(choice, 2 * S, Ok(c), file))?
        .unwrap();
    assert_eq!(store.selected, slot);
    settings.stored(
        choice,
        match fault {
            "rejected" => Outcome::Rejected,
            "unknown" => Outcome::Unknown,
            _ => Outcome::Confirmed,
        },
    )?;
    let old = Lane {
        slot: from.slot,
        phase: 5,
        step: 0,
        want: 0,
        fail: 0,
        switches: 4,
    };
    let lane = Lane {
        slot,
        switches: if fault == "count" { 6 } else { 5 },
        ..old
    };
    let request = |lane| {
        let current = View {
            lane: Some(lane),
            selected: Some(slot),
            present: true,
            blocked: false,
            secondary: Some(Secondary {
                card: target,
                ready: true,
                packet_state: 6,
                rat: policy::PacketRat::Lte,
                profile: ProfileWork::Submitted(target),
            }),
        };
        Request {
            current,
            confirmed: Some(current),
            settings: Some(&settings),
            session: true,
            apn: Some(Apn::new(6, "example", "", "").unwrap()),
            ..Request::default()
        }
    };
    let mut state = State::default();
    if slot == Slot::Two {
        assert!(matches!(
            state.prepare(target, 2, 2 * S, request(old))?,
            policy::Intent::Idle
        ));
    }
    let policy::Intent::Switch { op, .. } = state.prepare(target, 3, 3 * S, request(old))? else {
        panic!("expected switch")
    };
    state.observe(
        target,
        3 * S,
        Event {
            serial: op.serial,
            outcome: Outcome::Confirmed,
        },
    )?;
    if fault == "cancelled" {
        state.cancel_reconnect();
        state.schedule_reconnect(target, 3 * S, 3 * S)?;
    }
    let now = if fault == "expired" {
        32 * S
    } else if inspect {
        5 * S
    } else {
        6 * S
    };
    let attempt =
        state.prepare_with_inspection(target, 4, now, request(lane), inspect.then_some(from))?;
    let policy::Intent::Connect { mut op, .. } = attempt else {
        assert!(inspect);
        return Err(Error::Stale);
    };
    assert_eq!(inspect, state.inspecting(op));
    if fault == "retry" {
        state.observe(
            target,
            now,
            Event {
                serial: op.serial,
                outcome: Outcome::Rejected,
            },
        )?;
        let policy::Intent::Connect { op: again, .. } =
            state.prepare(target, 5, now + 20 * S, request(lane))?
        else {
            panic!("expected generic retry")
        };
        op = again;
    }
    let now = if fault == "retry" { now + 20 * S } else { now };
    let mut old_card = from;
    match fault {
        "source" => old_card.generation += 1,
        "edit" => settings.changed(now),
        "owner" => settings.owner_changed(),
        "hotplug" => settings.interrupt(target),
        _ => {}
    }
    let mut actual = op;
    if fault == "target" {
        actual.binding.generation += 1;
    }
    let read = disconnected(actual, fault)?;
    if inspect && !read.latched_idle() {
        assert!(state.defer_inspection(op));
        return Err(Error::WrongState);
    }
    let selected = state.take_selection(&mut settings, old_card, op, lane, now);
    if inspect && selected.is_none() {
        return Err(Error::Stale);
    }
    let result =
        read.target_after_selection(local_modem(slot), fault != "at-home", selected, false);
    assert!(state
        .take_selection(&mut settings, old_card, op, lane, now)
        .is_none());
    result
}

#[test]
fn explicit_move_can_activate_its_own_neutral_profile_only_once() {
    for slot in Slot::ALL {
        assert!(selected_activation(slot, "at-home").is_ok());
        assert!(selected_activation(slot, "auto").is_ok());
        let intent = selected_activation(slot, "").unwrap();
        let m = intent.action.message(OWNER).unwrap();
        assert_eq!(m.member().as_deref(), Some("ActivateConnection"));
        assert_eq!(m.destination().as_deref(), Some(OWNER));
        let Action::Activate { path, device } = intent.action else {
            panic!("expected activation")
        };
        assert_eq!(path.as_ref(), PATH);
        assert_eq!(device.as_ref(), [DEV, PEER][slot as usize]);
        for fault in [
            "ambiguous",
            "periodic",
            "rejected",
            "unknown",
            "edit",
            "owner",
            "source",
            "target",
            "hotplug",
            "expired",
            "cancelled",
            "retry",
            "count",
            "new-path",
            "new-version",
            "drift",
            "profile-off",
            "home",
            "restricted",
            "operator",
            "disabled",
            "unmanaged",
            "manual",
            "late",
            "lost",
            "no-reason",
            "replaced",
            "auto-late",
            "foreign",
        ] {
            assert!(
                selected_activation(slot, fault).is_err(),
                "{slot:?} {fault}"
            );
        }
    }
}

#[test]
fn an_early_directed_read_keeps_all_version_owner_and_profile_checks() {
    for slot in Slot::ALL {
        let intent = activation_at(slot, "at-home", true).unwrap();
        assert!(matches!(intent.action, Action::Activate { .. }));
        for fault in [
            "auto",
            "ambiguous",
            "periodic",
            "rejected",
            "unknown",
            "edit",
            "owner",
            "source",
            "target",
            "hotplug",
            "cancelled",
            "count",
            "new-path",
            "new-version",
            "drift",
            "profile-off",
            "home",
            "restricted",
            "operator",
            "disabled",
            "unmanaged",
            "manual",
            "late",
            "lost",
            "no-reason",
            "replaced",
            "auto-late",
            "foreign",
        ] {
            assert!(
                activation_at(slot, fault, true).is_err(),
                "{slot:?} {fault}"
            );
        }
    }
}
