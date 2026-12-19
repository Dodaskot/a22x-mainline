use a22x_voice_service::ims::client::{Fault, MultiAction};
mod support;
use support::*;

#[test]
fn new_legs_require_active_primary_and_fresh_worker_keys() {
    let mut r = Rig::new(TWO, true);
    r.online();
    let (a, dial) = r.dial();
    let _ = r.leg(A, LegState::Active, None);
    assert!(!r.s.can_hold(&r.b, a));
    let _ = r.out(dial, CallEvent::Active);
    let _ = r.leg(A, LegState::Active, None);
    assert!(r.s.can_hold(&r.b, a));
    for key in [A, LegKey { serial: 51, ..A }, LegKey { serial: 49, ..B }] {
        assert_eq!(r.leg(key, LegState::Waiting, None).announce[0], None);
    }
    let b = r.waiting();
    assert_eq!(r.b.object(b).unwrap().owner, TWO);
    assert_eq!(r.b.object(b).unwrap().number, "+555");
    assert_eq!(r.state(b), Phase::Waiting);
    assert_eq!(r.s.list(&r.b, TWO).unwrap(), [a, b]);
    assert!(r.s.list(&r.b, ONE).unwrap().is_empty());
    assert!(!r.s.can_hold(&r.b, a));
    assert!(r.req(R::SetHeld(a, true)).is_err());
    let _ = r.leg(B, LegState::Active, None);
    assert_eq!(r.state(b), Phase::Waiting);
    let _ = r.leg(B, LegState::Ended, None);
    assert!(r.leg(B, LegState::Waiting, None).announce[0].is_none());
    let c = r
        .leg(
            LegKey { serial: 52, ..B },
            LegState::Waiting,
            Some("invalid"),
        )
        .announce[0]
        .unwrap();
    assert!(r.b.object(c).unwrap().number.is_empty());
    let _ = r.leg(B, LegState::Ended, None);
    assert_eq!(r.state(c), Phase::Waiting);
}

#[test]
fn waiting_then_switch_hold_and_manual_resume() {
    let mut r = Rig::new(ONE, true);
    let a = r.group();
    let b = r.waiting();
    let t = token(r.req(R::Answer(b)).unwrap());
    assert_eq!(
        t.operation,
        Operation::Multi {
            action: MultiAction::Accept,
            key: B
        }
    );
    let u = r.write(t);
    assert_eq!(u.cancel_tones, Some(a));
    assert!(r.s.switching());
    assert_eq!(
        r.s.audio_snapshot(&r.b).unwrap().calls().multi_pending,
        Some(b)
    );
    let _ = r.leg(A, LegState::Held, None);
    assert_eq!(
        r.s.audio_snapshot(&r.b).unwrap().calls().volte_path,
        Some(b)
    );
    let _ = r.leg(B, LegState::Active, None);
    assert_eq!(r.s.active(&r.b), Some((ONE, b)));
    assert!(r.s.can_hold(&r.b, a) && r.s.can_hold(&r.b, b));
    assert!(r.req(R::SetHeld(a, true)).unwrap().intent.is_none());
    let t = token(r.req(R::SetHeld(b, true)).unwrap());
    assert_eq!(
        t.operation,
        Operation::Multi {
            action: MultiAction::Accept,
            key: A
        }
    );
    let _ = r.write(t);
    let _ = r.leg(A, LegState::Failed, None);
    assert!(!r.s.switching());
    let _ = r.leg(B, LegState::Ended, Some("failed-remote"));
    assert_eq!(r.why(b), Reason::Failed);
    assert!(r.s.switching());
    let _ = r.leg(A, LegState::Active, None);
    let t = token(r.req(R::SetHeld(a, true)).unwrap());
    assert_eq!(
        t.operation,
        Operation::Multi {
            action: MultiAction::Hold,
            key: A
        }
    );
    let _ = r.write(t);
    let _ = r.leg(A, LegState::Held, Some("manual"));
    assert!(!r.s.switching());
    assert!(r.s.can_hold(&r.b, a));
    let t = token(r.req(R::SetHeld(a, false)).unwrap());
    assert_eq!(
        t.operation,
        Operation::Multi {
            action: MultiAction::Accept,
            key: A
        }
    );
    let _ = r.write(t);
    let _ = r.leg(A, LegState::Active, None);
    assert_eq!(r.s.active(&r.b), Some((ONE, a)));
}

#[test]
fn accepted_drop_hides_object_until_termination_and_drain() {
    let mut r = Rig::new(TWO, true);
    let a = r.group();
    let b = r.waiting();
    let t = token(r.req(R::Delete(b)).unwrap());
    assert_eq!(
        t.operation,
        Operation::Multi {
            action: MultiAction::Drop,
            key: B
        }
    );
    assert!(r.s.visible(&r.b, TWO, b));
    assert_eq!(r.write(t).hidden, Some(b));
    assert!(!r.s.visible(&r.b, TWO, b));
    assert!(r.b.object(b).is_ok());
    assert_eq!(r.s.list(&r.b, TWO).unwrap(), [a]);
    assert_eq!(r.s.audio_snapshot(&r.b).unwrap().calls().list.len(), 1);
    let _ = r.leg(B, LegState::Ended, None);
    assert!(r.b.object(b).is_err());
    let t = token(r.req(R::HangupAll).unwrap());
    assert_eq!(t.operation, Operation::DropAll);
    let _ = r.write(t);
    assert!(r.s.closing());
    assert!(r.req(R::HangupAll).unwrap().intent.is_none());
    let _ = r.leg(A, LegState::Ended, None);
    assert!(r.s.owns_ims());
    assert!(r.req(R::Create("55")).is_err());
    let _ = r.send(E::MultiDone);
    assert!(!r.s.owns_ims());
    assert_ne!(a, r.draft());
}

#[test]
fn busy_is_attributed_to_the_other_worker_only() {
    let mut r = Rig::new(TWO, false);
    r.online();
    let a = r.active();
    r.owner = ONE;
    r.online();
    assert_eq!(r.send(E::Incoming(None)).automatic, Some(Automatic::Busy));
    assert!(r.send(E::Incoming(None)).automatic.is_none());
    let t = token(r.req(Request::Automatic(Automatic::Busy)).unwrap());
    assert!(matches!(r.start(t), ims::Command::Busy));
    let _ = r.finish(t, Outcome::Confirmed);
    let _ = r.send(E::Ended("busy".into()));
    assert_eq!(r.s.active(&r.b), Some((TWO, a)));
    assert!(r.s.list(&r.b, ONE).unwrap().is_empty());
    assert!(r.req(R::HangupAll).unwrap().intent.is_none());
}

#[test]
fn recheck_audio_and_pending_result_before_multi_write() {
    let mut r = Rig::new(ONE, true);
    let a = r.group();
    let b = r.waiting();
    let t = token(r.req(R::HangupAndAccept).unwrap());
    assert!(r.s.action_pending(a) && r.s.action_pending(b));
    r.s.set_gate(Gate {
        local_audio_ready: false,
        ..gate()
    });
    assert!(r.s.take_ims(&r.b, t, r.now).is_err());
    let _ = r.finish(t, Outcome::Rejected);
    assert!(!r.s.action_pending(a) && !r.s.action_pending(b));
    assert!(!r.s.switching());
    r.s.set_gate(gate());
    let t = token(r.req(R::HoldAndAccept).unwrap());
    let _ = r.start(t);
    let u = r.finish(t, Outcome::Unknown);
    assert!(r.s.action_pending(a) && r.s.action_pending(b));
    assert_eq!(u.reply.unwrap().result, Err(Error::Timeout));
    assert!(r.req(R::Answer(b)).is_err());
    assert!(r.req(R::HangupAll).is_err());
    let _ = r.leg(B, LegState::Ended, None);
    assert!(r.s.action_pending(a) && r.s.action_pending(b));
    let _ = r.finish(t, Outcome::Confirmed);
    assert!(!r.s.action_pending(a) && !r.s.action_pending(b));
    assert!(!r.s.switching());
    assert_eq!(r.s.active(&r.b), Some((ONE, a)));
    let _ = r
        .notice(N::Withdraw(E::Fault(Fault::WorkerCrash)), None)
        .unwrap();
    assert!(!r.s.owns_ims());
    assert_eq!(r.why(a), Reason::Failed);
}
