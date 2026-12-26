// SPDX-License-Identifier: GPL-2.0-or-later
use super::{Command::*, Frame, Slot, MAX_BODY};

fn endpoint(sid: u8, peer: u16) -> [u8; 47] {
    let mut b = [0; 47];
    b[..2].copy_from_slice(&[sid, 3]);
    b[2..4].copy_from_slice(&1235u16.to_le_bytes());
    b[4..6].copy_from_slice(&(peer + 1).to_le_bytes());
    b[6..8].copy_from_slice(&1234u16.to_le_bytes());
    b[8..10].copy_from_slice(&peer.to_le_bytes());
    b[10] = 2;
    b[11..15].copy_from_slice(&[0x20, 1, 0x0d, 0xb8]);
    b[26] = 2;
    b[27] = 2;
    b[28..32].copy_from_slice(&[0x20, 1, 0x0d, 0xb8]);
    b[43] = 1;
    b[44..].copy_from_slice(&[10, 0x21, 0x43]);
    b
}

#[test]
fn headers_types_and_non_ims_operations_stay_distinct() {
    for slot in Slot::ALL {
        let (prefix, sid) = match slot {
            Slot::One => ("raw ", 0),
            Slot::Two => ("raw1 ", 8),
        };
        let mut codec = [0; 29];
        codec[0] = sid;
        codec[6] = 99;
        codec[26..].copy_from_slice(&[9, 1, 99]);
        let channel = endpoint(sid, 4800);
        let media = [1, sid, 3, 1];
        let dtmf = [sid, 101, 0, 0x80, 0x3e, 101];
        let rtcp = [sid, 0, 0x91, 5, 0, 0, 0xdb, 1, 0, 0, 0xaa];
        let info = &channel[28..44];
        let reg = [1, 3, 0, 0, 6, 0];
        let stamp = [2, 1, 2, 3, 4, 5, 6, 0, 0, 0];
        let cases: [(_, _, &[u8]); 13] = [
            (ImsCallList(&[0]), "020603", &[0]),
            (ImsChannel(&channel), "160103", &channel),
            (ImsCodec(&codec), "160203", &codec),
            (ImsMedia(&media), "160303", &media),
            (ImsDtmf(&dtmf), "160403", &dtmf),
            (ImsRtcp(&rtcp), "160503", &rtcp),
            (ImsCallInfo(info), "160603", info),
            (ImsRegistration(&reg), "160803", &reg),
            (ImsNetwork(&[1, 0]), "160903", &[1, 0]),
            (ImsTimestamp(&stamp), "160a03", &stamp),
            (ImsStatus(&[3]), "161105", &[3]),
            (ImsActivity(&[1]), "161203", &[1]),
            (ImsAccess(&[1, 255, 4]), "161903", &[1, 255, 4]),
        ];
        for (command, head, body) in cases {
            let frame = Frame::encode(slot, command).unwrap();
            let hex: String = body.iter().map(|b| format!("{b:02x}")).collect();
            assert!(frame.bytes() == format!("{prefix}{head}{hex}").as_bytes());
        }
        let query = Frame::encode(slot, VoiceList).unwrap();
        let digit = Frame::encode(slot, ImsTone(b'#')).unwrap();
        assert!(query.bytes() == format!("{prefix}020602").as_bytes());
        assert!(digit.bytes() == format!("{prefix}160401000b0000").as_bytes());
    }
}

#[test]
fn registration_notifications_and_timestamp_have_closed_layouts() {
    for slot in Slot::ALL {
        for registered in [[0, 0, 0, 0, 6, 32], [1, 3, 0, 0, 6, 0], [0, 0, 0, 0, 6, 2]] {
            assert!(Frame::encode(slot, ImsRegistration(&registered)).is_ok());
            for index in 0..6 {
                let mut bad = registered;
                bad[index] ^= 0x80;
                assert!(Frame::encode(slot, ImsRegistration(&bad)).is_err());
            }
        }
        for b in 0..=255 {
            assert_eq!(
                Frame::encode(slot, ImsStatus(&[b])).is_ok(),
                (1..=3).contains(&b)
            );
            assert_eq!(Frame::encode(slot, ImsActivity(&[b])).is_ok(), b <= 1);
            assert_eq!(
                Frame::encode(slot, ImsAccess(&[b, 255, 4])).is_ok(),
                b == 1 || b == 2
            );
            assert_eq!(Frame::encode(slot, ImsNetwork(&[1, b])).is_ok(), b == 0);
        }
        assert!(Frame::encode(slot, ImsNetwork(&[0, 0])).is_err());
        assert!(Frame::encode(slot, ImsAccess(&[1, 0, 4])).is_err());
        assert!(Frame::encode(slot, ImsAccess(&[2, 255, 3])).is_err());
        for stamp in [0, 255] {
            let mut time = [2, stamp, stamp, stamp, stamp, stamp, stamp, 0, 0, 0];
            assert!(Frame::encode(slot, ImsTimestamp(&time)).is_ok());
            for index in [0, 7, 8, 9] {
                time[index] ^= 1;
                assert!(Frame::encode(slot, ImsTimestamp(&time)).is_err());
                time[index] ^= 1;
            }
        }
    }
}

#[test]
fn roster_has_one_typed_leg_or_a_single_clear_byte() {
    for slot in Slot::ALL {
        for (direction, phase) in [(1, 1), (1, 3), (1, 4), (2, 1), (2, 5)] {
            let entry = [
                1, 0, 1, 0, direction, phase, 0, 4, 0x81, b'+', b'0', b'0', b'0',
            ];
            assert!(Frame::encode(slot, ImsCallList(&entry)).is_ok());
            for i in 0..entry.len() {
                let mut bad = entry;
                bad[i] = 255;
                assert!(Frame::encode(slot, ImsCallList(&bad)).is_err());
                assert!(Frame::encode(slot, ImsCallList(&entry[..i])).is_err());
            }
        }
        assert!(Frame::encode(slot, ImsCallList(&[1, 0, 1, 0, 2, 5, 0, 0, 0x81])).is_ok());
        for plus in [false, true] {
            for n in [1, 32, 33] {
                let mut number = vec![1, 0, 1, 0, 2, 5, 0, n + u8::from(plus), 0x81];
                if plus {
                    number.push(b'+');
                }
                number.extend(std::iter::repeat_n(b'0', usize::from(n)));
                assert_eq!(Frame::encode(slot, ImsCallList(&number)).is_ok(), n <= 32);
            }
        }
        for bad in [
            &[0, 0][..],
            &[1, 0, 1, 0, 1, 1, 0, 0, 0x81],
            &[1, 0, 1, 0, 1, 5, 0, 1, 0x81, b'0'],
            &[1, 0, 1, 0, 2, 4, 0, 1, 0x81, b'0'],
            &[1, 0, 1, 0, 2, 5, 0, 1, 0x81, b'+'],
            &[1, 0, 1, 0, 1, 1, 0, 1, 0x81, b'\n'],
            &[1, 0, 1, 0, 1, 1, 0, 2, 0x81, b'0', b'+'],
        ] {
            assert!(Frame::encode(slot, ImsCallList(bad)).is_err());
        }
    }
}

#[test]
fn media_is_bound_to_the_line_and_adjacent_rtcp_ports() {
    for (slot, sid, wrong) in [(Slot::One, 0, 8), (Slot::Two, 8, 0)] {
        for op in [1, 2] {
            assert!(Frame::encode(slot, ImsMedia(&[op, sid, 3, 1])).is_ok());
            assert!(Frame::encode(slot, ImsMedia(&[op, wrong, 3, 1])).is_err());
            assert!(Frame::encode(slot, ImsMedia(&[op, sid, 3, 0])).is_err());
        }
        assert!(Frame::encode(slot, ImsMedia(&[3, sid, 3, 1])).is_err());
        for port in [1, 4800, 65534] {
            let body = endpoint(sid, port);
            assert!(Frame::encode(slot, ImsChannel(&body)).is_ok());
            for i in [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 27] {
                let mut bad = body;
                bad[i] ^= 1;
                assert!(Frame::encode(slot, ImsChannel(&bad)).is_err());
            }
            for i in [11, 28] {
                let mut bad = body;
                bad[i..i + 16].fill(0);
                assert!(Frame::encode(slot, ImsChannel(&bad)).is_err());
                bad[i + 15] = 1;
                assert!(Frame::encode(slot, ImsChannel(&bad)).is_err());
                bad[i + 10..i + 12].fill(255);
                assert!(Frame::encode(slot, ImsChannel(&bad)).is_err());
                bad[i] = 255;
                assert!(Frame::encode(slot, ImsChannel(&bad)).is_err());
            }
        }
        assert!(Frame::encode(slot, ImsChannel(&endpoint(sid, 0))).is_err());
        let mut bad = endpoint(sid, 65534);
        bad[8..10].copy_from_slice(&u16::MAX.to_le_bytes());
        assert!(Frame::encode(slot, ImsChannel(&bad)).is_err());
        assert!(Frame::encode(slot, ImsChannel(&endpoint(wrong, 4800))).is_err());
        assert!(Frame::encode(slot, ImsCodec(&[wrong; 29])).is_err());
        assert!(Frame::encode(slot, ImsDtmf(&[wrong; 6])).is_err());
        assert!(Frame::encode(slot, ImsRtcp(&[wrong; 11])).is_err());
    }
}

#[test]
fn variable_profile_fields_have_explicit_bounds_before_hex_expansion() {
    for (slot, sid) in [(Slot::One, 0), (Slot::Two, 8)] {
        let bytes = [sid; MAX_BODY + 1];
        for n in 0..=bytes.len() {
            let body = &bytes[..n];
            for (op, min) in [
                (ImsCodec(body), 29),
                (ImsDtmf(body), 1),
                (ImsRtcp(body), 8),
                (ImsCallInfo(body), 16),
            ] {
                assert_eq!(
                    Frame::encode(slot, op).is_ok(),
                    (min..=MAX_BODY).contains(&n)
                );
            }
        }
    }
}

#[test]
fn a_channel_has_one_ip_version_for_both_ends() {
    for (slot, sid) in [(Slot::One, 0), (Slot::Two, 8)] {
        let ok = |b: &[u8; 47]| Frame::encode(slot, ImsChannel(b)).is_ok();
        let six = endpoint(sid, 4800);
        let mut four = six;
        for (at, octets) in [(10, [192, 0, 2, 2]), (27, [10, 20, 30, 40])] {
            four[at] = 1;
            four[at + 1..at + 5].copy_from_slice(&octets);
            four[at + 5..at + 17].fill(0);
        }
        assert!(ok(&six) && ok(&four));
        for (at, value) in [
            (10, 2),
            (27, 2),
            (10, 3),
            (11, 0),
            (11, 127),
            (28, 224),
            (15, 1),
            (43, 1),
        ] {
            let mut bad = four;
            bad[at] = value;
            assert!(!ok(&bad), "{at} {value}");
        }
    }
}
