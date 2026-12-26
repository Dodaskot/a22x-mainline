//! A Start that was refused before it reached the worker. In memory only.
mod support;
use std::cell::Cell;
use support::*;

/// One attempt. `refuse` stops it before the pipe, as an expired line sample
/// does; `pipe` counts what the worker could have seen.
fn attempt(
    r: &mut Rig,
    id: Id,
    refuse: Option<Error>,
    unsent: bool,
    pipe: &Cell<u32>,
) -> Result<Update<'static>, Error> {
    let t = token(r.req(R::Start(id)).unwrap());
    let asked = Cell::new(false);
    let at = r.now;
    let u = r.s.dispatch_ims_kept(
        &mut r.b,
        t,
        r.now,
        || Ok(at),
        || {
            asked.set(true);
            unsent
        },
        |binding, serial, command| {
            assert!(matches!(command, ims::Command::Dial("+5555")));
            if let Some(error) = refuse {
                return Err(error);
            }
            pipe.set(pipe.get() + 1);
            Ok(ims::Receipt {
                key: ims::Key {
                    binding,
                    serial: serial + 100,
                },
                serial: Some(serial),
                delivery: ims::Delivery::Written,
            })
        },
    );
    assert_eq!(asked.get(), refuse.is_some(), "only after a refusal");
    u
}

fn goes_out_once(owner: Binding) {
    for error in [Error::Timeout, Error::InProgress, Error::Stale] {
        let mut r = Rig::new(owner, false);
        r.online();
        let id = r.draft();
        r.b.drain().for_each(drop);
        let pipe = Cell::new(0);
        for _ in 0..3 {
            r.now += 1;
            assert_eq!(
                attempt(&mut r, id, Some(error), true, &pipe).err(),
                Some(error)
            );
            assert_eq!((r.state(id), r.why(id)), (Phase::Draft, Reason::None));
            assert!(!r.s.pending(id) && !r.s.action_pending(id));
            assert!(!r.s.owns_ims() && r.b.unresolved().is_none());
            assert_eq!(r.s.deadline_ns(), None);
            assert_eq!(r.b.drain().count(), 0, "nobody hears of it");
        }
        r.now += 1;
        let u = attempt(&mut r, id, None, true, &pipe).unwrap();
        assert_eq!(u.reply.unwrap().result, Ok(()));
        assert_eq!((r.state(id), pipe.get()), (Phase::Dialing, 1));
        // The same request again is no second INVITE.
        assert!(r.req(R::Start(id)).unwrap().intent.is_none());
        assert_eq!(pipe.get(), 1);
    }
}

#[test]
fn a_start_refused_before_the_pipe_on_sim1_goes_out_once_with_the_next_attempt() {
    goes_out_once(ONE);
}

#[test]
fn a_start_refused_before_the_pipe_on_sim2_goes_out_once_with_the_next_attempt() {
    goes_out_once(TWO);
}

#[test]
fn a_draft_given_back_can_be_ended_or_overtaken_like_a_new_one() {
    for owner in [ONE, TWO] {
        for caller in [false, true] {
            let mut r = Rig::new(owner, false);
            r.online();
            let id = r.draft();
            let pipe = Cell::new(0);
            let _ = attempt(&mut r, id, Some(Error::Timeout), true, &pipe).err();
            if caller {
                r.incoming();
                assert_eq!(r.why(id), Reason::Failed);
            } else {
                assert!(r.req(R::Hangup(id)).unwrap().intent.is_none());
                assert_eq!(r.why(id), Reason::Ended);
            }
            assert_eq!((r.state(id), pipe.get()), (Phase::Ended, 0));
            assert!(r.req(R::Start(id)).is_err());
        }
    }
}

#[test]
fn without_the_proof_a_refusal_still_ends_the_call() {
    for owner in [ONE, TWO] {
        let mut r = Rig::new(owner, false);
        r.online();
        let id = r.draft();
        let pipe = Cell::new(0);
        let u = attempt(&mut r, id, Some(Error::Timeout), false, &pipe).unwrap();
        assert_eq!(u.reply.unwrap().result, Err(Error::Timeout));
        assert_eq!((r.state(id), r.why(id)), (Phase::Ended, Reason::Failed));
        assert_eq!(pipe.get(), 0);
    }
}

#[test]
fn a_ticket_that_was_used_or_disputed_is_never_taken_back() {
    use a22x_telephony::backend::{Action, Start};
    for owner in [ONE, TWO] {
        for outcome in [Outcome::Confirmed, Outcome::Unknown] {
            let mut r = Rig::new(owner, false);
            let id = r.draft();
            let Start::Submit(t) = r.b.begin(id, Action::Start, r.now).unwrap() else {
                panic!("a new draft");
            };
            let _ = r.b.finish(t, outcome, r.now);
            let before = (r.state(id), r.b.unresolved());
            assert_eq!(r.b.withdraw_start(t), Err(Error::Stale));
            assert_eq!((r.state(id), r.b.unresolved()), before);
        }
    }
}
