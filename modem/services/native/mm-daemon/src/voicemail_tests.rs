// SPDX-License-Identifier: GPL-2.0-or-later
use super::*;
use crate::bus::MM;
use dbus::arg::ArgType;

fn owner(slot: Slot, generation: u64) -> Binding {
    Binding { slot, generation }
}

#[test]
fn voicemail_all_wire_counts_are_distinct_from_unknown() {
    assert_eq!(encode(None), (false, false, -1));
    assert_eq!(encode(Some(Voicemail::Waiting)), (true, true, -1));
    for n in 0..=u8::MAX {
        assert_eq!(
            encode(Some(Voicemail::Count(n))),
            (true, n != 0, i32::from(n))
        );
    }
}

#[test]
fn voicemail_excludes_hidden_or_inconsistent_owners_before_reading() {
    for case in 0..4 {
        let map = statuses(
            |s| match case {
                0 => None,
                1 => Some((owner(s, 0), 3)),
                2 => Some((owner(s, 3), 0)),
                _ => Some((owner(Slot::ALL[1 - s as usize], 3), 4)),
            },
            |_| panic!("hidden line"),
        );
        assert!(map.is_empty());
    }
}

#[test]
fn voicemail_dbus_shape_keeps_two_lines_separate_even_with_the_same_generation() {
    let data = statuses(
        |s| Some((owner(s, 8), 14 + s as u64)),
        |o| match o.slot {
            Slot::One => Some(Voicemail::Waiting),
            Slot::Two => Some(Voicemail::Count(0)),
        },
    );
    let mut m = Message::new_method_call(MM, ROOT, EXT, "GetVoicemail").unwrap();
    m.set_serial(9);
    let response = m.method_return().append2(1u32, data);
    let (version, rows) = response.read2::<u32, Statuses>().unwrap();
    assert_eq!(version, 1);
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows[&modem(Slot::One)],
        (sim(Slot::One), 1, 14, true, true, -1)
    );
    assert_eq!(
        rows[&modem(Slot::Two)],
        (sim(Slot::Two), 2, 15, true, false, 0)
    );
    let mut args = response.iter_init();
    assert!(args.next());
    assert_eq!(args.signature().to_string(), "a{o(outbbi)}");
    assert!(!args.next());
}

#[test]
fn voicemail_snapshot_retains_unknown_rows_and_rejects_replaced_cards() {
    for s in Slot::ALL {
        let old = owner(s, 11);
        let rows = statuses(
            |slot| (slot == s).then_some((owner(slot, 12), 6)),
            |b| (b == old).then_some(Voicemail::Count(8)),
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[&modem(s)],
            (sim(s), u32::from(s.number()), 6, false, false, -1)
        );
    }
}

#[test]
fn voicemail_one_empty_invalidation_per_visible_change() {
    let mut cache = Published::default();
    let new = Some((3, Voicemail::Count(2)));
    let clear = Some((3, Voicemail::Count(0)));
    let replaced = Some((4, Voicemail::Count(2)));
    assert!(cache.update([None, None]).is_none());
    for state in [
        [new, None],
        [new, clear],
        [replaced, clear],
        [None, clear],
        [None, None],
    ] {
        let signal = cache.update(state).unwrap();
        assert_eq!(signal.member().as_deref(), Some("VoicemailChanged"));
        assert_eq!(signal.path().as_deref(), Some(ROOT));
        assert_eq!(signal.interface().as_deref(), Some(EXT));
        assert_eq!(signal.iter_init().arg_type(), ArgType::Invalid);
        assert!(cache.update(state).is_none());
    }
}
