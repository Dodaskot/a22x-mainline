//! D18 Internet rows. Inject the observation and the independent link
//! receipt into the real bearer state machine. No bus or link helper.
use super::{bearer, current_setup, files, service, Binding, Operation, Outcome, Slot};

fn setup(slot: Slot) -> (service::Setup, files::Snapshot) {
    let op = Operation {
        binding: Binding {
            slot,
            generation: 1,
        },
        serial: 7,
    };
    let session = files::Session::parse("test 2001:db8::1 v4=192.0.2.1").unwrap();
    let setup = service::Setup {
        op,
        session,
        family: bearer::Family::Dual,
    };
    let snapshot = files::Snapshot {
        selected: Some(slot),
        explicit: Some(slot),
        owner: Some(slot),
        radio_on: true,
        mobile_enabled: true,
        status: files::Status {
            pdn: Some(5),
            faults: [Some(0); 4],
            registered: Some(12),
            state: Some(2),
            stamps_ms: [Some(100); 5],
        },
        lane: Some(files::Lane {
            slot,
            phase: 5,
            want: 0,
            step: 0,
            fail: 0,
            switches: 1,
        }),
        now_ns: 1_000_000_000,
        monotonic_ms: 1000,
        session: Some(session),
        ..Default::default()
    };
    (setup, snapshot)
}

#[test]
fn owner_loss_before_issue_retires_only_the_local_nm_offer() {
    use super::{keep_nm_offer, Error};
    for slot in Slot::ALL {
        let (setup, _) = setup(slot);
        let op = setup.op;
        let mut later = op;
        later.serial += 1;
        let mut replaced = op;
        replaced.binding.generation += 1;
        let mut peer = op;
        peer.binding.slot = Slot::ALL[1 - slot as usize];
        assert_eq!(keep_nm_offer(op, Some(op), false), Ok(true));
        for pending in [None, Some(later), Some(replaced), Some(peer)] {
            assert_eq!(keep_nm_offer(op, pending, false), Ok(false));
            assert_eq!(keep_nm_offer(op, pending, true), Err(Error::Aborted));
        }
        assert_eq!(keep_nm_offer(op, Some(op), true), Err(Error::Aborted));
    }
}

#[test]
fn choice_missing_is_distinct_from_invalid_and_cannot_replace_an_explicit_choice() {
    use files::Setting::{Invalid, Missing, Text};
    for (setting, wanted) in [
        (Missing, Some(Slot::One)),
        (Invalid, None),
        (Text(""), None),
        (Text(" "), None),
        (Text(" 1\n"), Some(Slot::One)),
        (Text("\t2\r\n"), Some(Slot::Two)),
        (Text("01"), None),
        (Text("1\n2"), None),
        (Text("3"), None),
    ] {
        assert_eq!(service::net::data_choice(setting), wanted);
    }
    let (setup, first) = setup(Slot::One);
    let absent = files::Snapshot {
        explicit: None,
        now_ns: first.now_ns + 1,
        ..first
    };
    assert!(!current_setup(&setup, first, absent));
    let later = files::Snapshot {
        now_ns: absent.now_ns + 1,
        ..absent
    };
    assert!(current_setup(&setup, absent, later));
}

#[test]
fn the_first_link_change_needs_a_current_pdn_cut_inside_the_original_budget() {
    use super::{can_begin_link_change, SAMPLE};
    for slot in Slot::ALL {
        let (_, first) = setup(slot);
        let mut fresh = files::Snapshot {
            now_ns: first.now_ns + 17_000_000,
            ..first
        };
        let now = fresh.now_ns;
        let until = now + SAMPLE + 2;
        assert!(can_begin_link_change(slot, first, fresh, now, until));
        for (t, limit) in [(now - 1, until), (now + SAMPLE + 1, until), (now, now)] {
            assert!(!can_begin_link_change(slot, first, fresh, t, limit));
        }
        fresh.status.pdn = Some(0);
        assert!(!can_begin_link_change(slot, first, fresh, now, until));
        fresh.status.pdn = first.status.pdn;
        fresh.status.stamps_ms[4] = Some(101);
        assert!(!can_begin_link_change(slot, first, fresh, now, until));
    }
}

#[test]
fn reused_alias_is_insufficient_after_a_context_or_policy_change() {
    for slot in Slot::ALL {
        let (setup, first) = setup(slot);
        let fresh = files::Snapshot {
            now_ns: first.now_ns + 1,
            ..first
        };
        assert!(current_setup(&setup, first, fresh));
        for change in 0..15 {
            let mut last = fresh;
            match change {
                0 => last.status.stamps_ms[4] = Some(101),
                1 => last.status.pdn = Some(0),
                2 => last.status.faults[1] = Some(1),
                3 => last.lane.as_mut().unwrap().switches += 1,
                4 => last.lane.as_mut().unwrap().want = 1,
                5 => last.lane.as_mut().unwrap().fail = 1,
                6 => last.mobile_enabled = false,
                7 => last.radio_on = false,
                8 => last.dns64 = files::Dns64::parse(b"2001:db8::53"),
                9 => last.selected = None,
                10 => last.owner = None,
                11 => last.session = None,
                12 => last.now_ns = first.now_ns,
                13 => last.monotonic_ms -= 1,
                _ => {
                    last.session =
                        Some(files::Session::parse("test 2001:db8::2 v4=192.0.2.1").unwrap())
                }
            }
            assert!(!current_setup(&setup, first, last), "{slot:?} {change}");
            let reason = match change {
                0 => "pdn-epoch",
                1 => "pdn",
                2 => "fault",
                3..=5 => "lane",
                6..=7 => "policy",
                8 => "dns",
                9..=10 => "selection",
                11 | 14 => "session",
                _ => "clock-or-incomplete",
            };
            assert_eq!(super::link_change_reason(slot, first, Some(last)), reason);
        }
        let mut changed_primary = fresh;
        changed_primary.status.state = Some(6);
        assert_eq!(super::link_change_reason(slot, first, None), "no-cut");
        if slot == Slot::One {
            assert_eq!(
                super::link_change_reason(slot, first, Some(changed_primary)),
                "registration"
            );
        }
        assert_eq!(
            current_setup(&setup, first, changed_primary),
            slot == Slot::Two
        );
    }
}

fn published(slot: Slot, outcome: Outcome) -> (bearer::State, Binding, bearer::Snapshot) {
    let (setup, first) = setup(slot);
    let binding = setup.op.binding;
    let serial = setup.op.serial;
    let (packet, advertised, roaming) = match slot {
        Slot::One => (2, 1, bearer::Roaming::Home),
        Slot::Two => (6, 5, bearer::Roaming::Away),
    };
    let snapshot = bearer::Snapshot {
        selected: first.selected,
        owner: first.owner,
        session: first.session,
        visible: true,
        present: true,
        peer_idle: true,
        mobile_enabled: true,
        radio_on: true,
        registration: Some(bearer::Registration {
            binding,
            packet,
            advertised,
        }),
        ..Default::default()
    };
    let mut state = bearer::State::default();
    let seen = state
        .observe(binding, 1, bearer::Event::Snapshot(snapshot))
        .unwrap();
    assert!(seen.action.is_none());
    let req = bearer::Request::SimpleConnect(bearer::Options {
        roaming,
        family: Some(setup.family),
    });
    let started = state.prepare(binding, serial, 2, req).unwrap();
    assert!(matches!(
        started.action,
        Some(bearer::Action::Setup {
            activation: None,
            ..
        })
    ));
    assert!(started.reply.is_none() && !state.connected(slot));
    let done = state
        .observe(
            binding,
            3,
            bearer::Event::Completed {
                serial,
                outcome,
                activation: None,
                snapshot,
            },
        )
        .unwrap();
    assert_eq!(
        done.reply.unwrap().result.is_ok(),
        outcome == Outcome::Confirmed
    );
    assert_eq!(state.connected(slot), outcome == Outcome::Confirmed);
    (state, binding, snapshot)
}

#[test]
fn both_slots_withdraw_addresses_and_never_treat_a_policy_change_as_lost_pdn() {
    for slot in Slot::ALL {
        for change in 0..5 {
            let (mut state, binding, mut snapshot) = published(slot, Outcome::Confirmed);
            let config = state.config(slot);
            assert!(config.connected() && config.ipv4.is_some() && config.ipv6.is_some());
            match change {
                0 => snapshot.session = None,
                1 => snapshot.registration = None,
                2 => snapshot.selected = None,
                3 => snapshot.mobile_enabled = false,
                _ => snapshot.radio_on = false,
            }
            let update = state
                .observe(binding, 4, bearer::Event::Snapshot(snapshot))
                .unwrap();
            assert_eq!(update.withdrawn, Some(slot));
            assert_eq!(update.primary_down, change == 0 && slot == Slot::One);
            assert!(state.config(slot) == bearer::Config::default());
            assert!(state.list_bearers(slot).next().is_none());
            assert!(!state.connected(slot));
        }
    }
}

#[test]
fn disconnect_respects_hold_and_unknown_setup_is_never_replayed() {
    for slot in Slot::ALL {
        for held in [true, false] {
            let (mut state, binding, mut snapshot) = published(slot, Outcome::Confirmed);
            snapshot.mms_present = slot == Slot::One;
            snapshot.held = held;
            let _ = state
                .observe(binding, 4, bearer::Event::Snapshot(snapshot))
                .unwrap();
            let closed = state
                .prepare(binding, 8, 5, bearer::Request::BearerDisconnect)
                .unwrap();
            assert_eq!(closed.reset_mms, slot == Slot::One && !held);
            assert!(!closed.primary_down && !state.connected(slot));
            assert!(state.config(slot) == bearer::Config::default());
        }
        let (mut state, binding, _) = published(slot, Outcome::Unknown);
        assert_eq!(state.unresolved(), Some((binding, 7)));
        assert!(state
            .prepare(binding, 8, 5, bearer::Request::BearerConnect)
            .is_err());
        assert_eq!(state.unresolved(), Some((binding, 7)));
    }
}

#[test]
fn address_precedes_connected_and_one_update_withdraws_both_families() {
    use crate::bus::{Props, BEARER, MODEM, PROPS};
    use dbus::arg::prop_cast;

    fn fields(msg: &dbus::Message, iface: &str) -> Props {
        assert_eq!(msg.interface().as_deref(), Some(PROPS));
        assert_eq!(msg.member().as_deref(), Some("PropertiesChanged"));
        let (actual, values, invalid) = msg.read3::<String, Props, Vec<String>>().unwrap();
        assert_eq!(actual, iface);
        assert!(invalid.is_empty());
        values
    }

    for slot in Slot::ALL {
        let (mut state, owner, mut snapshot) = published(slot, Outcome::Confirmed);
        let up = super::View {
            owner,
            config: state.config(slot),
            state: 11,
        };
        let added = up.changes(Default::default());
        assert_eq!(added.len(), 3);
        let addresses = fields(&added[0], BEARER);
        assert!(!addresses.contains_key("Connected"));
        for key in ["Ip4Config", "Ip6Config", "Interface", "Properties"] {
            assert!(addresses.contains_key(key));
        }
        assert_eq!(
            prop_cast::<bool>(&fields(&added[1], BEARER), "Connected"),
            Some(&true)
        );
        assert!(fields(&added[2], MODEM).contains_key("Bearers"));
        assert_eq!(up.list(), [up.path()]);

        snapshot.session = None;
        let update = state
            .observe(owner, 4, bearer::Event::Snapshot(snapshot))
            .unwrap();
        assert_eq!(update.withdrawn, Some(slot));
        let down = super::View {
            owner,
            config: state.config(slot),
            state: 8,
        };
        let withdrawn = down.changes(up.config);
        assert_eq!(withdrawn.len(), 2);
        let cleared = fields(&withdrawn[0], BEARER);
        assert_eq!(prop_cast::<bool>(&cleared, "Connected"), Some(&false));
        assert!(prop_cast::<String>(&cleared, "Interface")
            .unwrap()
            .is_empty());
        assert!(fields(&withdrawn[1], MODEM).contains_key("Bearers"));
        assert!(down.list().is_empty() && down.changes(down.config).is_empty());
        let stable = down.discover();
        let fixed = &stable[BEARER];
        for key in ["Ip4Config", "Ip6Config"] {
            assert!(cleared.contains_key(key));
            let ip = prop_cast::<Props>(fixed, key).unwrap();
            assert_eq!(ip.len(), 1);
            assert_eq!(prop_cast::<u32>(ip, "method"), Some(&0));
        }
        assert_eq!(prop_cast::<i32>(fixed, "ProfileId"), Some(&-1));
        for key in ["Stats", "Properties"] {
            assert!(prop_cast::<Props>(fixed, key).unwrap().is_empty());
        }
    }
}

#[test]
fn replacement_session_never_keeps_the_old_public_addresses_or_explicitly_redials() {
    for slot in Slot::ALL {
        let (mut state, owner, mut snapshot) = published(slot, Outcome::Confirmed);
        snapshot.session = Some(files::Session::parse("test 2001:db8::8 v4=192.0.2.8").unwrap());
        let change = state
            .observe(owner, 4, bearer::Event::Snapshot(snapshot))
            .unwrap();
        assert_eq!(change.withdrawn, Some(slot));
        assert!(change.action.is_none() && !change.primary_down);
        assert!(state.config(slot) == bearer::Config::default());
        if slot == Slot::One {
            assert_eq!(
                change.reconnect,
                Some(bearer::Reconnect::Schedule {
                    slot,
                    delay_ns: 4_000_000_000
                })
            );
        }
        let mut next = owner;
        next.generation += 1;
        snapshot.registration.as_mut().unwrap().binding = next;
        let _ = state
            .observe(next, 5, bearer::Event::Snapshot(snapshot))
            .unwrap();
        assert!(state
            .prepare(owner, 8, 6, bearer::Request::BearerConnect)
            .is_err());
        assert!(!state.connected(slot) && state.pending().is_none());
    }
}
