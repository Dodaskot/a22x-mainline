mod support;
use a22x_ussd_service::*;
use support::*;

#[test]
fn head_rejects_bad_interior_duplicates_regression_and_incomplete_sequences() {
    for raw in [
        &b"1 0 ipc0 0c08/3 00000301\n"[..],
        b"1 0 ipc0 0c08/3 014400",
        b"bad\n2 0 ipc0 x\n",
        b"1 0 ipc0 x\n1 0 ipc1 x\n",
        b"1 0 ipc0 x\n1 0 ipc0 x\n1 0 ipc0 x\n",
        b"4294967295 0 ipc0 x\n",
        b"1 0 ipc0 8001/2 xx\n",
    ] {
        assert!(Snapshot::parse(raw).is_err());
    }
    assert!(Snapshot::parse(&vec![0; 32769]).is_err());
    let many = (1..=65)
        .map(|i| format!("{i} 0 ipc0 x\n"))
        .collect::<String>();
    assert!(Snapshot::parse(many.as_bytes()).is_err());
    let mut s = pair();
    let head = Snapshot::parse(b"1 0 ipc0 x\n1\t0 ipc0 x  \n").unwrap();
    assert_eq!(head.head(), 1);
    let no_floor = Floors::default();
    assert_eq!(s.boundary_snapshot(A, &head, no_floor, at(1)), Ok(1));
    for floors in [
        Floors {
            legacy_cb: Some(2),
            cs: None,
        },
        Floors {
            legacy_cb: None,
            cs: Some(2),
        },
    ] {
        assert_eq!(
            s.boundary_snapshot(A, &head, floors, at(1)),
            Err(Error::Stale)
        );
        assert!(matches!(
            s.prepare_at(A, 1, at(1), Request::Initiate("*00#")),
            Err(Error::WrongState)
        ));
    }
    let missing = Snapshot::parse(b"3 0 ipc0 x\n").unwrap();
    assert_eq!(
        s.boundary_snapshot(A, &missing, no_floor, at(1)),
        Err(Error::Aborted)
    );
    assert_eq!(s.poll_at(at(2), Ok(b"")).fault, Some(Error::Stale));
    assert_eq!(s.cursor(), Some(1));
}

#[test]
fn initial_history_never_grants_response_and_each_new_sim_gets_its_own_floor() {
    let mut s = State::new();
    s.bind(A).unwrap();
    let history = s.poll_at(at(0), Ok(MENU));
    assert!(history.fault.is_none() && history.changes.is_empty());
    assert_eq!(s.cursor(), Some(1));
    assert!(s.properties(A.slot).network_request.is_empty());
    assert!(matches!(
        s.prepare_at(A, 1, at(0), Request::Initiate("*00#")),
        Err(Error::WrongState)
    ));
    s.bind_at(B, 3, at(1)).unwrap();
    let raw = b"2 2 ipc0 0c08/3 0144024f4b\n3 3 ipc1 0c08/3 02440158\n";
    let updates = s.poll_at(at(4), Ok(raw));
    assert_eq!(updates.changes.len(), 1);
    assert_eq!(s.properties(A.slot).network_notification, "OK");
    assert!(s.properties(B.slot).network_request.is_empty());
    assert_eq!(s.cursor(), Some(3));
    let _batch = s.poll_at(at(5), Ok(b"4 4 ipc1 0c08/3 02440158\n"));
    assert_eq!(s.properties(B.slot).network_request, "X");
    assert!(!s.bound(B));
    assert!(matches!(
        s.prepare_mm(B, 1, at(5), Request::Respond("1"), true, true),
        Err(Error::WrongState)
    ));
}

#[test]
fn a_read_fault_does_not_extend_pending_network_deadlines() {
    let mut p = Memory::default();
    let mut s = pair();
    begin(&mut s, &mut p, A);
    let early = s.poll_at(at(29999), Err(Error::Aborted));
    assert_eq!(early.fault, Some(Error::Aborted));
    assert!(early.changes.is_empty());
    let mut expired = s.poll_at(at(30001), Err(Error::Aborted));
    assert_eq!(expired.fault, Some(Error::Aborted));
    let reply = expired.changes.pop().unwrap().1.completed.unwrap();
    assert_eq!(
        (reply.owner, reply.serial, reply.result),
        (A, 1, Err(Failure::Timeout))
    );
    assert!(s.poll_at(at(40000), Err(Error::Aborted)).changes.is_empty());
    assert_eq!(s.owner(), None);
}

#[test]
fn unrelated_lane_traffic_never_qualifies_ims_and_never_completes_the_other_slot() {
    let mut p = Memory::default();
    for (port, eligible) in [("ipc0", true), ("ipc1", false), ("unknown", false)] {
        let mut s = pair();
        ready(&mut s);
        begin(&mut s, &mut p, A);
        let sample =
            format!("1 1 ipc0 8001/2 0c08012481\n2 2 {port} 0c07/3 01\n3 3 ipc0 0c08/3 050f00\n");
        let mut batch = s.poll_at(at(3), Ok(sample.as_bytes()));
        assert_eq!(batch.fault, None);
        assert_eq!(s.cursor(), Some(3));
        assert_eq!(s.ussi_selected(), eligible);
        let failure = batch
            .changes
            .pop()
            .unwrap()
            .1
            .completed
            .unwrap()
            .result
            .unwrap_err();
        assert_eq!(
            failure,
            if eligible {
                Failure::Unsupported
            } else {
                Failure::Network(5)
            }
        );
    }
    assert!(p.commands.is_empty());
}

#[test]
fn padding_is_bounded_and_a_bad_nul_does_not_hide_later_fresh_traffic() {
    let mut s = pair();
    let mut p = Memory::default();
    begin(&mut s, &mut p, A);
    let raw = format!(
        "1 1 ipc0 0c08/3 01440100\n2 2 ipc0 0c08/3 0144024f4b{}\n",
        "ff".repeat(12_000)
    );
    let batch = s.poll_at(at(2), Ok(raw.as_bytes()));
    assert_eq!(batch.changes.len(), 2);
    assert_eq!(
        batch.changes[0].1.completed.as_ref().unwrap().result,
        Err(Failure::InvalidResponse)
    );
    assert_eq!(s.properties(A.slot).network_notification, "OK");
    assert_eq!(s.cursor(), Some(2));
    let bad = s.poll_at(
        at(3),
        Ok(b"3 3 ipc0 0c08/3 01440100\n4 4 ipc0 0c08/3 01440151\n"),
    );
    assert_eq!(bad.fault, Some(Error::Protocol));
    assert_eq!(bad.changes.len(), 1);
    assert_eq!(s.cursor(), Some(4));
    assert_eq!(s.properties(A.slot).network_notification, "Q");
}

#[test]
fn same_snapshot_and_repeated_ticks_do_not_duplicate_invocations() {
    let mut p = Memory::default();
    let mut s = pair();
    begin(&mut s, &mut p, A);
    let batch = s.poll_at(at(1), Ok(MENU));
    assert_eq!(batch.changes.len(), 1);
    assert!(batch.changes[0].1.completed.is_some());
    assert!(s.poll_at(at(2), Ok(MENU)).changes.is_empty());
    let ended = s.poll_at(at(3), Ok(DONE));
    assert_eq!(ended.changes.len(), 1);
    assert!(ended.changes[0].1.completed.is_none());
    assert!(!s.bound(A));
    assert!(s.poll_at(at(4), Ok(DONE)).changes.is_empty());
    assert!(s
        .poll_at(at(5), Ok(&[MENU, DONE].concat()))
        .changes
        .is_empty());
}

#[test]
fn queued_cs_answer_precedes_ordinary_timeout_but_not_ims_probe_deadline() {
    for probe in [false, true] {
        let mut p = Memory::default();
        let mut s = pair();
        if probe {
            ready(&mut s);
        }
        begin(&mut s, &mut p, A);
        let batch = s.poll_at(at(30001), Ok(b"1 29000 ipc0 0c08/3 0144024f4b\n"));
        assert_eq!(batch.fault, None);
        let emitted: Vec<_> = batch
            .changes
            .into_iter()
            .filter_map(|(_, u)| u.completed)
            .collect();
        assert_eq!(emitted.len(), 1);
        assert_eq!(
            emitted[0].result.as_deref(),
            if probe {
                Err(&Failure::Timeout)
            } else {
                Ok("OK")
            }
        );
        assert_eq!(s.properties(A.slot).network_notification, "OK");
        assert!(s.owner().is_none());
    }
}

#[test]
fn mm_can_drive_both_clocks_and_shared_rows_without_a_second_snapshot_parser() {
    let mut p = Memory::default();
    let mut s = pair();
    begin(&mut s, &mut p, B);
    let first = Clock {
        boot_ns: at(77000).boot_ns,
        monotonic_ns: at(20000).monotonic_ns,
    };
    assert!(s.before_sec(first).unwrap().completed.is_none());
    assert!(s
        .sec(B, first, 1, 19990, Sec::Other)
        .unwrap()
        .completed
        .is_none());
    assert!(s.tick(first).unwrap().completed.is_none());
    assert_eq!(s.deadline_ns(), Some(at(87000).boot_ns));
    let now = Clock {
        boot_ns: at(88000).boot_ns,
        monotonic_ns: at(31000).monotonic_ns,
    };
    assert!(s.before_sec(now).unwrap().completed.is_none());
    let u = s
        .sec(B, now, 2, 29000, Sec::Indication(&[1, 68, 1, 65]))
        .unwrap();
    assert_eq!(u.completed.unwrap().result.as_deref(), Ok("A"));
    assert!(s.tick(now).unwrap().completed.is_none());
    assert!(matches!(s.before_sec(first), Err(Error::Protocol)));
}
