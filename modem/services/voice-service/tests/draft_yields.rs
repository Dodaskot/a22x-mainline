//! A caller on one SIM while the other has a call that was never dialed.
//! In-memory events only.
mod support;
use a22x_telephony::backend::{Action, Change, Direction, Start};
use support::*;

const EPOCH: u64 = 79;
const RING: &[u8] = &[2, 2, 3];
const ROW: &[u8] = &[2, 6, 2, 1, 0, 0, 7, 2, 5, 0, 0, 0];

/// `draft` has an outgoing call without a command, `line` hears the ring.
fn bench(line: Binding, draft: Binding, worker: bool) -> (Rig, Id) {
    let mut r = Rig::new(line, false);
    if worker {
        r.epoch = Some(EPOCH);
        r.online();
    }
    r.owner = draft;
    let id = r.draft();
    r.owner = line;
    r.b.drain().for_each(drop);
    (r, id)
}

fn ring(r: &mut Rig, worker: bool) -> Update<'static> {
    if worker {
        r.worker(None, N::Voice(E::Incoming(None)), None).unwrap()
    } else {
        r.frame(1, RING).unwrap()
    }
}

fn announced(r: &mut Rig, mut first: Update<'static>, worker: bool) -> Id {
    if worker {
        let owner = r.owner;
        r.s.take_worker_announcement(&r.b, owner, EPOCH, &mut first)
            .unwrap()
            .unwrap()
    } else {
        r.frame(2, ROW).unwrap().announce[0].unwrap()
    }
}

/// `line` is called, on its own draft and on that of the other SIM.
fn draft_yields(line: Binding, peer: Binding, worker: bool) {
    for other in [line, peer] {
        let (mut r, draft) = bench(line, other, worker);
        let u = ring(&mut r, worker);
        assert_eq!(u.automatic, None, "nobody hears a busy tone");
        assert!(u.missed.is_none() && u.peer_collision.is_none());
        assert_eq!(
            (r.state(draft), r.why(draft)),
            (Phase::Ended, Reason::Failed)
        );
        let changes: Vec<_> = r.b.drain().collect();
        let [Change::State { id: old, owner, .. }, Change::Added {
            id,
            owner: called,
            direction: Direction::Incoming,
            ..
        }] = changes[..]
        else {
            panic!("first the draft ends, then the caller appears: {changes:?}");
        };
        assert_eq!((old, owner, called), (draft, other, line));
        assert_eq!(announced(&mut r, u, worker), id);
        assert_eq!(r.s.current_call(&r.b, line), Ok(Some(id)));
        assert_eq!(r.state(id), Phase::Incoming);
        // The audio of the draft's line belongs to the caller's now.
        let rows = r.s.audio_roster(&r.b).unwrap();
        assert_eq!((rows.owner, rows.calls().list.len()), (Some(line), 1));
        // A Start that was on its way finds nothing to dial.
        r.owner = other;
        assert_eq!(r.req(R::Start(draft)).err(), Some(Error::WrongState));
        assert_eq!(r.b.unresolved(), None);
        r.owner = line;
        assert_eq!(r.state(id), Phase::Incoming);
        assert!(r.req(R::Answer(id)).unwrap().intent.is_some());
    }
}

#[test]
fn an_untouched_draft_yields_to_a_circuit_caller_on_sim1() {
    draft_yields(ONE, TWO, false);
}

#[test]
fn an_untouched_draft_yields_to_a_circuit_caller_on_sim2() {
    draft_yields(TWO, ONE, false);
}

#[test]
fn an_untouched_draft_yields_to_an_ims_caller_on_sim1() {
    draft_yields(ONE, TWO, true);
}

#[test]
fn an_untouched_draft_yields_to_an_ims_caller_on_sim2() {
    draft_yields(TWO, ONE, true);
}

#[test]
fn a_start_that_was_accepted_first_keeps_the_conversation() {
    for worker in [false, true] {
        for (line, other) in [(ONE, TWO), (TWO, ONE)] {
            for uncertain in [false, true] {
                let (mut r, draft) = bench(line, other, worker);
                let Start::Submit(t) = r.b.begin(draft, Action::Start, r.now).unwrap() else {
                    panic!("the draft was not free");
                };
                if uncertain {
                    let _ = r.b.finish(t, Outcome::Unknown, r.now);
                }
                let before = (r.state(draft), r.b.unresolved());
                r.b.drain().for_each(drop);
                let u = ring(&mut r, worker);
                assert_eq!(u.automatic, worker.then_some(Automatic::Busy));
                assert!(u.announce == [None; 2] && u.intent.is_none());
                assert_eq!((r.state(draft), r.b.unresolved()), before);
                assert_eq!(r.b.drain().count(), 0);
            }
        }
    }
}

#[test]
fn only_a_ring_that_can_be_shown_ends_a_draft() {
    for (line, other) in [(ONE, TWO), (TWO, ONE)] {
        for case in ["inventory", "blocked", "away"] {
            // A circuit ring reaches SIM2 in its short Searching state, too.
            if (case, line) == ("away", TWO) {
                continue;
            }
            let (mut r, draft) = bench(line, other, false);
            let mut bytes = RING;
            match case {
                "inventory" => bytes = ROW,
                "blocked" => r.s.set_gate(Gate {
                    blocked: true,
                    ..gate()
                }),
                _ => {
                    r.b.update_line(Line {
                        owner: line,
                        state: LineState::Searching,
                    })
                    .unwrap()
                }
            }
            r.b.drain().for_each(drop);
            let _ = r.frame(1, bytes);
            assert_eq!(r.state(draft), Phase::Draft, "{case}");
            assert_eq!(r.b.drain().count(), 0);
        }
    }
}
