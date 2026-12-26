// SPDX-License-Identifier: GPL-2.0-or-later
use super::*;

#[test]
fn segmented_input_and_coalesced_frames_have_unambiguous_boundaries() {
    let mut s = selector();
    let mut t = s.turn(10, frame()).unwrap();
    let (_, mut m) = begin(&mut t, Slot::One);
    arm(&mut t, &mut m);
    let ike = Message::new(m.names(), "ike-updown").bytes();
    let child = Message::new(m.names(), "child-updown").bytes();
    for frame in [&ike, &child] {
        for cut in 0..frame.len() {
            assert_eq!(frame_len(&frame[..cut]), Ok(None));
        }
        assert_eq!(frame_len(frame), Ok(Some(frame.len())));
    }
    let bytes = [ike, child].concat();
    let width = frame_len(&bytes).unwrap().unwrap();
    let (a, b) = bytes.split_at(width);
    assert_eq!(m.receive(&mut t, nz(SERVICE), a), Ok(Update::Partial));
    assert_eq!(m.receive(&mut t, nz(SERVICE), b), Ok(Update::Pair));
    for length in [0_u32, 512 * 1024 + 1, u32::MAX] {
        assert_eq!(frame_len(&length.to_be_bytes()), Err(Error::Protocol));
    }
    assert_eq!(frame_len(&(512_u32 * 1024).to_be_bytes()), Ok(None));
}

#[test]
fn framing_and_structure_rejections_revoke_the_exact_attempt() {
    for case in 0..20 {
        let mut s = selector();
        let mut t = s.turn(10, frame()).unwrap();
        let (k, mut m) = begin(&mut t, Slot::One);
        arm(&mut t, &mut m);
        let mut msg = Message::new(m.names(), "ike-updown");
        match case {
            0 => msg.extra = vec![2],
            1 => msg.extra = vec![6],
            2 => msg.extra = vec![5, 0, 0],
            3 => msg.extra = vec![7],
            4 => msg.extra = named(4, "list"),
            5 => msg.extra = [named(4, "list"), named(4, "nested"), vec![6, 6]].concat(),
            6 => msg.extra = [named(4, "list"), value("item", b"x"), vec![6]].concat(),
            7 => msg.extra = value("state", b"ESTABLISHED"),
            8 => msg.extra = list("state", &[b"ESTABLISHED"]),
            9 => msg.extra = value("", b"empty"),
            10 => msg.extra = value("no\0null", b"void"),
            11 => msg.extra = [named(3, "bad"), vec![255, 255]].concat(),
            12 => msg.extra = named(1, "open"),
            13 => msg.extra = [named(1, "level").repeat(6), vec![2; 6]].concat(),
            14 => msg.extra = list("large", &vec![b"x".as_slice(); 257]),
            15 => msg.extra = [vec![2], named(1, "extra")].concat(),
            16 => msg.extra = vec![3, 254],
            17 => msg.event = "unsubscribed",
            18 | 19 => (),
            _ => unreachable!(),
        }
        let mut raw = msg.bytes();
        if case == 18 {
            raw.pop();
        }
        if case == 19 {
            raw.extend(CONFIRM);
        }
        assert!(m.receive(&mut t, nz(SERVICE), &raw).is_err(), "case {case}");
        assert_eq!(t.reserve(Slot::One, 35), Ok(Some(Work::Release(k))));
        assert!(m.subscribe().is_err());
    }
}

#[test]
fn only_a_correlated_ikev2_esp_tunnel_can_contribute_evidence() {
    for bad in 0..26 {
        let mut s = selector();
        let mut t = s.turn(10, frame()).unwrap();
        let (k, mut m) = begin(&mut t, Slot::One);
        arm(&mut t, &mut m);
        assert_eq!(event(&mut t, &mut m, "ike-updown"), Ok(Update::Partial));
        let mut msg = Message::new(m.names(), "child-updown");
        match bad {
            0 => msg.ike_fields[0].1 = b"1",
            1 => msg.ike_fields[1].1 = b"7",
            2 => msg.ike_fields[2].1 = b"CONNECTING",
            3 => msg.ike_fields[3].1 = b"no",
            4 => msg.ike_fields[4].1 = b"-1",
            5 => msg.child_fields[0].1 = b"0",
            6 => msg.child_fields[1].1 = b"RETRYING",
            7 => msg.child_fields[2].1 = b"AH",
            8 => msg.child_fields[3].1 = b"TRANSPORT",
            9 => msg.child_fields[4].1 = b"0",
            10 => msg.child_fields[4].1 = b"4294967296",
            11 => msg.child_fields[5].1 = b"+1",
            12 => msg.child_fields[6].1 = b"0x0",
            13 => msg.child_fields[7].1 = b"0x0b",
            14 => msg.child_fields[7].1 = b"0x00000000a",
            15 => msg.child_fields[7].1 = b"0x-a",
            16 => msg.child_fields[7].1 = b"0x",
            17 => msg.ips.clear(),
            18 => msg.ips.push(b"2001:db8::1"),
            19 => msg.ips[0] = b"192.0.2.1",
            20 => msg.ips[0] = b"2001:db8::2",
            21 => msg.child = "unrelated",
            22 => msg.up = Some(b"unknown"),
            23 => msg.child_fields.retain(|(n, _)| *n != "life-time"),
            24 => msg.child_fields.retain(|(n, _)| *n != "if-id-in"),
            _ => msg.ike_fields[1].1 = b"06",
        }
        let raw = msg.bytes();
        assert!(m.receive(&mut t, nz(SERVICE), &raw).is_err(), "case {bad}");
        assert_eq!(t.reserve(Slot::One, 60), Ok(Some(Work::Release(k))));
    }
}

#[test]
fn disappearing_monitors_never_remove_the_existing_gate() {
    for at in 0..5 {
        let mut s = selector();
        let mut t = s.turn(10, frame()).unwrap();
        let (k, mut m) = begin(&mut t, Slot::One);
        if at >= 1 {
            arm(&mut t, &mut m);
        }
        if at >= 2 {
            let tunnel = t.connected(config(k, 120), link(k)).unwrap();
            if at >= 3 {
                pair(&mut t, &mut m, false);
                m.corroborate(&mut t, &tunnel, assoc()).unwrap();
                if at == 4 {
                    assert_eq!(t.reserve(Slot::One, 50), Ok(Some(Work::Register(k))));
                    drop(m);
                    assert!(t.attach(k, scope(k), &tunnel).is_err());
                    assert_eq!(t.reserve(Slot::One, 60), Ok(Some(Work::Release(k))));
                    continue;
                }
            }
        }
        drop(m);
        assert_eq!(t.reserve(Slot::One, 60), Ok(Some(Work::Release(k))));
    }
}

#[test]
fn the_connection_deadline_cannot_be_extended_by_configuration_alone() {
    let mut s = selector();
    let mut t = s.turn(10, frame()).unwrap();
    let (k, mut m) = begin(&mut t, Slot::One);
    arm(&mut t, &mut m);
    let tunnel = t.connected(config(k, 120), link(k)).unwrap();
    pair(&mut t, &mut m, false);
    let mut t = s.turn(30, frame()).unwrap();
    assert!(m.corroborate(&mut t, &tunnel, assoc()).is_err());
    assert_eq!(t.reserve(Slot::One, 60), Ok(Some(Work::Release(k))));
}

#[test]
fn stale_sim_and_wlan_evidence_never_reach_registration() {
    for change in 0..3 {
        let mut s = selector();
        let mut t = s.turn(10, frame()).unwrap();
        let (k, mut m) = begin(&mut t, Slot::One);
        arm(&mut t, &mut m);
        pair(&mut t, &mut m, true);
        let tunnel = t.connected(config(k, 120), link(k)).unwrap();
        let mut f = frame();
        match change {
            0 => f.lines[0].as_mut().unwrap().owner.generation += 1,
            1 => f.wlan = Some(uplink(7, 5)),
            _ => f.wlan = Some(uplink(9, 8)),
        }
        let mut t = s.turn(11, f).unwrap();
        assert!(m.corroborate(&mut t, &tunnel, assoc()).is_err());
        assert_eq!(t.reserve(Slot::One, 60), Ok(Some(Work::Release(k))));
    }
}
