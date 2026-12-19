use a22x_ims_runtime::*;
use std::io::{Read, Seek, Write};
use std::os::fd::AsRawFd;
use std::time::Duration;
#[path = "support/files.rs"]
mod files;
use files::*;

// A wait status belongs to the process owner. A pending command is not
// evidence for that status and cannot lend it an operation or MM serial.
fn assert_reaped(notices: &[Notice], expected: &[Binding], rc: i32, planned: bool) {
    let mut remaining = expected.to_vec();
    for n in notices {
        if let NoticeKind::Withdraw(EventKind::Exited {
            code,
            signal,
            planned: actual,
        }) = n.kind
        {
            let i = remaining
                .iter()
                .position(|b| *b == n.binding)
                .expect("duplicate or misdirected wait status");
            remaining.swap_remove(i);
            assert!(n.serial.is_none() && n.operation.is_none());
            assert_eq!((code, signal, actual), (Some(rc), None, planned));
        }
    }
    assert!(
        remaining.is_empty(),
        "missing wait status for {remaining:?}"
    );
}

#[test]
fn shared_wait_leaves_external_bytes_and_obeys_boot_clock() {
    let mut r = Runtime::new();
    assert!(matches!(
        r.poll_once(&mut [], None, &mut ()),
        Err(Error::WrongState)
    ));
    let (mut reader, mut writer) = std::io::pipe().unwrap();
    let mut fds = [libc::pollfd {
        fd: reader.as_raw_fd(),
        events: libc::POLLIN,
        revents: -1,
    }];
    let begin = clock().unwrap().boot_ns;
    let v = r
        .poll_once(&mut fds, Some(Duration::from_millis(8)), &mut ())
        .unwrap();
    assert!(v.is_empty());
    assert!(clock().unwrap().boot_ns >= begin + 8_000_000);
    assert_eq!(fds[0].revents, 0);
    writer.write_all(b"X").unwrap();
    assert!(r.poll_once(&mut fds, None, &mut ()).unwrap().is_empty());
    assert_ne!(fds[0].revents & libc::POLLIN, 0);
    let mut byte = [0];
    reader.read_exact(&mut byte).unwrap();
    assert_eq!(byte, *b"X");
    let mut too_many = [fds[0]; MAX_EXTERNAL + 1];
    assert!(matches!(
        r.poll_once(&mut too_many, Some(Duration::ZERO), &mut ()),
        Err(Error::TooMany)
    ));
}

#[test]
#[ignore = "explicit verified local worker and digest"]
fn admitted_workers_share_one_serial_sequence_through_two_generations() {
    let dir = Fixture::new();
    let mut r = Runtime::with_serial(100);
    let [a, b] = pair(7);
    let mut bad = dir.config();
    bad.digest[17] ^= 1;
    assert_eq!(r.attach(a, 101, bad, |_| Ok(())), Err(Error::Rejected));
    assert!(r.all_drained());
    assert_eq!(
        r.attach(a, 102, dir.config(), |_| Err(Error::Rejected)),
        Err(Error::Rejected)
    );
    assert_eq!(
        r.attach(b, 102, dir.config(), |_| panic!("reused")),
        Err(Error::Stale)
    );
    assert_eq!(r.poll_fds(), [-1; 4]);
    for generation in 7..=8 {
        let owners = pair(generation);
        for b in owners {
            assert_eq!(r.decision(b, demand()), Ok(Decision::Start));
            let mut cfg = dir.config();
            cfg.worker.seek(std::io::SeekFrom::Start(31)).unwrap();
            let serial = r.last_serial() + 1;
            r.attach(b, serial, cfg, |a| {
                assert_eq!(
                    a,
                    Attempt {
                        binding: b,
                        serial,
                        kind: Kind::Attach
                    }
                );
                Ok(())
            })
            .unwrap();
        }
        let fds = r.poll_fds();
        for (i, &fd) in fds.iter().enumerate() {
            assert!(fd >= 3 && !fds[..i].contains(&fd));
        }
        let mut alias = [libc::pollfd {
            fd: fds[0],
            events: libc::POLLIN,
            revents: 0,
        }];
        assert!(matches!(
            r.poll_once(&mut alias, None, &mut ()),
            Err(Error::InvalidArgs)
        ));
        let v = wait(&mut r, |r| owners.iter().all(|&b| r.ready(b)));
        let mut serials = [0; 2];
        for b in owners {
            assert_eq!(
                v.iter()
                    .filter(|n| n.binding == b
                        && matches!(n.kind, NoticeKind::Publish(EventKind::Ready)))
                    .count(),
                1
            );
            let serial = r.last_serial() + 1;
            let rx = r
                .observe(
                    b,
                    serial,
                    Observation::Network(client::Network::default()),
                    |a| {
                        assert_eq!(
                            a,
                            Attempt {
                                binding: b,
                                serial,
                                kind: Kind::Network
                            }
                        );
                        Ok(())
                    },
                )
                .unwrap();
            assert_eq!(
                (rx.delivery, rx.serial, rx.key.binding, rx.key.serial),
                (Delivery::Written, Some(serial), b, 1)
            );
            let serial = serial + 1;
            serials[b.slot as usize] = serial;
            let tx = r
                .submit(b, serial, Command::EnableMulti, |a| {
                    assert_eq!(
                        a,
                        Attempt {
                            binding: b,
                            serial,
                            kind: Kind::EnableMulti
                        }
                    );
                    Ok(())
                })
                .unwrap();
            assert_eq!(
                (tx.delivery, tx.serial, tx.key.serial),
                (Delivery::Written, Some(serial), 2)
            );
        }
        let v = wait(&mut r, |r| owners.iter().all(|&b| r.multi_ready(b)));
        for b in owners {
            assert!(v.iter().any(|n| n.binding == b
                && n.serial == Some(serials[b.slot as usize])
                && matches!(n.kind, NoticeKind::Publish(EventKind::MultiReady))));
            assert_eq!(r.phase(b), Some(Phase::Running));
            assert_eq!(r.uncertain(b.slot), None);
            assert_eq!(r.decision(b, demand()), Ok(Decision::Running(b)));
        }
        if generation == 7 {
            for b in owners {
                assert_eq!(r.update(b, Demand::default()), Ok(Decision::Stop(b)));
                let due = r.deadline_ns().unwrap();
                assert!(due <= clock().unwrap().boot_ns + 65 * client::SECOND);
            }
        } else {
            assert_eq!(r.stop(a), Err(Error::Stale));
            r.shutdown().unwrap();
            r.shutdown().unwrap();
        }
        let end = wait(&mut r, Runtime::all_drained);
        assert_reaped(&end, &owners, 0, true);
        assert_eq!(r.poll_fds(), [-1; 4]);
        assert_eq!(r.deadline_ns(), None);
        assert!(r.step(&mut ()).unwrap().is_empty());
    }
}

#[test]
#[ignore = "explicit verified local worker and digest"]
fn pending_pipe_keeps_exact_owner_until_reconciled_without_replay() {
    let mut r = Runtime::new();
    let dir = Fixture::new();
    let [a, b] = pair(7);
    let next = pair(8)[0];
    for owner in [a, b] {
        dir.attach(&mut r, owner);
    }
    let _ready = wait(&mut r, |r| r.ready(a) && r.ready(b));
    let receipt = r.submit(a, 3, Command::EnableMulti, |_| Ok(())).unwrap();
    assert_eq!(receipt.delivery, Delivery::Written);
    assert_eq!(r.update(next, demand()), Ok(Decision::Revoke(a)));
    assert_eq!(
        r.uncertain(a.slot),
        Some(Doubt {
            key: receipt.key,
            space: Space::Pipe,
            serial: Some(3)
        })
    );
    assert!(r.ready(b));
    let exit = wait(&mut r, |r| r.drained(a));
    assert_reaped(&exit, &[a], 0, true);
    assert_eq!(r.phase(a), Some(Phase::Exited));
    assert!(r.ready(b) && !r.drained(b));
    r.stop(a).unwrap();
    assert_reaped(&r.step(&mut ()).unwrap(), &[], 0, true);
    assert_eq!(r.uncertain(a.slot).unwrap().key, receipt.key);
    assert_eq!(
        r.update(next, demand()),
        Ok(Decision::Wait(Wait::Uncertain))
    );
    assert_eq!(
        r.attach(next, 4, dir.config(), |_| panic!("fence")),
        Err(Error::InProgress)
    );
    assert_eq!(
        r.submit(a, 4, Command::EnableMulti, |_| panic!("retry")),
        Err(Error::InProgress)
    );
    assert_eq!(
        r.reconcile(b, Space::Pipe, receipt.key.serial, Outcome::Confirmed),
        Err(Error::Stale)
    );
    assert_eq!(
        r.reconcile(a, Space::Dispatch, receipt.key.serial, Outcome::Confirmed),
        Err(Error::Stale)
    );
    assert_eq!(
        r.reconcile(a, Space::Pipe, receipt.key.serial, Outcome::Unknown),
        Err(Error::InvalidArgs)
    );
    r.reconcile(a, Space::Pipe, receipt.key.serial, Outcome::Rejected)
        .unwrap();
    assert_eq!(
        r.reconcile(a, Space::Pipe, receipt.key.serial, Outcome::Rejected),
        Err(Error::Stale)
    );
    assert_eq!(r.last_serial(), 3);
    dir.attach(&mut r, next);
    let ready = wait(&mut r, |r| r.ready(next));
    assert_reaped(&ready, &[], 0, true);
    assert_eq!(r.stop(a), Err(Error::Stale));
    assert!(!r.multi_ready(next) && r.ready(b));
    r.shutdown().unwrap();
    let end = wait(&mut r, Runtime::all_drained);
    assert_reaped(&end, &[next, b], 0, true);
    assert!(r.step(&mut ()).unwrap().is_empty());
}
#[test]
#[ignore = "explicit verified local worker and digest"]
fn unexpected_eof_backs_off_without_restarting_or_displacing_owner() {
    let dir = Fixture::new();
    let mut first = Runtime::new();
    let mut other = Runtime::new();
    let owner = pair(7)[1];
    dir.attach(&mut first, owner);
    let _ready = wait(&mut first, |r| r.ready(owner));
    dir.attach(&mut other, owner);
    let events = wait(&mut other, Runtime::all_drained);
    assert!(events
        .iter()
        .any(|e| matches!(e.kind, NoticeKind::Withdraw(EventKind::Fault(_)))));
    // The failed claim exits with ExitCode::FAILURE before Ready.
    assert_reaped(&events, &[owner], 1, false);
    assert!(!events
        .iter()
        .any(|e| matches!(e.kind, NoticeKind::Publish(EventKind::Ready))));
    assert!(other.step(&mut ()).unwrap().is_empty());
    assert!(first.ready(owner));
    let next = pair(8)[1];
    let deadline = other.cooldown(Slot::Two).until_ns().unwrap();
    assert_eq!(other.deadline_ns(), Some(deadline));
    assert_eq!(
        other.update(next, demand()),
        Ok(Decision::Wait(Wait::Cooldown { until_ns: deadline }))
    );
    assert_eq!(
        other.attach(next, 2, dir.config(), |_| panic!("backoff")),
        Err(Error::InProgress)
    );
    assert_eq!(other.poll_fds(), [-1; 4]);
    first.shutdown().unwrap();
    let complete = wait(&mut first, Runtime::all_drained);
    assert_reaped(&complete, &[owner], 0, true);
}

#[test]
#[ignore = "explicit verified local worker and digest"]
fn a_skipped_generation_can_never_be_reintroduced() {
    let mut r = Runtime::new();
    let dir = Fixture::new();
    let [a, b] = pair(7);
    let future = pair(9)[0];
    let stale = pair(8)[0];
    dir.attach(&mut r, a);
    let _ready = wait(&mut r, |r| r.ready(a));
    assert_eq!(r.update(future, demand()), Ok(Decision::Revoke(a)));
    assert_eq!(r.update(stale, demand()), Err(Error::Stale));
    let _drain = wait(&mut r, |r| r.drained(a));
    assert_eq!(
        r.attach(stale, 2, dir.config(), |_| panic!(
            "stale generation was admitted"
        )),
        Err(Error::Stale)
    );
    assert_eq!(r.last_serial(), 1);
    assert_eq!(r.decision(future, demand()), Ok(Decision::Start));
    assert_eq!(r.decision(b, demand()), Ok(Decision::Start));
}
