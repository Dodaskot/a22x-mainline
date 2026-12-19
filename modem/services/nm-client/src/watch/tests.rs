//! Pure message fixtures. No connection, daemon, socket or wall clock.
use super::{Rules, Watch};
use crate::*;
use dbus::arg::Variant;
use std::{cell::RefCell, collections::HashMap};

static BUS: &str = ":1.9";
const OWNER: &str = ":1.19";
const NEW: &str = ":1.20";
const OP: Operation = Operation {
    binding: Binding {
        slot: Slot::Two,
        generation: 1,
    },
    serial: 17,
};

struct Recorder {
    fail_at: usize,
    log: RefCell<Vec<(bool, &'static str)>>,
}

impl Rules for Recorder {
    fn add(&self, rule: &'static str) -> Result<(), dbus::Error> {
        let mut log = self.log.borrow_mut();
        log.push((true, rule));
        if log.len() == self.fail_at + 1 {
            return Err(dbus::Error::new_failed("synthetic subscription failure"));
        }
        Ok(())
    }

    fn remove(&self, rule: &'static str) {
        self.log.borrow_mut().push((false, rule));
    }
}

#[test]
fn watch_installs_once_and_releases_only_successful_matches_in_reverse() {
    let n = MATCH_RULES.len();
    for i in 0..=n {
        let bus = Recorder {
            fail_at: i,
            log: RefCell::default(),
        };
        let watch = Watch::register(&bus);
        assert_eq!(watch.is_ok(), i == n);
        if watch.is_ok() {
            assert_eq!(bus.log.borrow().len(), n);
        }
        drop(watch);
        let expected = MATCH_RULES
            .iter()
            .take((i + 1).min(n))
            .map(|&r| (true, r))
            .chain(MATCH_RULES[..i].iter().rev().map(|&r| (false, r)))
            .collect::<Vec<_>>();
        assert_eq!(bus.log.into_inner(), expected);
    }
}

fn signal(sender: &str, path: &str, interface: &str, member: &str) -> Message {
    let mut m = Message::new_signal(path, interface, member).unwrap();
    m.set_sender(Some(BusName::new(sender).unwrap()));
    m
}

fn change(name: &str, old: &str, new: &str) -> Message {
    signal(DBUS, BUS_PATH, DBUS, "NameOwnerChanged").append3(name, old, new)
}

fn wwan(sender: &str, enabled: bool) -> Message {
    signal(sender, policy::nm::ROOT, PROPS, "PropertiesChanged").append3(
        NM,
        HashMap::from([("WwanEnabled", Variant(enabled))]),
        Vec::<String>::new(),
    )
}

#[test]
fn name_filter_exactly_matches_sender_message_scope_and_signature() {
    let mut c = Client::new();
    let epoch = c.epoch.clone();
    let acquired = change(NM, "", OWNER);
    assert!(network_appeared(&acquired));
    assert!(c.signal(BUS, &acquired).is_none());
    let mut forged = change(NM, OWNER, "");
    forged.set_sender(Some(OWNER.into()));
    for msg in [
        forged,
        signal(DBUS, "/other", DBUS, "NameOwnerChanged").append3(NM, OWNER, ""),
        signal(DBUS, BUS_PATH, NM, "NameOwnerChanged").append3(NM, OWNER, ""),
        signal(DBUS, BUS_PATH, DBUS, "Other").append3(NM, OWNER, ""),
        signal(DBUS, BUS_PATH, DBUS, "NameOwnerChanged").append3(NM, OWNER, 2u32),
        change(NM, OWNER, "").append1(true),
        change("org.example.Other", OWNER, ""),
        change(NM, OWNER, OWNER),
        change(NM, "", ""),
    ] {
        assert!(!network_appeared(&msg));
        assert!(c.signal(BUS, &msg).is_none());
    }
    assert!(c.signal(":1.8", &change(NM, OWNER, "")).is_none());
    assert!(Arc::ptr_eq(&epoch, &c.epoch));
    assert!(matches!(
        c.signal(BUS, &change(NM, OWNER, "")),
        Some(Notice::OwnerChanged {
            manager: Manager::Network,
            cancelled: None
        })
    ));
    assert!(!Arc::ptr_eq(&epoch, &c.epoch));
    assert!(c.signal(BUS, &acquired).is_none());
    assert!(c.owner().is_none());
    assert!(!Arc::ptr_eq(&epoch, &c.epoch));
}

#[test]
fn wwan_notifications_are_tied_to_one_acquisition_and_one_message() {
    let mut c = Client::new();
    assert!(c.signal(BUS, &wwan(OWNER, true)).is_none());
    assert!(c.signal(BUS, &change(NM, "", OWNER)).is_none());
    assert!(c.owner().is_none());
    for enabled in [false, true] {
        let msg = wwan(OWNER, enabled);
        assert!(matches!(c.signal(BUS, &msg), Some(Notice::WwanEnabled {
            enabled: value, cancelled: None
        }) if enabled == value));
        let first = c.wwan_event().unwrap();
        assert_eq!(first.enabled(), enabled);
        assert!(c.signal(BUS, &wwan(NEW, !enabled)).is_none());
        assert!(c.signal(":1.8", &wwan(OWNER, !enabled)).is_none());
        for key in ["WwanEnabled", "Other"] {
            let bad = signal(OWNER, policy::nm::ROOT, PROPS, "PropertiesChanged").append3(
                NM,
                HashMap::from([(key, Variant(1u32))]),
                Vec::<String>::new(),
            );
            assert!(c.signal(BUS, &bad).is_none());
        }
        assert_eq!(c.wwan_event().as_ref(), Some(&first));
        assert!(c.signal(BUS, &msg).is_some());
        assert_ne!(c.wwan_event().as_ref(), Some(&first));
    }
    assert!(c.signal(BUS, &change(NM, OWNER, NEW)).is_some());
    assert!(c.wwan_event().is_none());
    assert!(c.signal(BUS, &wwan(OWNER, true)).is_none());
    assert!(c.signal(BUS, &wwan(NEW, true)).is_some());
    assert!(c.reset().is_none());
    assert!(c.wwan_event().is_none());
    assert!(c.signal(BUS, &wwan(NEW, false)).is_none());
    // No read has started on the replacement connection.
    assert!(c.signal(":1.8", &change(NM, NEW, "")).is_some());
}

#[test]
fn replacement_preserves_the_new_wwan_event_until_an_actual_release() {
    for direct in [false, true] {
        let mut c = Client::new();
        let acquired = change(NM, "", OWNER);
        assert!(c.signal(BUS, &acquired).is_none());
        assert!(c.signal(BUS, &wwan(OWNER, true)).is_some());
        let old = c.wwan_event().unwrap();
        let edge = change(NM, OWNER, if direct { NEW } else { "" });
        assert!(matches!(
            c.signal(BUS, &edge),
            Some(Notice::OwnerChanged {
                manager: Manager::Network,
                cancelled: None
            })
        ));
        assert!(c.wwan_event().is_none());
        if !direct {
            let first = change(NM, "", NEW);
            assert!(!c.network_present() && network_appeared(&first));
            assert!(c.precedes_poll(BUS, &first));
            assert!(c.signal(BUS, &first).is_none());
        }
        assert!(c.network_present() && c.owner().is_none());
        assert!(c.signal(BUS, &wwan(NEW, true)).is_some());
        let current = c.wwan_event().unwrap();
        assert_ne!(current, old);
        let epoch = c.epoch.clone();
        for late in [
            change(NM, "", OWNER),
            change(NM, "", NEW),
            change(NM, "not-unique", OWNER),
            change(NM, NEW, "not-unique"),
            wwan(OWNER, false),
            signal(
                OWNER,
                "/org/freedesktop/NetworkManager/Settings/7",
                CONNECTION,
                "Removed",
            ),
        ] {
            assert!(!c.precedes_poll(BUS, &late));
            assert!(c.signal(BUS, &late).is_none());
            assert!(Arc::ptr_eq(&epoch, &c.epoch));
            assert_eq!(c.wwan_event().as_ref(), Some(&current));
            assert!(c.network_present() && c.owner().is_none());
        }
        assert!(c.signal(BUS, &wwan(NEW, false)).is_some());
        assert!(!c.wwan_event().unwrap().enabled());
        assert!(c.signal(BUS, &change(NM, NEW, "")).is_some());
        assert!(!c.network_present() && c.wwan_event().is_none());
        assert!(c.precedes_poll(BUS, &acquired));
        assert!(c.signal(BUS, &acquired).is_none());
        assert!(c.signal(BUS, &wwan(NEW, true)).is_none());
        assert!(c.signal(BUS, &wwan(OWNER, true)).is_some());
        assert_ne!(c.wwan_event().unwrap(), old);
        assert!(c.reply_serial().is_none() && c.uncertain().is_none());
    }
}

#[test]
fn inconsistent_replacement_retires_authority_without_nominating_another_sender() {
    let mut c = client(Job::Read(Box::new(Work::new(Goal::Choice))), false);
    assert!(c.signal(BUS, &wwan(OWNER, true)).is_some());
    assert!(matches!(
        c.signal(BUS, &change(NM, ":1.77", NEW)),
        Some(Notice::OwnerChanged {
            manager: Manager::Network,
            cancelled: Some(Completion::Failed {
                op: OP,
                error: Error::Stale
            })
        })
    ));
    assert!(!c.network_present() && c.wwan_event().is_none());
    for sender in [OWNER, NEW] {
        assert!(c.signal(BUS, &wwan(sender, true)).is_none());
    }
    assert!(c.signal(BUS, &change(NM, "", NEW)).is_none());
    assert!(c.signal(BUS, &wwan(NEW, true)).is_some());
    assert!(c.owner().is_none() && c.poll(u64::MAX).is_none());
}

fn client(job: Job, dispatched: bool) -> Client {
    let epoch = Arc::new(());
    let flight = Flight {
        scope: Scope {
            op: OP,
            mm: BUS.into(),
            owner: OWNER.into(),
            epoch: epoch.clone(),
            recovery: None,
            sequence: 1,
            deadline: 2_000_000_100,
        },
        job,
        serial: 45,
        phase: Phase::FirstNm,
        sent_at: 100,
        due: 700_000_100,
        dispatched,
    };
    Client {
        flight: Some(flight),
        epoch,
        bus: Some(BUS.into()),
        owner: Some(OWNER.into()),
        mm: Some(BUS.into()),
        ..Client::new()
    }
}

#[test]
fn property_signal_retires_inflight_probe_without_reviving_stale_reply() {
    for enabled in [false, true] {
        let mut c = client(Job::Read(Box::new(Work::new(Goal::Wwan))), false);
        assert!(c.signal(BUS, &wwan(NEW, !enabled)).is_none());
        assert_eq!(c.reply_serial(), Some(45));
        assert!(matches!(c.signal(BUS, &wwan(OWNER, enabled)),
            Some(Notice::WwanEnabled {
                enabled:actual,
                cancelled:Some(Completion::Failed {op:OP,error:Error::Stale})
            }) if actual == enabled));
        assert_eq!(c.wwan_event().unwrap().enabled(), enabled);
        assert!(c.reply_serial().is_none());
        assert!(c.poll(u64::MAX).is_none());
    }

    let mut c = client(Job::Read(Box::new(Work::new(Goal::Wwan))), false);
    let invalidated = signal(OWNER, policy::nm::ROOT, PROPS, "PropertiesChanged").append3(
        NM,
        HashMap::<&str, Variant<bool>>::new(),
        vec!["WwanEnabled"],
    );
    assert!(matches!(
        c.signal(BUS, &invalidated),
        Some(Notice::Complete(Completion::Failed {
            op: OP,
            error: Error::Stale
        }))
    ));
    assert!(c.wwan_event().is_none() && c.reply_serial().is_none());
    assert!(c.signal(BUS, &invalidated).is_none());
}

#[test]
fn only_matching_live_observations_can_precede_a_due_poll() {
    let mut c = Client::new();
    let bus = String::from(BUS);
    let other_bus = String::from(BUS);
    let acquired = change(NM, "", OWNER);
    assert!(c.precedes_poll(&bus, &acquired));
    assert!(c.signal(&bus, &acquired).is_none());
    assert!(c.signal(&bus, &wwan(OWNER, true)).is_some());
    let grant = c.wwan_event().unwrap();
    let epoch = c.epoch.clone();
    let settings = "/org/freedesktop/NetworkManager/Settings/7";
    let invalidated = signal(OWNER, policy::nm::ROOT, PROPS, "PropertiesChanged").append3(
        NM,
        HashMap::<&str, Variant<bool>>::new(),
        vec!["WwanEnabled"],
    );
    for msg in [
        change(NM, OWNER, ""),
        change(NM, OWNER, NEW),
        change(MM, &bus, ""),
        wwan(OWNER, false),
        wwan(OWNER, true),
        invalidated,
        signal(OWNER, settings, CONNECTION, "Updated"),
        signal(OWNER, settings, CONNECTION, "Removed"),
        signal(OWNER, SETTINGS_PATH, SETTINGS, "NewConnection")
            .append1(Path::new(settings).unwrap()),
        signal(OWNER, SETTINGS_PATH, SETTINGS, "ConnectionRemoved")
            .append1(Path::new(settings).unwrap()),
    ] {
        assert!(c.precedes_poll(&bus, &msg));
        assert!(!c.precedes_poll(&other_bus, &msg));
        assert!(c.signal(&other_bus, &msg).is_none());
    }
    let mut false_owner = change(NM, OWNER, "");
    false_owner.set_sender(Some(OWNER.into()));
    for msg in [
        false_owner,
        change(NM, OWNER, OWNER),
        change(NM, OWNER, "not-a-unique-name"),
        change(NM, OWNER, "").append1(true),
        change("org.example.Other", OWNER, NEW),
        signal(OWNER, settings, CONNECTION, "Updated").append1(1u32),
        signal(OWNER, settings, CONNECTION, "Other"),
        signal(OWNER, SETTINGS_PATH, SETTINGS, "NewConnection").append1(settings),
        signal(OWNER, SETTINGS_PATH, SETTINGS, "ConnectionRemoved")
            .append1(Path::new("/other").unwrap()),
        wwan(NEW, false),
        wwan(OWNER, true).append1(true),
        signal(OWNER, policy::nm::ROOT, PROPS, "PropertiesChanged").append3(
            NM,
            HashMap::from([("Other", Variant(false))]),
            Vec::<String>::new(),
        ),
        signal(OWNER, policy::nm::ROOT, PROPS, "PropertiesChanged").append3(
            NM,
            HashMap::from([("WwanEnabled", Variant(1u32))]),
            Vec::<String>::new(),
        ),
    ] {
        assert!(!c.precedes_poll(&bus, &msg));
    }
    assert_eq!(c.wwan_event().as_ref(), Some(&grant));
    assert!(Arc::ptr_eq(&epoch, &c.epoch));
    assert!(matches!(
        c.signal(&bus, &change(NM, OWNER, "")),
        Some(Notice::OwnerChanged {
            manager: Manager::Network,
            cancelled: None
        })
    ));
    assert!(c.wwan_event().is_none());
    assert!(!c.precedes_poll(&bus, &wwan(OWNER, false)));
}

#[test]
fn wwan_invalidation_retires_authority_before_or_after_dispatch_once() {
    for dispatched in [false, true] {
        let mut c = client(
            Job::Write(Action::Activate {
                path: "/p".into(),
                device: "/d".into(),
            }),
            dispatched,
        );
        let bus = c.bus.as_ref().unwrap();
        assert_eq!(bus.name.as_ref(), BUS);
        let invalidated = signal(OWNER, policy::nm::ROOT, PROPS, "PropertiesChanged").append3(
            NM,
            HashMap::<&str, Variant<bool>>::new(),
            vec!["WwanEnabled"],
        );
        assert!(c.precedes_poll(BUS, &invalidated));
        assert_eq!(c.reply_serial(), Some(45));
        let Some(Notice::Complete(Completion::Applied { op: OP, outcome })) =
            c.signal(BUS, &invalidated)
        else {
            panic!()
        };
        assert_eq!(
            outcome,
            if dispatched {
                Outcome::Unknown
            } else {
                Outcome::Rejected
            }
        );
        assert_eq!(c.uncertain(), dispatched.then_some(OP));
        assert!(c.signal(BUS, &invalidated).is_none());
        assert!(c.reset().is_none() && c.poll(u64::MAX).is_none());
        assert_eq!(c.uncertain(), dispatched.then_some(OP));
    }
}

#[test]
fn invalidation_revokes_deferred_tile_without_inventing_a_value() {
    let mut c = Client::new();
    assert!(c.signal(BUS, &change(NM, "", OWNER)).is_none());
    for changed in [false, true] {
        assert!(c.signal(BUS, &wwan(OWNER, true)).is_some());
        let grant = c.wwan_event().unwrap();
        let message = |from: &str, key: &str| {
            let mut props = HashMap::new();
            if changed {
                props.insert("WwanEnabled", Variant(false));
            }
            signal(from, policy::nm::ROOT, PROPS, "PropertiesChanged").append3(
                NM,
                props,
                vec!["Other", key],
            )
        };
        assert!(c.signal(BUS, &message(NEW, "WwanEnabled")).is_none());
        if !changed {
            assert!(c.signal(BUS, &message(OWNER, "Other2")).is_none());
        }
        assert_eq!(c.wwan_event().as_ref(), Some(&grant));
        assert!(c.signal(BUS, &message(OWNER, "WwanEnabled")).is_none());
        assert!(c.wwan_event().is_none());
    }
}

#[test]
fn owner_loss_between_activation_ack_and_final_owner_checks_is_terminal() {
    const PRIMARY: Operation = Operation {
        binding: Binding {
            slot: Slot::One,
            generation: 1,
        },
        serial: 17,
    };
    for phase in [Phase::LastMm, Phase::LastNm] {
        let action = Action::Activate {
            path: "/p".into(),
            device: "/d".into(),
        };
        let mut call = action.message(OWNER).unwrap();
        call.set_serial(45);
        let ack = call
            .method_return()
            .append1(Path::new("/org/freedesktop/NetworkManager/ActiveConnection/7").unwrap());
        action.check(&ack).unwrap();
        let mut c = client(Job::Write(action), true);
        let flight = c.flight.as_mut().unwrap();
        flight.scope.op = PRIMARY;
        flight.phase = phase;
        let prior = c.epoch.clone();
        assert!(matches!(
            c.signal(BUS, &change(NM, OWNER, NEW)),
            Some(Notice::OwnerChanged {
                manager: Manager::Network,
                cancelled: Some(Completion::Applied {
                    op: PRIMARY,
                    outcome: Outcome::Unknown
                })
            })
        ));
        assert!(!Arc::ptr_eq(&prior, &c.epoch));
        assert!(c.signal(BUS, &wwan(OWNER, true)).is_none());
        assert!(c.wwan_event().is_none());
        assert!(c.signal(BUS, &wwan(NEW, true)).is_some());
        let event = c.wwan_event().unwrap();
        assert!(c.signal(BUS, &wwan(OWNER, false)).is_none());
        assert_eq!(c.wwan_event(), Some(event));
        assert!(c.owner().is_none());
        assert!(c.reply_serial().is_none() && c.poll(u64::MAX).is_none());
        assert_eq!(c.reconciled(PRIMARY, Outcome::Unknown), Err(Error::Stale));
        assert!(c.reset().is_none());
        assert_eq!(c.uncertain(), Some(PRIMARY));
    }
}

#[test]
fn authority_loss_cancels_once_and_late_poll_cannot_restart_a_request() {
    let mut c = client(Job::Read(Box::new(Work::new(Goal::Preparing))), false);
    let pin = Pin {
        op: OP,
        epoch: c.epoch.clone(),
        owner: OWNER.into(),
        device: "/d".into(),
        profile: "/p".into(),
        active: "/a".into(),
    };
    assert!(Query::Recheck(&pin).goal(OP, &c.epoch).is_ok());
    assert!(matches!(
        c.signal(BUS, &change(NM, OWNER, "")),
        Some(Notice::OwnerChanged {
            manager: Manager::Network,
            cancelled: Some(Completion::Failed {
                op: OP,
                error: Error::Stale
            })
        })
    ));
    assert!(c.signal(BUS, &change(NM, "", OWNER)).is_none());
    assert!(matches!(
        Query::Recheck(&pin).goal(OP, &c.epoch),
        Err(Error::Stale)
    ));
    assert_eq!(c.reply_serial(), None);
    assert!(c.poll(u64::MAX).is_none());
    for dispatched in [false, true] {
        let mut c = client(
            Job::Write(Action::Disconnect {
                device: "/d".into(),
            }),
            dispatched,
        );
        let Some(Notice::OwnerChanged {
            cancelled: Some(Completion::Applied { op: OP, outcome }),
            ..
        }) = c.signal(BUS, &change(NM, OWNER, NEW))
        else {
            panic!()
        };
        assert_eq!(
            outcome,
            if dispatched {
                Outcome::Unknown
            } else {
                Outcome::Rejected
            }
        );
        assert_eq!(c.uncertain(), dispatched.then_some(OP));
        assert!(c.reset().is_none() && c.poll(u64::MAX).is_none());
        assert_eq!(c.uncertain(), dispatched.then_some(OP));
    }
}

#[test]
fn boottime_expires_at_the_first_boundary_without_a_second_completion() {
    let mut c = client(Job::Read(Box::new(Work::new(Goal::Wwan))), false);
    let due = c.deadline_ns().unwrap();
    assert!(c.poll(due - 1).is_none());
    assert!(matches!(
        c.poll(due),
        Some(Notice::Complete(Completion::Failed {
            op: OP,
            error: Error::Timeout
        }))
    ));
    assert!(c.poll(due + 1).is_none());
}

#[test]
fn directed_values_and_strict_paths_keep_object_types_and_lexical_order() {
    assert_eq!(need(true), Ok(()));
    assert_eq!(need(false), Err(Error::Protocol));
    let request = Work::new(Goal::Wwan).message(OWNER, &Step::Root).unwrap();
    assert_eq!(request.destination().as_deref(), Some(OWNER));
    assert_eq!(request.path().as_deref(), Some(policy::nm::ROOT));
    assert_eq!(request.interface().as_deref(), Some(PROPS));
    assert_eq!(request.member().as_deref(), Some("GetAll"));
    assert_eq!(request.get1::<&str>(), Some(NM));
    codec::exact(&request, "s").unwrap();
    assert!(!request.get_auto_start());
    let root = policy::nm::ROOT;
    for count in [0, 2, 64, 65] {
        let paths = (0..count)
            .rev()
            .map(|i| Path::new(format!("{root}/Devices/{i}")).unwrap())
            .collect::<Vec<_>>();
        let m = signal(OWNER, root, NM, "Example")
            .append1(HashMap::from([("Devices", Variant(paths))]));
        let got = codec::Props::from(&m, codec::ROOT);
        if count > 64 {
            assert!(matches!(got, Err(Error::TooMany)));
        } else {
            let p = got.unwrap();
            let values = p.paths("Devices").unwrap();
            assert_eq!(values.len(), count);
            assert!(values.windows(2).all(|pair| pair[0] < pair[1]));
            assert_eq!(p.flag("WwanEnabled"), Err(Error::Protocol));
        }
    }
    for paths in [
        vec!["Devices/1", "Devices/1"],
        vec!["Settings/1"],
        vec!["Devices/a"],
        vec!["Devices/0/1"],
    ] {
        let values = paths
            .iter()
            .map(|p| Path::new(format!("{root}/{p}")).unwrap())
            .collect::<Vec<_>>();
        let m = signal(OWNER, root, NM, "Example")
            .append1(HashMap::from([("Devices", Variant(values))]));
        assert!(matches!(
            codec::Props::from(&m, codec::ROOT),
            Err(Error::Protocol)
        ));
    }
}
