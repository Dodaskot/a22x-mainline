//! A new call object must never inherit an attempt, on either modem.
use super::*;

fn state(
    e: &Endpoint,
    slot: u8,
    path: &Obj,
    incoming: bool,
    phase: i64,
    reason: i64,
    pending: bool,
) {
    let proxy = e.observer.with_proxy(MM, path, TIMEOUT);
    let (props,): (PropMap,) = proxy
        .method_call(
            "org.freedesktop.DBus.Properties",
            "GetAll",
            ("org.freedesktop.ModemManager1.Call",),
        )
        .unwrap();
    assert_eq!(props["State"].0.as_i64(), Some(phase));
    assert_eq!(props["StateReason"].0.as_i64(), Some(reason));
    assert_eq!(
        props["Direction"].0.as_i64(),
        Some(if incoming { 1 } else { 2 })
    );
    assert!(props["Number"].0.as_str().is_some_and(|s| !s.is_empty()));
    assert_eq!(snapshot(&e.bus).2[path], (u32::from(slot), 1, pending));
    for physical in [1, 2] {
        let (calls,): (Vec<Obj>,) = e
            .observer
            .with_proxy(MM, modem(physical), TIMEOUT)
            .method_call("org.freedesktop.ModemManager1.Modem.Voice", "ListCalls", ())
            .unwrap();
        assert_eq!(calls.contains(path), physical == slot);
    }
    println!(
        "STATE|{:?}|{slot}|mt={incoming}|phase={phase}|reason={reason}|pending={pending}",
        e.kind
    );
}

fn op(e: &Endpoint, slot: u8, path: &Obj, method: &str, opcode: u8) {
    let serial = e.send(slot, path, method, vec![]);
    let tx = Peer { endpoint: e, slot }.command(opcode, 0);
    if let Some(t) = tx {
        if opcode == 1 {
            assert_eq!(t.data, b"00000001");
        }
    }
    assert!(e.response(serial).unwrap().is_empty());
    e.awaiting(serial);
}

fn check(kind: Provider, slot: u8, incoming: bool) {
    let mut e = Endpoint::new(kind);
    let peer = 3 - slot;
    let path = if incoming {
        Peer { endpoint: &e, slot }.incoming()
    } else {
        e.create(slot, 1, "CreateCall")
    };
    let check = |method: &str, line: u8, expected: &str| {
        let result = invoke(&e.bus, line, 1, &path, method, vec![]).map(|p| p.len());
        if expected == "ok" {
            assert_eq!(result, Ok(0));
        } else {
            assert_eq!(result, Err(expected.into()), "{kind:?} {line} {method}");
        }
    };
    let phase = if incoming { 3 } else { 0 };
    let reason = if incoming { 2 } else { 0 };
    state(&e, slot, &path, incoming, phase, reason, false);
    check(
        if incoming { "Start" } else { "Accept" },
        slot,
        "WrongState",
    );
    for line in [slot, peer] {
        let mut invalid = PropMap::new();
        invalid.insert("number".into(), Variant(Box::new("x".to_string())));
        assert_eq!(
            invoke(
                &e.bus,
                line,
                1,
                &modem(line),
                "CreateCall",
                vec![Variant(Box::new(invalid))],
            )
            .unwrap_err(),
            "InvalidArgs"
        );
        let refusal = invoke(
            &e.bus,
            line,
            1,
            &modem(line),
            "CreateCall",
            draft("CreateCall"),
        )
        .unwrap_err();
        println!("COLLISION|{kind:?}|{slot}|mt={incoming}|requested={line}|{refusal}");
        assert_eq!(refusal, "Failed");
    }
    state(&e, slot, &path, incoming, phase, reason, false);
    let (first, code) = if incoming {
        ("Accept", 2)
    } else {
        ("Start", 1)
    };
    op(&e, slot, &path, first, code);
    check(first, slot, if incoming { "InProgress" } else { "ok" });
    for method in ["Start", "Accept", "Hangup"] {
        check(method, peer, "WrongState");
    }
    state(
        &e,
        slot,
        &path,
        incoming,
        if incoming { 3 } else { 1 },
        if incoming { 2 } else { 1 },
        true,
    );
    op(&e, slot, &path, "Hangup", 3);
    check("Start", slot, "WrongState");
    check("Accept", slot, "WrongState");
    check("Hangup", slot, "ok");
    state(&e, slot, &path, incoming, 7, 4, false);
    let next = e.create(peer, 1, "CreateCall");
    assert_ne!(next, path);
    state(&e, peer, &next, false, 0, 0, false);
    assert!(invoke(&e.bus, peer, 1, &next, "Hangup", vec![])
        .unwrap()
        .is_empty());
    state(&e, peer, &next, false, 7, 4, false);
    Peer { endpoint: &e, slot }.verify(&[if incoming { "answer" } else { "dial" }, "hangup"]);
    if kind == Provider::Baseline {
        let (stats,): (HashMap<String, u32>,) = e
            .observer
            .with_proxy(MM, ROOT, TIMEOUT)
            .method_call(ACTIONS, "Stats", ())
            .unwrap();
        let excluded = if incoming { "dial" } else { "answer" };
        for line in [slot, peer] {
            assert!(!stats.contains_key(&format!("{excluded}{line}")));
            assert!(!stats.contains_key(&format!("submit{line}")));
        }
    }
    e.terminate();
    println!("SINGLE|{kind:?}|{slot}|{first}=1|Hangup=1|extra=0|peer=0");
}

#[test]
#[ignore = "isolated, synthetic private bus and pinned source tree only"]
fn d18_voice_lifecycle() {
    for kind in [Provider::Baseline, Provider::Native] {
        for slot in [1, 2] {
            for incoming in [false, true] {
                check(kind, slot, incoming);
            }
        }
    }
}
