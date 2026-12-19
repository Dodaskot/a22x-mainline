use super::*;

#[test]
fn only_private_locked_directory_with_no_shared_handle_shortcut() {
    let dir = Temp::new();
    let handle = dir.root();
    let duplicate = handle.try_clone().unwrap();
    let service = Service::open(handle).unwrap();
    assert!(matches!(Service::open(duplicate), Err(Error::InProgress)));
    assert!(matches!(Service::open(dir.root()), Err(Error::InProgress)));
    drop(service);
    let svc = dir.open();
    drop(svc);
    fs::set_permissions(&dir.0, Permissions::from_mode(0o750)).unwrap();
    assert!(matches!(Service::open(dir.root()), Err(Error::Protocol)));
    assert!(matches!(
        Service::open(dir.file("not-dir", b"")),
        Err(Error::Protocol)
    ));
}

#[test]
fn no_plaintext_or_message_dump_in_metadata() {
    let dir = Temp::new();
    let mut s = dir.bound(FIRST, NOW);
    let a = alert(&mut s);
    let before = dir.journal();
    let meta = fs::metadata(dir.0.join("receipts")).unwrap();
    assert_eq!(meta.mode() & 0o7777, 0o600);
    assert_eq!(meta.nlink(), 1);
    assert_eq!(before.len(), 116);
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    for marker in [
        a.body.as_bytes(),
        a.title.as_bytes(),
        b"00730079006e0074",
        b"ipc0",
        b"040d/3",
    ] {
        assert!(!before.windows(marker.len()).any(|w| w == marker));
    }
    s.complete(FIRST, a.serial, Outcome::Confirmed).unwrap();
    assert_ne!(
        meta.ino(),
        fs::metadata(dir.0.join("receipts")).unwrap().ino()
    );
    assert_eq!(before.len(), dir.journal().len());
}

#[test]
fn corrupt_truncated_or_linked_state_never_becomes_an_empty_store() {
    let dir = Temp::new();
    let mut s = dir.bound(FIRST, NOW);
    let _a = alert(&mut s);
    drop(s);
    let path = dir.0.join("receipts");
    let bytes = dir.journal();
    let mut corrupted = bytes.clone();
    corrupted[56] ^= 1;
    for raw in [
        vec![],
        bytes[..bytes.len() - 1].to_vec(),
        corrupted,
        vec![0; 8300],
    ] {
        fs::write(&path, raw).unwrap();
        assert!(matches!(Service::open(dir.root()), Err(Error::Protocol)));
    }
    fs::write(&path, &bytes).unwrap();
    fs::set_permissions(&path, Permissions::from_mode(0o640)).unwrap();
    assert!(matches!(Service::open(dir.root()), Err(Error::Protocol)));
    fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
    fs::hard_link(&path, dir.0.join("other")).unwrap();
    assert!(matches!(Service::open(dir.root()), Err(Error::Protocol)));
    fs::remove_file(&path).unwrap();
    symlink("other", &path).unwrap();
    assert!(matches!(Service::open(dir.root()), Err(Error::Protocol)));
    assert!(fs::read(dir.0.join("other")).unwrap() == bytes);
}

#[test]
fn failed_before_reserve_exposes_no_partial_batch_and_poison_is_sticky() {
    let dir = Temp::new();
    let mut s = dir.bound(FIRST, NOW);
    legacy(&mut s, FIRST, NOW, "");
    let original = dir.journal();
    let staging = dir.0.join("receipts.new");
    symlink("receipts", &staging).unwrap();
    let rows = format!("{}{}", row(1, 1, 1, 0, "one"), row(2, 2, 2, 0, "two"));
    assert!(matches!(
        s.process(FIRST, NOW + 1, Event::Legacy(&rows)),
        Err(Error::Aborted)
    ));
    assert!(original == dir.journal());
    assert!(!s.reserved(FIRST, 1));
    fs::remove_file(staging).unwrap();
    assert!(matches!(
        s.process(FIRST, NOW + 2, Event::Tick),
        Err(Error::Aborted)
    ));
    drop(s);
    let _partial = dir.file("receipts.new", b"interrupted");
    assert!(matches!(Service::open(dir.root()), Err(Error::InProgress)));
}

#[test]
fn post_reserve_replacement_rejects_dispatch_and_settlement() {
    let dir = Temp::new();
    let mut s = dir.bound(FIRST, NOW);
    let a = alert(&mut s);
    let original = dir.journal();
    let _other = dir.file("replacement", &original);
    fs::rename(dir.0.join("replacement"), dir.0.join("receipts")).unwrap();
    assert!(!s.reserved(FIRST, a.serial));
    assert_eq!(
        s.complete(FIRST, a.serial, Outcome::Confirmed),
        Err(Error::Stale)
    );
    assert_eq!(
        s.complete(FIRST, a.serial, Outcome::Unknown),
        Err(Error::Aborted)
    );
    drop(s);
    let mut s = dir.bound(NEXT, NOW + 1);
    legacy(&mut s, NEXT, NOW + 1, "");
    assert!(legacy(
        &mut s,
        NEXT,
        NOW + 1,
        &row(1, a.message_serial, a.channel, 0, "repeat")
    )
    .alerts
    .is_empty());
}

#[test]
fn fifo_bounds_and_open_callbacks_survive_other_completions() {
    let dir = Temp::new();
    let mut s = dir.bound(FIRST, NOW);
    let first = alert(&mut s);
    let mut seq = 1u64;
    let mut open = Vec::new();
    for _ in 0..5 {
        let mut rows = String::new();
        for _ in 0..52 {
            seq += 1;
            rows.push_str(&row(seq, seq as u16, 1, 0, "synthetic"));
        }
        let update = legacy(&mut s, FIRST, NOW + seq, &rows);
        assert_eq!(update.alerts.len(), 52);
        for alert in update.alerts {
            open.push(alert.serial);
        }
        // Keep the first callback alive past normal FIFO capacity.
        for serial in open.drain(..) {
            s.complete(FIRST, serial, Outcome::Confirmed).unwrap();
        }
    }
    assert!(s.reserved(FIRST, first.serial));
    assert_eq!(dir.journal().len(), 84 + 257 * 32);
    s.complete(FIRST, first.serial, Outcome::Confirmed).unwrap();
    assert_eq!(dir.journal().len(), 84 + 256 * 32);
    drop(s);
    let mut s = dir.bound(NEXT, NOW + seq + 1);
    legacy(&mut s, NEXT, NOW + seq + 1, "");
    assert!(
        legacy(&mut s, NEXT, NOW + seq + 1, &row(1, 261, 1, 0, "duplicate"))
            .alerts
            .is_empty()
    );
    assert_eq!(
        legacy(&mut s, NEXT, NOW + seq + 1, &row(2, 2, 1, 0, "evicted"))
            .alerts
            .len(),
        1
    );
}

#[test]
fn four_full_sec_batches_exhaust_pending_cap_without_replaying() {
    let dir = Temp::new();
    let mut s = dir.bound(FIRST, NOW);
    legacy(&mut s, FIRST, NOW, "");
    for i in 0..4 {
        let mut rows = String::new();
        for seq in 1 + i * 64..=64 + i * 64 {
            rows.push_str(&row(seq, seq as u16, 3, 0, "test"));
        }
        assert_eq!(legacy(&mut s, FIRST, NOW, &rows).alerts.len(), 64);
    }
    let before = dir.journal();
    assert!(matches!(
        s.process(FIRST, NOW, Event::Legacy(&row(257, 257, 3, 0, "overflow"))),
        Err(Error::TooMany)
    ));
    assert!(dir.journal() == before);
    assert!(matches!(
        s.process(FIRST, NOW, Event::Tick),
        Err(Error::Aborted)
    ));
    drop(s);
    let mut restored = dir.bound(NEXT, NOW + 1);
    legacy(&mut restored, NEXT, NOW + 1, "");
    assert!(
        legacy(&mut restored, NEXT, NOW + 1, &row(1, 12, 3, 0, "duplicate"))
            .alerts
            .is_empty()
    );
}
