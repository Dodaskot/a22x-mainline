use super::*;

#[test]
fn owner_clock_and_descriptor_admission_fail_closed() {
    let dir = Temp::new();
    let mut config = dir.config();
    config.sources = config.journal.try_clone().unwrap();
    assert!(matches!(Watcher::open(config), Err(Error::Protocol)));
    let mut config = dir.config();
    config.null = config.notify.try_clone().unwrap();
    assert!(matches!(Watcher::open(config), Err(Error::Protocol)));
    let mut config = dir.config();
    config.null = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(dir.path.join("linked"))
        .unwrap();
    assert!(matches!(Watcher::open(config), Err(Error::Protocol)));
    mode(dir.path.join("sources"), 0o770);
    assert!(matches!(Watcher::open(dir.config()), Err(Error::Protocol)));
    mode(dir.path.join("sources"), 0o700);
    let mut w = Watcher::open(dir.config()).unwrap();
    assert!(matches!(
        Watcher::open(dir.config()),
        Err(Error::InProgress)
    ));
    assert_eq!(w.bind(SECOND, 1, 1, NOW), Err(Error::Unsupported));
    assert!(matches!(w.step(OWNER, NOW, None), Err(Error::Stale)));
    w.bind(OWNER, 1, 1, NOW).unwrap();
    assert!(matches!(w.step(SECOND, NOW, None), Err(Error::Unsupported)));
    assert!(matches!(w.step(NEXT, NOW, None), Err(Error::Stale)));
    assert_eq!(w.poll(NOW - 1), Err(Error::Stale));
    assert_eq!(w.interrupt(NEXT), Err(Error::Stale));
    assert!(w.step(OWNER, NOW, None).unwrap().read_fault);
    assert!(w.step(OWNER, NOW, Some(&[0xff])).unwrap().read_fault);
    assert!(w.step(OWNER, NOW, Some(&[b' '; 32769])).unwrap().read_fault);
    assert!(legacy(&mut w, "invalid\n").read_fault);
    assert!(!w.busy());
}

#[test]
fn dedicated_source_seeds_without_reading_rows_and_never_falls_back() {
    let dir = Temp::new();
    let mut w = dir.bound(OWNER);
    assert!(legacy(&mut w, "").ready.is_empty());
    let old = row(1, 1, "history");
    let other = row(2, 2, "ok");
    dir.source("cb_heads", Some(b"v1 1 4\n"));
    for _ in 0..2 {
        let out = legacy(&mut w, &old);
        assert!(out.ready.is_empty());
        assert!(!out.read_fault);
    }
    dir.source("cb_heads", Some(b"v1 2 4\n"));
    let out = legacy(&mut w, &old);
    assert!(out.read_fault);
    assert!(out.ready.is_empty());
    assert_eq!(w.service.cursor(), Some(1));
    dir.source("cb0", Some(format!("{old}{other}").as_bytes()));
    let out = legacy(&mut w, &old);
    assert_eq!(out.ready.len(), 1);
    assert_eq!(w.pending.front().unwrap().alert.body, "ok");
    assert_eq!(w.service.cursor(), Some(2));
    dir.source("cb_heads", None);
    assert!(legacy(&mut w, &old).read_fault);
    drop(w);
    let mut w = dir.bound(OWNER);
    assert!(legacy(&mut w, &old).read_fault);
    assert!(w.service.dedicated());
    assert!(!w.busy());
}

#[test]
fn malformed_head_latches_and_oversized_rows_do_not_advance_the_cursor() {
    let dir = Temp::new();
    let mut w = dir.bound(OWNER);
    let old = row(1, 1, "ok");
    assert!(legacy(&mut w, "").ready.is_empty());
    for bytes in [
        &[0xff][..],
        &[b' '; 65],
        b"v1 2 0",
        b"v1 18446744073709551616 0\n",
    ] {
        dir.source("cb_heads", Some(bytes));
        assert!(legacy(&mut w, &old).read_fault);
        assert!(w.service.dedicated());
        assert_eq!(w.service.cursor(), None);
        dir.source("cb_heads", None);
        assert!(legacy(&mut w, &old).read_fault);
    }
    dir.source("cb_heads", Some(b"v1 0 0\n"));
    assert!(!legacy(&mut w, &old).read_fault);
    dir.source("cb_heads", Some(b"v1 1 0\n"));
    for bytes in [
        &[b' '; 8193][..],
        &[0xff],
        b"1 0 ipc1 040d/3\n",
        b"1 0 ipc0 040d/3",
    ] {
        dir.source("cb0", Some(bytes));
        assert!(legacy(&mut w, &old).read_fault);
        assert_eq!(w.service.cursor(), Some(0));
    }
    dir.source("cb0", Some(old.as_bytes()));
    let out = w.step(OWNER, NOW, None).unwrap();
    assert_eq!(out.ready.len(), 1);
    assert_eq!(w.service.cursor(), Some(1));
    assert!(dir.markers().is_empty());
}

#[test]
fn symlink_wrong_mode_or_hard_link_never_becomes_a_source() {
    let dir = Temp::new();
    let mut w = dir.bound(OWNER);
    let root = dir.path.join("sources");
    let head = root.join("cb_heads");
    dir.source("other", Some(b"v1 1 0\n"));
    symlink("other", &head).unwrap();
    assert!(legacy(&mut w, "").read_fault);
    fs::remove_file(&head).unwrap();
    fs::hard_link(root.join("other"), &head).unwrap();
    assert!(legacy(&mut w, "").read_fault);
    dir.source("cb_heads", Some(b"v1 1 0\n"));
    mode(&head, 0o644);
    assert!(legacy(&mut w, "").read_fault);
    assert_eq!(w.service.cursor(), None);
    mode(&head, 0o400);
    assert!(!legacy(&mut w, "").read_fault);
    assert_eq!(w.service.cursor(), Some(1));
}

#[test]
fn a_newer_complete_ring_reports_the_gap_and_admits_its_last_page() {
    let dir = Temp::new();
    let mut w = dir.bound(OWNER);
    dir.source("cb_heads", Some(b"v1 0 0\n"));
    assert!(!w.step(OWNER, NOW, None).unwrap().read_fault);
    let mut ring: String = (3..=33)
        .map(|i| format!("{i} 0 ipc0 041a/3 00\n"))
        .collect();
    ring.push_str(&row(34, 3, "ok"));
    dir.source("cb_heads", Some(b"v1 33 0\n"));
    dir.source("cb0", Some(ring.as_bytes()));
    let out = w.step(OWNER, NOW, None).unwrap();
    assert_eq!(out.missing, 2);
    assert!(!out.read_fault);
    assert_eq!(out.ready.len(), 1);
    assert_eq!(w.service.cursor(), Some(34));
}

#[test]
fn journal_substitution_after_offer_prevents_execution() {
    let dir = Temp::new();
    let mut w = dir.bound(OWNER);
    let k = key(&mut w, "ok");
    fs::rename(
        dir.path.join("journal/receipts"),
        dir.path.join("journal/moved"),
    )
    .unwrap();
    assert!(w.apply(k, NOW).is_err());
    assert!(w.apply(k, NOW).is_err());
    assert!(dir.markers().is_empty());
}
