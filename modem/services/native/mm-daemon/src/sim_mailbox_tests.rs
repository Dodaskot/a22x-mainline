// SPDX-License-Identifier: GPL-2.0-or-later
//! A made-up card. All identities and numbers are invented test data.
use super::*;

const CARD: [u8; 10] = [0x98, 0x01, 0x10, 0x32, 0x54, 0x76, 0x98, 0x10, 0x32, 0xf4];

fn ok(data: &[u8]) -> Vec<u8> {
    [&[0x90, 0, data.len() as u8], data].concat()
}
fn fcp(size: u8, count: u8) -> Vec<u8> {
    ok(&[0x62, 7, 0x82, 5, 0x42, 0x21, 0, size, count])
}
fn record(size: usize, number: &[u8]) -> Vec<u8> {
    let mut out = vec![0xff; size];
    let at = size - 14;
    out[at..at + number.len()].copy_from_slice(number);
    ok(&out)
}
fn read(answers: &[Option<Vec<u8>>]) -> (Reader, Vec<(u16, u8, bool)>) {
    let mut reader = Reader::default();
    let mut asked = vec![];
    for answer in answers {
        let (request, aid) = reader.request().expect("too many answers");
        asked.push((request.file, request.p1, aid.is_some()));
        reader.answer(answer.as_deref());
    }
    assert!(reader.done() && reader.request().is_none());
    (reader, asked)
}
const MISSING: [u8; 3] = [0x6a, 0x82, 0];

#[test]
fn a_usim_names_its_mailbox_record() {
    let mut dir = vec![0x61, 18, 0x4f, 16, 0xa0, 0, 0, 0, 0x87, 0x10, 0x02];
    dir.resize(20, 0xff);
    let (reader, asked) = read(&[
        Some(fcp(20, 1)),
        Some(ok(&dir)),
        Some(ok(&CARD)),
        Some(fcp(4, 1)),
        Some(ok(&[2, 0, 0, 0])),
        Some(fcp(20, 3)),
        Some(record(20, &[3, 0x81, 0x21, 0x43])),
    ]);
    assert_eq!(
        asked,
        [
            (EF_DIR, 0, false),
            (EF_DIR, 1, false),
            (EF_ICCID, 0, false),
            (EF_MBI, 0, true),
            (EF_MBI, 1, true),
            (EF_MBDN, 0, true),
            (EF_MBDN, 2, true),
        ]
    );
    let (card, number) = reader.into_parts();
    assert_eq!(card, Some(CARD));
    assert_eq!(number, CardNumber::Number("1234".into()));
}

#[test]
fn no_number_is_not_the_same_as_no_answer() {
    let missing = || Some(MISSING.to_vec());
    let start = || vec![missing(), Some(ok(&CARD))];
    let refused = Some(vec![0x69, 0x82, 0]);
    let unused = Some(ok(&[0xff; 20]));
    let digits = |raw: &[u8]| Some(record(20, raw));
    let to_record = |last| vec![Some(fcp(4, 1)), Some(ok(&[1])), Some(fcp(20, 1)), last];
    for (rest, expected) in [
        (vec![missing()], CardNumber::None),
        (vec![None], CardNumber::Unknown),
        (vec![refused.clone()], CardNumber::Unknown),
        (vec![Some(fcp(4, 1)), Some(ok(&[0]))], CardNumber::None),
        (vec![Some(fcp(4, 1)), None], CardNumber::Unknown),
        (
            vec![Some(fcp(4, 1)), Some(ok(&[1])), missing()],
            CardNumber::None,
        ),
        // A record outside of the file is a damaged card, not an empty one.
        (
            vec![Some(fcp(4, 1)), Some(ok(&[9])), Some(fcp(20, 2))],
            CardNumber::Unknown,
        ),
        (to_record(unused), CardNumber::None),
        (to_record(None), CardNumber::Unknown),
        // Never a service code, a pause with a passcode or an emergency call.
        (
            to_record(digits(&[3, 0x81, 0x1a, 0xb2])),
            CardNumber::Unknown,
        ),
        (
            to_record(digits(&[4, 0x81, 0x21, 0xc3, 0x11])),
            CardNumber::Unknown,
        ),
        (
            to_record(digits(&[3, 0x81, 0x11, 0xf2])),
            CardNumber::Unknown,
        ),
        (
            to_record(digits(&[4, 0x91, 0x21, 0x43, 0xf5])),
            CardNumber::Number("+12345".into()),
        ),
    ] {
        let answers: Vec<_> = start().into_iter().chain(rest).collect();
        let (reader, _) = read(&answers);
        assert_eq!(reader.into_parts(), (Some(CARD), expected));
    }
}

#[test]
fn only_a_complete_card_identity_confirms_a_card() {
    let mut short = CARD;
    short[7] = 0xff;
    let mut prefix = CARD;
    prefix[0] = 0x11;
    for bad in [
        None,
        Some(MISSING.to_vec()),
        Some(ok(&CARD[..9])),
        Some(ok(&short)),
        Some(ok(&prefix)),
        Some(ok(&[0xff; 10])),
    ] {
        let (reader, _) = read(&[None, bad, Some(MISSING.to_vec())]);
        assert_eq!(reader.into_parts(), (None, CardNumber::None));
    }
}

#[test]
fn only_plain_numbers_are_callable() {
    for good in ["123", "3311", "+4915112345", "123456789012345"] {
        assert!(callable(good, true) && callable(good, false), "{good}");
    }
    for bad in [
        "",
        "12",
        "+",
        "+0123",
        "*100#",
        "123,45",
        "112",
        "+112",
        "911",
        "1 23",
        "1234567890123456",
        "٣٣١١",
    ] {
        assert!(!callable(bad, true) && !callable(bad, false), "{bad}");
    }
    // An operator can use these, but without a card they are emergency calls.
    for other in ["118", "119", "999", "000"] {
        assert!(callable(other, true) && !callable(other, false), "{other}");
    }
}
