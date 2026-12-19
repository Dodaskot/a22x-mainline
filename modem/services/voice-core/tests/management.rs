mod support;
use a22x_telephony::backend::Action;
use a22x_voice_core::Manage;
use support::*;

#[test]
fn management_requires_opt_in_and_never_implicitly_answers() {
    let mut r = Rig::new(Slot::Two, false);
    let id = r.active();
    assert!(!r.s.can_hold());
    assert_eq!(
        r.request(Request::SetHeld(id, true)),
        Err(Error::WrongState)
    );
    assert_eq!(r.request(Request::HoldAndAccept), Err(Error::Unsupported));
    assert!(r.frame(0x0202, 3, &[]).unwrap().intent.is_none());
    assert!(r.list(&[row(1, 1, 1, b""), row(2, 0, 6, b"")]).is_err());
    let mut r = Rig::new(Slot::Two, true);
    let (active, waiting) = r.pair();
    assert_eq!(r.phase(waiting), Phase::Waiting);
    assert!(!r.s.can_hold());
    assert_eq!(
        r.request(Request::SetHeld(active, true)),
        Err(Error::WrongState)
    );
    r.s.set_gate(Gate {
        local_audio_ready: false,
        ..gate()
    });
    assert_eq!(r.request(Request::Answer(waiting)), Err(Error::WrongState));
    r.s.set_gate(Gate {
        tone_on: true,
        ..gate()
    });
    assert_eq!(r.request(Request::Answer(waiting)), Err(Error::InProgress));
    r.s.set_gate(gate());
    let Intent::Manage(change) = r.request(Request::Answer(waiting)).unwrap() else {
        panic!()
    };
    assert_eq!(change.operation, Manage::HoldAndAccept);
    assert_eq!(change.binding, r.line);
    assert_eq!(&change.operation.body()[..3], &[4, 255, 0]);
    assert!(r.s.switching());
    assert_eq!(r.request(Request::HangupAndAccept), Err(Error::InProgress));
    r.now = 800 * MS;
    assert!(matches!(
        r.event(Event::Tick).unwrap().intent,
        Some(Intent::Read(_))
    ));
    let u = r
        .list(&[row(2, 0, 1, b"55502"), row(1, 1, 2, b"")])
        .unwrap();
    assert_eq!(u.transitions[0].unwrap().id, active);
    assert_eq!(u.transitions[0].unwrap().after, Phase::Held);
    assert_eq!(u.transitions[1].unwrap().id, waiting);
    assert_eq!(r.s.active(), Some((r.line, waiting)));
    assert!(r.s.can_hold());
    assert_eq!(r.request(Request::SetHeld(active, true)), Ok(Intent::Noop));
    let Intent::Manage(change) = r.request(Request::Hangup(active)).unwrap() else {
        panic!()
    };
    assert_eq!(change.operation, Manage::Release(1));
    assert_eq!(&change.operation.body()[..3], &[3, 1, 0]);
}

#[test]
fn only_a_confirmed_original_survivor_gets_the_second_hangup() {
    let mut r = Rig::new(Slot::One, true);
    let (a, w) = r.pair();
    let Intent::Manage(change) = r.request(Request::HangupAll).unwrap() else {
        panic!()
    };
    assert_eq!(change.operation, Manage::DropWaiting);
    assert!(r.s.closing());
    assert_eq!(r.request(Request::HangupAll), Ok(Intent::Noop));
    let ack = r
        .event(Event::Management {
            serial: change.serial,
            outcome: Outcome::Confirmed,
        })
        .unwrap();
    assert_eq!(ack.reply.unwrap().result, Ok(()));
    assert!(matches!(r.status(2, 4).intent, Some(Intent::Read(_))));
    assert_eq!(r.phase(w), Phase::Ended);
    assert_eq!(r.phase(a), Phase::Active);
    let u = r.list(&[row(1, 1, 1, b"")]).unwrap();
    let Intent::Submit {
        ticket: t,
        serial,
        binding,
    } = u.intent.unwrap()
    else {
        panic!()
    };
    assert_eq!(
        (t.object(), t.action(), serial, binding),
        (a, Action::Hangup, change.serial, r.line)
    );
    assert!(r.receipt(t, Outcome::Confirmed).reply.is_none());
    assert_eq!(r.phase(a), Phase::Ended);
    assert!(!r.s.closing());
    assert_eq!(r.s.deadline_ns(), None);
}

#[test]
fn late_list_after_release_cannot_restore_an_old_waiter_or_drop_a_new_one() {
    let mut r = Rig::new(Slot::Two, true);
    let (a, w) = r.pair();
    let _ = r.request(Request::HangupAll).unwrap();
    r.now = 800 * MS;
    assert!(matches!(
        r.event(Event::Tick).unwrap().intent,
        Some(Intent::Read(_))
    ));
    assert!(r.status(2, 4).intent.is_none());
    assert_eq!(r.phase(w), Phase::Ended);
    let stale = r
        .list(&[row(1, 1, 1, b""), row(2, 0, 6, b"55502")])
        .unwrap();
    assert!(matches!(stale.intent, Some(Intent::Read(_))));
    let fresh = r
        .list(&[row(1, 1, 1, b""), row(3, 0, 6, b"55503")])
        .unwrap();
    assert!(fresh.intent.is_none());
    let new_id = fresh.announce[0].unwrap();
    assert_ne!(new_id, w);
    assert_eq!(r.phase(new_id), Phase::Waiting);
    assert_eq!(r.phase(a), Phase::Active);
    assert!(!r.s.closing());
    assert_eq!(r.b.unresolved(), None);
}

#[test]
fn malformed_or_contradictory_list_publishes_neither_leg() {
    let mut r = Rig::new(Slot::One, true);
    let (active, waiting) = r.pair();
    r.b.drain().for_each(drop);
    let Intent::Manage(change) = r.request(Request::HangupAll).unwrap() else {
        panic!()
    };
    let ack = r
        .event(Event::Management {
            serial: change.serial,
            outcome: Outcome::Confirmed,
        })
        .unwrap();
    assert_eq!(ack.reply.unwrap().result, Ok(()));
    r.now = 800 * MS;
    let _ = r.event(Event::Tick).unwrap();
    for bad in [
        table(&[row(1, 1, 2, b""), row(2, 0, 1, b"55503")]),
        table(&[row(1, 1, 1, b""), row(2, 1, 7, b"")]),
        table(&[row(1, 1, 1, b""), row(1, 0, 7, b"")]),
        table(&[row(1, 1, 1, b""), row(3, 0, 7, b"")]),
        table(&[row(1, 1, 1, b""), row(2, 0, 1, b"")]),
        vec![1, 0, 0, 1, 1, 1, 0, 4, 0, 0],
    ] {
        assert!(r.frame(0x0206, 2, &bad).is_err());
        assert_eq!(
            (r.phase(active), r.phase(waiting)),
            (Phase::Active, Phase::Waiting)
        );
        assert_eq!(r.b.drain().count(), 0);
        assert!(r.s.closing());
    }
    let complete = r.list(&[row(1, 1, 1, b""), row(2, 0, 7, b"")]).unwrap();
    assert_eq!(ticket(complete.intent.unwrap()).object(), active);
}

#[test]
fn reads_retry_once_and_are_bound_to_the_original_live_set() {
    let mut r = Rig::new(Slot::One, true);
    let (id, token) = r.ring();
    let _ = r.event(Event::ReadFailed { token }).unwrap();
    assert_eq!(r.s.deadline_ns(), Some(400 * MS));
    assert_eq!(r.event(Event::ReadFailed { token }), Err(Error::Stale));
    r.now = 400 * MS;
    let Some(Intent::Read(read)) = r.event(Event::Tick).unwrap().intent else {
        panic!()
    };
    assert_ne!(read.token, token);
    let _ = r.event(Event::ReadFailed { token: read.token }).unwrap();
    r.now = 3000 * MS;
    let u = r.event(Event::Tick).unwrap();
    assert_eq!(u.announce[0], Some(id));
    assert!(u.intent.is_none());
    assert_eq!(r.s.deadline_ns(), None);
    let _ = r.status(1, 4);
    let (next, new_token) = r.ring();
    assert_ne!(next, id);
    assert_ne!(new_token, token);
    assert_eq!(r.event(Event::ReadFailed { token }), Err(Error::Stale));
}

#[test]
fn repeated_ring_rechecks_and_announcement_never_duplicates() {
    let mut r = Rig::new(Slot::One, true);
    let (id, _) = r.ring();
    assert!(r.frame(0x0202, 3, &[]).unwrap().intent.is_none());
    let u = r.list(&[row(9, 0, 5, b"555")]).unwrap();
    assert_eq!(u.announce[0], Some(id));
    assert!(matches!(u.intent, Some(Intent::Read(_))));
    let u = r.list(&[row(9, 0, 5, b"555")]).unwrap();
    assert!(u.intent.is_none());
    assert_eq!(u.announce, [None; 2]);
    assert_eq!(r.b.objects().count(), 1);
}

#[test]
fn management_expiry_never_repeats_a_swap_or_hangup() {
    let mut r = Rig::new(Slot::Two, true);
    let id = r.active();
    let Intent::Manage(change) = r.request(Request::SetHeld(id, true)).unwrap() else {
        panic!()
    };
    assert_eq!(r.s.deadline_ns(), Some(800 * MS));
    assert_eq!(
        r.event(Event::SecVerdict {
            sequence: 5,
            code: 9
        }),
        Err(Error::Stale)
    );
    let u = r
        .event(Event::Management {
            serial: change.serial,
            outcome: Outcome::Unknown,
        })
        .unwrap();
    assert_eq!(u.reply.unwrap().result, Err(Error::Timeout));
    for at in [800, 2000, 3000, 3200, 4500, 10_000] {
        r.now = at * MS;
        let u = r.event(Event::Tick).unwrap();
        assert!(matches!(u.intent, None | Some(Intent::Read(_))));
    }
    assert!(r.s.switching());
    assert!(!r.s.can_hold());
    assert_eq!(r.request(Request::HoldAndAccept), Err(Error::InProgress));
    assert!(matches!(
        r.event(Event::SecVerdict {
            sequence: 6,
            code: 9
        })
        .unwrap()
        .intent,
        Some(Intent::Read(_))
    ));
    let _ = r.list(&[row(1, 1, 1, b"")]).unwrap();
    assert!(!r.s.switching());
    assert!(r.s.can_hold());
}

#[test]
fn management_hand_off_gets_one_reply_and_no_duplicate_change() {
    let mut r = Rig::new(Slot::One, true);
    let id = r.active();
    let Intent::Manage(op) = r.request(Request::SetHeld(id, true)).unwrap() else {
        panic!()
    };
    let ack = || Event::Management {
        serial: op.serial,
        outcome: Outcome::Confirmed,
    };
    assert_eq!(r.event(ack()).unwrap().reply.unwrap().serial, op.serial);
    assert_eq!(r.event(ack()), Err(Error::Stale));
    r.now = 3000 * MS;
    assert!(r.event(Event::Tick).unwrap().reply.is_none());
    assert_eq!(r.request(Request::HoldAndAccept), Err(Error::InProgress));
    assert_eq!(r.s.interrupt(r.line), None);
    assert_eq!(r.s.deadline_ns(), None);
}

#[test]
fn management_interruption_and_missing_handoff_fail_once() {
    for interrupt in [false, true] {
        let mut r = Rig::new(Slot::One, true);
        let id = r.active();
        let Intent::Manage(op) = r.request(Request::SetHeld(id, true)).unwrap() else {
            panic!()
        };
        if interrupt {
            let reply = r.s.interrupt(r.line).unwrap();
            assert_eq!(
                (reply.serial, reply.result),
                (op.serial, Err(Error::Aborted))
            );
            assert_eq!(r.s.interrupt(r.line), None);
        } else {
            r.now = 3000 * MS;
            let reply = r.event(Event::Tick).unwrap().reply.unwrap();
            assert_eq!(
                (reply.serial, reply.result),
                (op.serial, Err(Error::Timeout))
            );
            assert!(r.event(Event::Tick).unwrap().reply.is_none());
            assert!(r
                .event(Event::Management {
                    serial: op.serial,
                    outcome: Outcome::Rejected
                })
                .unwrap()
                .reply
                .is_none());
        }
    }
}

#[test]
fn full_native_change_queue_cannot_publish_half_a_swap() {
    use a22x_telephony::subscription::Selection;
    let mut r = Rig::new(Slot::Two, true);
    let (a, w) = r.pair();
    // Fill the backend's bounded change queue with unrelated retained SMS
    // object changes until only one entry or less remains.
    while r.b.reserve(2).is_ok() {
        let id =
            r.b.create_sms(Selection::Explicit(r.line.slot), "555".into(), "x".into())
                .unwrap();
        r.b.delete(r.line, id).unwrap();
    }
    assert_eq!(
        r.list(&[row(1, 1, 2, b""), row(2, 0, 1, b"55502")]),
        Err(Error::TooMany)
    );
    assert_eq!((r.phase(a), r.phase(w)), (Phase::Active, Phase::Waiting));
    r.b.drain().for_each(drop);
    let _ = r
        .list(&[row(1, 1, 2, b""), row(2, 0, 1, b"55502")])
        .unwrap();
    assert_eq!((r.phase(a), r.phase(w)), (Phase::Held, Phase::Active));
}

#[test]
fn held_call_cannot_cross_the_shared_sms_submission_fence() {
    use a22x_telephony::{backend::Start, subscription::Selection};
    let mut r = Rig::new(Slot::Two, true);
    let id = r.active();
    let sms =
        r.b.create_sms(Selection::Explicit(r.line.slot), "555".into(), "x".into())
            .unwrap();
    let Start::Submit(t) = r.b.begin(sms, Action::Send, r.now).unwrap() else {
        panic!()
    };
    assert_eq!(
        r.request(Request::SetHeld(id, true)),
        Err(Error::InProgress)
    );
    assert_eq!(r.request(Request::Submit(t)), Err(Error::InvalidArgs));
    assert_eq!(r.b.unresolved(), Some(t));
}

#[test]
fn unsolicited_survivor_table_requires_a_fresh_read_before_hangup() {
    let mut r = Rig::new(Slot::Two, true);
    let (active, waiting) = r.pair();
    let Intent::Manage(op) = r.request(Request::HangupAll).unwrap() else {
        panic!()
    };
    let _ = r
        .event(Event::Management {
            serial: op.serial,
            outcome: Outcome::Confirmed,
        })
        .unwrap();
    // Arrives before the scheduled 800 ms probe.
    let first = r.list(&[row(1, 1, 1, b"")]).unwrap();
    assert!(matches!(first.intent, Some(Intent::Read(_))));
    assert_eq!(r.phase(waiting), Phase::Ended);
    assert_eq!(r.phase(active), Phase::Active);
    assert_eq!(r.b.unresolved(), None);
    let next = r.list(&[row(1, 1, 1, b"")]).unwrap();
    assert_eq!(ticket(next.intent.unwrap()).object(), active);
}
