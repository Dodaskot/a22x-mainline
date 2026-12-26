//! All messages are constructed and examined in memory. No bus is opened.
use super::*;
use crate::source::Witness;
use a22x_profile_native::{CardKey, Generation, Status};
use std::cell::Cell;

pub(super) fn radio(slot: Slot, event: u32) -> Radio {
    Radio {
        owner: match slot {
            Slot::One => Witness::Primary(event),
            Slot::Two => Witness::Secondary(Generation {
                serial: u64::from(event),
                card: CardKey {
                    run_ns: 37,
                    epoch: 1,
                    card_event: u64::from(event),
                },
            }),
        },
        card: Status::Ready,
        status: LineState::Home,
        registration: 1,
        unlock: 1,
        packet: 2,
        packet_code: Some(2),
        packet_act: None,
        circuit: true,
        access: 1 << 14,
        quality: (0, false),
        modem_state: None,
    }
}

fn service(slot: Slot, storage: Option<u32>) -> Interfaces {
    let mut fields = device(slot, radio(slot, 2));
    api::per_sim::overlay(
        slot,
        &mut fields,
        Some(voice_fields(false, None, Vec::new)),
        messaging_fields(storage, None, Vec::new),
        ussd_fields(&a22x_ussd_service::State::default(), slot),
    );
    fields
}

pub(super) fn read(slot: Slot, iface: &str, key: Option<&str>) -> Message {
    let name = if key.is_some() { "Get" } else { "GetAll" };
    let mut m = Message::new_method_call(MM, modem(slot), PROPS, name)
        .unwrap()
        .append1(iface);
    m.set_serial(17);
    if let Some(key) = key {
        m = m.append1(key);
    }
    m
}

#[test]
fn same_per_sim_schema_for_initial_export_get_and_get_all() {
    for slot in Slot::ALL {
        let path = modem(slot);
        for storage in [None, Some(STORAGE_ME)] {
            let view = service(slot, storage);
            let xml = describe(&view, &[], methods, signals);
            for (iface, names) in [
                (VOICE, ["Calls", "EmergencyOnly", "A22xCallManagement"]),
                (
                    MESSAGING,
                    ["Messages", "DefaultStorage", "SupportedStorages"],
                ),
                (USSD, ["State", "NetworkRequest", "NetworkNotification"]),
            ] {
                assert_eq!(
                    xml.matches(&format!(r#"<interface name="{iface}">"#))
                        .count(),
                    1
                );
                let property = |request: &Message| {
                    read_properties(
                        request,
                        methods,
                        |s| s == slot,
                        |target| {
                            assert_eq!(target.slot, slot);
                            let mut v = service(slot, storage);
                            v.remove(target.interface)
                        },
                    )
                    .unwrap()
                    .unwrap()
                };
                let m = read(slot, iface, None);
                assert_eq!(m.path().as_deref(), Some(&*path));
                let all = property(&m).read1::<Props>().unwrap();
                assert_eq!(all.len(), 3);
                for name in names {
                    let single = property(&read(slot, iface, Some(name)))
                        .read1::<Value>()
                        .unwrap();
                    let expected = &view[iface][name];
                    assert_eq!(single.0.signature(), expected.0.signature());
                    assert_eq!(all[name].0.signature(), expected.0.signature());
                    let check = |v: &Value| match name {
                        "Calls" | "Messages" => assert_eq!(v.0.as_iter().unwrap().count(), 0),
                        "DefaultStorage" => {
                            assert_eq!(v.0.as_u64(), Some(u64::from(storage.unwrap_or(0))))
                        }
                        "SupportedStorages" => assert_eq!(
                            v.0.as_iter()
                                .unwrap()
                                .map(|n| n.as_u64().unwrap())
                                .collect::<Vec<_>>(),
                            storage.into_iter().map(u64::from).collect::<Vec<_>>()
                        ),
                        "NetworkRequest" | "NetworkNotification" => {
                            assert_eq!(v.0.as_str(), Some(""))
                        }
                        "State" => assert_eq!(v.0.as_u64(), Some(1)),
                        _ => assert_eq!(v.0.as_u64(), Some(0)),
                    };
                    check(&single);
                    check(&all[name]);
                }
            }
        }
    }
}

#[test]
fn only_messages_and_messaging_get_all_check_the_current_slot_once() {
    for slot in Slot::ALL {
        let checks = Cell::new(0);
        let slot_read = |request: &Message, visible: Option<Slot>| {
            read_properties(
                request,
                methods,
                |s| visible == Some(s),
                |target| {
                    assert_eq!(target.slot, slot);
                    match target.interface {
                        MESSAGING => Some(messaging_fields(Some(STORAGE_ME), target.key, || {
                            checks.set(checks.get() + 1);
                            let owner = Binding {
                                slot,
                                generation: 3,
                            };
                            let view = InboxView::for_list(Service::Messaging, owner, || true);
                            assert!(view.valid(owner, || panic!("duplicate check")));
                            vec![]
                        })),
                        VOICE => Some(voice_fields(false, target.key, || {
                            panic!("unrelated call list")
                        })),
                        USSD => Some(ussd_fields(&a22x_ussd_service::State::default(), slot)),
                        _ => panic!("unrelated interface"),
                    }
                },
            )
        };
        let messages = read(slot, MESSAGING, Some("Messages"));
        assert!(slot_read(&messages, None).is_none());
        assert!(slot_read(&messages, Some(Slot::ALL[1 - slot as usize])).is_none());
        for (iface, key) in [
            (MESSAGING, "SupportedStorages"),
            (MESSAGING, "DefaultStorage"),
            (VOICE, "EmergencyOnly"),
            (USSD, "State"),
        ] {
            assert!(slot_read(&read(slot, iface, Some(key)), Some(slot))
                .unwrap()
                .is_ok());
        }
        let unknown = read(slot, MESSAGING, Some("Unknown"));
        assert!(slot_read(&unknown, Some(slot)).unwrap().is_err());
        let extra = read(slot, MESSAGING, Some("Messages")).append1(42u32);
        assert!(slot_read(&extra, Some(slot)).unwrap().is_err());
        let set = Message::new_method_call(MM, modem(slot), PROPS, "Set")
            .unwrap()
            .append3(MESSAGING, "Messages", value(Vec::<ObjectPath>::new()));
        assert!(slot_read(&set, Some(slot)).is_none());
        assert_eq!(checks.get(), 0);
        for (i, request) in [messages, read(slot, MESSAGING, None)].iter().enumerate() {
            assert!(slot_read(request, Some(slot)).unwrap().is_ok());
            assert_eq!(checks.get(), i + 1);
        }
    }
}

#[test]
fn replaced_modem_retires_only_old_interfaces_before_adding_the_new_view() {
    for slot in Slot::ALL {
        let a = radio(slot, 2);
        let b = radio(slot, 3);
        assert!(Departure::for_change(None, Some(b), |_| panic!("new line")).is_none());
        assert!(Departure::for_change(
            Some(a),
            Some(Radio {
                quality: (85, true),
                ..a
            }),
            |_| panic!("same card")
        )
        .is_none());
        let old = || {
            Departure::for_change(Some(a), Some(b), |seen| {
                assert_eq!(seen, a);
                service(slot, Some(STORAGE_ME))
            })
        };
        let mut locked = device(
            slot,
            Radio {
                status: LineState::Pin,
                card: Status::Pin,
                unlock: 2,
                ..b
            },
        );
        assert!(!locked.contains_key(VOICE));
        let messages = replacement_signals(slot, old(), Some(std::mem::take(&mut locked)));
        assert_eq!(messages.len(), 2);
        for message in &messages {
            assert_eq!(message.interface().as_deref(), Some(OM));
            assert_eq!(message.path().as_deref(), Some(ROOT));
            assert_eq!(message.read1::<ObjectPath>().unwrap(), modem(slot));
        }
        assert_eq!(messages[0].member().as_deref(), Some("InterfacesRemoved"));
        let (_, names) = messages[0].read2::<ObjectPath, Vec<String>>().unwrap();
        assert_eq!(names.len(), 6);
        for name in [MODEM, REG, SIMPLE, VOICE, MESSAGING, USSD] {
            assert!(names.iter().any(|key| key == name));
        }
        assert_eq!(messages[1].member().as_deref(), Some("InterfacesAdded"));
        let (_, fields) = messages[1].read2::<ObjectPath, Interfaces>().unwrap();
        assert_eq!(fields.len(), 3);
        assert_eq!(fields[MODEM]["State"].0.as_i64(), Some(2));
        assert_eq!(fields[MODEM]["Sim"].0.as_str(), Some(&*sim(slot)));
        assert!(authority_signal(true, true, true, [2, 3]).is_none());
        let gone = replacement_signals(slot, old(), None);
        assert_eq!(gone.len(), 1);
        let back = replacement_signals(slot, None, Some(service(slot, None)));
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].member().as_deref(), Some("InterfacesAdded"));
        assert!(replacement_signals(slot, None, None).is_empty());
    }
}

#[test]
fn root_audio_update_contains_only_changed_fields_in_both_directions() {
    let sample = |bits: u32| a22x_audio_core::Properties {
        speaker: bits & 1 != 0,
        mute: bits & 2 != 0,
        bluetooth_requested: bits & 4 != 0,
        bluetooth_active: bits & 8 != 0,
        bluetooth_blocked: bits & 16 != 0,
    };
    for from in 0..32 {
        for to in 0..32 {
            let fields = audio_delta(sample(from), sample(to));
            assert_eq!(fields.len(), (from ^ to).count_ones() as usize);
            let before = audio_fields(sample(from));
            let after = audio_fields(sample(to));
            for (name, current) in &after {
                assert_eq!(
                    fields.get(name).map(|v| v.0.as_u64().unwrap()),
                    (current.0.as_u64() != before[name].0.as_u64())
                        .then(|| current.0.as_u64().unwrap())
                );
            }
        }
    }
}
