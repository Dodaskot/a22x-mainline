mod support;
use a22x_ussd_service::*;
use support::*;

fn menu(token: u64) -> UssiEvent {
    UssiEvent::Need {
        token,
        text: "Вибір".into(),
    }
}

fn registration(epoch: u64) -> Registration {
    Registration {
        owner: A,
        epoch,
        availability: ONLINE,
    }
}

#[test]
fn external_tag_epoch_binding_and_token_all_match_before_menu_or_result() {
    let mut p = Memory::default();
    let mut s = active(&mut p);
    for mode in 0..6 {
        let mut n = notice(Some(102), menu(TOKEN));
        let mut epoch = EPOCH;
        match mode {
            0 => n.binding = B,
            1 => epoch += 1,
            2 => n.serial = None,
            3 => n.serial = s.active().unwrap().pipe_serial,
            4 => n.serial = Some(2),
            _ => n.kind = ims::NoticeKind::Ussi(menu(TOKEN + 1)),
        }
        assert!(matches!(
            s.ims_notice_at(epoch, at(4), n),
            Err(Error::Stale)
        ));
    }
    assert!(matches!(
        s.observe_at(A, at(4), Event::Ussi(menu(TOKEN))),
        Err(Error::Stale)
    ));
    assert_eq!(s.properties(A.slot).state, Phase::Active);
    let u = s
        .ims_notice_at(EPOCH, at(4), notice(Some(102), menu(TOKEN)))
        .unwrap();
    let c = u.completed.unwrap();
    assert_eq!(
        (c.owner, c.serial, c.result.as_deref()),
        (A, 2, Ok("Вибір"))
    );
    assert_eq!(s.properties(A.slot).network_request, "Вибір");
    assert_eq!(s.properties(A.slot).state, Phase::UserResponse);
    assert_eq!(s.deadline_ns(), Some(at(120004).boot_ns));
    assert!(matches!(
        s.ims_notice_at(EPOCH, at(4), notice(Some(102), menu(TOKEN))),
        Err(Error::Stale)
    ));
    assert!(!s.needs_boundary(A, &Request::Respond("так")));
    let i = s
        .prepare_mm(A, 3, at(5), Request::Respond("так"), true, true)
        .unwrap();
    let grant = permit(s.pending().unwrap(), 113);
    let Submission::Resolved { update, fault, .. } = s.submit_at(i, grant, at(5), &mut p).unwrap()
    else {
        panic!()
    };
    assert!(update.completed.is_none() && fault.is_none() && s.bound(A));
    assert!(s.properties(A.slot).network_request.is_empty());
    let done = || UssiEvent::Result {
        token: TOKEN,
        text: "Готово".into(),
    };
    assert!(matches!(
        s.ims_notice_at(EPOCH, at(6), notice(Some(102), done())),
        Err(Error::Stale)
    ));
    let u = s
        .ims_notice_at(EPOCH, at(6), notice(Some(113), done()))
        .unwrap();
    let c = u.completed.unwrap();
    assert_eq!(
        (c.owner, c.serial, c.result.as_deref()),
        (A, 3, Ok("Готово"))
    );
    assert!(!s.bound(A) && s.owner().is_none() && s.ussi_selected());
    assert!(s.properties(A.slot).network_notification.is_empty());
    assert!(s.properties(B.slot).network_notification.is_empty());
    assert_eq!(p.commands, [(A, "start"), (A, "reply")]);
    assert!(matches!(
        s.ims_notice_at(EPOCH, at(7), notice(Some(113), done())),
        Err(Error::Stale)
    ));
}

#[test]
fn network_failure_does_not_retry_or_promote_sim_two() {
    for reason in [
        Reason::Unsupported,
        Reason::Lost,
        Reason::Failed,
        Reason::Network(4),
    ] {
        let mut p = Memory::default();
        let mut s = active(&mut p);
        let event = UssiEvent::Error {
            token: TOKEN,
            reason,
        };
        let u = s
            .ims_notice_at(EPOCH, at(4), notice(Some(102), event))
            .unwrap();
        assert_eq!(u.completed.unwrap().result, Err(Failure::Ims(reason)));
        assert!(u.cleanup.is_none() && s.owner().is_none());
        assert_eq!(s.ussi_selected(), reason != Reason::Unsupported);
        assert!(s.needs_boundary(B, &Request::Initiate("*00#")));
        assert_eq!(s.ussi_token(B, 5), Err(Error::WrongState));
        let _u = s.tick(at(100000)).unwrap();
        assert_eq!((p.frames.len(), p.commands.len()), (1, 1));
    }
}

#[test]
fn one_terminal_cleanup_uses_a_fresh_io_tag_and_a_different_pipe_ticket() {
    for mode in 0..4 {
        let mut p = Memory::default();
        let mut s = active(&mut p);
        let end = if mode == 0 {
            let _u = s
                .ims_notice_at(EPOCH, at(4), notice(Some(102), menu(TOKEN)))
                .unwrap();
            at(120004)
        } else {
            at(30003)
        };
        let prior = s.active().unwrap();
        let mut u = if mode == 1 {
            s.ims_notice_at(EPOCH, end, notice(Some(102), menu(TOKEN)))
                .unwrap()
        } else if mode == 2 {
            s.ims_notice_at(
                EPOCH,
                at(4),
                notice(Some(102), UssiEvent::Invalid { token: TOKEN }),
            )
            .unwrap()
        } else {
            s.tick(end).unwrap()
        };
        assert_eq!(
            u.completed.map(|c| c.result),
            match mode {
                0 => None,
                1 => Some(Err(Failure::LateResponse)),
                2 => Some(Err(Failure::InvalidImsResponse)),
                _ => Some(Err(Failure::Timeout)),
            }
        );
        assert!(s.owner().is_none() && s.cleanup_due() == Some(prior));
        assert!(matches!(
            s.prepare_at(B, 3, end, Request::Cancel),
            Err(Error::InProgress)
        ));
        assert!(s.tick(end).unwrap().cleanup.is_none());
        p.unknown = mode == 3;
        let receipt = s
            .cleanup_at(u.cleanup.take().unwrap(), permit(prior, 125), end, &mut p)
            .unwrap();
        assert_eq!(receipt.attempt.io_serial, Some(125));
        assert_eq!(receipt.attempt.pipe_serial, Some(2));
        assert_eq!(p.commands, [(A, "start"), (A, "cancel")]);
        assert_eq!(s.discard_cleanup(A, 2), Err(Error::Stale));
        assert!(s.tick(end).unwrap().cleanup.is_none());
        if mode == 3 {
            assert!(s.fence() == Some(receipt.attempt));
            assert_eq!(
                s.reconcile_attempt(prior, Outcome::Confirmed),
                Err(Error::Stale)
            );
            assert_eq!(
                s.reconcile(prior.identity(), Outcome::Confirmed),
                Err(Error::Stale)
            );
            s.reconcile_attempt(receipt.attempt, Outcome::Rejected)
                .unwrap();
        } else {
            assert_eq!(receipt.outcome, Outcome::Confirmed);
        }
        assert!(s.fence().is_none() && s.cleanup_due().is_none());
    }
}

#[test]
fn withdrawing_or_replacing_ims_before_terminal_cleanup_never_writes() {
    for mode in 0..5 {
        let mut p = Memory::default();
        let mut s = active(&mut p);
        let now = at(30004);
        let mut cleanup = s.tick(now).unwrap().cleanup.unwrap();
        let prior = s.cleanup_due().unwrap();
        let mut grant = permit(prior, 115);
        match mode {
            0 => {
                let _u = s.registration_at(A, now, None).unwrap();
            }
            1 => {
                let _u = s
                    .registration_at(A, now, Some(registration(EPOCH + 1)))
                    .unwrap();
            }
            2 => s.discard_cleanup(A, 2).unwrap(),
            3 => grant.io_serial = 102,
            _ => {
                cleanup.command = UssiCommand::Cancel {
                    cookie: COOKIE,
                    token: TOKEN + 1,
                }
            }
        }
        assert!(s.cleanup_at(cleanup, grant, now, &mut p).is_err());
        assert!(s.cleanup_due().is_none());
        assert!(s.tick(at(31000)).unwrap().cleanup.is_none());
        assert_eq!(p.commands, [(A, "start")]);
    }
}

#[test]
fn stale_or_missing_delivery_is_never_replayed_after_ims_restart() {
    for mode in 0..3 {
        let mut p = Memory::default();
        let mut s = selected(&mut p);
        p.bad_receipt = mode == 0;
        p.unknown = mode == 1;
        p.failed = mode == 2;
        let Submission::Resolved {
            attempt, update, ..
        } = start_ims(&mut s, &mut p)
        else {
            panic!()
        };
        assert_eq!(
            update.completed.unwrap().result,
            Err(if mode == 2 {
                Failure::ControlUnavailable
            } else {
                Failure::Unknown
            })
        );
        let _u = s
            .registration_at(A, at(4), Some(registration(EPOCH + 1)))
            .unwrap();
        assert!(!s.ussi_selected());
        assert_eq!(s.ims_epoch(), Some(EPOCH + 1));
        assert!(matches!(
            s.registration_at(A, at(4), Some(registration(EPOCH))),
            Err(Error::Stale)
        ));
        assert_eq!(s.fence().is_some(), mode != 2);
        if mode != 2 {
            assert!(s.fence() == Some(attempt));
            s.reconcile_attempt(attempt, Outcome::Rejected).unwrap();
        }
        assert_eq!(p.commands.len(), usize::from(mode != 2));
        assert_eq!(p.frames.len(), 1);
    }
}

#[test]
fn prompt_ends_once_on_registration_loss_at_each_dispatch_stage() {
    for mode in 0..3 {
        let mut p = Memory::default();
        let mut s = selected(&mut p);
        if mode == 2 {
            let _x = start_ims(&mut s, &mut p);
        } else {
            s.ussi_token(A, TOKEN).unwrap();
            let _i = s
                .prepare_at(A, 2, at(3), Request::Initiate("*00#"))
                .unwrap();
            if mode == 1 {
                s.check_dispatch(A, 2, at(3).boot_ns).unwrap();
            }
        }
        let u = s.registration_at(A, at(4), None).unwrap();
        assert_eq!(
            u.completed.unwrap().result,
            Err(match mode {
                0 => Failure::ControlUnavailable,
                1 => Failure::Unknown,
                _ => Failure::Ims(Reason::Lost),
            })
        );
        assert!(s.owner().is_none() && s.pending().is_none() && s.cleanup_due().is_none());
        assert!(!s.ussi_selected());
        assert!(s
            .registration_at(A, at(5), None)
            .unwrap()
            .completed
            .is_none());
        assert!(matches!(
            s.registration_at(A, at(5), Some(registration(EPOCH))),
            Err(Error::Stale)
        ));
        assert_eq!(p.commands.len(), usize::from(mode == 2));
        assert_eq!(s.fence().is_some(), mode == 1);
    }
}

#[test]
fn unregistered_separates_cancel_from_the_original_waiter_and_its_successor() {
    let withdrawn = |binding, serial| ims::Notice {
        binding,
        serial,
        operation: None,
        kind: ims::NoticeKind::Withdraw(ims::EventKind::Unregistered(ims::client::Reason::Stopped)),
    };
    for (answered, issued) in [(false, false), (true, false), (false, true)] {
        let mut io = Memory::default();
        let mut s = active(&mut io);
        if answered {
            let menu = s
                .ims_notice_at(EPOCH, at(4), notice(Some(102), menu(TOKEN)))
                .unwrap();
            assert_eq!(menu.completed.unwrap().serial, 2);
        }
        let cancel = s
            .prepare_mm(A, 3, at(5), Request::Cancel, false, true)
            .unwrap();
        assert!(matches!(
            cancel.action,
            Action::Ussi(UssiCommand::Cancel { .. })
        ));
        if issued {
            s.check_dispatch(A, 3, at(5).boot_ns).unwrap();
        }
        assert!(matches!(
            s.ims_notice_at(EPOCH, at(6), withdrawn(B, None)),
            Err(Error::Stale)
        ));
        assert!(matches!(
            s.ims_notice_at(EPOCH, at(6), withdrawn(A, Some(102))),
            Err(Error::Protocol)
        ));
        assert!(s.bound(A) && s.pending().is_some());
        let u = s.ims_notice_at(EPOCH, at(6), withdrawn(A, None)).unwrap();
        let cancel = u.cancel_reply.unwrap();
        assert_eq!((cancel.owner, cancel.serial), (A, 3));
        assert_eq!(
            cancel.result,
            Err(if issued {
                Failure::Unknown
            } else {
                Failure::ControlUnavailable
            })
        );
        assert_eq!(u.completed.is_none(), answered);
        if let Some(first) = u.completed {
            assert_eq!((first.owner, first.serial), (A, 2));
            assert_eq!(
                first.result,
                Err(if issued {
                    Failure::Unknown
                } else {
                    Failure::Ims(Reason::Lost)
                })
            );
        }
        assert!(u.cleanup.is_none() && s.cleanup_due().is_none());
        assert_eq!(s.properties(A.slot).state, Phase::Idle);
        assert!(s.properties(A.slot).network_request.is_empty() && !s.ussi_selected());
        let detached = s.interrupt_at(A, at(7)).unwrap();
        assert!(detached.completed.is_none() && detached.cancel_reply.is_none());
        let next = Binding {
            generation: A.generation + 1,
            ..A
        };
        s.bind(next).unwrap();
        assert!(matches!(
            s.ims_notice_at(EPOCH, at(8), withdrawn(A, None)),
            Err(Error::Stale)
        ));
        assert_eq!(s.binding(A.slot), Some(next));
        assert_eq!(s.binding(B.slot), Some(B));
        assert_eq!(
            s.fence().map(|a| (a.owner, a.serial)),
            issued.then_some((A, 3))
        );
        assert_eq!(io.commands, [(A, "start")]);
        assert_eq!(io.frames.len(), 1);
    }
}

#[test]
fn changed_policy_command_or_epoch_is_rejected_before_pipe_entry() {
    for mode in 0..4 {
        let mut p = Memory::default();
        let mut s = selected(&mut p);
        s.ussi_token(A, TOKEN).unwrap();
        let mut i = s
            .prepare_at(A, 2, at(3), Request::Initiate("*00#"))
            .unwrap();
        let mut grant = permit(s.pending().unwrap(), 102);
        match mode {
            0 => grant.route = Route::Ussi { epoch: EPOCH + 1 },
            1 => {
                i.action = Action::Ussi(UssiCommand::Cancel {
                    cookie: COOKIE,
                    token: TOKEN,
                })
            }
            2 => i.deadline_ns += 1,
            _ => {
                let mut reg = registration(EPOCH);
                reg.availability.in_call = true;
                let _u = s.registration_at(A, at(4), Some(reg)).unwrap();
            }
        }
        let Submission::Resolved { update, fault, .. } =
            s.submit_at(i, grant, at(4), &mut p).unwrap()
        else {
            panic!()
        };
        assert!(fault.is_some());
        assert_eq!(
            update.completed.unwrap().result,
            Err(Failure::ControlUnavailable)
        );
        assert!(p.commands.is_empty() && s.owner().is_none() && s.uncertain().is_none());
    }
}
