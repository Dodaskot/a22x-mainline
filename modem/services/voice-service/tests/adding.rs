//! DIAL-12, QUEUE-10, QUEUE-11, QUEUE-22, QUEUE-26 and QUEUE-27 at the MM
//! boundary: one line, one conversation and one more outgoing call.
mod support;
use a22x_telephony::backend::Change;
use ims::client::MultiAction;
use support::*;

const EPOCH: u64 = 20;

fn deliver(r: &mut Rig, event: E, serial: Option<u64>) -> Update<'static> {
    let n = ims::Notice {
        binding: r.owner,
        serial,
        operation: None,
        kind: N::Voice(event),
    };
    let id = r.s.group_target(r.owner, EPOCH, &n).unwrap();
    r.s.observe_worker(&mut r.b, r.owner, r.now, EPOCH, id, &n)
        .unwrap()
}

fn leg(r: &mut Rig, key: LegKey, state: LegState, detail: Option<&str>) -> Update<'static> {
    report(r, key, state, detail, None)
}

fn report(
    r: &mut Rig,
    key: LegKey,
    state: LegState,
    detail: Option<&str>,
    serial: Option<u64>,
) -> Update<'static> {
    let event = E::Leg {
        key,
        state,
        detail: detail.map(str::to_owned),
    };
    deliver(r, event, serial)
}

fn rigs() -> impl Iterator<Item = (Rig, Id)> {
    [ONE, TWO].into_iter().map(|owner| {
        let mut r = Rig::new(owner, true);
        r.epoch = Some(EPOCH);
        r.online();
        assert!(!r.s.can_add_call(&r.b, owner), "no call yet");
        let a = r.active();
        assert!(!r.s.can_add_call(&r.b, owner), "no group yet");
        let _ = leg(&mut r, A, LegState::Active, None);
        assert!(r.s.can_add_call(&r.b, owner));
        (r, a)
    })
}

/// The second call was written and named by the worker. A is still talking.
fn dialing(r: &mut Rig) -> (Id, u64) {
    let b = r.draft();
    assert_eq!(r.state(b), Phase::Draft);
    let t = token(r.req(R::Start(b)).unwrap());
    assert_eq!(t.operation, Operation::Add { id: b });
    assert!(matches!(r.start(t), ims::Command::DialLeg("+5555")));
    let u = r.finish(t, Outcome::Confirmed);
    assert_eq!(u.reply.unwrap().result, Ok(()));
    assert_eq!(r.state(b), Phase::Dialing);
    let _ = report(r, B, LegState::Dialing, None, Some(t.serial));
    (b, t.serial)
}

fn one_audio(r: &Rig) {
    let active =
        r.b.objects()
            .filter(|o| matches!(o.state, State::Call(Phase::Active, _)))
            .count();
    assert!(active <= 1);
    r.s.audio_roster(&r.b).unwrap();
}

#[test]
fn a_second_call_goes_from_draft_to_conversation_and_back() {
    for (mut r, a) in rigs() {
        let (b, _) = dialing(&mut r);
        one_audio(&r);
        assert!(r.s.action_pending(b) && !r.s.can_hold(&r.b, a));
        assert!(!r.s.can_add_call(&r.b, r.owner));
        assert!(leg(&mut r, A, LegState::Held, None).audio_changed);
        assert_eq!((r.state(a), r.state(b)), (Phase::Held, Phase::Dialing));
        let _ = leg(&mut r, B, LegState::Alerting, None);
        assert_eq!((r.state(b), r.why(b)), (Phase::Alerting, Reason::Started));
        assert_eq!(r.s.current_call(&r.b, r.owner), Ok(Some(b)));
        assert!(r.s.current_calls(&r.b, r.owner).unwrap().is_ims_call(b));
        one_audio(&r);
        let _ = leg(&mut r, B, LegState::Active, None);
        assert_eq!((r.state(a), r.state(b)), (Phase::Held, Phase::Active));
        assert_eq!(r.s.active(&r.b), Some((r.owner, b)));
        assert!(r.s.can_hold(&r.b, a) && r.s.can_hold(&r.b, b));
        assert!(!r.s.can_add_call(&r.b, r.owner), "both places are taken");
        assert_eq!(r.req(R::Create("7")).err(), Some(Error::WrongState));

        // Hanging up B returns to A once, without another command from MM.
        let t = token(r.req(R::Hangup(b)).unwrap());
        let _ = r.write(t);
        let _ = report(&mut r, B, LegState::Ended, Some("local"), Some(t.serial));
        assert_eq!((r.state(a), r.state(b)), (Phase::Held, Phase::Ended));
        assert!(r.s.switching() && !r.s.can_hold(&r.b, a));
        let _ = leg(&mut r, A, LegState::Active, None);
        assert!(!r.s.switching() && r.s.can_add_call(&r.b, r.owner));
        one_audio(&r);
        let _ = leg(&mut r, A, LegState::Ended, Some("remote"));
        let _ = deliver(&mut r, E::MultiDone, None);
        assert!(!r.s.owns_ims() && r.s.active(&r.b).is_none());
    }
}

#[test]
fn an_unanswered_second_call_reports_its_cause_and_returns() {
    for (cause, why) in [
        ("busy", Reason::Declined),
        ("declined", Reason::Declined),
        ("failed:hold", Reason::Failed),
        ("unavailable", Reason::Ended),
    ] {
        for (mut r, a) in rigs() {
            let (b, _) = dialing(&mut r);
            let held = cause != "failed:hold";
            if held {
                let _ = leg(&mut r, A, LegState::Held, None);
            }
            let u = leg(&mut r, B, LegState::Ended, Some(cause));
            assert_eq!((r.state(b), r.why(b)), (Phase::Ended, why), "{cause}");
            assert_eq!(u.mm_finish.unwrap().id, b);
            assert_eq!(r.s.switching(), held);
            if held {
                let _ = leg(&mut r, A, LegState::Active, None);
            }
            assert_eq!(r.s.active(&r.b), Some((r.owner, a)));
            assert!(r.s.can_add_call(&r.b, r.owner));
        }
    }
}

#[test]
fn a_remote_end_leaves_the_return_to_the_user() {
    for (mut r, a) in rigs() {
        let (b, _) = dialing(&mut r);
        let _ = leg(&mut r, A, LegState::Held, None);
        let _ = leg(&mut r, B, LegState::Active, None);
        let _ = leg(&mut r, B, LegState::Ended, Some("remote"));
        let _ = leg(&mut r, A, LegState::Held, Some("kept"));
        assert_eq!((r.state(a), r.state(b)), (Phase::Held, Phase::Ended));
        assert!(!r.s.switching() && r.s.can_hold(&r.b, a));
        let t = token(r.req(R::SetHeld(a, false)).unwrap());
        assert!(matches!(
            r.start(t),
            ims::Command::Multi {
                key: A,
                action: MultiAction::Accept
            }
        ));
    }
}

#[test]
fn a_refused_dial_ends_only_the_new_object() {
    for (mut r, a) in rigs() {
        // The worker had no place.
        let b = r.draft();
        let t = token(r.req(R::Start(b)).unwrap());
        let _ = r.write(t);
        assert_eq!(r.req(R::Hangup(b)).err(), Some(Error::InProgress));
        let _ = deliver(&mut r, E::MultiRefused("busy".into()), Some(t.serial));
        assert_eq!((r.state(b), r.why(b)), (Phase::Ended, Reason::Failed));
        assert_eq!(r.state(a), Phase::Active);
        // Nothing was written.
        let c = r.draft();
        let t = token(r.req(R::Start(c)).unwrap());
        let u = r.finish(t, Outcome::Rejected);
        assert_eq!(u.reply.unwrap().result, Err(Error::Rejected));
        assert_eq!((r.state(c), r.why(c)), (Phase::Ended, Reason::Failed));
        assert!(r.s.can_add_call(&r.b, r.owner) && r.state(a) == Phase::Active);
        // A late or foreign refusal belongs to no draft.
        let stale = ims::Notice {
            binding: r.owner,
            serial: Some(t.serial),
            operation: None,
            kind: N::Voice(E::MultiRefused("busy".into())),
        };
        assert_eq!(r.s.group_target(r.owner, EPOCH, &stale), Err(Error::Stale));
    }
}

#[test]
fn a_draft_reserves_nothing_and_yields_to_a_caller() {
    for (mut r, a) in rigs() {
        for delete in [false, true] {
            let b = r.draft();
            assert_eq!(r.req(R::Create("6")).err(), Some(Error::WrongState));
            let u = r
                .req(if delete { R::Delete(b) } else { R::Hangup(b) })
                .unwrap();
            assert!(u.intent.is_none() && u.reply.unwrap().result.is_ok());
            assert_eq!(r.b.object(b).is_err(), delete);
            assert!(r.state(a) == Phase::Active && r.s.can_add_call(&r.b, r.owner));
        }
        // QUEUE-22: a call arrives while the number is being chosen.
        let b = r.draft();
        let c = leg(&mut r, B, LegState::Waiting, Some("+555")).announce[0].unwrap();
        assert_eq!((r.state(b), r.why(b)), (Phase::Ended, Reason::Failed));
        assert_eq!((r.state(a), r.state(c)), (Phase::Active, Phase::Waiting));
        assert_eq!(r.req(R::Start(b)).err(), Some(Error::WrongState));
        assert!(!r.s.can_add_call(&r.b, r.owner));
        let t = token(r.req(R::Answer(c)).unwrap());
        assert!(matches!(
            r.start(t),
            ims::Command::Multi {
                key: B,
                action: MultiAction::Accept
            }
        ));
    }
}

#[test]
fn a_dial_is_checked_again_right_before_the_write() {
    for (mut r, a) in rigs() {
        let b = r.draft();
        let t = token(r.req(R::Start(b)).unwrap());
        assert_eq!(r.req(R::Start(b)).err(), Some(Error::InProgress));
        // The conversation ended between the request and the write.
        let _ = leg(&mut r, A, LegState::Ended, Some("remote"));
        assert_eq!(r.state(a), Phase::Ended);
        assert_eq!(r.s.take_ims(&r.b, t, r.now).err(), Some(Error::WrongState));
        let _ = r.finish(t, Outcome::Rejected);
        assert_eq!((r.state(b), r.why(b)), (Phase::Ended, Reason::Failed));
        let _ = deliver(&mut r, E::MultiDone, None);
        assert!(!r.s.owns_ims());
    }
}

#[test]
fn emergency_and_foreign_lines_never_join_a_group() {
    for (mut r, a) in rigs() {
        for number in ["112", "911", "1 1 0"] {
            assert_eq!(r.req(R::Create(number)).err(), Some(Error::WrongState));
        }
        let own = r.owner;
        r.owner = if own == ONE { TWO } else { ONE };
        assert!(!r.s.can_add_call(&r.b, r.owner));
        assert!(r.req(R::Create("5")).is_err());
        r.owner = own;
        assert_eq!(r.state(a), Phase::Active);
        let live =
            r.b.drain()
                .filter(|c| matches!(c, Change::Added { .. }))
                .count();
        assert_eq!(live, 1);
    }
}

#[test]
fn a_lost_worker_ends_every_stage_of_the_second_call() {
    for stage in 0..4 {
        for (mut r, a) in rigs() {
            let b = match stage {
                0 => r.draft(),
                1 => {
                    let b = r.draft();
                    let t = token(r.req(R::Start(b)).unwrap());
                    let _ = r.write(t);
                    b
                }
                _ => {
                    let (b, _) = dialing(&mut r);
                    if stage == 3 {
                        let _ = leg(&mut r, A, LegState::Held, None);
                        let _ = leg(&mut r, B, LegState::Active, None);
                    }
                    b
                }
            };
            let _ = r
                .worker(
                    None,
                    N::Withdraw(E::Fault(ims::client::Fault::WorkerCrash)),
                    None,
                )
                .unwrap();
            assert_eq!((r.state(a), r.state(b)), (Phase::Ended, Phase::Ended));
            assert!(!r.s.owns_ims() && r.s.active(&r.b).is_none());
            one_audio(&r);
        }
    }
}

#[test]
fn hanging_up_everything_takes_an_unwritten_draft_along() {
    for (mut r, _) in rigs() {
        let b = r.draft();
        let t = token(r.req(R::HangupAll).unwrap());
        assert_eq!(r.state(b), Phase::Ended);
        assert!(matches!(r.start(t), ims::Command::DropAll));
    }
}
