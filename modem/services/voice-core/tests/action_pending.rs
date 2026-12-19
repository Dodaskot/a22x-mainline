mod support;
use support::*;

#[test]
fn active_after_dial_is_idle_but_cannot_be_submitted_again() {
    for slot in Slot::ALL {
        let mut r = Rig::new(slot, true);
        let id = r.create();
        assert!(!r.s.action_pending(id));
        let start = ticket(r.request(Request::Start(id)).unwrap());
        assert!(r.s.action_pending(id));
        assert_eq!(r.request(Request::Start(id)), Err(Error::InProgress));
        let _ = r.receipt(start, Outcome::Confirmed);
        assert_eq!(r.phase(id), Phase::Dialing);
        assert!(r.s.action_pending(id));
        assert_eq!(r.request(Request::Start(id)), Ok(Intent::Noop));
        let _ = r.status(1, 1);
        assert_eq!(r.phase(id), Phase::Alerting);
        assert!(r.s.action_pending(id));
        let _ = r.status(1, 3);
        assert_eq!(r.s.active(), Some((r.line, id)));
        assert!(r.s.pending(id));
        assert!(!r.s.action_pending(id));
        assert!(r.s.can_hold());
        assert_eq!(r.request(Request::Start(id)), Err(Error::WrongState));
        assert_eq!(r.request(Request::Submit(start)), Err(Error::Stale));
        assert!(r.b.unresolved().is_none());
        eprintln!("slot={slot:?} active=true old_pending=true action_pending=false can_hold=true unresolved=false");
    }
}

#[test]
fn answered_call_waits_for_active_and_uncertain_release_remains_blocked() {
    for slot in Slot::ALL {
        let mut r = Rig::new(slot, true);
        let (id, _) = r.ring();
        assert!(!r.s.action_pending(id));
        let answer = ticket(r.request(Request::Answer(id)).unwrap());
        let _ = r.receipt(answer, Outcome::Confirmed);
        assert_eq!(r.phase(id), Phase::Incoming);
        assert!(r.s.action_pending(id));
        r.now = answer.deadline();
        assert!(r.event(Event::Tick).unwrap().reply.is_none());
        assert_eq!(r.s.uncertain(), Some(answer));
        assert!(r.s.action_pending(id));
        assert!(r.request(Request::Hangup(id)).is_err());
        let _ = r.status(1, 3);
        assert_eq!(r.s.active(), Some((r.line, id)));
        assert!(!r.s.action_pending(id));
        assert!(r.s.pending(id));
        assert_eq!(r.request(Request::Answer(id)), Err(Error::WrongState));
        let release = ticket(r.request(Request::Hangup(id)).unwrap());
        assert!(r.s.action_pending(id));
        let _ = r.receipt(release, Outcome::Unknown);
        r.now = release.deadline() + MS;
        let _ = r.event(Event::Tick).unwrap();
        assert!(r.s.action_pending(id));
        assert_eq!(r.s.uncertain(), Some(release));
        assert_eq!(r.request(Request::Hangup(id)), Err(Error::WrongState));
        assert!(r.receipt(release, Outcome::Confirmed).reply.is_none());
        assert!(!r.s.action_pending(id));
        assert_eq!(r.phase(id), Phase::Ended);
    }
}

#[test]
fn uncertain_dial_remains_fenced_until_the_exact_old_receipt() {
    for slot in Slot::ALL {
        let mut r = Rig::new(slot, false);
        let old = r.line;
        let id = r.create();
        let start = ticket(r.request(Request::Start(id)).unwrap());
        let _ = r.receipt(start, Outcome::Unknown);
        assert!(r.s.action_pending(id));
        assert!(r.request(Request::Delete(id)).is_err());
        assert_eq!(r.s.interrupt(old), None);
        let next = Binding {
            generation: old.generation + 1,
            ..old
        };
        r.b.update_line(Line {
            owner: next,
            state: LineState::Home,
        })
        .unwrap();
        assert_eq!(r.s.uncertain(), Some(start));
        assert!(r.s.action_pending(id));
        r.line = next;
        let receipt = || Event::Receipt {
            ticket: start,
            outcome: Outcome::Confirmed,
        };
        assert_eq!(r.event(receipt()), Err(Error::Stale));
        assert_eq!(r.b.unresolved(), Some(start));
        r.line = old;
        assert_eq!(r.event(receipt()), Err(Error::Stale));
        assert_eq!(r.b.unresolved(), None);
        assert!(!r.s.action_pending(id));
        r.line = next;
        r.s.registration(next, true, false).unwrap();
        let fresh = r.create();
        assert_ne!(fresh, id);
        assert!(!r.s.action_pending(fresh));
    }
}

#[test]
fn a_pair_stays_busy_through_unresolved_switch_until_the_roster_changes() {
    for slot in Slot::ALL {
        let mut r = Rig::new(slot, true);
        let (active, waiting) = r.pair();
        assert!(r.s.pending(active));
        assert!(!r.s.pending(waiting));
        assert!(!r.s.action_pending(active));
        assert!(!r.s.action_pending(waiting));
        let Intent::Manage(op) = r.request(Request::HoldAndAccept).unwrap() else {
            panic!()
        };
        for id in [active, waiting] {
            assert!(r.s.action_pending(id))
        }
        let _ = r
            .event(Event::Management {
                serial: op.serial,
                outcome: Outcome::Unknown,
            })
            .unwrap();
        r.now = 4000 * MS;
        let _ = r.event(Event::Tick).unwrap();
        assert_eq!(r.request(Request::HoldAndAccept), Err(Error::InProgress));
        for id in [active, waiting] {
            assert!(r.s.action_pending(id))
        }
        let _ = r
            .list(&[row(1, 1, 2, b""), row(2, 0, 1, b"55502")])
            .unwrap();
        assert_eq!(r.phase(active), Phase::Held);
        assert_eq!(r.phase(waiting), Phase::Active);
        assert!(r.s.can_hold());
        for id in [active, waiting] {
            assert!(!r.s.action_pending(id))
        }
    }
}

#[test]
fn hangup_all_keeps_the_survivor_pending_across_the_read_boundary() {
    for slot in Slot::ALL {
        let mut r = Rig::new(slot, true);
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
        let _ = r.status(2, 4);
        assert!(r.s.closing());
        assert!(!r.s.switching());
        assert!(r.s.action_pending(active));
        assert!(!r.s.action_pending(waiting));
        let release = ticket(r.list(&[row(1, 1, 1, b"")]).unwrap().intent.unwrap());
        assert_eq!(release.object(), active);
        assert!(r.s.action_pending(active));
        let _ = r.receipt(release, Outcome::Confirmed);
        assert!(!r.s.action_pending(active));
    }
}

#[test]
fn refusal_settles_the_action_without_weakening_the_attempt_guard() {
    for slot in Slot::ALL {
        let mut r = Rig::new(slot, true);
        let id = r.active();
        let release = ticket(r.request(Request::Hangup(id)).unwrap());
        assert!(r.s.action_pending(id));
        let _ = r.receipt(release, Outcome::Rejected);
        assert!(r.s.pending(id));
        assert_eq!(r.phase(id), Phase::Active);
        assert!(!r.s.action_pending(id));
        assert_eq!(r.request(Request::Hangup(id)), Err(Error::InProgress));
        r.now = release.deadline() + MS;
        let _ = r.event(Event::Tick).unwrap();
        assert_eq!(r.request(Request::Hangup(id)), Err(Error::WrongState));
        assert!(r.b.unresolved().is_none());
    }
}

#[test]
fn the_public_flag_does_not_grant_hold_or_bypass_a_read() {
    for slot in Slot::ALL {
        let mut plain = Rig::new(slot, false);
        let id = plain.active();
        assert!(!plain.s.action_pending(id));
        assert!(!plain.s.can_hold());
        assert_eq!(
            plain.request(Request::SetHeld(id, true)),
            Err(Error::WrongState)
        );

        let mut r = Rig::new(slot, true);
        let id = r.active();
        let _ = r.frame(0x0202, 3, &[]).unwrap();
        assert!(!r.s.action_pending(id));
        assert_eq!(
            r.request(Request::SetHeld(id, true)),
            Err(Error::WrongState)
        );
        let _ = r.list(&[row(1, 1, 1, b"")]).unwrap();
        assert!(r.s.can_hold());
        let Intent::Manage(op) = r.request(Request::SetHeld(id, true)).unwrap() else {
            panic!()
        };
        assert!(r.s.action_pending(id));
        let _ = r
            .event(Event::Management {
                serial: op.serial,
                outcome: Outcome::Confirmed,
            })
            .unwrap();
        assert!(r.s.action_pending(id));
        let _ = r.list(&[row(1, 1, 2, b"")]).unwrap();
        assert_eq!(r.phase(id), Phase::Held);
        assert!(!r.s.action_pending(id));
        assert!(r.s.pending(id));
    }
}

#[test]
fn refused_release_while_dialing_does_not_finish_setup() {
    for slot in Slot::ALL {
        let mut r = Rig::new(slot, false);
        let id = r.dial();
        let release = ticket(r.request(Request::Hangup(id)).unwrap());
        let _ = r.receipt(release, Outcome::Rejected);
        assert!(r.s.action_pending(id));
        let _ = r.status(1, 1);
        assert!(r.s.action_pending(id));
        let _ = r.status(1, 3);
        assert!(!r.s.action_pending(id));
        assert_eq!(r.request(Request::Hangup(id)), Err(Error::InProgress));
    }
}
