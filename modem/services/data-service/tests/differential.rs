use a22x_data_service::*;
use std::process::Command;

mod common;
use common::*;

fn reference() -> String {
    if let Some(path) = std::env::var_os("A22X_DATA_REFERENCE") {
        return std::fs::read_to_string(path).unwrap();
    }
    let out = Command::new("python3")
        .args(["-IB", "tests/reference.py"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn select(s: &mut Snapshot, slot: Option<Slot>) {
    s.files.selected = slot;
    s.files.explicit = slot;
    s.files.owner = net::data_owner(s.files.lane, slot);
}

#[test]
fn original_python_lane_dwell_owner_registration_and_independent_confirmation() {
    let rows = reference();
    let trace = std::env::var_os("A22X_SIM2_TRACE").is_some();
    let mut count = 0usize;
    let mut switches = [0; 3];
    for row in rows.lines() {
        let v: Vec<u8> = row.split_whitespace().map(|n| n.parse().unwrap()).collect();
        let [selected,physical,off,present,ready,ps,resolved,want,elapsed,change,owner,state,target]:
            [u8;13]=v.try_into().unwrap();
        let mut service = service();
        let binding = if selected == 2 { TWO } else { ONE };
        let mut s = cut(0, binding, if physical == 2 { TWO } else { ONE });
        s.files.lane.as_mut().unwrap().want = want.into();
        select(&mut s, Slot::try_from(selected).ok());
        s.files.mobile_enabled = off != 1;
        s.files.radio_on = off != 2;
        for l in s.lines.iter_mut().flatten() {
            l.ready = ready != 0;
            l.present = present != 0;
            l.state = if ps == 0 { 7 } else { 8 };
            l.registration = if ps == 0 {
                None
            } else {
                Some(bearer::Registration {
                    binding: l.binding,
                    packet: ps.into(),
                    advertised: if ps == 2 { 1 } else { 5 },
                })
            };
            l.profile = if resolved != 0 {
                net::ProfileWork::Resolved(l.binding)
            } else {
                net::ProfileWork::Pending
            };
        }
        let init = service.observe(binding, 0, s.clone()).unwrap();
        assert!(init.effects.is_empty());
        assert_eq!(service.owner(), Slot::try_from(owner).ok(), "{row}");
        assert_eq!(service.primary_state(), i32::from(state), "{row}");
        let observed = service.owner().map_or(0, Slot::number);
        let initial = service.primary_state();
        let mut actual = 0;
        if selected != 0 {
            let time = u64::from(elapsed) * S;
            s.files.now_ns = time;
            s.files.monotonic_ms = time / 1_000_000;
            match change {
                1 => select(
                    &mut s,
                    Some(if selected == 2 { Slot::One } else { Slot::Two }),
                ),
                2 => s.files.lane.as_mut().unwrap().switches += 1,
                3 => s.lines[1].as_mut().unwrap().ready = false,
                _ => (),
            }
            let apn = (change != 4).then(|| net::Apn::new(2, "example", "", "").unwrap());
            let mut out = service.confirm(binding, time, s, apn).unwrap();
            assert!(out.replies.is_empty());
            if let Some(effect) = out.effects.pop() {
                let Effect::Switch { op, from } = effect else {
                    panic!("unexpected effect")
                };
                assert_eq!(from.slot.number(), physical);
                assert_eq!(op.binding, binding);
                actual = op.binding.slot.number();
            }
            assert!(out.effects.is_empty());
        }
        assert_eq!(actual, target, "{row}");
        if trace {
            println!("LANE\t{selected} {physical} {off} {present} {ready} {ps} {resolved} {want} {elapsed} {change} {observed} {initial} {actual}");
        }
        switches[actual as usize] += 1;
        count += 1;
    }
    assert_eq!(count, 8640);
    assert!(switches.into_iter().all(|n| n != 0));
    println!("Python policy sequences {count}, idle / switch SIM1 / switch SIM2 {switches:?}");
}
