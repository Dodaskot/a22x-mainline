//! The timer takes its line from the operation even without a call path.
mod support;
use support::*;

fn enable(r: &mut Rig) -> Token {
    let update = r.notice(N::Publish(E::Ready), None).unwrap();
    assert_eq!(update.automatic, Some(Automatic::EnableMulti));
    token(r.req(Request::Automatic(Automatic::EnableMulti)).unwrap())
}

fn tick(r: &mut Rig, at: u64, owner: Binding) -> Update<'static> {
    let deadline = r.s.deadline().unwrap();
    assert_eq!(deadline, (at, owner));
    assert_eq!(r.s.deadline_ns(), Some(at));
    (r.now, r.owner) = deadline;
    r.event(Event::Tick).unwrap()
}

#[test]
fn hidden_worker_operation_ignores_an_older_draft_on_the_peer() {
    for (owner, peer) in [(ONE, TWO), (TWO, ONE)] {
        for older in [false, true] {
            let mut r = Rig::new(peer, true);
            let draft = older.then(|| r.draft());
            r.owner = owner;
            let t = enable(&mut r);
            assert!(r.s.list(&r.b, owner).unwrap().is_empty());
            assert!(matches!(r.start(t), ims::Command::EnableMulti));
            let u = tick(&mut r, t.deadline_ns, owner);
            let reply = u.reply.unwrap();
            assert_eq!((reply.binding, reply.serial), (owner, t.serial));
            assert_eq!(reply.result, Err(Error::Timeout));
            assert_eq!(r.s.uncertain(), Some(t));
            assert_eq!(r.s.deadline(), None);
            assert_eq!(r.s.deadline_ns(), None);
            assert!(r.s.take_ims(&r.b, t, r.now).is_err());
            if let Some(id) = draft {
                assert_eq!(r.state(id), Phase::Draft);
            }
        }
    }
}

#[test]
fn cs_ticket_and_ims_answer_keep_their_owner_until_spent() {
    for owner in [ONE, TWO] {
        let mut r = Rig::new(owner, false);
        let id = r.draft();
        let cs = ticket(r.req(R::Start(id)).unwrap());
        assert_eq!(r.s.cs().deadline(), Some((cs.deadline(), owner)));
        assert_eq!(r.s.cs().deadline_ns(), Some(cs.deadline()));
        let u = tick(&mut r, cs.deadline(), owner);
        assert_eq!(u.reply.unwrap().result, Err(Error::Timeout));
        assert_eq!(r.s.cs().uncertain(), Some(cs));
        assert_eq!(r.s.deadline(), None);

        let mut r = Rig::new(owner, false);
        r.online();
        let incoming = r.incoming();
        let t = token(r.req(R::Answer(incoming)).unwrap());
        let _ = r.write(t);
        let u = tick(&mut r, t.deadline_ns, owner);
        assert!(u.intent.is_none() && u.reply.is_none());
        assert_eq!(r.s.uncertain(), Some(t));
        assert_eq!(r.s.deadline(), None);
    }
}

#[test]
fn tied_deadlines_retire_the_worker_then_announce_and_track_inventory() {
    const ANNOUNCE: u64 = 700_000_000;
    for (worker, line) in [(ONE, TWO), (TWO, ONE)] {
        let mut r = Rig::new(worker, true);
        let t = enable(&mut r);
        r.owner = line;
        let ring = t.deadline_ns - ANNOUNCE;
        r.now = ring;
        let u = r.frame(1, &[2, 2, 3]).unwrap();
        let id = u.cs_transitions[0].unwrap().id;
        assert_eq!(r.s.cs().deadline(), Some((t.deadline_ns, line)));
        let expired = tick(&mut r, t.deadline_ns, worker);
        assert_eq!(expired.reply.unwrap().binding, worker);
        assert_eq!(expired.announce, [None, None]);
        let call = tick(&mut r, t.deadline_ns, line);
        assert_eq!(call.announce, [Some(id), None]);
        let inventory = ring + a22x_telephony::backend::CS_LIST_NS;
        assert_eq!(r.s.deadline(), Some((inventory, line)));
        assert_eq!(r.s.cs().deadline_ns(), Some(inventory));
        assert_eq!(r.s.interrupt(line), None);
        assert_eq!(r.s.deadline(), None);
    }
}
