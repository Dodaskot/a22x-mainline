mod support;
use a22x_ussd_service::*;
use support::*;

#[derive(Default)]
struct Shared {
    cb: Vec<(usize, String)>,
    verdicts: Vec<(u32, u16)>,
    keep: bool,
}
impl Consumers for Shared {
    fn legacy_cb(&mut self, data: LegacyRows<'_>) -> Result<(), Error> {
        self.cb
            .push((data.snapshot.as_ptr() as usize, data.selected.to_owned()));
        Ok(())
    }
    fn cs_verdict(&mut self, seq: u32, code: u16) -> bool {
        assert!(!self.cb.is_empty());
        self.verdicts.push((seq, code));
        self.keep
    }
}

#[test]
fn older_management_and_cb_cursors_survive_a_later_ussd_submission() {
    let raw = b"1 0 ipc0 ignored\n2 0 ipc0 8001/2 0c07032481\n3 0 ipc1 8001/2 0c07033412\n4 0 ipc0 8001/2 0c07035678\n5 0 ipc0 0c08/3 0144024f4b\n";
    for keep in [false, true] {
        let mut s = pair();
        let mut link = Memory::default();
        let snapshot =
            Snapshot::parse(&raw[..raw.iter().rposition(|b| *b == b'\n').unwrap()]).err();
        assert_eq!(snapshot, Some(Error::Protocol));
        let mut floors = Floors {
            legacy_cb: Some(1),
            cs: Some(1),
        };
        let mut observer = Shared {
            keep,
            ..Shared::default()
        };
        s.boundary(A, 4, 0).unwrap();
        let intent = s
            .prepare_mm(A, 1, at(0), Request::Initiate("*00#"), false, true)
            .unwrap();
        let grant = permit(s.pending().unwrap(), 101);
        assert!(matches!(
            s.submit_at(intent, grant, at(0), &mut link).unwrap(),
            Submission::Pending(_)
        ));
        let _u = s.receipt_at(A, 101, at(0), Outcome::Confirmed).unwrap();
        let mut batch = s.poll_shared_at(at(2), Ok(raw), &mut floors, &mut observer);
        assert_eq!(batch.fault, None);
        assert_eq!(batch.changes.len(), 1);
        assert_eq!(
            batch
                .changes
                .pop()
                .unwrap()
                .1
                .completed
                .unwrap()
                .result
                .as_deref(),
            Ok("OK")
        );
        assert_eq!(
            observer.cb,
            [(
                raw.as_ptr() as usize,
                std::str::from_utf8(raw)
                    .unwrap()
                    .split_once('\n')
                    .unwrap()
                    .1
                    .to_owned()
            )]
        );
        assert_eq!(
            observer.verdicts,
            if keep {
                vec![(2, 0x8124), (4, 0x7856)]
            } else {
                vec![(2, 0x8124)]
            }
        );
        assert_eq!(floors.legacy_cb, Some(5));
        assert_eq!(floors.cs, keep.then_some(5));
        assert_eq!(s.cursor(), Some(5));
        let repeated = s.poll_shared_at(at(3), Ok(raw), &mut floors, &mut observer);
        assert!(repeated.changes.is_empty() && repeated.fault.is_none());
        assert_eq!(observer.cb[1].1, "");
        assert_eq!(observer.verdicts.len(), if keep { 2 } else { 1 });
    }
}

#[test]
fn missing_or_discontinuous_input_cannot_move_a_cursor_or_delay_completion() {
    let mut s = pair();
    let mut p = Memory::default();
    begin(&mut s, &mut p, A);
    let mut floors = Floors {
        legacy_cb: Some(0),
        cs: Some(0),
    };
    let mut observer = Shared::default();
    for (raw, err) in [
        (Err(Error::Aborted), Error::Aborted),
        (Ok(&b"2 0 ipc0 ignored\n"[..]), Error::Aborted),
        (Ok(&b"1 0 ipc0 ignored"[..]), Error::Protocol),
    ] {
        let batch = s.poll_shared_at(at(9), raw, &mut floors, &mut observer);
        assert_eq!(batch.fault, Some(err));
        assert!(batch.changes.is_empty());
    }
    floors.cs = Some(2);
    let mut batch = s.poll_shared_at(at(30001), Ok(MENU), &mut floors, &mut observer);
    assert_eq!(batch.fault, Some(Error::Stale));
    assert_eq!(
        batch.changes.pop().unwrap().1.completed.unwrap().result,
        Err(Failure::Timeout)
    );
    assert!(observer.cb.is_empty() && observer.verdicts.is_empty());
    assert_eq!(s.cursor(), Some(0));
    assert_eq!((floors.legacy_cb, floors.cs), (Some(0), Some(2)));
}

#[test]
fn old_menu_before_receipt_is_never_an_answer_after_receipt() {
    for shared in [false, true] {
        let mut s = pair();
        let mut p = Memory::default();
        s.boundary(A, 0, 0).unwrap();
        let i = s
            .prepare_mm(A, 1, at(0), Request::Initiate("*00#"), false, true)
            .unwrap();
        let grant = permit(s.pending().unwrap(), 101);
        assert!(matches!(
            s.submit_at(i, grant, at(0), &mut p).unwrap(),
            Submission::Pending(_)
        ));
        let mut floors = Floors {
            legacy_cb: Some(0),
            cs: None,
        };
        let mut observer = Shared::default();
        let batch = if shared {
            s.poll_shared_at(at(1), Ok(MENU), &mut floors, &mut observer)
        } else {
            s.poll_at(at(1), Ok(MENU))
        };
        assert_eq!(batch.fault, Some(Error::InProgress));
        assert_eq!(observer.cb.len(), usize::from(shared));
        assert_eq!(s.cursor(), Some(1));
        assert!(batch.changes.is_empty());
        let _u = s.receipt_at(A, 101, at(1), Outcome::Confirmed).unwrap();
        let repeated = s.poll_at(at(2), Ok(MENU));
        assert!(repeated.changes.is_empty() && repeated.fault.is_none());
        assert_eq!(s.properties(A.slot).state, Phase::Active);
        assert_eq!(s.properties(A.slot).network_request, "");
        let mut reply = s.poll_at(at(3), Ok(DONE));
        assert_eq!(
            reply
                .changes
                .pop()
                .unwrap()
                .1
                .completed
                .unwrap()
                .result
                .as_deref(),
            Ok("OK")
        );
        assert_eq!(p.frames.len(), 1);
    }
}

#[test]
fn an_intervening_sec_read_revokes_unissued_cs_cut() {
    let mut s = pair();
    let mut p = Memory::default();
    s.boundary(A, 0, 0).unwrap();
    let i = s
        .prepare_mm(A, 1, at(0), Request::Initiate("*00#"), false, true)
        .unwrap();
    let grant = permit(s.pending().unwrap(), 101);
    assert_eq!(s.poll_at(at(1), Ok(MENU)).fault, Some(Error::InProgress));
    assert!(matches!(
        s.submit_at(i, grant, at(1), &mut p).unwrap(),
        Submission::Resolved {
            fault: Some(Error::Stale),
            ..
        }
    ));
    assert!(s.pending().is_none() && s.uncertain().is_none() && p.frames.is_empty());
}

#[test]
fn generation_is_checked_once_before_write_while_waiting_and_during_menu() {
    for owner in [A, B] {
        for phase in 0..3 {
            let mut s = pair();
            let mut p = Memory::default();
            assert!(matches!(
                s.current_at(at(0), |_| panic!("idle lookup")).unwrap(),
                Ownership::Idle
            ));
            if phase == 0 {
                s.boundary(owner, 0, 0).unwrap();
                let _i = s
                    .prepare_mm(owner, 1, at(0), Request::Initiate("*00#"), false, true)
                    .unwrap();
            } else {
                begin(&mut s, &mut p, owner);
                if phase == 2 {
                    let menu = format!("1 1 ipc{} 0c08/3 02440158\n", owner.slot as usize);
                    assert_eq!(s.poll_at(at(1), Ok(menu.as_bytes())).changes.len(), 1);
                }
            }
            assert!(
                matches!(s.current_at(at(2),|slot| {assert_eq!(slot,owner.slot);Some(owner)}).unwrap(),Ownership::Current(o) if o==owner)
            );
            let next = Binding {
                slot: owner.slot,
                generation: owner.generation + 1,
            };
            let Ownership::Withdrawn { owner: old, update } =
                s.current_at(at(3), |_| Some(next)).unwrap()
            else {
                panic!()
            };
            assert_eq!(old, owner);
            assert_eq!(
                update.completed.map(|c| c.result),
                (phase != 2).then_some(Err(Failure::OwnerChanged))
            );
            assert!(update.cleanup.is_none() && s.pending().is_none() && s.active().is_none());
            assert!(p.commands.is_empty() && s.uncertain().is_none());
            assert_eq!(s.properties(owner.slot).state, Phase::Idle);
            assert!(matches!(
                s.current_at(at(4), |_| panic!("repeated withdrawal"))
                    .unwrap(),
                Ownership::Idle
            ));
            s.bind_at(next, s.cursor().unwrap(), at(5)).unwrap();
            assert_eq!(s.binding(owner.slot), Some(next));
            assert_eq!(p.frames.len(), usize::from(phase > 0));
        }
    }
}

#[test]
fn replacing_after_submit_fences_unknown_ticket_and_never_resubmits() {
    let mut s = pair();
    let mut p = Memory::default();
    s.boundary(A, 0, 0).unwrap();
    let i = s
        .prepare_mm(A, 1, at(0), Request::Initiate("*00#"), false, true)
        .unwrap();
    let grant = permit(s.pending().unwrap(), 101);
    let Submission::Pending(a) = s.submit_at(i, grant, at(0), &mut p).unwrap() else {
        panic!()
    };
    let Ownership::Withdrawn { owner, update } = s.current_at(at(1), |_| None).unwrap() else {
        panic!()
    };
    assert_eq!(owner, A);
    assert!(s.fence() == Some(a));
    assert_eq!(update.completed.unwrap().result, Err(Failure::OwnerChanged));
    assert!(update.cleanup.is_none());
    assert!(matches!(
        s.receipt_at(A, 101, at(2), Outcome::Confirmed),
        Err(Error::Stale)
    ));
    assert!(matches!(
        s.prepare_at(B, 2, at(2), Request::Initiate("*00#")),
        Err(Error::InProgress)
    ));
    s.reconcile_attempt(a, Outcome::Rejected).unwrap();
    assert!(s.uncertain().is_none());
    assert_eq!(p.frames.len(), 1);
}

#[test]
fn active_ims_and_menu_are_retired_without_cancel_or_selection_on_successor() {
    for menu in [false, true] {
        let mut link = Memory::default();
        let mut s = active(&mut link);
        if menu {
            let update = s
                .ims_notice_at(
                    EPOCH,
                    at(4),
                    notice(
                        Some(102),
                        UssiEvent::Need {
                            token: TOKEN,
                            text: "Menu".into(),
                        },
                    ),
                )
                .unwrap();
            assert_eq!(update.completed.unwrap().result.as_deref(), Ok("Menu"));
        }
        let next = Binding {
            slot: A.slot,
            generation: A.generation + 1,
        };
        let Ownership::Withdrawn { owner, update } = s.current_at(at(5), |_| Some(next)).unwrap()
        else {
            panic!()
        };
        assert_eq!(owner, A);
        assert!(update.cleanup.is_none() && s.cleanup_due().is_none());
        assert_eq!(
            update.completed.map(|c| c.result),
            (!menu).then_some(Err(Failure::OwnerChanged))
        );
        assert!(s.active().is_none() && s.ims_epoch().is_none() && !s.ussi_selected());
        assert_eq!(s.properties(A.slot).state, Phase::Idle);
        s.bind_at(next, s.cursor().unwrap(), at(6)).unwrap();
        assert!(matches!(
            s.ims_notice_at(
                EPOCH,
                at(7),
                notice(
                    Some(102),
                    UssiEvent::Result {
                        token: TOKEN,
                        text: "late".into()
                    }
                )
            ),
            Err(Error::Stale)
        ));
        assert_eq!(link.commands, [(A, "start")]);
        assert_eq!(link.frames.len(), 1);
    }
}

#[test]
fn withdrawal_during_cancel_finishes_both_invocations_once() {
    for owner in [A, B] {
        let mut link = Memory::default();
        let mut s = pair();
        begin(&mut s, &mut link, owner);
        let intent = s
            .prepare_mm(owner, 2, at(1), Request::Cancel, false, true)
            .unwrap();
        let grant = permit(s.pending().unwrap(), 102);
        let Submission::Pending(attempt) = s.submit_at(intent, grant, at(1), &mut link).unwrap()
        else {
            panic!()
        };
        let Ownership::Withdrawn { update, .. } = s.current_at(at(2), |_| None).unwrap() else {
            panic!()
        };
        let main = update.completed.unwrap();
        let cancel = update.cancel_reply.unwrap();
        assert_eq!(
            (main.owner, main.serial, main.result),
            (owner, 1, Err(Failure::OwnerChanged))
        );
        assert_eq!(
            (cancel.owner, cancel.serial, cancel.result),
            (owner, 2, Err(Failure::OwnerChanged))
        );
        assert!(update.cleanup.is_none() && s.fence() == Some(attempt));
        assert!(matches!(
            s.current_at(at(3), |_| panic!()).unwrap(),
            Ownership::Idle
        ));
        assert!(matches!(
            s.receipt_at(owner, 102, at(4), Outcome::Confirmed),
            Err(Error::Stale)
        ));
        assert_eq!(link.frames.len(), 2);
        assert_eq!(link.frames[1].1[0], 3);
    }
}

#[test]
fn first_passive_scan_seeds_ussd_but_still_serves_older_consumers() {
    let raw = b"7 0 ipc0 ignored\n8 1 ipc0 8001/2 0c07032481\n9 2 ipc0 0c08/3 0144024f4b\n";
    let mut s = State::new();
    s.bind(A).unwrap();
    let mut floors = Floors {
        legacy_cb: Some(7),
        cs: Some(7),
    };
    let mut observer = Shared::default();
    let batch = s.poll_shared_at(at(2), Ok(raw), &mut floors, &mut observer);
    assert!(batch.changes.is_empty() && batch.fault.is_none());
    assert_eq!(s.cursor(), Some(9));
    assert_eq!(observer.verdicts, [(8, 0x8124)]);
    assert_eq!(observer.cb.len(), 1);
    assert!(observer.cb[0].1.starts_with("8 "));
    assert_eq!(s.properties(A.slot).network_notification, "");
}
