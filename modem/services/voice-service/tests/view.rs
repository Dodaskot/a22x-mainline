mod support;
use a22x_telephony::backend::Change;
use ims::client::mm::Finish;
use support::*;

const EPOCH: u64 = 79;
fn scoped(line: Binding, groups: bool) -> Rig {
    let mut r = Rig::new(line, groups);
    r.epoch = Some(EPOCH);
    r
}
fn view(r: &Rig, id: Id) -> View {
    r.s.view(&r.b, r.owner, id).unwrap()
}
fn ended(cause: &str) -> N {
    N::Voice(E::Ended(cause.into()))
}
fn leg_end(key: LegKey) -> N {
    N::Voice(E::Leg {
        key,
        state: LegState::Ended,
        detail: Some("busy".into()),
    })
}

fn terminal_changes(r: &mut Rig) -> Vec<(Id, Reason)> {
    r.b.drain()
        .filter_map(|change| match change {
            Change::State {
                id,
                new: State::Call(Phase::Ended, reason),
                ..
            } => Some((id, reason)),
            _ => None,
        })
        .collect()
}

#[test]
fn confirmed_ims_terminal_change_matches_d18_before_any_later_delete() {
    // D18 ims_event uses the detail, independently of the previous phase.
    for line in [ONE, TWO] {
        for (detail, expected) in [
            ("busy", 5),
            ("declined", 5),
            ("failed media", 6),
            ("busy-late", 4),
            ("remote", 4),
        ] {
            for (incoming, phase) in [
                (true, Phase::Incoming),
                (true, Phase::Active),
                (false, Phase::Dialing),
                (false, Phase::Alerting),
                (false, Phase::Active),
            ] {
                let mut r = scoped(line, false);
                r.online();
                let (id, notice, serial) = if incoming {
                    let id = r.incoming();
                    if phase == Phase::Active {
                        let t = token(r.req(R::Answer(id)).unwrap());
                        let _ = r.write(t);
                        let _ = r
                            .worker(Some(id), N::Voice(E::Active), Some(t.serial))
                            .unwrap();
                    }
                    (id, ended(detail), None)
                } else {
                    let (id, dial) = r.dial();
                    if phase == Phase::Alerting {
                        let _ = r.out(dial, CallEvent::Ringing);
                    } else if phase == Phase::Active {
                        let _ = r.out(dial, CallEvent::Active);
                    }
                    let event = CallEvent::Ended(detail.into());
                    (id, N::Voice(E::Outgoing { dial, event }), Some(dial))
                };
                assert_eq!(r.state(id), phase);
                let before = r.b.object(id).unwrap().state;
                r.b.drain().for_each(drop);
                let u = r.worker(Some(id), notice, serial).unwrap();
                assert_eq!(u.mm_finish.unwrap().finish.reason(), expected);
                let v = view(&r, id);
                assert_eq!((v.state, v.reason as u32), (Phase::Ended, expected));
                let raw = r.b.object(id).unwrap().state;
                if expected == 5 && matches!(phase, Phase::Incoming | Phase::Active) {
                    assert_eq!(raw, State::Call(Phase::Ended, Reason::Ended));
                }
                let _ = r.req(R::Delete(id)).unwrap();
                assert_eq!(r.s.view(&r.b, line, id), Err(Error::NotFound));
                assert_eq!(
                    r.b.drain().collect::<Vec<_>>(),
                    [
                        Change::State {
                            id,
                            owner: line,
                            old: before,
                            new: State::Call(Phase::Ended, v.reason)
                        },
                        Change::Removed {
                            id,
                            owner: line,
                            state: raw
                        },
                    ]
                );
            }
        }
    }
}

#[test]
fn a_late_or_foreign_refusal_cannot_rewrite_another_terminal_event() {
    for line in [ONE, TWO] {
        let mut r = scoped(line, false);
        r.online();
        let first = r.incoming();
        let _ = r.worker(Some(first), ended("remote"), None).unwrap();
        let second = r.incoming();
        let _ = r.worker(Some(second), ended("unanswered"), None).unwrap();
        let newer = Binding {
            generation: line.generation + 1,
            ..line
        };
        let other = if line == ONE { TWO } else { ONE };
        for (owner, id) in [(line, first), (other, second), (newer, second)] {
            r.b.record_ims_decline(owner, id);
        }
        assert_eq!(
            r.worker(Some(first), ended("busy"), None).err(),
            Some(Error::Stale)
        );
        assert_eq!(
            terminal_changes(&mut r),
            [(first, Reason::Ended), (second, Reason::Ended)]
        );
        r.b.record_ims_decline(line, second);
        assert_eq!(r.b.drain().count(), 0);
        assert_eq!(view(&r, second).reason, Reason::Ended);
    }
}

#[test]
fn scoped_cause_tracks_exact_terminal_not_a_newer_dialog_or_late_replacement() {
    for line in [ONE, TWO] {
        let mut r = scoped(line, false);
        r.online();
        let first = r.incoming();
        assert!(view(&r, first).mm_finish.is_none());
        let event = r.worker(Some(first), ended("busy"), None).unwrap();
        let proof = MmFinish {
            binding: line,
            id: first,
            worker_epoch: EPOCH,
            key: None,
            serial: None,
            finish: Finish::Declined,
        };
        assert_eq!(event.mm_finish, Some(proof));
        assert_eq!(
            view(&r, first),
            View {
                binding: line,
                id: first,
                state: Phase::Ended,
                reason: Reason::Declined,
                mm_finish: Some(proof)
            }
        );
        assert_eq!(r.why(first), Reason::Ended);
        let second = r.incoming();
        assert_eq!(
            r.worker(Some(first), ended("busy"), None).err(),
            Some(Error::Stale)
        );
        assert_eq!(
            r.worker(None, ended("busy"), None).err(),
            Some(Error::Stale)
        );
        assert_eq!(
            r.worker(Some(second), ended("busy"), Some(33)).err(),
            Some(Error::Stale)
        );
        assert_eq!(r.state(second), Phase::Incoming);
        let normal = r.worker(Some(second), ended("remote"), None).unwrap();
        assert_eq!(normal.mm_finish.unwrap().finish, Finish::Ended);
        assert_eq!(
            r.worker(Some(second), ended("busy"), None).err(),
            Some(Error::Stale)
        );
        assert_eq!(view(&r, second).reason, Reason::Ended);
        assert_eq!(view(&r, first).mm_finish, Some(proof));
        assert!(r
            .req(R::Delete(first))
            .unwrap()
            .reply
            .unwrap()
            .result
            .is_ok());
        assert_eq!(r.s.view(&r.b, line, first), Err(Error::NotFound));
        assert!(r.s.interrupt(line).is_none());
        assert_eq!(r.s.view(&r.b, line, second), Err(Error::Stale));
        let next = Binding {
            generation: line.generation + 1,
            ..line
        };
        r.b.update_line(Line {
            owner: next,
            state: LineState::Home,
        })
        .unwrap();
        r.s.seed(next, 0).unwrap();
        assert!(r.s.view(&r.b, next, second).is_err());
        assert_eq!(
            r.worker(Some(second), ended("busy"), None).err(),
            Some(Error::Stale)
        );
    }
}

#[test]
fn filter_binding_epoch_serial_and_key_before_any_terminal_mutation() {
    let mut r = scoped(ONE, true);
    r.epoch = Some(0);
    assert_eq!(
        r.notice(N::Publish(E::Ready), None).err(),
        Some(Error::Stale)
    );
    r.epoch = Some(EPOCH);
    let first = r.group();
    let second = r.waiting();
    assert_eq!(
        r.worker(Some(first), leg_end(B), None).err(),
        Some(Error::Stale)
    );
    assert_eq!(
        r.worker(Some(second), leg_end(A), None).err(),
        Some(Error::Stale)
    );
    assert_eq!(
        r.worker(Some(second), leg_end(B), Some(14)).err(),
        Some(Error::Stale)
    );
    assert_eq!(
        r.worker(Some(second), ended("busy"), None).err(),
        Some(Error::Stale)
    );
    for epoch in [None, Some(0), Some(EPOCH - 1), Some(EPOCH + 1)] {
        r.epoch = epoch;
        assert_eq!(
            r.worker(Some(second), leg_end(B), None).err(),
            Some(Error::Stale)
        );
    }
    r.epoch = Some(EPOCH);
    for binding in [
        TWO,
        Binding {
            generation: ONE.generation + 1,
            ..ONE
        },
    ] {
        let n = ims::Notice {
            binding,
            serial: None,
            operation: None,
            kind: leg_end(B),
        };
        assert_eq!(
            r.s.observe_worker(&mut r.b, ONE, r.now, EPOCH, Some(second), &n)
                .err(),
            Some(Error::Stale)
        );
    }
    assert_eq!(r.state(first), Phase::Active);
    assert_eq!(r.state(second), Phase::Waiting);
    let drop = token(r.req(R::Hangup(second)).unwrap());
    let _ = r.write(drop);
    assert_eq!(
        r.worker(Some(second), leg_end(B), Some(drop.serial + 1))
            .err(),
        Some(Error::Stale)
    );
    let proof = r
        .worker(Some(second), leg_end(B), Some(drop.serial))
        .unwrap()
        .mm_finish
        .unwrap();
    assert_eq!(proof.serial, Some(drop.serial));
    assert_eq!(proof.key, Some(B));
    assert_eq!(view(&r, second).reason, Reason::Declined);
    assert_eq!(r.why(second), Reason::Ended);
    let _ = r.leg(A, LegState::Held, Some("manual"));
    let u = r.worker(Some(first), leg_end(A), None).unwrap();
    assert_eq!(u.mm_finish.unwrap().key, Some(A));
    assert_eq!(view(&r, first).reason, Reason::Declined);
    let _ = r.send(E::MultiDone);
    assert_eq!(view(&r, second).mm_finish, Some(proof));
    assert_eq!(
        terminal_changes(&mut r),
        [(second, Reason::Declined), (first, Reason::Declined)]
    );
}

#[test]
fn local_hangup_hidden_delete_or_uncertain_handoff_cannot_supply_a_new_cause() {
    let mut r = scoped(TWO, false);
    r.online();
    let id = r.incoming();
    let t = token(r.req(R::Hangup(id)).unwrap());
    let _ = r.write(t);
    assert_eq!(
        r.worker(None, ended("busy"), Some(t.serial)).err(),
        Some(Error::Stale)
    );
    assert!(r
        .worker(Some(id), ended("busy"), Some(t.serial))
        .unwrap()
        .mm_finish
        .is_none());
    assert_eq!(view(&r, id).reason, Reason::Ended);
    assert_eq!(view(&r, id).mm_finish, None);
    assert_eq!(terminal_changes(&mut r), [(id, Reason::Ended)]);
    let mut r = scoped(TWO, true);
    let first = r.group();
    let second = r.waiting();
    let drop = token(r.req(R::Delete(second)).unwrap());
    assert_eq!(r.write(drop).hidden, Some(second));
    assert!(r
        .worker(Some(second), leg_end(B), Some(drop.serial))
        .unwrap()
        .mm_finish
        .is_none());
    assert_eq!(r.s.view(&r.b, TWO, second), Err(Error::NotFound));
    let hold = token(r.req(R::SetHeld(first, true)).unwrap());
    let _ = r.start(hold);
    let _ = r.finish(hold, Outcome::Unknown);
    assert!(r
        .worker(Some(first), leg_end(A), None)
        .unwrap()
        .mm_finish
        .is_none());
    assert_eq!(view(&r, first).reason, Reason::Ended);
    assert_eq!(r.s.uncertain(), Some(hold));
    assert!(r.s.take_ims(&r.b, hold, r.now).is_err());
    assert!(r.s.action_pending(first));
    assert_eq!(
        terminal_changes(&mut r),
        [(second, Reason::Ended), (first, Reason::Ended)]
    );
}

#[test]
fn reject_retrofit_and_disagreeing_outgoing_serial() {
    let mut r = Rig::new(ONE, false);
    r.online();
    r.epoch = Some(EPOCH);
    assert_eq!(
        r.notice(N::Publish(E::Ready), None).err(),
        Some(Error::Stale)
    );
    let mut r = scoped(ONE, false);
    r.online();
    let (id, dial) = r.dial();
    let end = |dial| {
        N::Voice(E::Outgoing {
            dial,
            event: CallEvent::Ended("busy".into()),
        })
    };
    assert_eq!(
        r.worker(Some(id), end(dial + 1), Some(dial)).err(),
        Some(Error::Stale)
    );
    assert_eq!(
        r.worker(Some(id), end(dial), Some(dial + 1)).err(),
        Some(Error::Stale)
    );
    assert_eq!(r.state(id), Phase::Dialing);
    let result = r.worker(Some(id), end(dial), Some(dial)).unwrap();
    assert_eq!(result.mm_finish.unwrap().finish, Finish::Declined);
    assert_eq!(r.why(id), Reason::Declined);
    assert_eq!(view(&r, id).reason, Reason::Declined);
}

fn planned_exit() -> N {
    N::Withdraw(E::Exited {
        code: Some(0),
        signal: None,
        planned: true,
    })
}

#[test]
fn reaped_worker_accepts_only_a_fresh_ready_and_rejects_all_late_events() {
    for line in [ONE, TWO] {
        for groups in [false, true] {
            let mut r = scoped(line, groups);
            r.online();
            let _ = r.notice(planned_exit(), None).unwrap();
            for epoch in [0, EPOCH - 1, EPOCH] {
                r.epoch = Some(epoch);
                assert_eq!(
                    r.notice(N::Publish(E::Ready), None).err(),
                    Some(Error::Stale)
                );
            }
            r.epoch = Some(EPOCH + 7);
            assert_eq!(
                r.notice(N::Publish(E::Ready), Some(1)).err(),
                Some(Error::Stale)
            );
            assert_eq!(
                r.notice(N::Publish(E::Registered), None).err(),
                Some(Error::Stale)
            );
            let ready = r.notice(N::Publish(E::Ready), None).unwrap();
            assert_eq!(ready.automatic, groups.then_some(Automatic::EnableMulti));
            assert_eq!(
                r.notice(N::Publish(E::Ready), None).err(),
                Some(Error::Stale)
            );
            if let Some(op) = ready.automatic {
                let t = token(r.req(Request::Automatic(op)).unwrap());
                let _ = r.write(t);
                let _ = r.notice(N::Publish(E::MultiReady), Some(t.serial)).unwrap();
            }
            let _ = r.notice(N::Publish(E::Registered), None).unwrap();
            r.s.refresh_worker(line, EPOCH + 7, true, true, true)
                .unwrap();
            let id = r.active();
            r.epoch = Some(EPOCH);
            for event in [
                planned_exit(),
                N::Publish(E::Ready),
                N::Publish(E::Registered),
                N::Voice(E::Active),
                ended("busy"),
            ] {
                assert_eq!(r.notice(event, None).err(), Some(Error::Stale));
            }
            assert_eq!(
                r.s.refresh_worker(line, EPOCH, true, false, false),
                Err(Error::Stale)
            );
            assert_eq!(r.s.active(&r.b), Some((line, id)));
        }
    }
}

/// Live 25.12.2026: a worker which had gone in the middle of its call left
/// the line without IMS for good. Whatever took the process away, it is gone,
/// and the next one starts from nothing. A mere fault is no end of a process.
#[test]
fn any_reaped_worker_makes_room_for_the_next_one_and_a_fault_does_not() {
    for line in [ONE, TWO] {
        for event in [
            N::Withdraw(E::Fault(ims::client::Fault::WorkerCrash)),
            N::Withdraw(E::Exited {
                code: Some(0),
                signal: None,
                planned: false,
            }),
            N::Withdraw(E::Exited {
                code: Some(1),
                signal: None,
                planned: true,
            }),
            N::Withdraw(E::Exited {
                code: None,
                signal: Some(9),
                planned: true,
            }),
        ] {
            let mut r = scoped(line, false);
            r.online();
            let reaped = matches!(event, N::Withdraw(E::Exited { .. }));
            let _ = r.notice(event, None).unwrap();
            assert_eq!(r.notice(planned_exit(), None).err(), Some(Error::Stale));
            let old = r.notice(N::Publish(E::Ready), None).err();
            assert_eq!(old, Some(Error::Stale));
            r.epoch = Some(EPOCH + 1);
            let next = r.notice(N::Publish(E::Ready), None);
            assert_eq!(next.err(), (!reaped).then_some(Error::Stale));
        }
    }
}

#[test]
fn reaped_worker_does_not_change_or_join_the_other_lines_call() {
    for (line, peer) in [(ONE, TWO), (TWO, ONE)] {
        let mut r = scoped(line, false);
        r.online();
        let _ = r.notice(planned_exit(), None).unwrap();
        r.owner = peer;
        r.online();
        let (id, dial) = r.dial();
        let _ = r.out(dial, CallEvent::Active);
        r.owner = line;
        // The next worker of this line is welcome next to that call, and has
        // no part in it.
        for epoch in [EPOCH, EPOCH + 1] {
            r.epoch = Some(epoch);
            let ready = r.notice(N::Publish(E::Ready), None).err();
            assert_eq!(ready, (epoch == EPOCH).then_some(Error::Stale));
            assert_eq!(
                r.worker(Some(id), ended("busy"), None).err(),
                Some(Error::Stale)
            );
            assert_eq!(r.s.active(&r.b), Some((peer, id)));
        }
        r.owner = peer;
        r.epoch = Some(EPOCH);
        let _ = r
            .worker(
                Some(id),
                N::Voice(E::Outgoing {
                    dial,
                    event: CallEvent::Ended("ended".into()),
                }),
                Some(dial),
            )
            .unwrap();
        assert_eq!(r.state(id), Phase::Ended);
        r.owner = line;
        r.epoch = Some(EPOCH + 1);
        let _ = r.notice(planned_exit(), None).unwrap();
        r.epoch = Some(EPOCH + 2);
        r.online();
        assert_eq!(r.state(id), Phase::Ended);
    }
}

#[test]
fn reaped_worker_returns_while_the_peer_call_is_active() {
    for (line, peer) in [(ONE, TWO), (TWO, ONE)] {
        let mut r = scoped(line, false);
        r.online();
        // The peer acquired a call while this line was already draining.
        r.owner = peer;
        r.online();
        let (id, dial) = r.dial();
        let _ = r.out(dial, CallEvent::Active);
        r.owner = line;
        let _ = r.notice(planned_exit(), None).unwrap();
        for epoch in [EPOCH, EPOCH + 1] {
            r.epoch = Some(epoch);
            let ready = r.notice(N::Publish(E::Ready), None).err();
            assert_eq!(ready, (epoch == EPOCH).then_some(Error::Stale));
            assert_eq!(r.s.active(&r.b), Some((peer, id)));
        }
        let _ = r.notice(planned_exit(), None).unwrap();
        r.owner = peer;
        r.epoch = Some(EPOCH);
        let _ = r
            .worker(
                Some(id),
                N::Voice(E::Outgoing {
                    dial,
                    event: CallEvent::Ended("ended".into()),
                }),
                Some(dial),
            )
            .unwrap();
        assert_eq!(r.state(id), Phase::Ended);
        r.owner = line;
        r.epoch = Some(EPOCH);
        assert_eq!(
            r.notice(N::Publish(E::Ready), None).err(),
            Some(Error::Stale)
        );
        r.epoch = Some(EPOCH + 2);
        r.online();
        assert_eq!(r.state(id), Phase::Ended);
    }
}

#[test]
fn reaped_worker_ends_its_own_call_and_the_next_one_can_begin() {
    for line in [ONE, TWO] {
        let mut r = scoped(line, false);
        r.online();
        let id = r.active();
        let _ = r.notice(planned_exit(), None).unwrap();
        assert_eq!(r.state(id), Phase::Ended);
        r.epoch = Some(EPOCH + 1);
        r.online();
        assert_eq!(r.state(id), Phase::Ended);
        let next = r.active();
        assert_eq!(r.s.active(&r.b), Some((line, next)));
    }
}
