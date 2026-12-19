mod support;
use a22x_telephony::{
    backend::{Action, Reason, Start},
    subscription::Service,
};
use support::*;

#[test]
fn explicit_binding_idempotence_and_deletion() {
    for slot in Slot::ALL {
        let mut r = Rig::new(slot, false);
        let id = r.create();
        assert_eq!(r.phase(id), Phase::Draft);
        assert_eq!(r.b.object(id).unwrap().number, "+15550101");
        let other = if slot == Slot::One {
            Slot::Two
        } else {
            Slot::One
        };
        r.b.prefer(Service::Voice, other);
        r.line = owner(other);
        assert_eq!(r.request(Request::HangupAll), Ok(Intent::Noop));
        assert_eq!(r.request(Request::Delete(id)), Err(Error::InvalidArgs));
        assert_eq!(r.request(Request::Start(id)), Err(Error::InvalidArgs));
        assert_eq!(r.request(Request::Create("555")), Err(Error::InProgress));
        r.line = owner(slot);
        assert_eq!(r.request(Request::Answer(id)), Err(Error::WrongState));
        let Start::Submit(t) = r.b.begin(id, Action::Start, r.now).unwrap() else {
            panic!()
        };
        assert_eq!(ticket(r.request(Request::Submit(t)).unwrap()), t);
        assert_eq!(t.owner(), r.line);
        assert_eq!(r.request(Request::Start(id)), Err(Error::InProgress));
        let u = r.receipt(t, Outcome::Confirmed);
        assert_eq!(u.reply.unwrap().serial, r.serial - 1);
        assert_eq!(r.phase(id), Phase::Dialing);
        assert_eq!(r.request(Request::Start(id)), Ok(Intent::Noop));
        let _ = r.status(1, 1);
        assert_eq!(r.phase(id), Phase::Alerting);
        assert_eq!(r.request(Request::Start(id)), Ok(Intent::Noop));
        let _ = r.status(1, 3);
        assert_eq!(r.phase(id), Phase::Active);
        assert_eq!(r.request(Request::Start(id)), Err(Error::WrongState));
        let release = ticket(r.request(Request::Delete(id)).unwrap());
        assert!(r.b.object(id).is_ok());
        assert_eq!(release.owner(), r.line);
        assert_eq!(
            r.receipt(release, Outcome::Confirmed).reply.unwrap().result,
            Ok(())
        );
        assert!(matches!(r.b.object(id), Err(Error::NotFound)));
        assert_eq!(r.s.active(), None);
    }
}

#[test]
fn refused_draft_frees_the_shared_resource_but_an_unknown_dial_does_not() {
    let mut r = Rig::new(Slot::Two, false);
    let id = r.create();
    r.s.set_gate(Gate {
        blocked: true,
        ..gate()
    });
    assert_eq!(r.request(Request::Start(id)), Err(Error::WrongState));
    assert_eq!(
        r.b.object(id).unwrap().state,
        ObjectState::Call(Phase::Ended, Reason::Failed)
    );
    assert_eq!(r.b.unresolved(), None);
    r.s.set_gate(gate());
    r.line = owner(Slot::One);
    let id = r.create();
    let t = ticket(r.request(Request::Start(id)).unwrap());
    assert_eq!(
        r.receipt(t, Outcome::Unknown).reply.unwrap().result,
        Err(Error::Timeout)
    );
    assert_eq!(r.phase(id), Phase::Draft);
    assert_eq!(r.s.uncertain(), Some(t));
    assert_eq!(r.request(Request::Start(id)), Err(Error::InProgress));
    assert_eq!(r.request(Request::HangupAll), Err(Error::WrongState));
    r.now = 60_000 * MS;
    assert_eq!(r.request(Request::Start(id)), Err(Error::WrongState));
    assert_eq!(r.request(Request::Delete(id)), Err(Error::WrongState));
    assert_eq!(r.b.unresolved(), Some(t));
    assert!(r.receipt(t, Outcome::Confirmed).reply.is_none());
    assert_eq!(r.phase(id), Phase::Dialing);
    assert_eq!(r.request(Request::Start(id)), Ok(Intent::Noop));
    assert_eq!(
        r.event(Event::Receipt {
            ticket: t,
            outcome: Outcome::Confirmed
        }),
        Err(Error::Stale)
    );
}

#[test]
fn answer_is_not_media_and_never_replays() {
    for slot in Slot::ALL {
        let mut r = Rig::new(slot, false);
        let (id, _) = r.ring();
        assert_eq!(r.s.deadline_ns(), Some(700 * MS));
        assert_eq!(r.request(Request::Start(id)), Err(Error::WrongState));
        let t = ticket(r.request(Request::Answer(id)).unwrap());
        let reply = r.receipt(t, Outcome::Confirmed).reply.unwrap();
        assert_eq!((reply.binding, reply.result), (r.line, Ok(())));
        assert_eq!(r.phase(id), Phase::Incoming);
        assert_eq!(r.b.unresolved(), Some(t));
        assert!(r.s.pending(id));
        assert_eq!(r.request(Request::Answer(id)), Err(Error::InProgress));
        let u = r.list(&[row(5, 0, 5, b"55501")]).unwrap();
        assert_eq!(u.announce[0], Some(id));
        assert_eq!(r.b.object(id).unwrap().number, "55501");
        assert_eq!(r.s.deadline_ns(), Some(t.deadline()));
        r.now = t.deadline();
        assert!(r.event(Event::Tick).unwrap().reply.is_none());
        assert_eq!(r.request(Request::Answer(id)), Err(Error::WrongState));
        assert_eq!(r.s.uncertain(), Some(t));
        assert!(r.status(5, 3).reply.is_none());
        assert_eq!(r.b.unresolved(), None);
        assert_eq!(r.s.active(), Some((r.line, id)));
        assert_eq!(r.request(Request::Answer(id)), Err(Error::WrongState));
        let h = ticket(r.request(Request::Hangup(id)).unwrap());
        assert_eq!(
            r.receipt(h, Outcome::Unknown).reply.unwrap().result,
            Err(Error::Timeout)
        );
        assert_eq!(r.request(Request::HangupAll), Err(Error::InProgress));
        assert_eq!(r.request(Request::Delete(id)), Err(Error::InProgress));
        assert_eq!(r.phase(id), Phase::Active);
        r.now += 60_000 * MS;
        assert_eq!(r.request(Request::Hangup(id)), Err(Error::WrongState));
        assert!(r.receipt(h, Outcome::Confirmed).reply.is_none());
        assert_eq!(r.phase(id), Phase::Ended);
        assert_eq!(r.request(Request::Hangup(id)), Ok(Intent::Noop));
    }
}

#[test]
fn no_forged_or_late_receipt_can_modify_a_new_generation() {
    let mut r = Rig::new(Slot::One, true);
    let id = r.create();
    let t = ticket(r.request(Request::Start(id)).unwrap());
    let old = r.line;
    r.line = owner(Slot::Two);
    assert_eq!(
        r.event(Event::Receipt {
            ticket: t,
            outcome: Outcome::Confirmed
        }),
        Err(Error::Stale)
    );
    assert_eq!(r.s.interrupt(old).unwrap().result, Err(Error::Aborted));
    assert_eq!(r.s.interrupt(old), None);
    r.line = old;
    assert_eq!(r.request(Request::Start(id)), Err(Error::Stale));
    let new = Binding {
        generation: 2,
        ..old
    };
    r.b.update_line(Line {
        owner: new,
        state: LineState::Home,
    })
    .unwrap();
    assert_eq!(r.b.unresolved(), Some(t));
    assert_eq!(
        r.event(Event::Receipt {
            ticket: t,
            outcome: Outcome::Confirmed
        }),
        Err(Error::Stale)
    );
    assert_eq!(r.b.unresolved(), None);
    assert!(r.b.object(id).is_err());
    r.line = new;
    let new_id = r.create();
    assert_ne!(id, new_id);
    assert_eq!(r.phase(new_id), Phase::Draft);
    assert_eq!(r.request(Request::Delete(new_id)), Ok(Intent::Noop));
    assert!(r.b.object(new_id).is_err());
}

#[test]
fn timeout_is_not_a_rejection_or_retry_and_unknown_answer_blocks_release() {
    let mut r = Rig::new(Slot::One, false);
    let (id, _) = r.ring();
    let t = ticket(r.request(Request::Answer(id)).unwrap());
    r.now = t.deadline();
    assert_eq!(
        r.event(Event::Tick).unwrap().reply.unwrap().result,
        Err(Error::Timeout)
    );
    assert_eq!(r.request(Request::Hangup(id)), Err(Error::InProgress));
    assert_eq!(r.request(Request::Answer(id)), Err(Error::WrongState));
    assert_eq!(r.b.unresolved(), Some(t));
    assert!(r.receipt(t, Outcome::Rejected).reply.is_none());
    assert_eq!(r.request(Request::Answer(id)), Err(Error::WrongState));
    assert_eq!(
        ticket(r.request(Request::Hangup(id)).unwrap()).action(),
        Action::Hangup
    );
}

#[test]
fn different_streams_and_boundaries_do_not_adopt_stale_calls() {
    let mut r = Rig::new(Slot::Two, false);
    r.s.seed(r.line, 10).unwrap();
    r.seq = 9;
    assert_eq!(r.frame(0x0202, 3, &[]), Err(Error::Stale));
    let (id, _) = r.ring();
    r.line = owner(Slot::One);
    assert_eq!(r.frame(0x0205, 3, &[0, 0, 1, 4]), Err(Error::WrongState));
    assert_eq!(r.phase(id), Phase::Incoming);
    r.line = owner(Slot::Two);
    r.now = 700 * MS;
    assert_eq!(r.event(Event::Tick).unwrap().announce[0], Some(id));
    assert_eq!(r.event(Event::Tick).unwrap().announce, [None; 2]);
    r.s.set_gate(Gate {
        ims_owns_voice: true,
        ..gate()
    });
    assert_eq!(r.frame(0x0205, 3, &[0, 0, 1, 4]), Err(Error::WrongState));
    assert_eq!(r.request(Request::Answer(id)), Err(Error::WrongState));
    assert_eq!(r.phase(id), Phase::Incoming);
    r.s.set_gate(gate());
    let _ = r.status(1, 4);
    assert_eq!(r.phase(id), Phase::Ended);
    assert_eq!(r.s.deadline_ns(), None);
}

#[test]
fn wire_refusals_do_not_terminate_an_active_conversation() {
    let mut r = Rig::new(Slot::One, false);
    let id = r.dial();
    let _ = r.frame(0x8001, 2, &[2, 1, 3, 7, 0]).unwrap();
    assert_eq!(
        r.b.object(id).unwrap().state,
        ObjectState::Call(Phase::Ended, Reason::Failed)
    );
    let active = r.active();
    let _ = r.frame(0x8001, 2, &[2, 1, 3, 7, 0]).unwrap();
    assert_eq!(r.phase(active), Phase::Active);
    assert!(r.frame(0x8001, 2, &[2, 8, 3, 1, 0]).unwrap().tone_refused);
    assert_eq!(
        r.request(Request::CallWaitingQuery),
        Err(Error::Unsupported)
    );
}

#[test]
fn written_answer_can_be_replaced_by_exactly_one_bound_release() {
    for slot in Slot::ALL {
        let mut r = Rig::new(slot, false);
        let (id, _) = r.ring();
        let a = ticket(r.request(Request::Answer(id)).unwrap());
        assert_eq!(r.request(Request::Hangup(id)), Err(Error::InProgress));
        let _ = r.receipt(a, Outcome::Confirmed);
        let h = ticket(r.request(Request::HangupAll).unwrap());
        assert_eq!(
            (h.action(), h.owner(), h.object()),
            (Action::Hangup, r.line, id)
        );
        assert_eq!(r.phase(id), Phase::Incoming);
        assert_eq!(
            r.event(Event::Receipt {
                ticket: a,
                outcome: Outcome::Confirmed
            }),
            Err(Error::Stale)
        );
        assert_eq!(r.request(Request::Delete(id)), Err(Error::InProgress));
        assert_eq!(r.b.unresolved(), Some(h));
        let _ = r.receipt(h, Outcome::Confirmed);
        assert_eq!(r.phase(id), Phase::Ended);
        assert_eq!(r.b.unresolved(), None);
    }
}

#[test]
fn late_correlated_receipt_resolves_without_an_extra_callback() {
    let mut r = Rig::new(Slot::Two, false);
    let id = r.create();
    let t = ticket(r.request(Request::Start(id)).unwrap());
    r.now = t.deadline() + MS;
    assert_eq!(
        r.receipt(t, Outcome::Confirmed).reply.unwrap().result,
        Err(Error::Timeout)
    );
    assert_eq!(r.phase(id), Phase::Dialing);
    assert_eq!(r.request(Request::Start(id)), Ok(Intent::Noop));
    assert_eq!(r.b.unresolved(), None);
}

#[test]
fn externally_begun_tickets_must_still_be_pending_in_the_shared_backend() {
    let mut r = Rig::new(Slot::Two, false);
    let id = r.create();
    let Start::Submit(t) = r.b.begin(id, Action::Start, 10).unwrap() else {
        panic!()
    };
    assert_eq!(r.request(Request::Submit(t)), Err(Error::Protocol));
    assert_eq!(r.b.finish(t, Outcome::Unknown, 11), Err(Error::Timeout));
    r.now = 12;
    assert_eq!(r.request(Request::Submit(t)), Err(Error::Stale));
    assert_eq!(r.request(Request::Delete(id)), Err(Error::WrongState));
    assert_eq!(r.b.unresolved(), Some(t));
}

#[test]
fn serial_time_and_owner_must_move_forward() {
    let mut r = Rig::new(Slot::One, false);
    r.now = 50;
    let id = r.create();
    assert_eq!(
        r.s.prepare(&mut r.b, r.line, r.serial, 51, Request::Start(id)),
        Err(Error::Stale)
    );
    assert_eq!(
        r.s.prepare(&mut r.b, r.line, r.serial + 1, 49, Request::Start(id)),
        Err(Error::Protocol)
    );
    assert_eq!(r.b.unresolved(), None);
    r.now = 52;
    let _ = r.request(Request::Delete(id)).unwrap();
    assert!(r.b.object(id).is_err());
}

#[test]
fn blocked_absent_or_non_owner_never_get_an_intent() {
    let mut r = Rig::new(Slot::One, false);
    let (id, _) = r.ring();
    for unavailable in [
        Gate {
            present: false,
            ..gate()
        },
        Gate {
            blocked: true,
            ..gate()
        },
        Gate {
            owns_bus_name: false,
            ..gate()
        },
        Gate {
            ims_owns_voice: true,
            ..gate()
        },
        Gate::default(),
    ] {
        r.s.set_gate(unavailable);
        assert_eq!(r.request(Request::Answer(id)), Err(Error::WrongState));
        assert_eq!(r.request(Request::Hangup(id)), Err(Error::WrongState));
        assert!(r.b.unresolved().is_none());
    }
}

#[test]
fn complete_list_can_correct_pre_active_states_but_never_regress_an_established_call() {
    let mut r = Rig::new(Slot::Two, true);
    let id = r.dial();
    let _ = r.list(&[row(8, 1, 4, b"")]).unwrap();
    assert_eq!(
        r.b.object(id).unwrap().state,
        ObjectState::Call(Phase::Alerting, Reason::None)
    );
    let _ = r.list(&[row(8, 1, 3, b"")]).unwrap();
    assert_eq!(
        r.b.object(id).unwrap().state,
        ObjectState::Call(Phase::Dialing, Reason::None)
    );
    let _ = r.status(8, 2);
    assert_eq!(
        r.b.object(id).unwrap().state,
        ObjectState::Call(Phase::Alerting, Reason::Started)
    );
    let _ = r.list(&[row(8, 1, 2, b"")]).unwrap();
    assert_eq!(r.phase(id), Phase::Held);
    assert!(r.list(&[row(8, 1, 3, b"")]).is_err());
    assert_eq!(r.phase(id), Phase::Held);
}

#[test]
fn secondary_packet_only_registration_never_authorizes_a_cs_start() {
    let mut r = Rig::new(Slot::Two, false);
    r.s.registration(r.line, false, false).unwrap();
    assert_eq!(r.request(Request::Create("555")), Err(Error::WrongState));
    r.s.registration(r.line, false, true).unwrap();
    let draft = r.create();
    assert_eq!(r.request(Request::Start(draft)), Err(Error::WrongState));
    assert_eq!(r.phase(draft), Phase::Draft);
    assert_eq!(r.b.unresolved(), None);
    r.s.registration(r.line, false, false).unwrap();
    assert_eq!(r.request(Request::Start(draft)), Err(Error::WrongState));
    assert_eq!(r.phase(draft), Phase::Ended);
    let old = r.line;
    r.s.registration(old, true, false).unwrap();
    r.s.interrupt(old);
    r.line.generation += 1;
    r.b.update_line(Line {
        owner: r.line,
        state: LineState::Home,
    })
    .unwrap();
    assert_eq!(r.s.registration(old, true, false), Err(Error::Stale));
    assert_eq!(r.request(Request::Create("555")), Err(Error::WrongState));
    r.s.registration(r.line, true, false).unwrap();
    let next = r.create();
    assert_ne!(draft, next);
}
