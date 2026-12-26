// SPDX-License-Identifier: GPL-2.0-or-later
//! The voicemail number of each card over the private bus and on disk.
//! Made-up cards answer from files of the rig. Nothing here can dial.
use super::*;
use dbus::blocking::BlockingSender;
use dbus::message::MatchRule;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

const FILE: &str = "var/lib/a22x-mm-incoming.v1/mailbox";
const ONE: &str = "98011032547698103254";
const TWO: &str = "98021032547698103254";
const THREE: &str = "98031032547698103254";
type Row = (Object<'static>, u32, u64, String, String, bool);
type Seen = (u32, u64, HashMap<Object<'static>, Row>);

/// `number`: Some("") is a card without a number, None one that is silent.
fn card(f: &Fixture, slot: u8, identity: &str, number: Option<&str>) {
    let mut text = format!("2fe2 00 90000a{identity}\n");
    match number {
        Some("") => {}
        Some(digits) => {
            let mut raw = vec!["ff".to_owned(); 14];
            raw[0] = format!("{:02x}", digits.len() / 2 + 1);
            raw[1] = "81".into();
            for (i, pair) in digits.as_bytes().chunks(2).enumerate() {
                raw[2 + i] = format!("{}{}", pair[1] as char, pair[0] as char);
            }
            text += "6fc9 00 900009620782054221000401\n";
            text += "6fc9 01 90000401000000\n";
            text += "6fc7 00 900009620782054221000e01\n";
            text += &format!("6fc7 01 90000e{}\n", raw.concat());
        }
        None => text += "6fc9 00 698200\n",
    }
    let path = f.root.join(format!("n084/card{slot}"));
    let _ = fs::remove_file(&path);
    files::put(&path, text.as_bytes(), 0o600);
}

fn call(name: &str, method: &str) -> Message {
    let mut m = Message::new_method_call(name, ROOT, AUTH, method).unwrap();
    m.set_auto_start(false);
    m
}

fn seen(f: &Fixture, name: &str) -> Seen {
    let reply = f
        .bus
        .send_with_reply_and_block(call(name, "GetMailboxes"), TIMEOUT)
        .unwrap();
    reply.read3().unwrap()
}

fn modem(slot: u8) -> Object<'static> {
    Object::from(format!("{ROOT}/Modem/{}", slot - 1))
}

/// Source, number and whether it can be changed, plus the epoch.
fn row(f: &Fixture, name: &str, slot: u8) -> (String, String, bool, u64) {
    let (version, _, rows) = seen(f, name);
    assert_eq!(version, 1);
    let r = &rows[&modem(slot)];
    assert_eq!(r.1, u32::from(slot));
    (r.3.clone(), r.4.clone(), r.5, r.2)
}

fn check(f: &Fixture, name: &str, slot: u8, source: &str, number: &str, editable: bool) -> u64 {
    let (s, n, e, epoch) = row(f, name, slot);
    assert_eq!((s.as_str(), n.as_str(), e), (source, number, editable));
    epoch
}

fn set(f: &Fixture, name: &str, slot: u8, epoch: u64, revision: u64, number: &str) -> Option<u64> {
    let m = call(name, "SetMailbox")
        .append3(modem(slot), epoch, revision)
        .append1(number);
    let reply = f.bus.send_with_reply_and_block(m, TIMEOUT).ok()?;
    Some(reply.read1().unwrap())
}

fn boot(f: &Fixture) -> (Worker, String) {
    let mm = Worker::run(&mut selected(&f.image, &f.root), &f.root, "READY");
    let (name,): (String,) = daemon(&f.bus)
        .method_call(DBUS, "GetNameOwner", (MM,))
        .unwrap();
    // Reading cannot complete the admission of a service that waits.
    let early = f
        .bus
        .send_with_reply_and_block(call(&name, "GetMailboxes"), TIMEOUT);
    assert!(early.is_err());
    let _guard = activate(f, &mm);
    (mm, name)
}

fn stop(f: &Fixture, mm: Worker) {
    drop(mm);
    let at = Instant::now();
    let owned = || -> Result<(String,), dbus::Error> {
        daemon(&f.bus).method_call(DBUS, "GetNameOwner", (MM,))
    };
    while owned().is_ok() {
        assert!(at.elapsed() < TIMEOUT);
        thread::sleep(Duration::from_millis(10));
    }
    f.bus.release_name(OF).unwrap();
    fs::remove_file(f.root.join(format!("proc/{}/exe", std::process::id()))).unwrap();
}

#[test]
fn a_mailbox_number_stays_with_its_card() {
    super::isolated::run(
        "invoke::mailbox::a_mailbox_number_stays_with_its_card",
        exercise,
    );
}

fn exercise() {
    let mut f = fixture(781, true, None);
    card(&f, 1, ONE, Some("3311"));
    card(&f, 2, TWO, Some(""));
    let (mm, name) = boot(&f);
    let changes = Arc::new(AtomicUsize::new(0));
    let count = changes.clone();
    f.bus
        .add_match(
            MatchRule::new_signal(AUTH, "MailboxesChanged"),
            move |(): (), _, m| {
                assert_eq!(m.iter_init().arg_type(), dbus::arg::ArgType::Invalid);
                count.fetch_add(1, Ordering::Release);
                true
            },
        )
        .unwrap();
    let first = check(&f, &name, 1, "card", "3311", true);
    let second = check(&f, &name, 2, "none", "", true);
    let (_, revision, _) = seen(&f, &name);
    assert!(revision > 0);
    let file = f.root.join(FILE);
    for number in [
        "112",
        "+112",
        "12",
        "*100#",
        "123,45",
        "+0123",
        "1234567890123456",
        " 3311",
    ] {
        assert!(
            set(&f, &name, 2, second, revision, number).is_none(),
            "{number}"
        );
    }
    assert!(set(&f, &name, 2, second + 1, revision, "4321").is_none());
    assert!(set(&f, &name, 2, first.max(second) + 9, revision, "4321").is_none());
    assert!(set(&f, &name, 2, second, revision + 1, "4321").is_none());
    assert!(set(&f, MM, 2, second, revision, "4321").is_none());
    assert!(!file.exists());
    check(&f, &name, 2, "none", "", true);

    let next = set(&f, &name, 2, second, revision, "+4915112345").unwrap();
    assert!(next > revision);
    assert!(set(&f, &name, 2, second, revision, "4321").is_none());
    check(&f, &name, 1, "card", "3311", true);
    check(&f, &name, 2, "manual", "+4915112345", true);
    let at = Instant::now();
    while changes.load(Ordering::Acquire) == 0 {
        assert!(at.elapsed() < TIMEOUT);
        f.bus.process(Duration::from_millis(20)).unwrap();
    }
    let saved = fs::read_to_string(&file).unwrap();
    assert_eq!(file.metadata().unwrap().mode() & 0o7777, 0o600);
    // The file names neither the card nor the slot.
    assert!(!saved.contains(TWO) && !saved.contains("8920012345678901"));
    assert_eq!(saved.lines().count(), 3);

    // Another card in the same slot: the number does not go to it.
    card(&f, 2, THREE, None);
    files::replace(&f.root);
    let at = Instant::now();
    let third = loop {
        let (_, _, rows) = seen(&f, &name);
        if let Some(r) = rows.get(&modem(2)).filter(|r| r.2 > second) {
            break r.2;
        }
        assert!(at.elapsed() < TIMEOUT);
        thread::sleep(Duration::from_millis(20));
    };
    check(&f, &name, 2, "unknown", "", true);
    assert!(set(&f, &name, 2, second, next, "4321").is_none());
    let last = set(&f, &name, 2, third, next, "4321").unwrap();
    check(&f, &name, 2, "manual", "4321", true);
    assert!(last > next && snapshot(&f.bus).1.is_empty());
    quiet(&mut f.reader);
    stop(&f, mm);

    // The first two cards changed places while the phone was off.
    card(&f, 1, TWO, Some(""));
    card(&f, 2, ONE, Some("3311"));
    let (mm, name) = boot(&f);
    let epoch = check(&f, &name, 1, "manual", "+4915112345", true);
    check(&f, &name, 2, "card", "3311", true);
    let (_, revision, _) = seen(&f, &name);
    set(&f, &name, 1, epoch, revision, "").unwrap();
    check(&f, &name, 1, "none", "", true);
    stop(&f, mm);
    let body = fs::read_to_string(&file).unwrap();
    assert_eq!(body.lines().count(), 3, "the third card keeps its number");

    // A damaged list: only the numbers of the cards, and no change.
    let mut broken = body.into_bytes();
    broken.extend_from_slice(b"partial");
    fs::write(&file, &broken).unwrap();
    let (mm, name) = boot(&f);
    let epoch = check(&f, &name, 2, "card", "3311", false);
    check(&f, &name, 1, "none", "", false);
    assert_eq!(seen(&f, &name).1, 0);
    assert!(set(&f, &name, 2, epoch, 0, "4321").is_none());
    assert!(fs::read(&file).unwrap() == broken);
    stop(&f, mm);

    // A card that does not name itself can keep nothing.
    fs::remove_file(&file).unwrap();
    card(&f, 1, "ffffffffffffffffffff", None);
    let (_mm, name) = boot(&f);
    let epoch = check(&f, &name, 1, "unknown", "", false);
    let (_, revision, _) = seen(&f, &name);
    assert!(set(&f, &name, 1, epoch, revision, "4321").is_none());
    assert!(!file.exists());
    assert!(snapshot(&f.bus).1.is_empty());
    quiet(&mut f.reader);
    assert!(pending(&f.root).is_empty());
}
