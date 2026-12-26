//! PerSim consumes the bound CALLS1 stream. No separate receiver or control
//! channel, no bus and no wall clock. All numbers and observations are synthetic.
mod support;

use a22x_telephony::{
    backend::{Action, Change, Direction, Start, MAX_OBJECTS},
    subscription::Selection,
};
use support::*;

const RING: &[u8] = &[2, 2, 3];
const END: &[u8] = &[2, 5, 3, 0, 0, 7, 4];
const NUMBER: &[u8] = &[2, 6, 2, 1, 0, 0, 7, 0, 5, 0, 4, 0, b'0', b'0', b'0', b'2'];
const DELAY: u64 = 700_000_000;

fn ring(r: &mut Rig, draft: Id, sequence: u64) -> (Id, cs::Intent) {
    r.b.drain().for_each(drop);
    let update = r.frame(sequence, RING).unwrap();
    assert_eq!(update.announce, [None, None]);
    assert!(update.automatic.is_none() && update.reply.is_none());
    let [Some(retired), Some(incoming)] = update.cs_transitions else {
        panic!("one terminal and one incoming transition expected")
    };
    assert_eq!(
        (retired.id, retired.before, retired.after),
        (draft, Some(Phase::Draft), Phase::Ended)
    );
    let id = incoming.id;
    assert_ne!(id, draft);
    assert_eq!((incoming.before, incoming.after), (None, Phase::Incoming));
    assert_eq!(
        r.b.drain().collect::<Vec<_>>(),
        [
            Change::State {
                id: draft,
                owner: TWO,
                old: State::Call(Phase::Draft, Reason::None),
                new: State::Call(Phase::Ended, Reason::Failed),
            },
            Change::Added {
                id,
                owner: TWO,
                direction: Direction::Incoming,
                state: State::Call(Phase::Incoming, Reason::Incoming),
            }
        ]
    );
    assert!(r.b.object(id).unwrap().number.is_empty());
    assert_eq!(r.s.list(&r.b, TWO).unwrap(), [draft, id]);
    assert_eq!(r.s.current_call(&r.b, TWO), Ok(Some(id)));
    assert_eq!(r.s.voice_lane(&r.b, id), Ok(TWO));
    assert!(r.s.list(&r.b, ONE).unwrap().is_empty());
    let Some(Intent::Cs(intent @ cs::Intent::Read(_))) = update.intent else {
        panic!("only an inventory read is permitted")
    };
    assert_eq!(r.s.check_cs(&r.b, r.now, &intent), Ok(()));
    assert_eq!(r.b.unresolved(), None);
    (id, intent)
}

#[test]
fn calls1_replaces_only_the_unsent_draft_and_announces_once_on_the_same_line() {
    for multi in [false, true] {
        for state in [LineState::Home, LineState::Roaming, LineState::Searching] {
            let mut r = Rig::with_groups(TWO, multi, false);
            let draft = r.draft();
            r.b.update_line(Line { owner: TWO, state }).unwrap();
            let (id, _) = ring(&mut r, draft, 1);
            assert_eq!(r.frame(1, RING).err(), Some(Error::Stale));
            let duplicate = r.frame(2, RING).unwrap();
            assert_eq!(duplicate.announce, [None, None]);
            assert!(
                duplicate.intent.is_none() && duplicate.cs_transitions.iter().all(Option::is_none)
            );
            assert_eq!(r.b.drain().count(), 0);
            let first = r.frame(3, NUMBER).unwrap();
            assert_eq!(first.announce, [Some(id), None]);
            assert_eq!(r.b.object(id).unwrap().number, "0002");
            assert_eq!(
                r.b.drain().collect::<Vec<_>>(),
                [Change::Number { owner: TWO, id }]
            );
            let second = r.frame(4, NUMBER).unwrap();
            assert_eq!(second.announce, [None, None]);
            r.now += DELAY;
            assert_eq!(r.event(Event::Tick).unwrap().announce, [None, None]);
            assert_eq!(r.req(R::Start(draft)).err(), Some(Error::WrongState));
            assert_eq!(r.state(id), Phase::Incoming);
            assert_eq!(r.b.unresolved(), None);
            assert_eq!(r.b.drain().count(), 0);
            let down = r.frame(5, END).unwrap();
            assert_eq!(down.announce, [None, None]);
            assert_eq!(r.state(id), Phase::Ended);
            assert_eq!(r.why(id), Reason::Ended);
            assert_eq!(r.s.current_call(&r.b, TWO), Ok(None));
            assert!(r.req(R::Delete(id)).unwrap().intent.is_none());
            assert!(r.req(R::Delete(draft)).unwrap().intent.is_none());
            assert!(r.s.list(&r.b, TWO).unwrap().is_empty());
        }
    }
}

#[test]
fn withdrawal_before_announcement_drops_the_old_timer_inventory_and_caller() {
    let mut r = Rig::new(TWO, false);
    let draft = r.draft();
    let (old, read) = ring(&mut r, draft, 10);
    r.now += DELAY - 1;
    assert_eq!(r.event(Event::Tick).unwrap().announce, [None, None]);
    assert_eq!(r.s.interrupt(TWO), None);
    let owner = Binding {
        generation: TWO.generation + 1,
        ..TWO
    };
    r.b.update_line(Line {
        owner,
        state: LineState::Searching,
    })
    .unwrap();
    r.s.seed(owner, 15).unwrap();
    r.s.registration(owner, false, false, false).unwrap();
    assert!(r.b.object(old).is_err() && r.b.object(draft).is_err());
    assert_eq!(r.s.check_cs(&r.b, r.now, &read), Err(Error::Stale));
    assert_eq!(r.frame(16, RING).err(), Some(Error::Stale));
    r.owner = owner;
    r.now += 1;
    let tick = r.event(Event::Tick).unwrap();
    assert_eq!(tick.announce, [None, None]);
    assert!(tick.intent.is_none());
    assert_eq!(r.frame(15, RING).err(), Some(Error::Stale));
    assert_eq!(r.frame(16, NUMBER).unwrap().announce, [None, None]);
    assert!(r.s.list(&r.b, owner).unwrap().is_empty());
    let id = r.frame(17, RING).unwrap().cs_transitions[0].unwrap().id;
    assert_ne!(id, old);
    assert_eq!(r.s.voice_lane(&r.b, id), Ok(owner));
    r.now += DELAY;
    assert_eq!(r.event(Event::Tick).unwrap().announce, [Some(id), None]);
    assert_eq!(r.event(Event::Tick).unwrap().announce, [None, None]);
    assert_eq!(r.frame(18, NUMBER).unwrap().announce, [None, None]);
    assert_eq!(r.b.object(id).unwrap().number, "0002");
    assert_eq!(r.b.unresolved(), None);
}

#[test]
fn stale_wrong_line_and_unconfirmed_indications_cannot_retire_a_draft() {
    for gate in [
        Gate {
            owns_bus_name: false,
            ..gate()
        },
        Gate {
            present: false,
            ..gate()
        },
        Gate {
            blocked: true,
            ..gate()
        },
        Gate {
            ims_owns_voice: true,
            ..gate()
        },
    ] {
        let mut r = Rig::new(TWO, false);
        let draft = r.draft();
        r.s.set_gate(gate);
        assert_eq!(r.frame(1, RING).err(), Some(Error::WrongState));
        assert_eq!(r.state(draft), Phase::Draft);
        assert_eq!(r.s.list(&r.b, TWO).unwrap(), [draft]);
    }
    let mut r = Rig::new(ONE, false);
    let first = r.draft();
    // Unclaimed, it would yield to the other line, see draft_yields.rs.
    let _ = r.b.begin(first, Action::Start, r.now).unwrap();
    r.owner = TWO;
    assert!(r.frame(1, RING).unwrap().intent.is_none());
    assert_eq!(r.s.current_call(&r.b, ONE), Ok(Some(first)));
    assert!(r.s.list(&r.b, TWO).unwrap().is_empty());
    let mut r = Rig::new(TWO, false);
    let id = r.draft();
    for (seq, bytes) in [(1, &[2, 2, 1][..]), (2, NUMBER), (3, END)] {
        let u = r.frame(seq, bytes).unwrap();
        assert!(u.intent.is_none() && u.announce.iter().all(Option::is_none));
        assert_eq!(r.state(id), Phase::Draft);
    }
    assert_eq!(r.frame(3, RING).err(), Some(Error::Stale));
    assert_eq!(r.state(id), Phase::Draft);
    assert_eq!(r.b.unresolved(), None);
}

#[test]
fn a_claimed_draft_and_an_ims_dialog_never_turn_into_a_second_cs_call() {
    let mut r = Rig::new(TWO, false);
    let draft = r.draft();
    let Start::Submit(claimed) = r.b.begin(draft, Action::Start, r.now).unwrap() else {
        panic!()
    };
    assert!(!r.s.pending(draft));
    let u = r.frame(1, RING).unwrap();
    assert!(u.intent.is_none() && u.announce.iter().all(Option::is_none));
    assert_eq!(r.b.unresolved(), Some(claimed));
    assert_eq!(r.state(draft), Phase::Draft);
    assert_eq!(r.s.list(&r.b, TWO).unwrap(), [draft]);
    for uncertain in [false, true] {
        let mut r = Rig::new(TWO, false);
        let id = r.draft();
        let t = ticket(r.req(R::Start(id)).unwrap());
        if uncertain {
            let _ = r
                .event(Event::Cs(cs::Event::Receipt {
                    ticket: t,
                    outcome: Outcome::Unknown,
                }))
                .unwrap();
        }
        let u = r.frame(1, RING).unwrap();
        assert!(u.intent.is_none() && u.announce.iter().all(Option::is_none));
        assert_eq!(r.b.unresolved(), Some(t));
        assert_eq!(r.s.list(&r.b, TWO).unwrap(), [id]);
        assert!(r.req(R::Start(id)).is_err());
        assert_eq!(r.b.unresolved(), Some(t));
    }
    let mut r = Rig::new(TWO, true);
    r.online();
    let id = r.incoming();
    for (seq, bytes) in [(1, RING), (2, NUMBER), (3, END)] {
        let u = r.frame(seq, bytes).unwrap();
        assert!(u.intent.is_none() && u.announce.iter().all(Option::is_none));
        assert_eq!(r.s.list(&r.b, TWO).unwrap(), [id]);
        assert!(r.s.current_calls(&r.b, TWO).unwrap().is_ims_call(id));
        assert_eq!(r.state(id), Phase::Incoming);
    }
    let _ = r.send(E::Ended("remote".into()));
    assert_eq!(r.state(id), Phase::Ended);
}

#[test]
fn exhausted_object_table_preserves_the_unclaimed_draft() {
    let mut r = Rig::new(TWO, false);
    // Messages can not fill it. Ended calls that nobody deleted still can.
    while r
        .b
        .draft_sms(ONE, "0002".into(), "x".into(), Default::default())
        .is_ok()
    {}
    r.b.drain().for_each(drop);
    while r.b.objects().count() < MAX_OBJECTS - 1 {
        let choice = Selection::Explicit(ONE.slot);
        let other = r.b.create_call(choice, "0003".into()).unwrap();
        r.b.refuse_draft(ONE, other).unwrap();
        r.b.drain().for_each(drop);
    }
    let id = r.draft();
    r.b.drain().for_each(drop);
    assert_eq!(r.frame(1, RING).err(), Some(Error::TooMany));
    assert_eq!(r.state(id), Phase::Draft);
    assert_eq!(r.b.drain().count(), 0);
    assert_eq!(r.b.unresolved(), None);
}
