use a22x_voice_service::ims::client::{Fallback, Fault};
mod support;
use support::*;

#[test]
fn own_line_only_and_single_dispatch() {
    for owner in [ONE, TWO] {
        let mut r = Rig::new(owner, false);
        r.online();
        let id = r.draft();
        let other = if owner == ONE { TWO } else { ONE };
        r.owner = other;
        r.online();
        assert_eq!(r.req(R::Start(id)).err(), Some(Error::InvalidArgs));
        assert!(r.req(Request::ListCalls).unwrap().calls.unwrap().is_empty());
        r.owner = owner;
        let t = token(r.req(R::Start(id)).unwrap());
        assert!(r.s.action_pending(id));
        assert_eq!(r.req(R::Start(id)).err(), Some(Error::InProgress));
        assert!(matches!(r.start(t), ims::Command::Dial("+5555")));
        assert!(matches!(r.s.take_ims(&r.b, t, r.now), Err(Error::Stale)));
        let wrong = ims::Receipt {
            key: ims::Key {
                binding: other,
                serial: 99,
            },
            serial: Some(t.serial),
            delivery: ims::Delivery::Written,
        };
        assert_eq!(
            r.s.delivered(&mut r.b, t, r.now, wrong).err(),
            Some(Error::Stale)
        );
        assert_eq!(
            r.finish(t, Outcome::Confirmed).reply.unwrap().serial,
            t.serial
        );
        assert_eq!(
            r.event(Event::Handoff {
                token: t,
                outcome: Outcome::Confirmed
            })
            .err(),
            Some(Error::Stale)
        );
        assert!(r.req(R::Start(id)).unwrap().intent.is_none());
        let _ = r.out(t.serial + 20, CallEvent::Active);
        assert_eq!(r.state(id), Phase::Dialing);
        let _ = r.out(t.serial, CallEvent::Ringing);
        assert!(r.s.action_pending(id));
        assert_eq!(r.state(id), Phase::Alerting);
        let _ = r.out(t.serial, CallEvent::Ended("busy".into()));
        assert!(!r.s.action_pending(id));
        assert_eq!(r.why(id), Reason::Declined);
        assert_eq!(r.s.list(&r.b, owner).unwrap(), [id]);
        let _ = r.req(R::Delete(id)).unwrap();
        assert!(!r.s.visible(&r.b, owner, id));
    }
}

#[test]
fn answer_waits_for_active_and_hangup_can_replace_it_once() {
    for supersede in [false, true] {
        let mut r = Rig::new(TWO, false);
        r.online();
        let id = r.incoming();
        let t = token(r.req(R::Answer(id)).unwrap());
        assert!(matches!(r.start(t), ims::Command::Answer));
        let _ = r.finish(t, Outcome::Confirmed);
        assert!(r.s.pending(id));
        assert!(r.s.action_pending(id));
        assert_eq!(r.state(id), Phase::Incoming);
        assert_eq!(r.req(R::Answer(id)).err(), Some(Error::InProgress));
        if !supersede {
            assert_eq!(
                r.notice(N::Voice(E::Active), Some(t.serial + 1)).err(),
                Some(Error::Stale)
            );
            let _ = r.notice(N::Voice(E::Active), Some(t.serial)).unwrap();
            assert!(!r.s.action_pending(id) && r.s.pending(id));
            assert_eq!(r.state(id), Phase::Active);
            assert!(r.b.unresolved().is_none());
        }
        let h = token(r.req(R::Hangup(id)).unwrap());
        assert!(matches!(r.start(h), ims::Command::Hangup));
        assert_eq!(r.finish(h, Outcome::Confirmed).cancel_tones, Some(id));
        assert_eq!(r.state(id), Phase::Ended);
        assert!(r.req(R::Hangup(id)).unwrap().intent.is_none());
        let _ = r.send(E::Active);
        assert!(r.s.active(&r.b).is_none());
        let _ = r.send(E::Ended("remote".into()));
        assert_ne!(id, r.incoming());
    }
}

#[test]
fn no_retry_after_unknown_or_clock_expiry() {
    let mut r = Rig::new(ONE, false);
    r.online();
    let id = r.draft();
    let t = token(r.req(R::Start(id)).unwrap());
    let _ = r.start(t);
    r.now = t.deadline_ns;
    let u = r.event(Event::Tick).unwrap();
    assert_eq!(u.reply.unwrap().result, Err(Error::Timeout));
    assert!(r.event(Event::Tick).unwrap().reply.is_none());
    assert_eq!(r.s.uncertain(), Some(t));
    assert!(r.s.action_pending(id));
    assert_eq!(r.req(R::Start(id)).err(), Some(Error::WrongState));
    assert!(r.req(R::Hangup(id)).is_err());
    assert!(r.req(R::Delete(id)).is_err());
    assert!(r.s.take_ims(&r.b, t, r.now).is_err());
    assert!(r.finish(t, Outcome::Confirmed).reply.is_none());
    assert!(r.s.uncertain().is_none());
    assert!(r
        .out(t.serial, CallEvent::Fallback(Fallback::NotRegistered))
        .candidate
        .is_none());
    assert_eq!(r.state(id), Phase::Ended);
}

#[test]
fn late_answer_and_worker_loss_do_not_dial() {
    for failed in [false, true] {
        let mut r = Rig::new(TWO, false);
        r.online();
        let id = r.incoming();
        let t = token(r.req(R::Answer(id)).unwrap());
        let _ = r.write(t);
        r.now = t.deadline_ns;
        assert!(r.event(Event::Tick).unwrap().reply.is_none());
        assert_eq!(r.s.uncertain(), Some(t));
        assert!(r.req(R::Hangup(id)).is_err());
        let u = if failed {
            r.notice(N::Withdraw(E::Fault(Fault::WorkerCrash)), None)
                .unwrap()
        } else {
            r.send(E::Active)
        };
        assert!(u.reply.is_none() && u.intent.is_none() && u.candidate.is_none());
        assert!(r.b.unresolved().is_none());
        assert_eq!(
            r.state(id),
            if failed { Phase::Ended } else { Phase::Active }
        );
    }
}

#[test]
fn interrupt_keeps_origin_and_retired_result_only_releases_fence() {
    let mut r = Rig::new(ONE, false);
    r.online();
    let id = r.draft();
    let t = token(r.req(R::Start(id)).unwrap());
    let _ = r.start(t);
    assert_eq!(
        r.s.interrupt(ONE),
        Some(cs::Reply {
            binding: ONE,
            serial: t.serial,
            result: Err(Error::Aborted)
        })
    );
    assert_eq!(r.s.interrupt(ONE), None);
    let next = Binding {
        generation: ONE.generation + 1,
        ..ONE
    };
    r.b.update_line(Line {
        owner: next,
        state: LineState::Home,
    })
    .unwrap();
    r.s.seed(next, 7).unwrap();
    assert_eq!(
        r.event(Event::Handoff {
            token: t,
            outcome: Outcome::Confirmed
        })
        .err(),
        Some(Error::Stale)
    );
    assert!(r.b.unresolved().is_none());
    assert!(r.s.uncertain().is_none());
    assert!(r.s.list(&r.b, next).unwrap().is_empty());
}

#[test]
fn preflight_rechecks_gate_and_destination() {
    let mut r = Rig::new(ONE, false);
    r.online();
    let id = r.draft();
    let t = token(r.req(R::Start(id)).unwrap());
    r.s.set_gate(Gate {
        blocked: true,
        ..gate()
    });
    assert!(matches!(
        r.s.take_ims(&r.b, t, r.now),
        Err(Error::WrongState)
    ));
    let _ = r.finish(t, Outcome::Rejected);
    assert_eq!(r.why(id), Reason::Failed);
    assert!(r.s.take_ims(&r.b, t, r.now).is_err());
}

#[test]
fn only_current_preinvite_candidate_can_request_one_fallback() {
    for mode in 0..6 {
        let mut r = Rig::new(TWO, false);
        r.online();
        let (id, dial) = r.dial();
        if mode == 1 {
            let _ = r.out(dial, CallEvent::Progress);
        }
        let u = r.out(dial, CallEvent::Fallback(Fallback::IncomingCollision));
        assert!(u.intent.is_none());
        if mode == 1 {
            assert_eq!(r.why(id), Reason::Failed);
            assert!(u.candidate.is_none());
            continue;
        }
        let c = u.candidate.unwrap();
        assert_eq!((c.binding, c.serial, c.id), (TWO, dial, id));
        let req = || Request::Fallback {
            candidate: c,
            allowed: mode != 2,
        };
        assert_eq!(
            r.req(Request::Fallback {
                candidate: Candidate {
                    serial: dial + 1,
                    ..c
                },
                allowed: true
            })
            .err(),
            Some(Error::Stale)
        );
        if mode == 3 {
            r.s.registration(TWO, false, true, true).unwrap()
        }
        if mode == 4 {
            let _ = r.req(R::Hangup(id)).unwrap();
            assert!(r.req(req()).is_err());
            continue;
        }
        let u = r.req(req()).unwrap();
        if matches!(mode, 2 | 3) {
            assert!(u.intent.is_none());
            assert_eq!(r.why(id), Reason::Failed);
            continue;
        }
        let t = token(u);
        assert_eq!(r.s.take_fallback(&r.b, t, r.now).unwrap(), "+5555");
        assert!(r.s.take_fallback(&r.b, t, r.now).is_err());
        if mode == 5 {
            let _ = r.finish(t, Outcome::Unknown);
            assert!(r.req(R::Hangup(id)).is_err());
            assert!(r.req(req()).is_err());
            assert!(r.finish(t, Outcome::Confirmed).reply.is_none());
        } else {
            let _ = r.finish(t, Outcome::Confirmed);
        }
        assert!(r.req(req()).is_err());
        let _ = r.frame(1, &[2, 5, 3, 0, 0, 1, 3]).unwrap();
        assert_eq!(r.state(id), Phase::Active);
        assert_eq!(
            r.s.audio_snapshot(&r.b).unwrap().calls().list[0].bearer,
            audio::Bearer::Cs
        );
    }
}

#[test]
fn one_callback_through_actual_client_even_for_short_write() {
    for short in [false, true] {
        let mut r = Rig::new(ONE, false);
        let mut client = ims::client::State::new(ONE, 0).unwrap();
        let ready = client.action(ONE, 1, "1 2 ready 1").unwrap().unwrap();
        let _ = r.notice(N::Publish(ready.kind), ready.serial).unwrap();
        let ring = client.legacy(ONE, 1, "incoming +555").unwrap().unwrap();
        let id = r.notice(N::Voice(ring.kind), ring.serial).unwrap().announce[0].unwrap();
        let t = token(r.req(R::Answer(id)).unwrap());
        let mut writes = 0;
        let u =
            r.s.dispatch_ims(&mut r.b, t, r.now, |binding, serial, cmd| {
                assert_eq!((binding, serial), (ONE, t.serial));
                let key = ims::Key {
                    binding,
                    serial: 47,
                };
                let delivery = client.send(binding, key.serial, 1, cmd, |bytes| {
                    writes += 1;
                    assert_eq!(bytes, b"answer\n");
                    Ok(bytes.len() - usize::from(short))
                })?;
                Ok(ims::Receipt {
                    key,
                    serial: Some(serial),
                    delivery,
                })
            })
            .unwrap();
        assert_eq!(writes, 1);
        assert!(r
            .s
            .dispatch_ims(&mut r.b, t, r.now, |_, _, _| panic!("replay"))
            .is_err());
        assert_eq!(r.state(id), Phase::Incoming);
        if short {
            assert_eq!(u.reply.unwrap().result, Err(Error::Timeout));
            assert_eq!(client.uncertain(), Some((ONE, 47)));
            assert_eq!(r.s.uncertain(), Some(t));
            assert!(r.req(R::Answer(id)).is_err());
        } else {
            assert_eq!(u.reply.unwrap().result, Ok(()));
            let active = client.legacy(ONE, 1, "active").unwrap().unwrap();
            assert_eq!(active.serial, Some(47));
            let _ = r.notice(N::Voice(active.kind), Some(t.serial)).unwrap();
            assert_eq!(r.state(id), Phase::Active);
        }
    }
}

#[test]
fn prior_native_ticket_uses_same_bearer_and_cannot_be_reclaimed() {
    use a22x_telephony::backend::{Action, Start};
    for ims in [false, true] {
        let mut r = Rig::new(TWO, false);
        if ims {
            r.online()
        }
        let id = r.draft();
        let Start::Submit(t) = r.b.begin(id, Action::Start, r.now).unwrap() else {
            panic!()
        };
        let u = r.req(R::Submit(t)).unwrap();
        if ims {
            let op = token(u);
            assert_eq!(op.operation, Operation::Single(t));
            assert!(r.req(R::Submit(t)).is_err());
            let _ = r.write(op);
        } else {
            assert_eq!(ticket(u), t);
            r.online();
            assert!(r.req(R::Submit(t)).is_err());
            let _ = r.cs_write(t);
        }
        let Start::Submit(end) = r.b.begin(id, Action::Hangup, r.now).unwrap() else {
            panic!()
        };
        let u = r.req(R::Submit(end)).unwrap();
        if ims {
            let _ = r.write(token(u));
        } else {
            assert_eq!(ticket(u), end);
            let _ = r.cs_write(end);
        }
        assert_eq!(r.state(id), Phase::Ended);
    }
}

#[test]
fn lost_worker_and_late_receipt_never_resurrect_a_dial() {
    let mut r = Rig::new(TWO, false);
    r.online();
    let id = r.draft();
    let t = token(r.req(R::Start(id)).unwrap());
    let _ = r.start(t);
    let loss = r
        .notice(N::Withdraw(E::Fault(Fault::WorkerCrash)), None)
        .unwrap();
    assert_eq!(loss.reply.unwrap().result, Err(Error::Timeout));
    assert_eq!(r.s.uncertain(), Some(t));
    assert!(r.finish(t, Outcome::Confirmed).reply.is_none());
    assert_eq!(r.why(id), Reason::Failed);
    assert!(!r.s.owns_ims());
    assert!(r.b.unresolved().is_none());
}

#[test]
fn later_progress_revokes_even_an_approved_but_unissued_candidate() {
    for issued in [false, true] {
        let mut r = Rig::new(ONE, false);
        r.online();
        let (id, serial) = r.dial();
        let c = r
            .out(serial, CallEvent::Fallback(Fallback::NotRegistered))
            .candidate
            .unwrap();
        let req = || Request::Fallback {
            candidate: c,
            allowed: true,
        };
        let pending = issued.then(|| token(r.req(req()).unwrap()));
        let update = r.out(serial, CallEvent::Ringing);
        assert_eq!(r.state(id), Phase::Alerting);
        if let Some(t) = pending {
            assert_eq!(
                update.reply,
                Some(cs::Reply {
                    binding: ONE,
                    serial: t.serial,
                    result: Err(Error::Aborted)
                })
            );
            assert!(r.s.take_fallback(&r.b, t, r.now).is_err());
        }
        assert!(r.req(req()).is_err());
    }
}

#[test]
fn remote_cause_retained_with_native_restriction_on_busy() {
    let mut r = Rig::new(ONE, false);
    r.online();
    let id = r.incoming();
    let u = r.send(E::Ended("busy".into()));
    assert_eq!(
        u.remote_finish,
        Some((id, ims::client::mm::Finish::Declined))
    );
    assert_eq!(r.why(id), Reason::Ended);
}
