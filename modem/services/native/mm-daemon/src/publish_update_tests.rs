//! Signed and unsigned values are decoded from real messages in memory.
use super::read_tests::{radio, read};
use super::*;
use a22x_bearer_core as bearer;

fn owner(slot: Slot, generation: u64) -> Binding {
    Binding { slot, generation }
}

fn events(slot: Slot, delta: RadioChange) -> Vec<Message> {
    let mut messages = Vec::new();
    delta
        .emit(slot, true, |message| {
            messages.push(message);
            Ok(())
        })
        .unwrap();
    messages
}

fn fields(message: &Message, path: &str, interface: &str) -> Props {
    assert_eq!(message.path().as_deref(), Some(path));
    assert_eq!(message.interface().as_deref(), Some(PROPS));
    assert_eq!(message.member().as_deref(), Some("PropertiesChanged"));
    let (actual, props, invalid) = message.read3::<String, Props, Vec<String>>().unwrap();
    assert_eq!(actual, interface);
    assert!(invalid.is_empty());
    props
}

fn paths(v: &Value) -> Vec<String> {
    v.0.as_iter()
        .unwrap()
        .map(|p| p.as_str().unwrap().to_owned())
        .collect()
}

fn keys(props: &Props) -> BTreeSet<&str> {
    props.keys().map(String::as_str).collect()
}

fn link(slot: Slot) -> crate::bearers::View {
    let session = bearer::Session::parse("test 2001:db8::11 v4=192.0.2.3 dns4=192.0.2.7").unwrap();
    crate::bearers::View {
        owner: owner(slot, 1),
        config: bearer::bearer_config(session, Default::default(), bearer::Family::Dual).unwrap(),
        state: 11,
    }
}

#[test]
fn one_parent_change_per_interface_after_link_commit_on_both_slots() {
    let mut cache = RadioUpdates::default();
    for slot in Slot::ALL {
        let start = RadioFields::base(
            Radio {
                access: 0,
                registration: 4,
                packet: 0,
                ..radio(slot, 1)
            },
            6,
        );
        assert!(events(slot, cache.update(slot, Some((owner(slot, 1), start)))).is_empty());
    }
    for slot in Slot::ALL {
        let active = Radio {
            quality: (73, true),
            ..radio(slot, 1)
        };
        let view = link(slot);
        let mut current = RadioFields::base(active, view.state);
        current.mask = u32::from(slot == Slot::Two);
        current.connected = true;
        let commit = Some((view.owner, current));
        let mut messages = view.configuration_changes(Default::default());
        messages.extend(events(slot, cache.update(slot, commit)));
        assert_eq!(messages.len(), 5);
        let conf = fields(&messages[0], &view.path(), BEARER);
        assert!(conf.contains_key("Ip4Config") && conf.contains_key("Ip6Config"));
        assert!(!conf.contains_key("Connected"));
        let up = fields(&messages[1], &view.path(), BEARER);
        assert_eq!(up["Connected"].0.as_i64(), Some(1));
        let parent = fields(&messages[2], &modem(slot), MODEM);
        assert_eq!(
            keys(&parent),
            BTreeSet::from(["AccessTechnologies", "Bearers", "SignalQuality", "State"])
        );
        assert_eq!(paths(&parent["Bearers"]), [bearer::path(slot)]);
        let network = fields(&messages[3], &modem(slot), REG);
        let mut names = BTreeSet::from(["RegistrationState", "PacketServiceState"]);
        if slot == Slot::Two {
            names.insert("EnabledFacilityLocks");
            assert_eq!(network["EnabledFacilityLocks"].0.as_u64(), Some(1));
        }
        assert_eq!(keys(&network), names);
        let transition = &messages[4];
        assert_eq!(transition.path().as_deref(), Some(&*modem(slot)));
        assert_eq!(transition.interface().as_deref(), Some(MODEM));
        assert_eq!(transition.member().as_deref(), Some("StateChanged"));
        assert_eq!(transition.read3::<i32, i32, u32>().unwrap(), (6, 11, 0));

        let project = |s: Slot, r: Radio| {
            assert_eq!(s, slot);
            let mut out = device(s, r);
            view.modem(&mut out);
            current
                .delta(RadioFields::base(r, view.state))
                .project(&mut out);
            out
        };
        let get = |interface: &str, key: Option<&str>| {
            read_modem(
                &read(slot, interface, key),
                methods,
                |s| (s == slot).then_some(active),
                project,
            )
            .unwrap()
            .unwrap()
        };
        let exported = replacement_signals(slot, None, Some(project(slot, active)));
        let (_, added) = exported[0].read2::<ObjectPath, Interfaces>().unwrap();
        for (interface, changed) in [(MODEM, parent), (REG, network)] {
            let all = get(interface, None).read1::<Props>().unwrap();
            assert_eq!(keys(&all), keys(&added[interface]));
            for (name, value) in changed {
                let single = get(interface, Some(&name)).read1::<Value>().unwrap();
                for actual in [&value, &single, &all[&name], &added[interface][&name]] {
                    assert_eq!(actual.0.signature(), value.0.signature());
                    match name.as_str() {
                        "SignalQuality" => {
                            let mut pair = actual.0.as_iter().unwrap();
                            assert_eq!(pair.next().unwrap().as_u64(), Some(73));
                            assert_eq!(pair.next().unwrap().as_i64(), Some(1));
                            assert!(pair.next().is_none());
                        }
                        "Bearers" => assert_eq!(paths(actual), paths(&value)),
                        "State" => assert_eq!(actual.0.as_i64(), value.0.as_i64()),
                        _ => assert_eq!(actual.0.as_u64(), value.0.as_u64()),
                    }
                }
            }
        }
        assert!(events(slot, cache.update(slot, commit)).is_empty());
        let down = crate::bearers::View {
            config: Default::default(),
            state: 8,
            ..view
        };
        current.connected = false;
        current.network.state = down.state;
        let mut off = down.configuration_changes(view.config);
        off.extend(events(
            slot,
            cache.update(slot, Some((view.owner, current))),
        ));
        assert_eq!(off.len(), 3);
        assert_eq!(
            fields(&off[0], &view.path(), BEARER)["Connected"]
                .0
                .as_i64(),
            Some(0)
        );
        let parent = fields(&off[1], &modem(slot), MODEM);
        assert_eq!(keys(&parent), BTreeSet::from(["State", "Bearers"]));
        assert!(paths(&parent["Bearers"]).is_empty());
        assert_eq!(off[2].read3::<i32, i32, u32>().unwrap(), (11, 8, 0));
    }
}

#[test]
fn hidden_changes_commit_and_a_rebound_path_never_compares_two_cards() {
    let mut cache = RadioUpdates::default();
    for slot in Slot::ALL {
        let mut now = RadioFields::base(radio(slot, 1), 8);
        let previous = owner(slot, 1);
        let rebound = owner(slot, 2);
        let _ = cache.update(slot, Some((previous, now)));
        now.network.state = 7;
        now.quality = (20, true);
        let delta = cache.update(slot, Some((previous, now)));
        assert_eq!(
            keys(&delta.modem),
            BTreeSet::from(["SignalQuality", "State"])
        );
        assert!(delta.reg.is_empty());
        assert_eq!(delta.state, Some((8, 7)));
        delta.emit(slot, false, |_| panic!("hidden modem")).unwrap();
        assert!(events(slot, cache.update(slot, Some((previous, now)))).is_empty());
        now.quality = (20, false);
        now.unlock = 2;
        let messages = events(slot, cache.update(slot, Some((previous, now))));
        assert_eq!(messages.len(), 1);
        assert_eq!(
            keys(&fields(&messages[0], &modem(slot), MODEM)),
            BTreeSet::from(["SignalQuality", "UnlockRequired"])
        );
        now = RadioFields::base(radio(slot, 2), 6);
        assert!(events(slot, cache.update(slot, Some((rebound, now)))).is_empty());
        now.network.state = 8;
        let after = events(slot, cache.update(slot, Some((rebound, now))));
        assert_eq!(after.len(), 2);
        assert_eq!(
            keys(&fields(&after[0], &modem(slot), MODEM)),
            BTreeSet::from(["State"])
        );
        assert_eq!(after[1].read3::<i32, i32, u32>().unwrap(), (6, 8, 0));
        assert!(events(slot, cache.update(slot, None)).is_empty());
        now.network.state = 2;
        assert!(events(slot, cache.update(slot, Some((owner(slot, 3), now)))).is_empty());
    }
}

#[test]
fn internet_changes_preserve_every_announced_mms_path_exactly_once() {
    let slot = Slot::One;
    let owner = owner(slot, 1);
    let mut cache = RadioUpdates::default();
    let mut now = RadioFields::base(radio(slot, 1), 11);
    // Exercise both possible orders at the publisher boundary, even though
    // current_mms requires a confirmed Internet path before activation.
    for (before, after) in [(false, false), (true, true), (true, false), (false, true)] {
        now.mms = before;
        now.connected = false;
        let _ = cache.update(slot, Some((owner, now)));
        now.mms = after;
        now.connected = true;
        let messages = events(slot, cache.update(slot, Some((owner, now))));
        if before == after {
            assert_eq!(messages.len(), 1);
            let props = fields(&messages[0], &modem(slot), MODEM);
            let expected = if after {
                vec![bearer::BEARER1, bearer::MMS_BEARER]
            } else {
                vec![bearer::BEARER1]
            };
            assert_eq!(paths(&props["Bearers"]), expected);
        } else {
            // The MMS publication emits its own complete listing.
            assert!(messages.is_empty());
        }
        now.connected = false;
        now.mms = before;
        let messages = events(slot, cache.update(slot, Some((owner, now))));
        if before == after {
            assert_eq!(messages.len(), 1);
            assert!(paths(&fields(&messages[0], &modem(slot), MODEM)["Bearers"]).is_empty());
        } else {
            assert!(messages.is_empty());
        }
    }
}

#[test]
fn malformed_hidden_and_unrelated_reads_do_not_project_parent_fields() {
    for slot in Slot::ALL {
        let active = radio(slot, 1);
        let request = read(slot, MODEM, Some("State"));
        assert!(read_modem(&request, methods, |_| None, |_, _| panic!("hidden")).is_none());
        let malformed = request.append1(3u32);
        assert!(read_modem(
            &malformed,
            methods,
            |_| Some(active),
            |_, _| panic!("malformed")
        )
        .unwrap()
        .is_err());
        let set = Message::new_method_call(MM, modem(slot), PROPS, "Set")
            .unwrap()
            .append3(MODEM, "State", value(8i32));
        for other in [
            set,
            read(slot, MESSAGING, Some("Messages")),
            read(slot, MESSAGING, None),
            read(slot, VOICE, None),
            read(slot, USSD, None),
        ] {
            assert!(read_modem(
                &other,
                methods,
                |_| panic!("unrelated"),
                |_, _| panic!("unrelated")
            )
            .is_none());
        }
        let unknown = read(slot, MODEM, Some("Unknown"));
        assert!(read_modem(&unknown, methods, |_| Some(active), device)
            .unwrap()
            .is_err());
    }
}

#[test]
fn each_messages_read_rechecks_the_current_owner_before_returning_paths() {
    for slot in Slot::ALL {
        let (mut backend, owner, _) = super::announcement_tests::incoming(slot);
        let delivered = backend
            .incoming(owner, 1, String::new(), Some("fixture".into()))
            .unwrap();
        let draft = backend
            .draft_sms(owner, "00001".into(), "fixture".into(), Default::default())
            .unwrap();
        let row = backend.object(delivered).unwrap();
        let local = backend.object(draft).unwrap();
        let mut checks = 0;
        for (i, valid) in [true, false, false, true].into_iter().enumerate() {
            let key = (i % 2 == 0).then_some("Messages");
            let msg = read(slot, MESSAGING, key);
            let result = read_properties(
                &msg,
                methods,
                |s| s == slot,
                |target| {
                    assert_eq!(target.slot, owner.slot);
                    assert_eq!(target.interface, MESSAGING);
                    Some(messaging_fields(Some(STORAGE_ME), target.key, || {
                        let view = InboxView::for_list(Service::Messaging, owner, || {
                            checks += 1;
                            valid
                        });
                        [row, local]
                            .into_iter()
                            .filter(|o| {
                                view.permits(o, o.id == delivered, || {
                                    panic!("duplicate verification")
                                })
                            })
                            .map(|o| child(o.id, o.state))
                            .collect()
                    }))
                },
            )
            .unwrap()
            .unwrap();
            let received = if key.is_some() {
                paths(&result.read1::<Value>().unwrap())
            } else {
                paths(&result.read1::<Props>().unwrap()["Messages"])
            };
            let mut expected = Vec::new();
            if valid {
                expected.push(child(row.id, row.state).to_string());
            }
            expected.push(child(local.id, local.state).to_string());
            assert_eq!(received, expected);
            assert_eq!(checks, i + 1);
        }
    }
}
