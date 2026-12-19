use super::*;

#[test]
fn one_handoff_per_reservation_and_no_replay_after_restart() {
    for (body, mark, outcome) in [
        ("Вітаю \0 «x»\n'$()*", b'c', Outcome::Confirmed),
        ("unknown", b'u', Outcome::Unknown),
    ] {
        let dir = Temp::new();
        let mut w = dir.bound(OWNER);
        let k = key(&mut w, body);
        assert!(dir.markers().is_empty());
        assert_eq!(w.apply(Key { owner: NEXT, ..k }, NOW), Err(Error::Stale));
        assert_eq!(
            w.apply(
                Key {
                    serial: k.serial + 1,
                    ..k
                },
                NOW
            ),
            Err(Error::Stale)
        );
        assert_eq!(w.apply(k, NOW - 1), Err(Error::Stale));
        assert_eq!(w.apply(k, NOW), Ok(None));
        assert_eq!(w.apply(k, NOW), Err(Error::Stale));
        assert_eq!(drain(&mut w, NOW), [Completion { key: k, outcome }]);
        assert_eq!(dir.markers(), [mark]);
        assert!(w.poll(NOW).unwrap().is_empty());
        assert!(!w.busy());
        assert_eq!(w.deadline_ns(), None);
        drop(w);
        let body = body.replace('\0', "�");
        for needle in ["Екстрене", body.as_str()] {
            assert!(!dir
                .journal()
                .windows(needle.len())
                .any(|s| s == needle.as_bytes()));
        }
        let mut next = dir.bound(NEXT);
        for snapshot in [String::new(), row(1, 123, "ok")] {
            assert!(next
                .step(NEXT, NOW, Some(snapshot.as_bytes()))
                .unwrap()
                .ready
                .is_empty());
        }
        assert_eq!(next.apply(k, NOW), Err(Error::Stale));
        assert_eq!(dir.markers(), [mark]);
    }
}

#[test]
fn authorization_expires_without_exec_or_reissue() {
    let dir = Temp::new();
    let mut w = dir.bound(OWNER);
    let k = key(&mut w, "ok");
    assert_eq!(w.deadline_ns(), Some(NOW + AUTHORIZE_NS));
    assert!(legacy(&mut w, &row(1, 123, "ok")).ready.is_empty());
    let done = w.poll(NOW + AUTHORIZE_NS).unwrap();
    assert_eq!(
        done,
        [Completion {
            key: k,
            outcome: Outcome::Rejected
        }]
    );
    assert_eq!(w.apply(k, NOW + AUTHORIZE_NS), Err(Error::Stale));
    assert!(dir.markers().is_empty());
    assert!(!w.busy());
}

#[test]
fn short_elf_header_is_rejected_without_fork() {
    let dir = Temp::new();
    fs::write(dir.path.join("notify"), b"\x7fELF").unwrap();
    assert!(matches!(Watcher::open(dir.config()), Err(Error::Protocol)));
    assert!(dir.markers().is_empty());
}

#[test]
fn helper_change_and_failed_exec_are_terminal() {
    for bad_elf in [false, true] {
        let dir = Temp::new();
        let program = dir.path.join("notify");
        if bad_elf {
            // A complete header with no loadable segments fails at execve.
            let elf = fs::read(&program).unwrap();
            fs::write(&program, &elf[..64]).unwrap();
        }
        let mut w = dir.bound(OWNER);
        let k = key(&mut w, "ok");
        if !bad_elf {
            mode(&program, 0o600);
        }
        let outcome = if bad_elf {
            Outcome::Unknown
        } else {
            Outcome::Rejected
        };
        assert_eq!(w.apply(k, NOW), Ok(Some(Completion { key: k, outcome })));
        assert_eq!(w.apply(k, NOW), Err(Error::Stale));
        assert!(dir.markers().is_empty());
        assert!(!w.busy());
    }
}

#[test]
fn hung_child_is_reaped_without_retransmitting() {
    let dir = Temp::new();
    let mut w = dir.bound(OWNER);
    let k = key(&mut w, "hang");
    assert_eq!(w.apply(k, NOW), Ok(None));
    wait_until(|| dir.markers() == b"h");
    assert_eq!(w.deadline_ns(), Some(NOW + REAP_NS));
    assert!(w.poll(NOW + 14_999_999_999).unwrap().is_empty());
    assert_eq!(w.deadline_ns(), Some(NOW + 15_000_000_000));
    let end = NOW + 15_000_000_000;
    assert_eq!(
        drain(&mut w, end),
        [Completion {
            key: k,
            outcome: Outcome::Unknown
        }]
    );
    assert_eq!(w.apply(k, end), Err(Error::Stale));
    assert_eq!(dir.markers(), b"h");
}

#[test]
fn interrupt_discards_pending_and_drains_old_generation_after_rebind() {
    let dir = Temp::new();
    let mut w = dir.bound(OWNER);
    assert!(legacy(&mut w, "").ready.is_empty());
    let mut batch = row(1, 1, "hang");
    batch.push_str(&row(2, 2, "ok"));
    let keys = legacy(&mut w, &batch).ready;
    assert_eq!(w.apply(keys[1], NOW), Err(Error::Stale));
    assert_eq!(w.apply(keys[0], NOW), Ok(None));
    wait_until(|| dir.markers() == b"h");
    assert_eq!(w.interrupt(NEXT), Err(Error::Stale));
    w.interrupt(OWNER).unwrap();
    assert!(w.busy());
    assert_eq!(w.apply(keys[1], NOW), Err(Error::Stale));
    w.bind(NEXT, 1, 1, NOW).unwrap();
    assert!(drain(&mut w, NOW).is_empty());
    assert!(!w.busy());
    assert!(w.step(NEXT, NOW, Some(b"")).unwrap().ready.is_empty());
    assert!(w
        .step(NEXT, NOW, Some(batch.as_bytes()))
        .unwrap()
        .ready
        .is_empty());
    assert_eq!(dir.markers(), b"h");
}

#[test]
fn burst_respects_child_bound_and_releases_each_key_once() {
    let dir = Temp::new();
    let mut w = dir.bound(OWNER);
    assert!(legacy(&mut w, "").ready.is_empty());
    let batch: String = (1..=9).map(|i| row(i, i as u16, "ok")).collect();
    let mut next = 1;
    for n in [4, 4, 1] {
        let ready = legacy(&mut w, &batch).ready;
        assert_eq!(ready.len(), n);
        assert!(legacy(&mut w, &batch).ready.is_empty());
        for k in ready {
            assert_eq!(k.serial, next);
            next += 1;
            assert_eq!(w.apply(k, NOW), Ok(None));
        }
        assert_eq!(w.running.len(), n);
        let done = drain(&mut w, NOW);
        assert_eq!(done.len(), n);
        assert!(done.iter().all(|d| d.outcome == Outcome::Confirmed));
        if next <= 9 {
            assert_eq!(w.deadline_ns(), Some(NOW));
        }
    }
    assert_eq!(dir.markers(), b"ccccccccc");
    assert!(!w.busy());
}

#[test]
fn helper_inherits_only_the_three_quiet_streams() {
    use std::os::fd::{AsRawFd, FromRawFd};
    let dir = Temp::new();
    let mut w = dir.bound(OWNER);
    let k = key(&mut w, "ok");
    // SAFETY: the unlinked scratch file is valid. The returned spare
    // descriptor is transferred once and deliberately lacks CLOEXEC.
    let fd = unsafe { libc::fcntl(dir.silent.as_raw_fd(), libc::F_DUPFD, 32) };
    assert!(fd >= 32);
    // SAFETY: F_DUPFD just created this descriptor.
    let extra = unsafe { File::from_raw_fd(fd) };
    assert_eq!(w.apply(k, NOW), Ok(None));
    drop(extra);
    assert_eq!(
        drain(&mut w, NOW),
        [Completion {
            key: k,
            outcome: Outcome::Confirmed
        }]
    );
    assert_eq!(dir.markers(), b"c");
}

#[test]
fn backpressure_preserves_the_next_cursor_without_overflowing_the_journal() {
    let dir = Temp::new();
    let mut w = dir.bound(OWNER);
    assert!(legacy(&mut w, "").ready.is_empty());
    let mut serial = 0;
    for _ in 0..4 {
        let mut batch = String::new();
        for _ in 0..64 {
            serial += 1;
            batch.push_str(&row(serial, serial as u16, "ok"));
        }
        let out = legacy(&mut w, &batch);
        assert!(!out.read_fault);
        assert_eq!(w.service.cursor(), Some(serial));
    }
    let next = row(257, 257, "ok");
    assert!(legacy(&mut w, &next).read_fault);
    assert_eq!(w.service.cursor(), Some(256));
    assert_eq!(w.pending.len(), 256);
    assert!(dir.markers().is_empty());
    w.interrupt(OWNER).unwrap();
    assert!(!w.busy());
}

#[test]
fn mm_can_only_borrow_the_current_durable_front_before_its_deadline() {
    let dir = Temp::new();
    let mut w = dir.bound(OWNER);
    assert!(legacy(&mut w, "").ready.is_empty());
    let batch = row(1, 41, "one") + &row(2, 42, "two");
    let keys = legacy(&mut w, &batch).ready;
    assert_eq!(keys.len(), 2);
    let first = keys[0];
    assert!(w.queued(OWNER, 41, 4380) && w.queued(OWNER, 42, 4380));
    assert!(!w.queued(NEXT, 41, 4380) && !w.queued(OWNER, 41, 1));
    for wrong in [
        keys[1],
        Key {
            owner: NEXT,
            ..first
        },
    ] {
        assert!(matches!(w.message(wrong, NOW), Err(Error::Stale)));
    }
    assert!(matches!(w.message(first, NOW - 1), Err(Error::Stale)));
    let item = w.message(first, NOW).unwrap();
    assert_eq!((item.serial, item.channel, item.text), (41, 4380, "one"));
    let expired = NOW + AUTHORIZE_NS;
    assert!(matches!(w.message(first, expired), Err(Error::Stale)));
    assert_eq!(w.poll(expired).unwrap().len(), 2);
    assert!(!w.queued(OWNER, 41, 4380));
    assert!(matches!(w.message(first, expired), Err(Error::Stale)));
    w.interrupt(OWNER).unwrap();
    assert!(w.receiving(OWNER).is_err());
    assert!(dir.markers().is_empty());
}
