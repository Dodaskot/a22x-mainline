// SPDX-License-Identifier: GPL-2.0-or-later
//! A made-up card answers through the same bytes as the modem. All names
//! and numbers here are invented test data.
use super::*;
use std::collections::HashMap;

const AID: [u8; 16] = [
    0xa0, 0, 0, 0, 0x87, 0x10, 0x02, 0xff, 0x00, 0xff, 0x01, 0x89, 0, 0, 0x01, 0,
];

fn ok(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x90, 0x00, data.len() as u8];
    out.extend_from_slice(data);
    out
}

fn missing() -> Vec<u8> {
    vec![0x6a, 0x82, 0]
}

/// A USIM FCP template of a linear fixed file.
fn fcp(size: u8, count: u8) -> Vec<u8> {
    vec![
        0x62, 0x0b, 0x82, 0x05, 0x42, 0x21, 0x00, size, count, 0x83, 0x02, 0x6f, 0x3a,
    ]
}

/// The 2G layout of a GET RESPONSE.
fn info2g(size: u8, count: u8) -> Vec<u8> {
    let total = u16::from(size) * u16::from(count);
    let mut out = vec![0; 15];
    out[2..4].copy_from_slice(&total.to_be_bytes());
    out[13] = 1;
    out[14] = size;
    out
}

fn adn(name: &[u8], ton: u8, digits: &str, size: usize) -> Vec<u8> {
    let mut out = vec![0xff; size];
    out[..name.len()].copy_from_slice(name);
    let x = size - 14;
    let mut bcd = vec![];
    let nibbles: Vec<u8> = digits
        .bytes()
        .map(|c| match c {
            b'*' => 10,
            b'#' => 11,
            _ => c - b'0',
        })
        .collect();
    for pair in nibbles.chunks(2) {
        bcd.push(pair[0] | pair.get(1).map_or(0xf0, |h| h << 4));
    }
    out[x] = bcd.len() as u8 + 1;
    out[x + 1] = ton;
    out[x + 2..x + 2 + bcd.len()].copy_from_slice(&bcd);
    out
}

type FileAddress = (Vec<u16>, u16);
type RecordFile = (Vec<u8>, Vec<Vec<u8>>);

#[derive(Default)]
struct Card {
    files: HashMap<FileAddress, RecordFile>,
    binary: HashMap<FileAddress, Vec<u8>>,
    asked: Vec<(Request, bool)>,
}

impl Card {
    fn records(&mut self, path: &[u16], file: u16, info: Vec<u8>, records: Vec<Vec<u8>>) {
        self.files.insert((path.to_vec(), file), (info, records));
    }

    fn reply(&mut self, r: Request, aid: Option<&[u8]>) -> Vec<u8> {
        self.asked.push((r, aid.is_some()));
        let key = (r.path.to_vec(), r.file);
        match r.command {
            GET_RESPONSE => self.files.get(&key).map_or_else(missing, |f| ok(&f.0)),
            READ_RECORD => self
                .files
                .get(&key)
                .and_then(|f| f.1.get(usize::from(r.p1) - 1))
                .map_or_else(missing, |rec| ok(rec)),
            READ_BINARY => self.binary.get(&key).map_or_else(missing, |b| ok(b)),
            _ => panic!("not a read"),
        }
    }

    fn read(&mut self) -> Reader {
        let mut reader = Reader::default();
        for _ in 0..1000 {
            let Some((request, aid)) = reader.request() else {
                return reader;
            };
            let body = request.frame(aid);
            // Every path starts at the master file and fits the frame.
            assert_eq!(body[22..24], [0x00, 0x3f]);
            assert!((1..=6).contains(&body[21]));
            let reply = self.reply(request, aid);
            reader.answer(Some(&reply));
        }
        panic!("the reader does not end");
    }
}

fn usim() -> Card {
    let mut card = Card::default();
    let mut dir = vec![0x61, 0x15, 0x4f, 0x10];
    dir.extend_from_slice(&AID);
    dir.extend_from_slice(&[0x50, 0x01, b'U']);
    dir.resize(32, 0xff);
    card.records(MF, EF_DIR, fcp(32, 2), vec![vec![0xff; 32], dir]);
    card
}

#[test]
fn the_frame_is_the_stock_layout() {
    let r = Request {
        command: READ_BINARY,
        file: 0x6f07,
        path: USIM,
        p1: 0,
        p2: 0,
        p3: 9,
    };
    let body = r.frame(Some(&AID));
    assert_eq!(body[..3], [0xb0, 0, 16]);
    assert_eq!(body[3..19], AID);
    assert_eq!(body[19..26], [0x07, 0x6f, 2, 0x00, 0x3f, 0xff, 0x7f]);
    assert!(body[26..36].iter().all(|&b| b == 0));
    assert_eq!(body[36], 9);
    let plain = Request::info(EF_ADN, TELECOM).frame(None);
    assert_eq!(plain[..3], [0xc0, 0, 0]);
    assert!(plain[3..19].iter().all(|&b| b == 0));
    assert_eq!(plain[19..26], [0x3a, 0x6f, 2, 0x00, 0x3f, 0x10, 0x7f]);
    assert_eq!(plain[34..], [0, 0, 15]);
}

#[test]
fn answers_and_file_sizes_in_both_layouts() {
    assert_eq!(answer(&[0x90, 0, 2, 1, 2, 3]), Some((0x9000, &[1, 2][..])));
    assert_eq!(answer(&[0x90, 0, 4, 1]), None);
    assert_eq!(answer(&[0x6a]), None);
    assert_eq!(records(&fcp(30, 250)), Some((30, 250)));
    assert_eq!(records(&info2g(28, 10)), Some((28, 10)));
    // A transparent file has no records.
    let mut transparent = info2g(28, 10);
    transparent[13] = 0;
    assert_eq!(records(&transparent), None);
    let mut fcp_transparent = fcp(30, 2);
    fcp_transparent[4] = 0x41;
    assert_eq!(records(&fcp_transparent), None);
}

#[test]
fn names_in_every_coding_of_the_sim() {
    assert_eq!(alpha(b"Alice\xff\xff\xff"), "Alice");
    // The GSM alphabet: '@' is 0, 'è' is 4, ESC 0x65 is the euro sign.
    assert_eq!(alpha(&[0x00, 0x04, 0x1b, 0x65, 0xff]), "@è€");
    // UCS2 0x80: "Іра" in Cyrillic, then padding.
    assert_eq!(
        alpha(&[0x80, 0x04, 0x06, 0x04, 0x40, 0x04, 0x30, 0xff, 0xff, 0xff]),
        "Іра"
    );
    // 0x81: three characters around the base 0x0400 (0x08 << 7): "Оля".
    assert_eq!(alpha(&[0x81, 0x03, 0x08, 0x9e, 0xbb, 0xcf, 0xff]), "Оля");
    // 0x82: a 16-bit base, mixed with a GSM character.
    assert_eq!(
        alpha(&[0x82, 0x04, 0x04, 0x00, 0x9c, 0xb0, 0x20, 0xc9, 0xff]),
        "Ма щ"
    );
    assert_eq!(alpha(&[0xff; 8]), "");
    assert_eq!(alpha(&[]), "");
    assert_eq!(spn(&[0x01, b'T', b'e', b's', b't', 0xff, 0xff]), "Test");
    assert_eq!(spn(&[0x00, 0xff, 0xff]), "");
}

#[test]
fn numbers_with_their_type_and_dial_characters() {
    let record = adn(b"Bob", 0x91, "1555010", 30);
    assert_eq!(contact(&record), Some(("Bob".into(), "+1555010".into())));
    let record = adn(b"Voice mail", 0x81, "*101#", 28);
    assert_eq!(
        contact(&record),
        Some(("Voice mail".into(), "*101#".into()))
    );
    // An empty record and one without a number are not contacts.
    assert_eq!(contact(&[0xff; 28]), None);
    let mut no_number = adn(b"Name", 0x81, "1", 28);
    no_number[14] = 0xff;
    assert_eq!(contact(&no_number), None);
    // A length beyond the field is not a number.
    let mut long = adn(b"X", 0x81, "12", 28);
    long[14] = 12;
    assert_eq!(contact(&long), None);
    assert_eq!(contact(&[0; 13]), None);
}

#[test]
fn a_usim_gives_its_name_and_the_telecom_phone_book() {
    let mut card = usim();
    card.binary.insert(
        (USIM.to_vec(), EF_SPN),
        [&[0x01][..], b"Made Up Mobile", &[0xff; 2]].concat(),
    );
    let records = vec![
        adn(b"Alice", 0x81, "0123456", 30),
        vec![0xff; 30],
        adn(&[0x80, 0x04, 0x1e, 0x04, 0x3b], 0x91, "44700900", 30),
    ];
    card.records(TELECOM, EF_ADN, fcp(30, 3), records);
    let reader = card.read();
    assert!(reader.done());
    assert_eq!(reader.spn(), Some("Made Up Mobile"));
    assert_eq!(
        reader.into_book(),
        [
            ("Alice".into(), "0123456".into()),
            ("Ол".into(), "+44700900".into())
        ]
    );
    // EF_DIR without the application, everything after with it.
    for (request, with_aid) in &card.asked {
        assert_eq!(*with_aid, request.file != EF_DIR, "{request:?}");
    }
    // No read beyond the last record, and no USIM phone book.
    assert!(!card.asked.iter().any(|(r, _)| r.file == EF_PBR));
    assert_eq!(
        card.asked
            .iter()
            .filter(|(r, _)| r.command == READ_RECORD && r.file == EF_ADN)
            .count(),
        3
    );
}

#[test]
fn an_empty_telecom_book_falls_back_to_the_usim_phone_book() {
    let mut card = usim();
    card.records(TELECOM, EF_ADN, info2g(28, 2), vec![vec![0xff; 28]; 2]);
    // No PBR in DF_TELECOM; the one of the ADF names ADN file 4F3A.
    let pbr = vec![
        0xa8, 0x0a, 0xc0, 0x03, 0x4f, 0x3a, 0x01, 0xc4, 0x03, 0x4f, 0x09, 0x02,
    ];
    card.records(USIM_BOOK, EF_PBR, fcp(12, 1), vec![pbr]);
    card.records(
        USIM_BOOK,
        0x4f3a,
        fcp(28, 2),
        vec![adn(b"Carol", 0x81, "5550101", 28), vec![0xff; 28]],
    );
    let reader = card.read();
    // No EF_SPN on this card: an empty name, not a made-up one.
    assert_eq!(reader.spn(), Some(""));
    assert_eq!(reader.into_book(), [("Carol".into(), "5550101".into())]);
}

#[test]
fn a_silent_modem_ends_each_file_and_the_read() {
    let mut reader = Reader::default();
    let mut steps = 0;
    while reader.request().is_some() {
        reader.answer(None);
        steps += 1;
        assert!(steps < 20);
    }
    assert_eq!(reader.spn(), Some(""));
    assert!(reader.into_book().is_empty());
    // A 2G SIM without EF_DIR reads its name from DF_GSM.
    let mut card = Card::default();
    card.binary
        .insert((GSM.to_vec(), EF_SPN), [&[0][..], b"Old Card"].concat());
    let reader = card.read();
    assert_eq!(reader.spn(), Some("Old Card"));
    assert!(card.asked.iter().all(|(_, aid)| !aid));
}

/// EF_IMSI of a made-up 15-digit IMSI: length 8, parity nibble 9, BCD.
fn imsi(digits: &str) -> Vec<u8> {
    let d: Vec<u8> = digits.bytes().map(|c| c - b'0').collect();
    let mut out = vec![8, (d[0] << 4) | 9];
    for pair in d[1..].chunks(2) {
        out.push(pair[0] | pair.get(1).map_or(0xf0, |h| h << 4));
    }
    out
}

#[test]
fn the_home_network_comes_from_the_imsi_and_the_mnc_length_of_ef_ad() {
    // Test network 001 with a three-digit MNC 001, made-up subscriber.
    let digits = "001001123456789";
    for (ad, expected) in [
        (Some(vec![0, 0, 0, 3]), Some("001001")),
        (Some(vec![0, 0, 0, 2]), Some("00100")),
        // No length on the card: only the catalogue decides.
        (Some(vec![0, 0, 0]), Some("001001")),
        (None, Some("001001")),
    ] {
        let mut card = usim();
        card.binary.insert((USIM.to_vec(), EF_IMSI), imsi(digits));
        if let Some(ad) = ad {
            card.binary.insert((USIM.to_vec(), EF_AD), ad);
        }
        let reader = card.read();
        assert_eq!(
            reader.home(|codes| codes.map(|c| c == "001001")).as_deref(),
            expected
        );
        // Read in the USIM application, after EF_DIR.
        assert!(card
            .asked
            .iter()
            .any(|(r, aid)| r.file == EF_IMSI && *aid && r.p3 == 9));
    }
    // Without the length both or neither known: no home at all.
    let mut card = usim();
    card.binary.insert((USIM.to_vec(), EF_IMSI), imsi(digits));
    let reader = card.read();
    assert_eq!(reader.home(|_| [true; 2]), None);
    assert_eq!(reader.home(|_| [false; 2]), None);
    // Then the length which Android assumes, never against the card's own.
    for (digits, home) in [
        ("001001123456789", "00100"),
        ("310260123456789", "310260"),
        ("405799123456789", "405799"),
        ("405011234567890", "40501"),
        ("502143123456789", "502143"),
        ("502121234567890", "50212"),
        ("262011234567890", "26201"),
    ] {
        for ad in [None, Some(vec![0, 0, 0]), Some(vec![0, 0, 0, 2])] {
            let own = ad.as_ref().is_some_and(|ad| ad.len() == 4);
            let mut card = usim();
            card.binary.insert((USIM.to_vec(), EF_IMSI), imsi(digits));
            if let Some(ad) = ad {
                card.binary.insert((USIM.to_vec(), EF_AD), ad);
            }
            let assumed = card.read().assumed_home();
            assert_eq!(assumed.as_deref(), (!own).then_some(home));
        }
    }
    assert!(usim().read().assumed_home().is_none());
    // A changing catalogue cannot be opened independently for each length.
    let mut checks = 0;
    let home = reader.home(|_| {
        checks += 1;
        Default::default()
    });
    assert!(home.is_none());
    assert_eq!(checks, 1);
    // A broken or missing EF_IMSI gives no home either.
    for bad in [
        vec![],
        vec![8, 0x09],
        vec![9; 9],
        vec![8, 0x0f, 0xff, 0xff, 0xff],
    ] {
        let mut card = usim();
        card.binary.insert((USIM.to_vec(), EF_IMSI), bad);
        card.binary.insert((USIM.to_vec(), EF_AD), vec![0, 0, 0, 2]);
        assert_eq!(card.read().home(|_| [true; 2]), None);
    }
    assert_eq!(usim().read().home(|_| [true; 2]), None);
}

/// A 2G answer about a transparent file of `size` bytes.
fn info_binary(size: u8) -> Vec<u8> {
    let mut out = vec![0, 0, 0, size, 0x6f, 0x3e, 4, 0, 0, 0, 0, 0, 1, 0, 0];
    out.truncate(15);
    out
}

#[test]
fn the_size_of_a_transparent_file_in_both_layouts() {
    assert_eq!(size(&info_binary(4), 20), Some(4));
    assert_eq!(size(&info_binary(200), 20), Some(20));
    assert_eq!(size(&info_binary(0), 20), None);
    // Record files, directories and cut answers have no such size.
    assert_eq!(size(&info2g(28, 10), 20), None);
    assert_eq!(size(&fcp(30, 2), 20), None);
    assert_eq!(size(&info_binary(4)[..13], 20), None);
    let template = |kind| [0x62, 8, 0x82, 2, kind, 0x21, 0x80, 2, 0, 5];
    assert_eq!(size(&template(0x41), 20), Some(5));
    assert_eq!(size(&template(0x42), 20), None);
    assert_eq!(size(&template(0x41)[..7], 20), None);
}

#[test]
fn the_group_files_are_read_at_their_size() {
    let mut card = usim();
    let [one, two] = EF_GID;
    card.records(USIM, one, info_binary(4), vec![]);
    card.binary
        .insert((USIM.to_vec(), one), vec![0x44, 0x4e, 0xff, 0xff]);
    // The second file does not exist, as on most cards.
    let reader = card.read();
    assert_eq!(reader.groups(), &[vec![0x44, 0x4e, 0xff, 0xff], vec![]]);
    let asked: Vec<_> = card
        .asked
        .iter()
        .filter(|(r, _)| EF_GID.contains(&r.file))
        .map(|(r, aid)| (r.command, r.file, r.p3, *aid))
        .collect();
    assert_eq!(
        asked,
        [
            (GET_RESPONSE, one, 15, true),
            (READ_BINARY, one, 4, true),
            (GET_RESPONSE, two, 15, true)
        ]
    );
}

#[test]
fn a_group_file_without_a_size_is_asked_at_most_twice() {
    // The template was cut before the size of the file.
    let cut = [0x62, 0x1e, 0x82, 2, 0x41, 0x21, 0x83, 2, 0x6f, 0x3e];
    let to_group = || {
        let mut reader = Reader::default();
        while reader.step != Step::GroupSize(0) {
            reader.answer(None);
        }
        reader.answer(Some(&ok(&cut)));
        assert_eq!(reader.step, Step::Group(0, USUAL_GROUP));
        reader
    };
    let mut reader = to_group();
    reader.answer(Some(&[0x6c, 3, 0]));
    assert_eq!(reader.step, Step::Group(0, 3));
    reader.answer(Some(&ok(&[1, 2, 3])));
    assert_eq!(
        (reader.step, reader.groups()[0].as_slice()),
        (Step::GroupSize(1), &[1, 2, 3][..])
    );
    // A card which never agrees with its own length ends the file.
    let mut reader = to_group();
    reader.answer(Some(&[0x6c, 3, 0]));
    reader.answer(Some(&[0x6c, 3, 0]));
    assert_eq!(
        (reader.step, reader.groups()[0].len()),
        (Step::GroupSize(1), 0)
    );
}

#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
fn only_a_few_digits_after_the_home_network_are_kept() {
    let mut card = usim();
    card.binary
        .insert((USIM.to_vec(), EF_IMSI), imsi("001011234567890"));
    let mut reader = card.read();
    assert!(reader.identified() && !Reader::default().identified());
    assert_eq!(
        (reader.after_home(5), reader.after_home(6)),
        ("123456".into(), "23456".into())
    );
    reader.forget_subscriber();
    // The sixth digit is part of a possible network code and stays.
    assert_eq!(
        (reader.after_home(5), reader.after_home(6)),
        ("1".into(), "".into())
    );
    assert_eq!(reader.home(|_| [true, false]).as_deref(), Some("00101"));
    assert_eq!(usim().read().after_home(5), "");
}

#[test]
fn the_number_of_the_card_itself_is_read_after_its_book() {
    // Written by the operator, repeated, and one empty record.
    let own = vec![
        adn(b"", 0x91, "1555010", 28),
        vec![0xff; 28],
        adn(b"Line", 0x91, "1555010", 28),
        adn(b"", 0x81, "555011", 28),
        adn(b"", 0x81, "555012", 28),
    ];
    let mut card = usim();
    card.records(USIM, EF_MSISDN, fcp(28, 5), own.clone());
    // The same file of the 2G directory is not asked on a USIM.
    card.records(
        TELECOM,
        EF_MSISDN,
        fcp(28, 1),
        vec![adn(b"", 0x81, "1", 28)],
    );
    let reader = card.read();
    assert_eq!(reader.own_numbers(), ["+1555010", "555011"]);
    assert!(reader.into_book().is_empty());
    let mut old = Card::default();
    old.records(TELECOM, EF_MSISDN, info2g(28, 5), own);
    assert_eq!(old.read().own_numbers().len(), 2);
    // Most cards have no number, and it is no contact either.
    assert!(usim().read().own_numbers().is_empty());
}

#[test]
fn the_emergency_numbers_of_a_usim() {
    let mut card = usim();
    let mut named = vec![0x11, 0xf2, 0xff];
    named.extend_from_slice(b"SOS\xff\xff\x07");
    let mut records = vec![named];
    for number in [
        [0x99, 0xf9, 0xff], // 999
        [0xff; 3],          // unused
        [0x80, 0xff, 0xff], // 08
        [0x21, 0x43, 0x65], // 123456
        [0xf1, 0xff, 0xff], // one digit
        [0x1a, 0xf2, 0xff], // a star in it
        [0x11, 0xff, 0xf2], // a digit after the end
        [0; 3],             // six zeros
    ] {
        records.push([&number[..], &[0xff; 6]].concat());
    }
    let count = records.len() as u8;
    card.records(USIM, EF_ECC, fcp(9, count), records);
    card.records(
        TELECOM,
        EF_ADN,
        fcp(30, 1),
        vec![adn(b"A", 0x81, "123", 30)],
    );
    let reader = card.read();
    let expected = ["112", "999", "08", "123456", "000000"].map(String::from);
    assert_eq!(reader.emergency(), Some(&expected[..]));
    // The phone book is read as before.
    assert_eq!(reader.into_book(), [("A".into(), "123".into())]);
}

#[test]
fn the_emergency_numbers_of_a_2g_sim() {
    let mut card = Card::default();
    card.records(GSM, EF_ECC, info_binary(9), vec![]);
    let numbers = vec![0x11, 0xf2, 0xff, 0xff, 0xff, 0xff, 0x11, 0xf8, 0xff];
    card.binary.insert((GSM.to_vec(), EF_ECC), numbers);
    let expected = ["112", "118"].map(String::from);
    assert_eq!(card.read().emergency(), Some(&expected[..]));
    let read = card
        .asked
        .iter()
        .find(|(r, _)| r.file == EF_ECC && r.command == READ_BINARY);
    assert_eq!(read.unwrap().0.p3, 9);
}

/// No file, or a modem which does not answer, is an empty list. Before the
/// file has been asked for there is no list at all.
#[test]
fn a_card_without_emergency_numbers() {
    assert_eq!(usim().read().emergency(), Some(&[][..]));
    let mut reader = Reader::default();
    let mut known = Vec::new();
    while !reader.done() {
        let ecc = reader.request().is_some_and(|(r, _)| r.file == EF_ECC);
        known.push((reader.emergency().is_some(), ecc));
        reader.answer(None);
    }
    let at = known.iter().position(|k| k.1).unwrap();
    assert!(known[..=at].iter().all(|k| !k.0) && known[at + 1..].iter().all(|k| k.0));
}
