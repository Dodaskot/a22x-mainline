//! D18 ims_event -> multi_observe / multi_finish, including ims_eof.
mod support;
use a22x_telephony::backend::Change;
use ims::client::{self, mm::Finish, Fault};
use support::*;

const EPOCH: u64 = 74;

fn group(owner: Binding) -> (Rig, Id) {
    let mut r = Rig::new(owner, true);
    r.epoch = Some(EPOCH);
    let active = r.group();
    (r, active)
}

fn leg(key: LegKey, state: LegState, detail: &str) -> N {
    N::Voice(E::Leg {
        key,
        state,
        detail: Some(detail.into()),
    })
}

fn loss(r: &mut Rig) -> Update<'static> {
    r.notice(N::Withdraw(E::Fault(Fault::WorkerCrash)), None)
        .unwrap()
}

fn published(r: &mut Rig) -> Vec<(Id, Reason)> {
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
fn confirmed_busy_precedes_failure_of_the_remaining_held_leg() {
    for owner in [ONE, TWO] {
        for done_before_loss in [true, false] {
            let (mut r, held) = group(owner);
            let hold = token(r.req(R::SetHeld(held, true)).unwrap());
            let _ = r.write(hold);
            let manual = leg(A, LegState::Held, "manual");
            let _ = r.worker(Some(held), manual, Some(hold.serial)).unwrap();
            assert_eq!(r.state(held), Phase::Held);
            let waiting = r.waiting();
            let release = token(r.req(R::Hangup(waiting)).unwrap());
            let _ = r.write(release);
            let queued = token(r.req(R::HangupAll).unwrap());
            r.b.drain().for_each(drop);
            let offline = N::Withdraw(E::Unregistered(client::Reason::Expired));
            let _ = r.notice(offline, None).unwrap();
            let busy = || leg(B, LegState::Ended, "busy");
            assert_eq!(
                r.worker(Some(waiting), busy(), Some(queued.serial)).err(),
                Some(Error::Stale)
            );
            let u = r
                .worker(Some(waiting), busy(), Some(release.serial))
                .unwrap();
            assert!(u.intent.is_none() && u.reply.is_none() && u.candidate.is_none());
            let proof = MmFinish {
                binding: owner,
                id: waiting,
                worker_epoch: EPOCH,
                key: Some(B),
                serial: Some(release.serial),
                finish: Finish::Declined,
            };
            assert_eq!(u.mm_finish, Some(proof));
            assert_eq!(r.s.group_command_target(queued, EPOCH), Err(Error::Stale));
            if done_before_loss {
                let done = r.worker(Some(held), N::Voice(E::MultiDone), None).unwrap();
                assert!(done.audio_changed && done.reply.is_none());
            }
            let lost = loss(&mut r);
            assert_eq!(lost.audio_changed, !done_before_loss);
            assert_eq!(
                lost.reply,
                Some(cs::Reply {
                    binding: owner,
                    serial: queued.serial,
                    result: Err(Error::Rejected),
                })
            );
            assert!(lost.intent.is_none() && lost.mm_finish.is_none());
            assert_eq!(r.s.deadline(), None);
            assert!(!r.s.owns_ims());
            assert!(r.s.take_ims(&r.b, queued, r.now).is_err());
            assert_eq!(
                r.worker(Some(waiting), busy(), Some(release.serial)).err(),
                Some(Error::Stale)
            );
            let view = r.s.view(&r.b, owner, waiting).unwrap();
            assert_eq!(view.mm_finish, Some(proof));
            assert_eq!(view.reason, Reason::Declined);
            assert_eq!(
                published(&mut r),
                [(waiting, Reason::Declined), (held, Reason::Failed)]
            );
        }
    }
}

#[test]
fn queued_hold_cannot_mask_a_worker_terminal_or_authorize_a_write() {
    for owner in [ONE, TWO] {
        for (detail, finish) in [
            ("remote", Finish::Ended),
            ("declined", Finish::Ended),
            ("failed-media", Finish::Failed),
        ] {
            let (mut r, id) = group(owner);
            let t = token(r.req(R::SetHeld(id, true)).unwrap());
            let event = leg(A, LegState::Ended, detail);
            let u = r.worker(Some(id), event, None).unwrap();
            assert_eq!(u.mm_finish.unwrap().finish, finish);
            assert!(u.reply.is_none() && u.intent.is_none());
            assert_eq!(r.s.deadline(), Some((t.deadline_ns, owner)));
            assert!(r.s.take_ims(&r.b, t, r.now).is_err());
            let lost = loss(&mut r);
            assert_eq!(lost.reply.unwrap().result, Err(Error::Rejected));
            let view = r.s.view(&r.b, owner, id).unwrap();
            assert_eq!(view.reason as u32, finish.reason());
            assert_eq!(published(&mut r), [(id, view.reason)]);
        }
    }
}

#[test]
fn late_hold_receipt_after_worker_loss_never_supplies_a_second_result() {
    for owner in [ONE, TWO] {
        for result in [Outcome::Confirmed, Outcome::Rejected] {
            let (mut r, id) = group(owner);
            let t = token(r.req(R::SetHeld(id, true)).unwrap());
            let _ = r.start(t);
            let lost = loss(&mut r);
            assert_eq!(lost.reply.unwrap().result, Err(Error::Timeout));
            assert_eq!(r.s.uncertain(), Some(t));
            assert!(r.s.take_ims(&r.b, t, r.now).is_err());
            assert_eq!(published(&mut r), [(id, Reason::Failed)]);
            let late = r.finish(t, result);
            assert!(late.reply.is_none() && late.intent.is_none() && late.mm_finish.is_none());
            assert_eq!(r.s.uncertain(), None);
            assert_eq!(r.s.view(&r.b, owner, id).unwrap().reason, Reason::Failed);
            assert!(r.b.drain().next().is_none());
        }
    }
}
