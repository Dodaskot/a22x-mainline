// SPDX-License-Identifier: MIT
use super::*;
use a22x_profile_policy::{Operation, CALL_NS, DBUS, NM, SETTINGS};
use dbus::arg::{IterAppend, PropMap, RefArg, Variant};
use dbus::strings::BusName;
use dbus::Signature;
use std::collections::HashMap;

const PIN_ONE: u32 = 2048;
pub(super) const PIN_TWO: u32 = 4096;
const WRONG_PORT: u32 = 8192;
const BUS: &str = ":1.31";
const CONNECTION: usize = 1;
const DAEMON: &str = ":1.19";
type Groups = HashMap<String, PropMap>;
fn set(g: &mut Groups, section: &str, key: &str, val: impl RefArg + 'static) {
    g.entry(section.into())
        .or_default()
        .insert(key.into(), Variant(Box::new(val)));
}
fn row(case: u32, other: bool, second: bool) -> Groups {
    let mut group = Groups::new();
    set(&mut group, "connection", "type", "gsm".to_string());
    set(&mut group, "connection", "autoconnect", case & 4 == 0);
    set(&mut group, "gsm", "auto-config", case & 1 == 0);
    set(&mut group, "gsm", "home-only", case & 8 != 0);
    set(
        &mut group,
        "gsm",
        "sim-operator-id",
        if case & 2 != 0 { "00102" } else { "00101" }.to_string(),
    );
    set(&mut group, "ipv4", "method", "auto".to_string());
    set(&mut group, "ipv4", "never-default", case & 16 != 0);
    set(
        &mut group,
        "ipv6",
        "method",
        if case & 32 != 0 { "ignore" } else { "auto" }.to_string(),
    );
    set(&mut group, "user", "data", HashMap::<String, String>::new());
    let mut values = vec![1u32, 2, 3];
    if case & 64 != 0 {
        set(&mut group, "gsm", "initial-eps-bearer-configure", true);
    }
    if case & 128 != 0 {
        set(&mut group, "gsm", "apn", "".to_string());
    }
    if other {
        set(&mut group, "gsm", "device-id", "elsewhere".to_string());
        if second && case & 256 != 0 {
            values[2] = 4
        }
    } else if second && case & 1024 != 0 {
        values[0] = 5
    }
    if case & (PIN_ONE | PIN_TWO) != 0 {
        let own = case & PIN_TWO != 0;
        let second_slot = own != other;
        let second_port = second_slot != (case & WRONG_PORT != 0);
        set(
            &mut group,
            "gsm",
            "device-id",
            if second_slot {
                "a22x-slot2"
            } else {
                "a22x-modem"
            }
            .to_string(),
        );
        set(
            &mut group,
            "connection",
            "interface-name",
            if second_port {
                "a22x-sim2"
            } else {
                "a22x-sim1"
            }
            .to_string(),
        );
    }
    set(&mut group, "fixture", "opaque", values);
    group
}

fn new(case: u32) -> Read {
    Read::new(
        Operation {
            binding: OWNER,
            serial: 1,
        },
        NOW,
        DevicePolicy {
            device: "fixture",
            home: "00101",
            roaming: case & 512 != 0,
        },
    )
    .unwrap()
}

pub(super) fn call(read: &mut Read, id: u32, now: u64) -> Message {
    let mut out = None;
    assert!(read
        .step_with(CONNECTION, BUS, now, |mut m| {
            assert!(!m.get_auto_start());
            m.set_sender(Some(BusName::new(BUS).unwrap()));
            m.set_serial(id);
            out = Some(m);
            Ok(id)
        })
        .is_none());
    assert!(read
        .step_with(CONNECTION, BUS, now, |_| panic!("second call pending"))
        .is_none());
    out.unwrap()
}
pub(super) fn response(msg: &Message, case: u32, second: bool) -> Message {
    let mut reply = msg.method_return();
    let dest = msg.destination().unwrap();
    reply.set_sender(Some(dest.clone()));
    match &*msg.member().unwrap() {
        "GetNameOwner" => {
            assert_eq!(&*dest, DBUS);
            assert_eq!(msg.get1::<&str>(), Some(NM));
            reply.append1(DAEMON)
        }
        "ListConnections" => {
            assert_eq!(&*dest, DAEMON);
            let mut paths = [2, 1]
                .into_iter()
                .map(|n| dbus::Path::new(format!("{SETTINGS}/{n}")).unwrap())
                .collect::<Vec<_>>();
            if second {
                paths.reverse()
            }
            reply.append1(paths)
        }
        "GetSettings" => {
            assert_eq!(&*dest, DAEMON);
            reply.append1(row(case, msg.path().unwrap().ends_with("/2"), second))
        }
        _ => panic!("unexpected operation"),
    }
}

#[test]
fn python_policy_matches_in_memory_bus() {
    let mut compared = 0;
    for line in reference().lines().filter(|l| l.starts_with("N ")) {
        let mut t = line.split_ascii_whitespace().skip(1);
        let case: u32 = t.next().unwrap().parse().unwrap();
        let expected = t.next().unwrap() == "1";
        let count: u32 = t.next().unwrap().parse().unwrap();
        assert_eq!(compared, case);
        let mut read = new(case);
        for index in 1..=count {
            let msg = call(&mut read, index, NOW);
            let reply = response(&msg, case, index >= 6);
            let result = read.dispatch(NOW, &reply);
            if index == count {
                let d = result.unwrap();
                assert_eq!(d.allowed(), expected, "case {case}");
                if let Ok(accepted) = d.result {
                    assert_eq!(&*accepted.owner, DAEMON);
                    assert!(accepted.choice.path.ends_with("/1"));
                }
                assert!(read.deadline_ns().is_none());
            } else {
                assert!(
                    result.is_none(),
                    "early result for case {case}, call {index}"
                );
            }
        }
        compared += 1;
    }
    assert_eq!(compared, 2048);
}

#[test]
fn forged_late_and_unrelated_traffic_is_not_consumed() {
    let mut read = new(0);
    let msg = call(&mut read, 51, NOW);
    let mut bad = response(&msg, 0, false);
    bad.set_sender(Some(BusName::new(":1.13").unwrap()));
    assert!(read.dispatch(NOW, &bad).is_none());
    bad.set_sender(Some(BusName::new(DBUS).unwrap()));
    bad.set_destination(Some(BusName::new(":1.25").unwrap()));
    assert!(read.dispatch(NOW, &bad).is_none());
    let reply = response(&msg, 0, false);
    assert!(read.dispatch(NOW, &reply).is_none());
    let msg2 = call(&mut read, 52, NOW);
    assert_eq!(&*msg2.destination().unwrap(), DAEMON);
    assert!(read.dispatch(NOW, &reply).is_none());
    let end = read
        .dispatch(NOW + CALL_NS, &response(&msg2, 0, false))
        .unwrap();
    assert!(matches!(end.result, Err(Error::Timeout)));
}

#[test]
fn stale_clock_owner_change_wrong_bus_and_send_failure_close() {
    for case in 0..5 {
        let mut r = new(0);
        if case == 0 {
            assert!(!r
                .step_with(CONNECTION, BUS, NOW, |_| Err(Error::Rejected))
                .unwrap()
                .allowed());
            continue;
        }
        let msg = call(&mut r, 7, NOW + 1);
        let end = match case {
            1 => r.step_with(CONNECTION, ":1.45", NOW + 1, |_| panic!()),
            2 => r.dispatch(NOW, &response(&msg, 0, false)),
            3 => {
                let mut changed =
                    Message::new_signal("/org/freedesktop/DBus", DBUS, "NameOwnerChanged")
                        .unwrap()
                        .append3(NM, DAEMON, ":1.20");
                changed.set_sender(Some(BusName::new(DBUS).unwrap()));
                r.dispatch(NOW + 1, &changed)
            }
            4 => {
                let bad = response(&msg, 0, false).append1(1u32);
                r.dispatch(NOW + 1, &bad)
            }
            _ => unreachable!(),
        };
        assert!(!end.unwrap().allowed());
        assert_eq!(r.deadline_ns(), None);
    }
}

#[test]
fn reject_duplicate_keys_malformed_types_and_large_data() {
    let mut read = new(0);
    let msg = call(&mut read, 1, NOW);
    let mut d = msg.method_return();
    IterAppend::new(&mut d).append_dict(
        &Signature::new("s").unwrap(),
        &Signature::new("a{sv}").unwrap(),
        |a| {
            for _ in 0..2 {
                a.append_dict_entry(|e| {
                    e.append("gsm");
                    e.append(PropMap::new());
                });
            }
        },
    );
    assert!(codec::settings(&d).is_err());
    let mut bad = row(0, false, false);
    set(&mut bad, "gsm", "auto-config", 1u32);
    assert!(codec::settings(&msg.method_return().append1(bad)).is_err());
    let mut big = row(0, false, false);
    set(&mut big, "opaque", "extra", "x".repeat(8193));
    assert!(codec::settings(&msg.method_return().append1(big)).is_err());
    let mut full = row(0, false, false);
    set(&mut full, "opaque", "extra", vec![0u8; 8192]);
    assert!(codec::settings(&msg.method_return().append1(full)).is_err());
}

#[test]
fn preserve_exact_dbus_types_for_unprojected_values() {
    let mut read = new(0);
    let msg = call(&mut read, 1, NOW);
    let mut a = row(0, false, false);
    set(&mut a, "opaque", "other", (1u32, "v".to_string()));
    let mut b = row(0, false, false);
    set(&mut b, "opaque", "other", (1i32, "v".to_string()));
    let ma = msg.method_return().append1(a);
    let mb = msg.method_return().append1(b);
    assert!(codec::settings(&ma).unwrap().1 != codec::settings(&mb).unwrap().1);
}

#[test]
fn independent_policy_factory_must_preserve_ticket_and_terminate_once() {
    use a22x_profile_policy::ReadSettings;
    let op = Operation {
        binding: OWNER,
        serial: 3,
    };
    let ctx = DevicePolicy {
        device: "fixture",
        home: "00101",
        roaming: false,
    };
    let wrong = Read::with_policy(op, NOW, ctx, |mut o, n, c| {
        o.serial += 1;
        ReadSettings::start(o, n, c)
    });
    assert!(matches!(wrong, Err(Error::Stale)));
    let mut r = Read::with_policy(op, NOW, ctx, ReadSettings::start).unwrap();
    let _ = call(&mut r, 7, NOW);
    assert!(!r.expire(NOW + CALL_NS).unwrap().allowed());
    assert!(r.expire(NOW - 1).is_none());
    assert!(r
        .step_with(CONNECTION, ":1.49", NOW, |_| panic!())
        .is_none());
}

#[test]
fn pinned_reader_matches_both_explicit_slots_only() {
    for (slot, device, pin) in [
        (Slot::One, "a22x-modem", PIN_ONE),
        (Slot::Two, "a22x-slot2", PIN_TWO),
    ] {
        let op = Operation {
            binding: Binding {
                slot,
                generation: 1,
            },
            serial: 1,
        };
        let ctx = DevicePolicy {
            device,
            home: "00101",
            roaming: false,
        };
        assert!(Read::new_pinned(
            op,
            NOW,
            DevicePolicy {
                device: "fixture",
                ..ctx
            }
        )
        .is_err());
        for case in [pin, 0, pin | WRONG_PORT, pin | 256] {
            let mut reader = Read::new_pinned(op, NOW, ctx).unwrap();
            let mut result = None;
            for index in 1..=9 {
                let message = call(&mut reader, index, NOW);
                let reply = response(&message, case, index >= 6);
                if let Some(done) = reader.dispatch(NOW, &reply) {
                    result = Some(done.allowed());
                    break;
                }
            }
            assert_eq!(result, Some(case == pin));
        }
    }
}

#[test]
fn callback_releases_one_next_turn_and_a_single_terminal_decision() {
    let mut read = new(0);
    for step in 1..=9 {
        let now = NOW + u64::from(step);
        assert!(read.needs_step());
        let msg = call(&mut read, step, now);
        assert!(!read.needs_step());
        let reply = response(&msg, 0, step >= 6);
        let end = read.dispatch_from(CONNECTION, Some(BUS), now, &reply);
        if step == 9 {
            let done = end.unwrap();
            assert!(done.allowed());
            assert_eq!(done.op.binding, OWNER);
            assert_eq!(done.op.serial, 1);
            assert_eq!(read.deadline_ns(), None);
        } else {
            assert!(end.is_none());
            assert_eq!(read.deadline_ns(), Some(now + CALL_NS));
        }
        assert_eq!(read.needs_step(), step < 9);
        assert!(read
            .dispatch_from(CONNECTION, Some(BUS), now, &reply)
            .is_none());
        assert_eq!(read.needs_step(), step < 9);
    }
}

#[test]
fn callback_loss_cancel_and_failure_are_terminal() {
    for case in 0..8 {
        let mut read = new(0);
        let msg = call(&mut read, 1, NOW);
        let reply = response(&msg, 0, false);
        let result = match case {
            0 => read.dispatch_from(CONNECTION + 1, Some(BUS), NOW, &reply),
            1 => read.dispatch_from(CONNECTION, Some(":1.32"), NOW, &reply),
            2 => read.dispatch_from(CONNECTION, None, NOW, &reply),
            3 => read.step_with(CONNECTION + 1, BUS, NOW, |_| panic!()),
            4 => {
                read.close();
                read.close();
                read.dispatch_from(CONNECTION, Some(BUS), NOW, &reply)
            }
            5 => read.dispatch_from(
                CONNECTION,
                Some(BUS),
                NOW,
                &response(&msg, 0, false).append1(3u32),
            ),
            6 => read.dispatch(NOW + CALL_NS, &msg),
            _ => read.dispatch(NOW - 1, &msg),
        };
        assert_eq!(
            result.map(|done| done.result.err().unwrap()),
            match case {
                4 => None,
                5 => Some(Error::Protocol),
                6 => Some(Error::Timeout),
                _ => Some(Error::Stale),
            }
        );
        assert!(!read.needs_step());
        assert_eq!(read.deadline_ns(), None);
        assert!(read
            .dispatch_from(CONNECTION, Some(BUS), NOW, &reply)
            .is_none());
        assert!(read.expire(NOW + CALL_NS).is_none());
        assert!(read.step_with(CONNECTION, BUS, NOW, |_| panic!()).is_none());
    }
}

#[test]
fn total_deadline_rejects_an_individually_timely_callback() {
    let mut read = new(0);
    for step in 1..=8 {
        let now = NOW + u64::from(step - 1) * 375_000_000;
        let msg = call(&mut read, step, now);
        let reply = response(&msg, 0, step >= 6);
        let result = read.dispatch_from(CONNECTION, Some(BUS), now + 375_000_000, &reply);
        if step == 8 {
            assert!(matches!(result.unwrap().result, Err(Error::Timeout)));
            assert!(!read.needs_step());
            assert_eq!(read.deadline_ns(), None);
        } else {
            assert!(result.is_none());
            assert!(read.needs_step());
        }
    }
}
