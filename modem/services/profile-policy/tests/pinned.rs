mod common;
use a22x_network_core::{DEVICE_IDS, PORTS};
use a22x_profile_policy::*;
use common::{operator, reserved};

const OWNER: &str = ":1.31";
const FIRST: &str = "/org/freedesktop/NetworkManager/Settings/1";
const SECOND: &str = "/org/freedesktop/NetworkManager/Settings/2";

fn binding(slot: Slot) -> Binding {
    Binding {
        slot,
        generation: 7,
    }
}

fn policy(slot: Slot) -> DevicePolicy<'static> {
    DevicePolicy {
        device: DEVICE_IDS[slot as usize],
        ..common::POLICY
    }
}

fn row(slot: Slot, managed: bool) -> Row<'static> {
    let i = slot as usize;
    let mut profile = if managed { reserved() } else { operator() };
    profile.gsm.device_id = DEVICE_IDS[i];
    profile.connection.interface_name = PORTS[i];
    Row {
        path: [FIRST, SECOND][i],
        profile,
    }
}

#[test]
fn explicit_pair_for_either_slot_is_independent_of_order_and_peer_priority() {
    for slot in Slot::ALL {
        let i = slot as usize;
        let b = binding(slot);
        let ctx = Context {
            device: DEVICE_IDS[i],
            port: PORTS[i],
            home: common::POLICY.home,
            roaming: Some(false),
            ..Default::default()
        };
        for managed in [false, true] {
            let mut rows = Slot::ALL.map(|s| row(s, managed));
            rows[1 - i].profile.connection.priority = i32::MAX;
            let own = rows[i];
            assert_eq!(auto_pinned(&own.profile, b), managed);
            assert!(!auto_pinned(&rows[1 - i].profile, b));
            for pair in [rows, [rows[1], rows[0]]] {
                let allowed = accepted_pinned(&pair, b, policy(slot)).unwrap();
                assert_eq!(allowed.path, own.path);
                assert_eq!(
                    allowed.kind,
                    if managed { Kind::Auto } else { Kind::Operator }
                );
                assert_eq!(prefer_pinned(&pair, b, ctx).unwrap().path, own.path);
                let active = Context {
                    active: Some(rows[1 - i].path),
                    ..ctx
                };
                assert_eq!(
                    prefer_pinned(&pair, b, active).err(),
                    Some(Reject::UnmatchedActive)
                );
                let active = Context {
                    active: Some(own.path),
                    ..ctx
                };
                assert_eq!(prefer_pinned(&pair, b, active).unwrap().kind, Kind::Active);
            }
            // The original unpinned policy still needs the old profile format.
            assert!(accepted(&[own], policy(slot)).is_none());
        }
    }
}

#[test]
fn missing_crossed_or_card_bound_fields_never_establish_ownership() {
    for slot in Slot::ALL {
        let i = slot as usize;
        let b = binding(slot);
        for managed in [false, true] {
            for device in ["", DEVICE_IDS[0], DEVICE_IDS[1], "unknown"] {
                for port in ["", PORTS[0], PORTS[1], "a22x0"] {
                    for sim in ["", "nonempty", "0000000000"] {
                        let mut v = row(slot, managed);
                        v.profile.gsm.device_id = device;
                        v.profile.connection.interface_name = port;
                        v.profile.gsm.sim_id = sim;
                        assert_eq!(
                            accepted_pinned(&[v], b, policy(slot)).is_some(),
                            device == DEVICE_IDS[i]
                                && (port == PORTS[i] || port.is_empty())
                                && sim.is_empty()
                        );
                    }
                }
            }
        }
        let mut restricted = row(slot, false);
        restricted.path = "restricted";
        restricted.profile.gsm.sim_id = "nonempty";
        assert!(accepted_pinned(&[row(slot, false), restricted], b, policy(slot)).is_none());
        let op = Operation {
            binding: b,
            serial: 1,
        };
        let wrong = DevicePolicy {
            device: DEVICE_IDS[1 - i],
            ..policy(slot)
        };
        assert!(ReadSettings::<u8>::start_pinned(op, 0, wrong).is_err());
        assert!(accepted_pinned(
            &[row(slot, false)],
            Binding { generation: 0, ..b },
            policy(slot)
        )
        .is_none());
    }
}

#[test]
fn complete_gsm_stamp_includes_the_other_slot() {
    for slot in Slot::ALL {
        for drift in [false, true] {
            let op = Operation {
                binding: binding(slot),
                serial: 9,
            };
            let mut r = ReadSettings::<u8>::start_pinned(op, 0, policy(slot)).unwrap();
            let rows = Slot::ALL.map(|s| row(s, true));
            let mut pass = 0;
            let mut calls = 0;
            let end = loop {
                let call = r.effect().unwrap();
                let (sender, reply) = match call.effect {
                    Effect::GetNameOwner => (DBUS, Reply::Owner(OWNER)),
                    Effect::ListConnections { .. } => {
                        pass += 1;
                        (OWNER, Reply::Paths(&[SECOND, FIRST]))
                    }
                    Effect::GetSettings { path, .. } => {
                        let i = usize::from(path == SECOND);
                        let changed = drift && pass == 2 && i != slot as usize;
                        (
                            OWNER,
                            Reply::Settings {
                                profile: &rows[i].profile,
                                stamp: u8::from(changed),
                            },
                        )
                    }
                };
                calls += 1;
                if let Some(done) = r
                    .advance(call.ticket, calls, Source::SameBus(sender), reply)
                    .unwrap()
                {
                    break done;
                }
            };
            assert_eq!(calls, 9);
            assert_eq!(end.op, op);
            if drift {
                assert_eq!(end.result.err(), Some(Error::Stale));
            } else {
                assert_eq!(
                    end.result.unwrap().choice.path.as_ref(),
                    rows[slot as usize].path
                );
            }
            assert!(r.effect().is_none());
        }
    }
}
