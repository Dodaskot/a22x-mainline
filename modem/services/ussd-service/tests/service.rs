mod support;
use a22x_ussd_service::*;
use support::*;

#[test]
fn single_writer_keeps_mm_and_io_tags_separate_for_both_sims() {
    for (owner, other, port) in [(A, B, "ipc0"), (B, A, "ipc1")] {
        let mut s = pair();
        let mut p = Memory::default();
        assert!(matches!(
            s.prepare_mm(owner, 1, at(0), Request::Cancel, true, true),
            Err(Error::WrongState)
        ));
        assert!(matches!(
            s.prepare_mm(owner, 1, at(0), Request::Initiate("*00#"), false, false),
            Err(Error::WrongState)
        ));
        begin(&mut s, &mut p, owner);
        assert!(matches!(
            s.receipt_at(owner, 101, at(0), Outcome::Confirmed),
            Err(Error::Stale)
        ));
        assert!(matches!(
            s.prepare_mm(other, 2, at(0), Request::Respond("1"), true, true),
            Err(Error::WrongState)
        ));
        assert!(matches!(
            s.prepare_at(other, 2, at(0), Request::Cancel)
                .unwrap()
                .action,
            Action::Noop
        ));
        let menu = format!("1 1 {port} 0c08/3 0244044d656e75ffff\n");
        let mut result = s.poll_at(at(1), Ok(menu.as_bytes()));
        assert_eq!(result.fault, None);
        let (source, u) = result.changes.pop().unwrap();
        let c = u.completed.unwrap();
        assert_eq!(
            (source, c.owner, c.serial, c.result.as_deref()),
            (owner, owner, 1, Ok("Menu"))
        );
        assert!(u.changed.network_request && u.changed.state);
        assert_eq!(s.properties(owner.slot).state.mm(), 3);
        assert!(s.bound(owner) && !s.bound(other));
        assert!(s.needs_boundary(owner, &Request::Respond("1")));
        s.boundary_snapshot(
            owner,
            &Snapshot::parse(menu.as_bytes()).unwrap(),
            Floors::default(),
            at(2),
        )
        .unwrap();
        let intent = s
            .prepare_mm(owner, 3, at(2), Request::Respond("1"), true, true)
            .unwrap();
        let grant = permit(s.pending().unwrap(), 111);
        assert!(matches!(
            s.submit_at(intent, grant, at(2), &mut p).unwrap(),
            Submission::Pending(_)
        ));
        assert!(matches!(
            s.receipt_at(other, 111, at(2), Outcome::Confirmed),
            Err(Error::Stale)
        ));
        assert!(matches!(
            s.receipt_at(owner, 101, at(2), Outcome::Confirmed),
            Err(Error::Stale)
        ));
        assert!(matches!(
            s.reject_at(owner, 3, at(2)),
            Err(Error::InProgress)
        ));
        assert!(
            s.receipt_at(owner, 111, at(2), Outcome::Confirmed)
                .unwrap()
                .changed
                .state
        );
        let done = format!("2 3 {port} 0c08/3 0144024f4b\n");
        let mut result = s.poll_at(at(3), Ok(done.as_bytes()));
        assert_eq!(result.fault, None);
        let reply = result.changes.pop().unwrap().1.completed.unwrap();
        assert_eq!(
            (reply.owner, reply.serial, reply.result.as_deref()),
            (owner, 3, Ok("OK"))
        );
        assert_eq!(s.properties(owner.slot).network_notification, "OK");
        assert!(s.properties(other.slot).network_notification.is_empty());
        assert_eq!(s.owner(), None);
        assert_eq!(p.frames.len(), 2);
        assert_eq!(p.frames[0].0, owner);
        assert_eq!(p.frames[1].1[0], 2);
    }
}

#[test]
fn each_recheck_or_journal_denial_ends_before_write() {
    for case in 0..6 {
        let mut s = pair();
        let mut p = Memory::default();
        s.boundary(A, 2, 0).unwrap();
        let intent = s
            .prepare_at(A, 1, at(0), Request::Initiate("*00#"))
            .unwrap();
        let mut grant = permit(s.pending().unwrap(), 101);
        let mut now = at(1);
        match case {
            0 => grant.owner = B,
            1 => grant.io_serial = 0,
            2 => grant.serial = 2,
            3 => grant.route = Route::Cs { cut: Some(3) },
            4 => now = at(30_000),
            _ => grant.route = Route::Ussi { epoch: EPOCH },
        }
        let Submission::Resolved { update, fault, .. } =
            s.submit_at(intent, grant, now, &mut p).unwrap()
        else {
            panic!()
        };
        assert!(fault.is_some());
        assert_eq!(update.completed.unwrap().result, Err(Failure::Rejected));
        assert!(s.uncertain().is_none() && s.owner().is_none());
        assert!(p.frames.is_empty() && p.commands.is_empty());
    }
    let mut s = pair();
    s.boundary(A, 0, 0).unwrap();
    let _intent = s
        .prepare_at(A, 1, at(0), Request::Initiate("*00#"))
        .unwrap();
    assert_eq!(
        s.reject_at(A, 1, at(1)).unwrap().completed.unwrap().result,
        Err(Failure::Rejected)
    );
    assert!(s.owner().is_none());
}

#[test]
fn unknown_tag_blocks_both_sims_across_replacement_no_resubmit() {
    for mode in 0..3 {
        let mut s = pair();
        let mut p = Memory {
            unknown: mode == 0,
            ..Default::default()
        };
        s.boundary(A, 0, 0).unwrap();
        let intent = s
            .prepare_at(A, 1, at(0), Request::Initiate("*00#"))
            .unwrap();
        let permit = permit(s.pending().unwrap(), 200);
        let update = match s.submit_at(intent, permit, at(0), &mut p).unwrap() {
            Submission::Resolved { update, .. } => update,
            Submission::Pending(_) if mode == 1 => {
                s.receipt_at(A, 200, at(1), Outcome::Unknown).unwrap()
            }
            Submission::Pending(_) => s.observe_at(A, at(30000), Event::Tick).unwrap(),
        };
        assert_eq!(update.completed.unwrap().result, Err(Failure::Unknown));
        let fence = s.fence().unwrap();
        assert_eq!(fence.io_serial, Some(200));
        assert_eq!(s.boundary(B, 0, 30000), Err(Error::InProgress));
        let _u = s.interrupt_at(A, at(30001)).unwrap();
        let next = Binding {
            generation: 10,
            ..A
        };
        s.bind(next).unwrap();
        assert!(matches!(
            s.prepare_at(next, 2, at(30001), Request::Cancel),
            Err(Error::InProgress)
        ));
        assert_eq!(
            s.reconcile(
                Uncertain {
                    owner: next,
                    serial: 1
                },
                Outcome::Confirmed
            ),
            Err(Error::Stale)
        );
        assert_eq!(
            s.reconcile_attempt(fence, Outcome::Unknown),
            Err(Error::Timeout)
        );
        assert_eq!(
            s.reconcile(fence.identity(), Outcome::Rejected),
            Err(Error::Stale)
        );
        s.reconcile_attempt(fence, Outcome::Rejected).unwrap();
        assert_eq!(
            s.reconcile(fence.identity(), Outcome::Rejected),
            Err(Error::Stale)
        );
        assert!(s.fence().is_none() && s.uncertain().is_none() && s.owner().is_none());
        assert_eq!(p.frames.len(), 1);
    }
}

#[test]
fn cutoff_or_generation_change_during_preparation_and_after_submit() {
    for issued in [false, true] {
        let mut s = pair();
        let mut p = Memory::default();
        s.boundary(B, 0, 0).unwrap();
        let intent = s
            .prepare_at(B, 1, at(0), Request::Initiate("*00#"))
            .unwrap();
        let grant = permit(s.pending().unwrap(), 15);
        let u = if issued {
            assert!(matches!(
                s.submit_at(intent, grant, at(0), &mut p).unwrap(),
                Submission::Pending(_)
            ));
            s.interrupt_at(B, at(2)).unwrap()
        } else {
            let u = s.interrupt_at(B, at(1)).unwrap();
            assert!(matches!(
                s.submit_at(intent, grant, at(2), &mut p),
                Err(Error::Stale)
            ));
            u
        };
        assert_eq!(u.completed.unwrap().result, Err(Failure::OwnerChanged));
        assert!(u.cleanup.is_none() && s.owner().is_none());
        assert_eq!(s.fence().is_some(), issued);
        assert_eq!(p.frames.len(), usize::from(issued));
        assert!(matches!(
            s.receipt_at(B, 15, at(3), Outcome::Confirmed),
            Err(Error::Stale)
        ));
    }
}

#[test]
fn cancel_completes_original_and_own_serial_once() {
    let mut s = pair();
    let mut p = Memory::default();
    begin(&mut s, &mut p, A);
    let intent = s.prepare_at(A, 2, at(1), Request::Cancel).unwrap();
    let grant = permit(s.pending().unwrap(), 111);
    assert!(matches!(grant.route, Route::Cs { cut: None }));
    let _submitted = s.submit_at(intent, grant, at(1), &mut p).unwrap();
    let update = s.receipt_at(A, 111, at(1), Outcome::Confirmed).unwrap();
    let c = update.completed.unwrap();
    let cancelled = update.cancel_reply.unwrap();
    assert_eq!(
        (c.owner, c.serial, c.result),
        (A, 1, Err(Failure::Cancelled))
    );
    assert_eq!(
        (cancelled.owner, cancelled.serial, cancelled.result),
        (A, 2, Ok(()))
    );
    assert!(s.owner().is_none() && s.active().is_none());
    assert_eq!(p.frames[1].1[0], 3);
}

#[test]
fn preserved_mm_methods_allow_manual_tag_correlation() {
    let mut s = State::default();
    s.bind(A).unwrap();
    s.boundary(A, 0, 0).unwrap();
    let i = s
        .prepare_at(A, 1, at(0), Request::Initiate("*00#"))
        .unwrap();
    assert!(matches!(i.action, Action::Cs(_)));
    s.check_dispatch(A, 1, 0).unwrap();
    assert_eq!(s.check_dispatch(A, 1, 0), Err(Error::InProgress));
    let u = s
        .observe_at(
            A,
            at(0),
            Event::Dispatch {
                serial: 1,
                outcome: Outcome::Confirmed,
            },
        )
        .unwrap();
    assert!(u.completed.is_none() && u.changed.state);
    let u = s
        .observe_at(
            A,
            at(1),
            Event::Sec {
                sequence: 1,
                stamp_ms: 1,
                kind: Sec::Indication(&[1, 68, 1, 65]),
            },
        )
        .unwrap();
    assert_eq!(u.completed.unwrap().result.as_deref(), Ok("A"));
    assert!(s.owner().is_none() && s.deadline_ns().is_none());
}
