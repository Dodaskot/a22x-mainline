//! D18 W23. Searching never grants a general right to originate or answer.
mod support;
use a22x_telephony::backend::{Action, CS_LIST_NS};
use support::*;

fn radio(r: &mut Rig, state: LineState) {
    r.b.update_line(Line {
        owner: r.line,
        state,
    })
    .unwrap();
    r.s.registration(r.line, state.registered(), false).unwrap();
}

fn ringing() -> (Rig, Id) {
    let mut r = Rig::new(Slot::Two, false);
    radio(&mut r, LineState::Searching);
    let (id, _) = r.ring();
    assert_eq!(r.phase(id), Phase::Incoming);
    assert!(r.b.object(id).unwrap().number.is_empty());
    assert!(r.b.unresolved().is_none());
    (r, id)
}

fn confirmed() -> (Rig, Id) {
    let (mut r, id) = ringing();
    r.now = 700 * MS;
    let tick = r.event(Event::Tick).unwrap();
    assert_eq!(tick.announce, [Some(id), None]);
    assert!(tick.intent.is_none());
    let applied = r.list(&[row(7, 0, 5, b"")]).unwrap();
    assert!(applied.roster_applied);
    assert_eq!(applied.announce, [None; 2]);
    assert!(applied.intent.is_none());
    assert!(r.b.unresolved().is_none());
    (r, id)
}

#[test]
fn searching_is_not_a_route_or_a_generic_answer() {
    let mut r = Rig::new(Slot::Two, false);
    radio(&mut r, LineState::Searching);
    assert_eq!(r.request(Request::Create("00008")), Err(Error::WrongState));
    assert_eq!(
        r.b.incoming(r.line, 1, String::new(), None),
        Err(Error::WrongState)
    );
    let (id, _) = r.ring();
    assert_eq!(r.request(Request::Answer(id)), Err(Error::WrongState));
    assert_eq!(r.request(Request::Start(id)), Err(Error::WrongState));
    assert!(r.b.incoming_cs(r.line, 1).is_err());
    assert!(r.b.unresolved().is_none());
    let applied = r.list(&[row(7, 0, 5, b"00008")]).unwrap();
    assert_eq!(applied.announce, [Some(id), None]);
    assert_eq!(r.b.object(id).unwrap().number, "00008");
    assert_eq!(r.b.begin(id, Action::Answer, r.now), Err(Error::WrongState));
    assert!(r.b.unresolved().is_none());
    assert_eq!(r.request(Request::Create("00009")), Err(Error::InProgress));
    r.line = owner(Slot::One);
    assert!(r.request(Request::Answer(id)).is_err());
    assert!(r.b.unresolved().is_none());
    r.line = owner(Slot::Two);
    let t = ticket(r.request(Request::Answer(id)).unwrap());
    assert_eq!(
        (t.owner(), t.object(), t.action()),
        (r.line, id, Action::Answer)
    );
}

#[test]
fn registered_answer_keeps_the_existing_rule_and_sim1_searching_does_not_change() {
    for slot in Slot::ALL {
        for state in [LineState::Home, LineState::Roaming] {
            let mut r = Rig::new(slot, false);
            radio(&mut r, state);
            let (id, _) = r.ring();
            let intent = r.request(Request::Answer(id)).unwrap();
            assert_eq!(r.b.unresolved().unwrap().cs_answer_until(), None);
            assert_eq!(r.s.check_write(&r.b, r.now, &intent), Ok(()));
            radio(&mut r, LineState::Searching);
            assert_eq!(
                r.s.check_write(&r.b, r.now, &intent),
                Err(Error::WrongState)
            );
        }
    }
    let mut r = Rig::new(Slot::One, false);
    radio(&mut r, LineState::Searching);
    assert_eq!(r.frame(0x0202, 3, &[]), Err(Error::WrongState));
    assert!(r.b.objects().next().is_none());
    radio(&mut r, LineState::Home);
    let (id, _) = r.ring();
    radio(&mut r, LineState::Searching);
    let _ = r.list(&[row(7, 0, 5, b"")]).unwrap();
    assert_eq!(r.request(Request::Answer(id)), Err(Error::WrongState));
}

#[test]
fn only_a_new_complete_same_call_table_can_confirm_the_mt_leg() {
    let (mut r, id) = confirmed();
    let _ = r.list(&[row(7, 0, 5, b"00008")]).unwrap();
    for table in [
        vec![1, 0],
        table(&[row(7, 0, 5, b"00009")]),
        table(&[row(4, 0, 5, b"00008")]),
        table(&[row(7, 1, 5, b"")]),
        table(&[row(7, 0, 5, b""), row(7, 0, 5, b"")]),
    ] {
        assert!(r.frame(0x0206, 2, &table).is_err());
        assert_eq!(r.request(Request::Answer(id)), Err(Error::WrongState));
        assert!(r.b.unresolved().is_none());
        assert_eq!(r.b.object(id).unwrap().number, "00008");
        let fresh = r.list(&[row(7, 0, 5, b"00008")]).unwrap();
        assert!(fresh.roster_applied && fresh.intent.is_none());
    }
    let intent = r.request(Request::Answer(id)).unwrap();
    assert_eq!(r.s.check_write(&r.b, r.now, &intent), Ok(()));
    assert!(r.frame(0x0206, 2, &[1]).is_err());
    assert_eq!(
        r.s.check_write(&r.b, r.now, &intent),
        Err(Error::WrongState)
    );
    assert_eq!(r.request(Request::Answer(id)), Err(Error::InProgress));
}

#[test]
fn proof_expires_before_reservation_or_first_write_but_not_after_a_receipt() {
    assert_eq!(CS_LIST_NS, 1_200 * MS);
    let (mut r, id) = confirmed();
    r.now += CS_LIST_NS;
    assert_eq!(r.request(Request::Answer(id)), Err(Error::WrongState));
    assert!(r.b.unresolved().is_none());
    let _ = r.list(&[row(7, 0, 5, b"")]).unwrap();
    let until = r.now + CS_LIST_NS;
    r.now = until - 1;
    let intent = r.request(Request::Answer(id)).unwrap();
    assert_eq!(r.b.unresolved().unwrap().cs_answer_until(), Some(until));
    assert_eq!(r.s.check_write(&r.b, r.now, &intent), Ok(()));
    assert_eq!(
        r.s.check_write(&r.b, until, &intent),
        Err(Error::WrongState)
    );
    let (mut r, id) = confirmed();
    let t = ticket(r.request(Request::Answer(id)).unwrap());
    let _ = r.receipt(t, Outcome::Confirmed);
    r.now += CS_LIST_NS;
    assert_eq!(r.phase(id), Phase::Incoming);
    assert!(r.s.action_pending(id));
    assert_eq!(r.request(Request::Answer(id)), Err(Error::InProgress));
    let _ = r.status(7, 3);
    assert_eq!(r.s.active(), Some((r.line, id)));
    assert!(!r.s.action_pending(id));
    assert_eq!(r.request(Request::Answer(id)), Err(Error::WrongState));
}

#[test]
fn no_retry_after_an_uncertain_or_rejected_answer_even_on_recovery() {
    for outcome in [Outcome::Rejected, Outcome::Unknown] {
        let (mut r, id) = confirmed();
        let intent = r.request(Request::Answer(id)).unwrap();
        let t = r.b.unresolved().unwrap();
        assert!(r.receipt(t, outcome).reply.unwrap().result.is_err());
        radio(&mut r, LineState::Home);
        for at in [r.now, t.deadline()] {
            r.now = at;
            assert!(r.s.check_write(&r.b, at, &intent).is_err());
            assert!(r.request(Request::Submit(t)).is_err());
            assert!(r.request(Request::Answer(id)).is_err());
            assert_eq!(r.s.uncertain(), (outcome == Outcome::Unknown).then_some(t));
        }
    }
}

#[test]
fn replacing_the_subscription_or_losing_ownership_voids_the_write() {
    let (mut r, id) = confirmed();
    let intent = r.request(Request::Answer(id)).unwrap();
    for blocked in [
        Gate::default(),
        Gate {
            ims_owns_voice: true,
            ..gate()
        },
        Gate {
            blocked: true,
            ..gate()
        },
    ] {
        r.s.set_gate(blocked);
        assert_eq!(
            r.s.check_write(&r.b, r.now, &intent),
            Err(Error::WrongState)
        );
    }
    r.s.set_gate(gate());
    let old = r.line;
    r.line.generation += 1;
    radio(&mut r, LineState::Searching);
    assert_eq!(r.s.check_write(&r.b, r.now, &intent), Err(Error::Stale));
    assert!(r.request(Request::Answer(id)).is_err());
    assert!(r.b.incoming_cs(old, r.seq + 1).is_err());
    assert!(r.b.objects().next().is_none());
    assert_eq!(r.b.unresolved(), Some(ticket(intent)));
}

#[test]
fn an_object_from_a_different_voice_provider_has_no_cs_origin() {
    let mut r = Rig::new(Slot::Two, false);
    let id = r.b.incoming(r.line, 1, String::new(), None).unwrap();
    radio(&mut r, LineState::Searching);
    r.seq = 1;
    let _ = r.list(&[row(7, 0, 5, b"")]).unwrap();
    assert_eq!(r.request(Request::Answer(id)), Err(Error::WrongState));
    assert!(r.b.unresolved().is_none());
}

#[test]
fn backend_consumes_the_origin_and_expires_the_first_write() {
    let mut r = Rig::new(Slot::Two, false);
    radio(&mut r, LineState::Searching);
    let origin = r.b.incoming_cs(r.line, 10).unwrap();
    for (sequence, observed, now) in [(9, 0, 0), (10, 0, 0), (11, 1, 0), (11, 0, CS_LIST_NS)] {
        assert_eq!(
            r.b.begin_cs_answer(origin, sequence, observed, now),
            Err(Error::WrongState)
        );
        assert!(r.b.unresolved().is_none());
    }
    let answer = r.b.begin_cs_answer(origin, 11, 1, 2).unwrap();
    assert_eq!(r.b.check_voice_submission(answer, CS_LIST_NS), Ok(()));
    assert_eq!(
        r.b.check_voice_submission(answer, CS_LIST_NS + 1),
        Err(Error::WrongState)
    );
    assert_eq!(
        r.b.finish(answer, Outcome::Rejected, CS_LIST_NS + 1),
        Err(Error::Rejected)
    );
    assert_eq!(
        r.b.begin_cs_answer(origin, 12, CS_LIST_NS + 2, CS_LIST_NS + 2),
        Err(Error::WrongState)
    );
    assert!(r.b.unresolved().is_none());
}

#[test]
fn a_confirmed_answer_can_be_released_once_after_the_first_write_window() {
    let (mut r, id) = confirmed();
    let answer = ticket(r.request(Request::Answer(id)).unwrap());
    let _ = r.receipt(answer, Outcome::Confirmed);
    r.now = answer.cs_answer_until().unwrap();
    let release = r.request(Request::Hangup(id)).unwrap();
    assert_eq!(r.s.check_write(&r.b, r.now, &release), Ok(()));
    let release = ticket(release);
    assert_eq!(
        (release.action(), release.object(), release.owner()),
        (Action::Hangup, id, r.line)
    );
    assert_eq!(release.cs_answer_until(), None);
    assert_eq!(r.b.check_voice_submission(answer, r.now), Err(Error::Stale));
    assert_eq!(r.request(Request::Hangup(id)), Err(Error::InProgress));
    let _ = r.receipt(release, Outcome::Confirmed);
    assert_eq!(r.phase(id), Phase::Ended);
    assert_eq!(r.request(Request::Answer(id)), Err(Error::WrongState));
    assert!(r.b.unresolved().is_none());
}
