//! Synthetic frames and isolated durable-store exercises. No transport.
use a22x_inbox_core::*;
use a22x_telephony::{
    backend::{Backend, SmsState, State as BusState, MAX_OBJECTS},
    sms_store::{Layout, ReceiptSink, StoreError},
    subscription::{Line, LineState},
};
use std::fmt::Write as _;
use std::num::NonZeroU32;

const ONE: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};
const TWO: Binding = Binding {
    slot: Slot::Two,
    generation: 1,
};
const NOW: Clock = Clock {
    boottime_ns: 321,
    realtime_ns: 10 * READ_WINDOW_NS,
};

fn state() -> State {
    let mut s = State::default();
    for owner in [ONE, TWO] {
        assert!(s.bind(owner).unwrap().ids.is_empty());
    }
    s
}

fn frame(text: &str, ies: &[u8]) -> Vec<u8> {
    let mut user = vec![];
    if !ies.is_empty() {
        user.push(ies.len() as u8);
        user.extend(ies);
    }
    user.extend(text.encode_utf16().flat_map(u16::to_be_bytes));
    let flags = if ies.is_empty() { 0 } else { 0x40 };
    let mut raw = vec![
        2,
        1,
        0,
        0,
        0,
        0,
        0,
        flags,
        3,
        0x91,
        0x00,
        0xf1,
        0,
        8,
        0x62,
        0x21,
        0x51,
        0x21,
        0x43,
        0x65,
        0x8a,
        user.len() as u8,
    ];
    raw.extend(user);
    raw[5] = (raw.len() - 6).try_into().unwrap();
    raw
}

fn hex(raw: &[u8]) -> String {
    let mut out = String::new();
    for x in raw {
        write!(&mut out, "{x:02x}").unwrap();
    }
    out
}

#[test]
fn voicemail_dcs_only_honours_the_six_complete_voice_encodings() {
    for dcs in 0..=u8::MAX {
        let mut raw = frame("", &[]);
        raw[13] = dcs;
        let got = decode(&raw).unwrap().unwrap().indication;
        let expected = match dcs {
            0xc0 | 0xd0 | 0xe0 => Some(Indication {
                voicemail: Voicemail::Count(0),
                store: dcs != 0xc0,
            }),
            0xc8 | 0xd8 | 0xe8 => Some(Indication {
                voicemail: Voicemail::Waiting,
                store: dcs != 0xc8,
            }),
            _ => None,
        };
        assert_eq!(got, expected);
    }
}

#[test]
fn voicemail_udh_counts_override_the_coding_scheme_and_preserve_store_requests() {
    for count in 0..=u8::MAX {
        for kind in [0, 0x80] {
            for dcs in [8, 0xc0, 0xc8, 0xd0, 0xd8, 0xe0, 0xe8] {
                let mut raw = frame("", &[1, 2, kind, count]);
                raw[13] = dcs;
                if matches!(dcs, 0xc0 | 0xc8 | 0xd0 | 0xd8) {
                    // Five UDH octets occupy six septets including two fill bits.
                    raw.push(0);
                    raw[5] += 1;
                    raw[21] = 6;
                }
                assert_eq!(
                    decode(&raw).unwrap().unwrap().indication,
                    Some(Indication {
                        voicemail: Voicemail::Count(count),
                        store: kind == 0x80 || matches!(dcs, 0xd0 | 0xd8 | 0xe0 | 0xe8)
                    })
                );
            }
        }
    }
}

#[test]
fn voicemail_ignores_ambiguous_multipart_port_and_non_voice_indications() {
    for ies in [
        &[1, 2, 0x20, 1][..],
        &[1, 2, 1, 1],
        &[1, 2, 7, 1],
        &[1, 1, 0],
        &[1, 3, 0, 1, 2],
        &[1, 2, 0, 3, 1, 2, 0, 1],
        &[1, 2, 0, 5, 0x23, 1, 0],
        &[1, 2, 0, 5, 4, 2, 0, 1],
        &[1, 2, 0, 5, 0, 3, 1, 2, 1],
        &[0x23, 1, 0],
    ] {
        let mut raw = frame("test", ies);
        raw[13] = 0xe8;
        let decoded = decode(&raw).unwrap().unwrap();
        assert_eq!(decoded.indication, None);
        assert_eq!(decoded.text, "test");
    }
    let mut raw = frame("test", &[]);
    raw[13] = 0xe8;
    raw[12] = 0x40;
    assert_eq!(decode(&raw).unwrap().unwrap().indication, None);
    raw[12] = 0;
    raw[21] -= 2;
    assert_eq!(decode(&raw).unwrap().unwrap().indication, None);
}

fn entry<'a>(name: &'a str, text: &str, ies: &[u8]) -> Entry<'a> {
    Entry::from_pdu(name, NOW.realtime_ns, &frame(text, ies))
        .unwrap()
        .unwrap()
}

fn accept(s: &mut State, owner: Binding, file: Entry<'_>) -> Delivery {
    let Update::Received(received) = s.observe(owner, NOW, file).unwrap() else {
        panic!("expected a delivery")
    };
    received
}

fn part(s: &mut State, owner: Binding, file: Entry<'_>) {
    assert!(matches!(s.observe(owner, NOW, file), Ok(Update::Pending)));
}

#[test]
fn historical_decode_does_not_assign_a_generation() {
    let raw = frame("🙂У", &[5, 4, 0, 1, 2, 3, 8, 4, 0, 7, 2, 1, 4, 2, 9, 10]);
    let e = Entry::from_pdu("test.hex", 111, &raw).unwrap().unwrap();
    assert_eq!(e.source(), Ok(None));
    let m = e.message;
    assert_eq!(m.timestamp, "2026-12-15T12:34:56-07:00");
    assert_eq!(m.sender, "+001");
    assert_eq!(m.text, "🙂У");
    assert_eq!(m.ports, [(5, vec![0, 1, 2, 3]), (4, vec![9, 10])]);
    assert!(
        m.group
            == Some(Group {
                reference: 0x10007,
                total: 2,
                index: 1
            })
    );
    assert!(decode_hex(format!("{}\n", hex(&raw).to_uppercase()).as_bytes()).unwrap() == Some(m));
    let mut other = raw.clone();
    other[7] |= 2;
    assert!(matches!(decode(&other), Ok(None)));
    let mut with_smsc = raw;
    with_smsc.splice(6..=6, [3, 0x91, 0, 0]);
    with_smsc[5] += 3;
    assert_eq!(decode(&with_smsc).unwrap().unwrap().text, "🙂У");
}

#[test]
fn truncated_and_ambiguous_frames_never_materialize() {
    let full = frame("x", &[0, 3, 0, 1, 1]);
    for n in 0..full.len() {
        assert!(decode(&full[..n]).is_err());
        if n >= 8 {
            let mut short = full[..n].to_vec();
            short[5] = (n - 6) as u8;
            assert!(decode(&short).is_err());
        }
    }
    for ies in [
        &[0, 3, 0, 2, 3][..],
        &[0, 3, 0, 2, 0],
        &[8, 4, 1],
        &[4],
        &[0, 3, 0, 2, 1, 0, 3, 0, 2, 1],
    ] {
        assert!(decode(&frame("A", ies)).is_err());
    }
    for h in ["0", "0 2", "x", "☂", "02 01", &"00".repeat(262)] {
        assert!(decode_hex(h.as_bytes()).is_err());
    }
    for i in [0, 5, 6, 8, 21, 22] {
        let mut bad = full.clone();
        bad[i] = 255;
        assert!(decode(&bad).is_err());
    }
}

#[test]
fn files_and_owner_are_independent_of_outgoing_settings() {
    let mut s = state();
    for name in [
        "../bad.hex",
        "bad.sim3.hex",
        ".hex",
        "x.sim1.hex.tmp",
        "x.hex\0",
    ] {
        assert!(matches!(
            Entry::from_pdu(name, 0, &frame("A", &[])),
            Err(Error::InvalidArgs)
        ));
    }
    for bad in ["old.hex", "other.sim1.hex"] {
        assert!(matches!(
            s.observe(TWO, NOW, entry(bad, "A", &[])),
            Err(Error::Stale)
        ));
    }
    let old = accept(&mut s, ONE, entry("old.hex", "A", &[]));
    assert!(old.unattributed);
    let next = accept(&mut s, TWO, entry("new.sim2.hex", "A", &[]));
    assert_eq!(next.owner, TWO);
    assert!(!next.unattributed);
    assert!(next.id > old.id);
    assert_eq!(s.files(TWO, old.id), Err(Error::NotFound));
    assert_eq!(s.dismiss(ONE, next.id), Err(Error::NotFound));
    assert_eq!(s.files(ONE, old.id).unwrap(), ["old.hex"]);
    assert!(matches!(
        s.observe(ONE, NOW, entry("old.hex", "A", &[])),
        Ok(Update::Known)
    ));
    assert!(matches!(
        s.observe(ONE, NOW, entry("copy.sim1.hex", "A", &[])),
        Ok(Update::Duplicate)
    ));
    s.dismiss(ONE, old.id).unwrap();
    assert_eq!(s.dismiss(ONE, old.id), Err(Error::NotFound));
    assert!(matches!(
        s.observe(ONE, NOW, entry("copy.sim1.hex", "A", &[])),
        Ok(Update::Duplicate)
    ));
}

#[test]
fn swapped_generations_never_join_old_or_other_lane_parts() {
    let mut s = state();
    let a = accept(&mut s, ONE, entry("single.sim1.hex", "S", &[]));
    let first = [0, 3, 7, 2, 1];
    let last = [0, 3, 7, 2, 2];
    part(&mut s, ONE, entry("a.sim1.hex", "1", &first));
    part(&mut s, TWO, entry("a.sim2.hex", "2", &last));
    assert!(s.drain(NOW.boottime_ns).is_empty());
    let owner = Binding {
        generation: 2,
        ..ONE
    };
    let retired = s.bind(owner).unwrap();
    assert_eq!(retired.owner, Some(ONE));
    assert_eq!(retired.ids, [a.id]);
    assert_eq!(retired.files, ["a.sim1.hex", "single.sim1.hex"]);
    assert!(matches!(s.bind(ONE), Err(Error::Stale)));
    assert!(matches!(s.interrupt(ONE), Err(Error::Stale)));
    assert!(matches!(
        s.observe(ONE, NOW, entry("b.sim1.hex", "B", &last)),
        Err(Error::Stale)
    ));
    assert!(matches!(
        s.observe(owner, NOW, entry("a.sim1.hex", "1", &first)),
        Err(Error::Stale)
    ));
    part(&mut s, owner, entry("b.sim1.hex", "B", &last));
    part(&mut s, TWO, entry("b.sim2.hex", "A", &first));
    let ready = s.drain(NOW.boottime_ns);
    assert_eq!(ready.len(), 1);
    assert_eq!(ready[0].owner, TWO);
    assert_eq!(ready[0].text, "A2");
    assert_eq!(s.interrupt(owner).unwrap().files, ["b.sim1.hex"]);
    assert!(s.archived(ONE, "a.sim1.hex"));
    assert!(!s.archived(ONE, "a.sim1.hex"));
    assert!(matches!(s.bind(owner), Err(Error::Stale)));
    assert!(s.drain(u64::MAX).is_empty());
    assert_eq!(s.deadline_ns(), None);
}

#[test]
fn multipart_expiry_is_strict_and_tracks_newest_file_across_boot() {
    let mut s = state();
    let mut early = entry("b.sim1.hex", "B", &[0, 3, 0, 7, 2]);
    early.mtime_ns -= PART_WAIT_NS * 4;
    part(&mut s, ONE, early);
    assert_eq!(s.deadline_ns(), Some(NOW.boottime_ns));
    let mut late = entry("d.hex", "D", &[0, 3, 0, 7, 4]);
    late.mtime_ns -= 10;
    part(&mut s, ONE, late);
    let boundary = NOW.boottime_ns + PART_WAIT_NS - 10;
    assert_eq!(s.deadline_ns(), Some(boundary + 1));
    assert!(s.drain(boundary).is_empty());
    let got = s.drain(boundary + 1);
    assert_eq!(got.len(), 1);
    let m = &got[0];
    assert!(m.unattributed);
    assert_eq!(m.text, " […] B […] D […]");
    assert_eq!(m.files, ["b.sim1.hex", "d.hex"]);
    assert_eq!(m.missing, 5);
    assert!(s.drain(u64::MAX).is_empty());
}

#[test]
fn identical_references_keep_formats_and_widths_separate() {
    let mut s = state();
    for (n, mut header) in [
        vec![0, 3, 5, 2, 1],
        vec![8, 4, 0, 5, 2, 1],
        vec![4, 2, 1, 2, 0, 3, 5, 2, 1],
        vec![0, 3, 5, 2, 1],
        vec![0, 3, 5, 2, 1],
    ]
    .into_iter()
    .enumerate()
    {
        for k in [2, 1] {
            *header.last_mut().unwrap() = k;
            let name = format!("n{n}-{k}.sim2.hex");
            let mut e = entry(&name, "X", &header);
            if n == 3 {
                e.message.pid = 1;
            }
            if n == 4 {
                e.message.dcs = 0xe0;
            }
            part(&mut s, TWO, e);
        }
    }
    assert_eq!(s.deadline_ns(), Some(0));
    let all = s.drain(NOW.boottime_ns);
    assert_eq!(all.len(), 5);
    for (n, m) in all.iter().enumerate() {
        assert_eq!(
            m.files,
            [format!("n{n}-1.sim2.hex"), format!("n{n}-2.sim2.hex")]
        );
        assert_eq!(m.text, "XX");
    }
}

#[test]
fn duplicates_never_advance_part_count_or_replace_an_index() {
    let mut s = state();
    let ies = [0, 3, 3, 2, 1];
    part(&mut s, ONE, entry("a.sim1.hex", "A", &ies));
    assert!(matches!(
        s.observe(ONE, NOW, entry("copy.sim1.hex", "A", &ies)),
        Ok(Update::Duplicate)
    ));
    assert!(matches!(
        s.observe(ONE, NOW, entry("a.sim1.hex", "A", &ies)),
        Ok(Update::Known)
    ));
    assert!(matches!(
        s.observe(ONE, NOW, entry("b.sim1.hex", "B", &ies)),
        Err(Error::Protocol)
    ));
    assert!(s.drain(NOW.boottime_ns).is_empty());
    part(&mut s, ONE, entry("c.sim1.hex", "C", &[0, 3, 3, 2, 2]));
    assert_eq!(s.drain(NOW.boottime_ns)[0].text, "AC");
}

#[test]
fn read_window_and_withheld_sender() {
    let mut s = state();
    let mut read = entry("a.sim2.hex", "A", &[]);
    read.mtime_ns -= READ_WINDOW_NS;
    s.remember_read(TWO, NOW, read).unwrap();
    assert!(matches!(
        s.observe(TWO, NOW, entry("b.sim2.hex", "A", &[])),
        Ok(Update::Duplicate)
    ));
    let later = Clock {
        boottime_ns: NOW.boottime_ns + 1,
        realtime_ns: NOW.realtime_ns + 1,
    };
    assert!(matches!(
        s.observe(TWO, later, entry("b.sim2.hex", "A", &[])),
        Ok(Update::Received(_))
    ));
    let mut read = entry("c.sim1.hex", "C", &[]);
    read.mtime_ns -= READ_WINDOW_NS + 1;
    s.remember_read(ONE, NOW, read).unwrap();
    accept(&mut s, ONE, entry("d.sim1.hex", "C", &[]));
    let mut hidden = frame("E", &[]);
    hidden[8] = 0;
    hidden[9] = 0x81;
    hidden.drain(10..12);
    hidden[5] -= 2;
    for name in ["e.hex", "f.hex"] {
        let record = Entry::from_pdu(name, 0, &hidden).unwrap().unwrap();
        assert!(accept(&mut s, ONE, record).sender.is_empty());
    }
    assert!(matches!(
        s.observe(ONE, NOW, entry("g.hex", "\0", &[])),
        Err(Error::Protocol)
    ));
}

#[test]
fn max_parts_and_object_pressure_are_bounded_per_slot() {
    let mut s = state();
    for k in (1..=255).rev() {
        part(
            &mut s,
            ONE,
            entry(&format!("p{k}.sim1.hex"), "A", &[0, 3, 0, 255, k]),
        );
    }
    let all = s.drain(NOW.boottime_ns);
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].text, "A".repeat(255));
    assert_eq!(all[0].files.len(), 255);
    assert_eq!(all[0].missing, 0);
    for k in 1..MAX_OBJECTS {
        accept(
            &mut s,
            ONE,
            entry(&format!("f{k}.sim1.hex"), &k.to_string(), &[]),
        );
    }
    assert!(matches!(
        s.observe(ONE, NOW, entry("limit.sim1.hex", "more", &[])),
        Err(Error::TooMany)
    ));
    accept(&mut s, TWO, entry("limit.sim2.hex", "more", &[]));
    s.dismiss(ONE, all[0].id).unwrap();
    accept(&mut s, ONE, entry("limit.sim1.hex", "more", &[]));
}

struct Sink {
    calls: usize,
    reject: bool,
}
impl ReceiptSink for Sink {
    fn confirm(&mut self, _: u32) -> std::io::Result<()> {
        self.calls += 1;
        if self.reject {
            Err(std::io::ErrorKind::Interrupted.into())
        } else {
            Ok(())
        }
    }
}

#[test]
fn native_store_receipts_backend_and_unknown_result_fence() {
    use std::{fs, os::unix::fs::DirBuilderExt, path::PathBuf};
    let root = std::env::var_os("EVIDENCE")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap())
        .join(format!("synthetic-inbox-{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    let mut backend = Backend::new(NonZeroU32::MIN);
    backend.attach_sms_store(&root, Layout::Inbox2, 0).unwrap();
    let mut sink = Sink {
        calls: 0,
        reject: false,
    };
    let mut copy = frame("A", &[]);
    let row = format!("1 0 {}\n2 1 {}\n", hex(&copy), hex(&copy));
    copy[4] = 3;
    copy[7] |= 4;
    let batch = format!("{row}3 1 {}\n", hex(&copy));
    let stats = backend
        .store_incoming_sms(batch.as_bytes(), 1, &mut sink)
        .unwrap();
    assert_eq!((stats.created, stats.confirmed, sink.calls), (3, 3, 3));
    let mut s = state();
    let mut duplicates = 0;
    for record in fs::read_dir(root.join("inbox")).unwrap() {
        let path = record.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap();
        let message = decode_hex(&fs::read(&path).unwrap()).unwrap().unwrap();
        let slot = file_slot(name).unwrap();
        let owner = Binding {
            slot,
            generation: 1,
        };
        backend
            .update_line(Line {
                owner,
                state: LineState::Home,
            })
            .unwrap();
        match s
            .observe(
                owner,
                NOW,
                Entry {
                    name,
                    mtime_ns: NOW.realtime_ns,
                    message,
                },
            )
            .unwrap()
        {
            Update::Received(m) => {
                let id = backend
                    .incoming(m.owner, m.id, m.sender, Some(m.text))
                    .unwrap();
                assert_eq!(
                    backend.object(id).unwrap().state,
                    BusState::Sms(SmsState::Received)
                );
            }
            Update::Duplicate => duplicates += 1,
            _ => panic!("unexpected delivery state"),
        }
    }
    assert_eq!((backend.objects().count(), duplicates), (2, 1));
    sink.reject = true;
    let next = format!("4 1 {}\n", hex(&frame("B", &[])));
    for _ in 0..2 {
        assert_eq!(
            backend.store_incoming_sms(next.as_bytes(), 2, &mut sink),
            Err(StoreError::ConfirmationUnknown)
        );
    }
    assert_eq!(sink.calls, 4);
    drop(backend);
    let mut fresh = Backend::new(NonZeroU32::MIN);
    assert_eq!(
        fresh.attach_sms_store(&root, Layout::Inbox2, 3),
        Err(StoreError::ConfirmationUnknown)
    );
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn same_length_binary_data_do_not_collide() {
    let mut s = state();
    for (name, text) in [("a.sim2.hex", "A"), ("b.sim2.hex", "B")] {
        let mut raw = frame(text, &[]);
        raw[13] = 4;
        let e = Entry::from_pdu(name, 0, &raw).unwrap().unwrap();
        assert_eq!(e.message.binary.as_deref(), Some(&raw[22..]));
        assert_eq!(accept(&mut s, TWO, e).text, "[2 bytes of binary data]");
    }
}

#[test]
fn old_archive_receipt_cannot_release_another_generation() {
    let mut s = state();
    let newer = Binding {
        generation: 2,
        ..ONE
    };
    let newest = Binding {
        generation: 3,
        ..ONE
    };
    let name = "old.sim1.hex";
    accept(&mut s, ONE, entry(name, "text", &[]));
    assert_eq!(s.bind(newer).unwrap().files, [name]);
    assert!(s.archived(ONE, name));
    accept(&mut s, newer, entry(name, "text", &[]));
    assert_eq!(s.bind(newest).unwrap().files, [name]);
    assert!(!s.archived(ONE, name));
    assert!(matches!(
        s.remember_read(newest, NOW, entry(name, "text", &[])),
        Err(Error::Stale)
    ));
    assert!(matches!(
        s.observe(newest, NOW, entry(name, "text", &[])),
        Err(Error::Stale)
    ));
    assert!(s.archived(newer, name));
    accept(&mut s, newest, entry(name, "text", &[]));
}
