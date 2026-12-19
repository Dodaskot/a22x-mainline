//! Emit independent Rust observations for comparison with the private Python bus.
#[path = "../tests/common/mod.rs"]
mod common;

use a22x_mm_authority_test::{Activity, Authority, ChildId, Kind, Method, Snapshot, Target};
use a22x_telephony::subscription::{
    LineState,
    Slot::{One, Two},
};
use common::*;

fn both(name: &str, snap: &Snapshot<'_>) {
    let a = snap.line(One).unwrap();
    let b = snap.line(Two).unwrap();
    println!(
        "{name}\t{{\"1\":[{},{}],\"2\":[{},{}]}}",
        a.0, a.1, b.0, b.1
    );
}

fn main() {
    let mut auth = Authority::default();
    let mut lines = initial();
    let idle = Activity::default();
    assert!(!auth.refresh(AVAILABLE, lines).unwrap());
    let mut changes = 0;
    for (n, line, kind) in [(1, 0, Kind::Sms), (2, 1, Kind::Sms), (3, 0, Kind::Call)] {
        auth.bind(ChildId(n), lines[line].line.owner, kind).unwrap();
        changes += u32::from(auth.snapshot(AVAILABLE, lines, idle).unwrap().changed);
    }
    println!("draft-change-count\t{changes}");
    lines[0] = sample(One, 2);
    let snap = auth.snapshot(AVAILABLE, lines, idle).unwrap();
    assert!(snap.child(ChildId(1)).is_none());
    let mut send = request(One, Method::Send);
    send.serial = snap.line(One).unwrap().0;
    send.target = Target::Child(ChildId(1));
    let err = snap
        .invoke(send, |_| lines[0].witness, |_| Ok(()))
        .unwrap_err();
    println!("retired-primary-child\t\"{}\"", err.mm());

    let mut auth = Authority::default();
    let mut lines = initial();
    auth.refresh(AVAILABLE, lines).unwrap();
    for (name, state, generation) in [
        ("CARD_NOT_PRESENT", LineState::Absent, 2),
        ("PUK_REQUIRED", LineState::Puk, 3),
        ("PIN_REQUIRED", LineState::Pin, 4),
        ("READY", LineState::Home, 5),
    ] {
        lines[0] = sample(One, generation);
        lines[0].line.state = state;
        let snap = auth.snapshot(AVAILABLE, lines, idle).unwrap();
        println!("visibility-signal-{name}\t{}", u8::from(snap.changed));
        if state == LineState::Home {
            both("visibility-READY", &snap);
        } else {
            assert!(snap.line(One).is_none());
        }
    }
    lines[1] = sample(Two, 2);
    lines[1].exported = false;
    assert!(auth
        .snapshot(AVAILABLE, lines, idle)
        .unwrap()
        .line(Two)
        .is_none());
    lines[1] = sample(Two, 3);
    let snap = auth.snapshot(AVAILABLE, lines, idle).unwrap();
    let (serial, flags) = snap.line(Two).unwrap();
    println!("secondary-returned\t[{serial},{flags}]");

    let mut auth = Authority::default();
    let mut lines = initial();
    let snap = auth.snapshot(AVAILABLE, lines, idle).unwrap();
    let create = request(One, Method::Create);
    let fresh = |_| lines[0].witness;
    let err = snap
        .invoke(create, fresh, |_| snap.invoke(create, fresh, |_| Ok(())))
        .unwrap_err();
    println!("guard-reentry\t\"{}\"", err.mm());
    let legacy = Activity {
        legacy_send: true,
        ..idle
    };
    let snap = auth.snapshot(AVAILABLE, lines, legacy).unwrap();
    let err = snap.invoke(create, fresh, |_| Ok(())).unwrap_err();
    println!(
        "legacy-explicit-sms-disabled\t[{},\"{}\"]",
        snap.line(One).unwrap().1,
        err.mm()
    );
    lines[0].sim_active = false;
    assert!(auth
        .snapshot(AVAILABLE, lines, idle)
        .unwrap()
        .line(One)
        .is_none());
    lines[0].sim_active = true;
    both(
        "inactive-property-restored",
        &auth.snapshot(AVAILABLE, lines, idle).unwrap(),
    );
    let mut state = AVAILABLE;
    state.blocked = true;
    let empty = auth.snapshot(state, lines, idle).unwrap();
    assert!(empty.line(One).is_none() && empty.line(Two).is_none());
    both(
        "radio-gated",
        &auth.snapshot(AVAILABLE, lines, idle).unwrap(),
    );
    let uncertain = Activity {
        uncertain: [false, true],
        ..idle
    };
    let snap = auth.snapshot(AVAILABLE, lines, uncertain).unwrap();
    println!("uncertain-bit\t{}", snap.line(Two).unwrap().1);

    let mut auth = Authority::default();
    let mut lines = initial();
    auth.refresh(AVAILABLE, lines).unwrap();
    for slot in [One, Two] {
        let i = slot as usize;
        lines[i] = sample(slot, 2);
        let snap = auth.snapshot(AVAILABLE, lines, idle).unwrap();
        let create = request(slot, Method::Create);
        let err = snap
            .invoke(create, |_| lines[i].witness, |_| Ok(()))
            .unwrap_err();
        println!(
            "sim{}-replacement-before-invoke\t\"{}\"",
            slot.number(),
            err.mm()
        );
    }
    for slot in [One, Two] {
        let i = slot as usize;
        let snap = auth.snapshot(AVAILABLE, lines, idle).unwrap();
        let mut create = request(slot, Method::Create);
        create.serial = snap.line(slot).unwrap().0;
        lines[i] = sample(slot, 3);
        let err = snap
            .invoke(create, |_| lines[i].witness, |_| Ok(()))
            .unwrap_err();
        println!(
            "sim{}-replacement-inside-handler\t\"{}\"",
            slot.number(),
            err.mm()
        );
    }
    lines[0].witness = None;
    let snap = auth.snapshot(AVAILABLE, lines, idle).unwrap();
    let mut create = request(One, Method::Create);
    create.serial = 3;
    let err = snap.invoke(create, |_| None, |_| Ok(())).unwrap_err();
    println!("sim1-ambiguous-witness\t\"{}\"", err.mm());
}
