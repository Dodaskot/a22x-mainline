//! An unsent draft has no physical voice leg. Play only in-memory CS events.
mod support;
use a22x_telephony::backend::{Action, Change, Start};
use support::*;

const RING: &[u8] = &[2, 2, 3];
const INCOMING: &[u8] = &[2, 6, 2, 1, 0, 0, 7, 2, 5, 0, 0, 0];

#[test]
fn same_line_ring_retires_only_the_local_draft_and_announces_once() {
    for (owner, other) in [(ONE, TWO), (TWO, ONE)] {
        for multi in [false, true] {
            for state in [LineState::Home, LineState::Roaming] {
                let mut r = Rig::with_groups(owner, multi, false);
                let draft = r.draft();
                r.b.update_line(Line { owner, state }).unwrap();
                r.b.drain().for_each(drop);
                let u = r.frame(4, RING).unwrap();
                let [Some(old), Some(new)] = u.cs_transitions else {
                    panic!("expected draft retirement and incoming call");
                };
                assert_eq!(
                    (old.id, old.before, old.after),
                    (draft, Some(Phase::Draft), Phase::Ended)
                );
                assert_eq!((new.before, new.after), (None, Phase::Incoming));
                assert_ne!(new.id, draft);
                assert_eq!(r.why(draft), Reason::Failed);
                let mut changes = r.b.drain();
                assert!(
                    matches!(changes.next(), Some(Change::State { id, owner: line, .. }) if id == draft && line == owner)
                );
                assert!(
                    matches!(changes.next(), Some(Change::Added { id, owner: line, .. }) if id == new.id && line == owner)
                );
                assert!(changes.next().is_none());
                drop(changes);
                let Some(Intent::Cs(intent @ cs::Intent::Read(_))) = u.intent else {
                    panic!("only inventory may be requested");
                };
                assert_eq!(r.s.check_cs(&r.b, r.now, &intent), Ok(()));
                assert_eq!(r.s.current_call(&r.b, owner), Ok(Some(new.id)));
                assert!(r.s.list(&r.b, other).unwrap().is_empty());
                assert_eq!(r.frame(4, RING).err(), Some(Error::Stale));
                assert!(r.frame(5, RING).unwrap().intent.is_none());
                assert_eq!(r.frame(6, INCOMING).unwrap().announce, [Some(new.id), None]);
                assert_eq!(r.frame(7, INCOMING).unwrap().announce, [None; 2]);
                assert_eq!(r.req(R::Start(draft)).err(), Some(Error::WrongState));
                assert_eq!(r.state(new.id), Phase::Incoming);
                assert_eq!(r.b.unresolved(), None);
            }
        }
    }
}

#[test]
fn foreign_ring_never_takes_a_claimed_draft_nor_an_unregistered_one_any() {
    for multi in [false, true] {
        let mut r = Rig::with_groups(ONE, multi, false);
        let draft = r.draft();
        // A ring of the other line ends only an unclaimed draft, see
        // draft_yields.rs.
        {
            let mut r = Rig::with_groups(ONE, multi, false);
            let claimed = r.draft();
            let _ = r.b.begin(claimed, Action::Start, r.now).unwrap();
            r.owner = TWO;
            assert!(r.frame(1, RING).unwrap().intent.is_none());
            assert_eq!(r.state(claimed), Phase::Draft);
        }
        r.b.update_line(Line {
            owner: ONE,
            state: LineState::Searching,
        })
        .unwrap();
        r.b.drain().for_each(drop);
        assert!(r.frame(2, RING).unwrap().intent.is_none());
        assert_eq!(r.state(draft), Phase::Draft);
        assert_eq!(r.b.drain().count(), 0);
        r.b.update_line(Line {
            owner: ONE,
            state: LineState::Home,
        })
        .unwrap();
        let Start::Submit(t) = r.b.begin(draft, Action::Start, r.now).unwrap() else {
            panic!("draft already consumed");
        };
        let u = r.frame(3, RING).unwrap();
        assert!(u.intent.is_none() && u.cs_transitions == [None; 2]);
        assert_eq!(r.b.unresolved(), Some(t));
        assert_eq!(r.state(draft), Phase::Draft);
    }
}

#[test]
fn a_new_transport_frame_cannot_reuse_an_old_backend_sequence_to_end_a_draft() {
    for owner in [TWO, ONE] {
        let mut r = Rig::new(owner, false);
        // An older call has raised the shared IMS/CS inbound floor.
        let prior = r.b.incoming(owner, 1, String::new(), None).unwrap();
        r.b.call_observed(owner, prior, Phase::Ended, Reason::Ended)
            .unwrap();
        let draft = r.draft();
        r.b.drain().for_each(drop);
        assert_eq!(r.frame(4, RING).err(), Some(Error::Stale));
        assert_eq!(r.state(draft), Phase::Draft);
        assert_eq!(r.b.drain().count(), 0);
        assert!(r.frame(5, RING).unwrap().cs_transitions[1].is_some());
        assert_eq!(r.state(draft), Phase::Ended);
    }
}

#[test]
fn an_ims_ring_must_also_clear_the_shared_floor_before_retiring_a_draft() {
    for owner in [ONE, TWO] {
        let mut r = Rig::new(owner, false);
        r.online();
        let prior = r.b.incoming(owner, 1, String::new(), None).unwrap();
        r.b.call_observed(owner, prior, Phase::Ended, Reason::Ended)
            .unwrap();
        let draft = r.draft();
        r.b.drain().for_each(drop);
        assert_eq!(
            r.notice(N::Voice(E::Incoming(None)), None).err(),
            Some(Error::Stale)
        );
        assert_eq!(r.state(draft), Phase::Draft);
        assert_eq!(r.b.drain().count(), 0);
        assert!(r.b.unresolved().is_none());
    }
}
