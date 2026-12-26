// SPDX-License-Identifier: GPL-2.0-or-later
use a22x_inbox_core::{
    sim_mail::{decode_card, Record::*},
    Error, Voicemail,
};

#[test]
fn every_status_count_pair_is_consistent_or_refused() {
    for flags in 0..=u8::MAX {
        for count in 0..=u8::MAX {
            let bytes = [flags, count, 8, 7, 9, 6];
            let out = decode_card(Data(&bytes), Absent);
            if flags == 0xff {
                assert_eq!(out, Ok(None));
            } else if flags & 1 == 0 {
                if count == 0 {
                    assert_eq!(out, Ok(Some(Voicemail::Count(0))));
                } else {
                    assert_eq!(out, Err(Error::Protocol));
                }
            } else if (1..=254).contains(&count) {
                assert_eq!(out, Ok(Some(Voicemail::Count(count))));
            } else {
                assert_eq!(out, Ok(Some(Voicemail::Waiting)));
            }
        }
    }
}

#[test]
fn valid_voice_always_precedes_secondary_file() {
    for other in [Unavailable, Absent, Data(&[]), Data(&[5]), Data(&[10])] {
        assert_eq!(
            decode_card(Data(&[1, 6, 9, 8, 7]), other),
            Ok(Some(Voicemail::Count(6)))
        );
        assert_eq!(
            decode_card(Data(&[0x1e, 0, 9, 8, 7]), other),
            Ok(Some(Voicemail::Count(0)))
        );
    }
}

#[test]
fn fallback_only_on_absence_or_unused_record_and_only_voice_nibble() {
    for first in [Absent, Data(&[0xff; 5])] {
        for value in 0..=u8::MAX {
            let expected = match value % 16 {
                5 => Some(Voicemail::Count(0)),
                10 => Some(Voicemail::Waiting),
                _ => None,
            };
            assert_eq!(decode_card(first, Data(&[value, 10])), Ok(expected));
        }
    }
}

#[test]
fn missing_is_not_clear_and_failure_cannot_grant_fallback() {
    assert_eq!(decode_card(Absent, Absent), Ok(None));
    assert_eq!(decode_card(Unavailable, Data(&[10])), Err(Error::Aborted));
    assert_eq!(decode_card(Absent, Unavailable), Err(Error::Aborted));
    assert_eq!(
        decode_card(Data(&[0, 4, 0, 0, 0]), Data(&[10])),
        Err(Error::Protocol)
    );
}

#[test]
fn truncated_and_excess_records_are_refused() {
    for len in 0..=257 {
        let bytes = vec![0; len];
        let first = decode_card(Data(&bytes), Data(&[10]));
        assert_eq!(first.is_ok(), (5..=255).contains(&len));
        let fallback = decode_card(Absent, Data(&bytes));
        assert_eq!(fallback.is_ok(), (1..=255).contains(&len));
    }
}
