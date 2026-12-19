//! Synthetic D18 completion ordering through the public voice service.
mod support;

use a22x_telephony::backend::{Action, Change};
use support::*;

const MS: u64 = 1_000_000;
const ACTIVE: &[u8] = &[2, 6, 2, 1, 0, 0, 1, 1, 1, 0, 0, 0];
const WAITING: &[u8] = &[2, 6, 2, 2, 0, 0, 1, 1, 1, 0, 0, 0, 0, 0, 2, 0, 6, 0, 0, 0];
const END_SECOND: &[u8] = &[2, 5, 3, 0, 0, 2, 4];

fn closing(r: &mut Rig, held: bool) -> (Id, Id, u64) {
    let active = r.draft();
    let t = ticket(r.req(R::Start(active)).unwrap());
    let _ = r.cs_write(t);
    let _ = r.frame(1, ACTIVE).unwrap();
    let _ = r.frame(2, &[2, 2, 3]).unwrap();
    let second = r.frame(3, WAITING).unwrap().announce[0].unwrap();
    let expected = if held {
        let mut table = WAITING.to_vec();
        table[16] = 2;
        let _ = r.frame(4, &table).unwrap();
        assert_eq!(r.state(second), Phase::Held);
        cs::Manage::Release(2)
    } else {
        assert_eq!(r.state(second), Phase::Waiting);
        cs::Manage::DropWaiting
    };
    let Some(Intent::Cs(intent)) = r.req(R::HangupAll).unwrap().intent else {
        panic!()
    };
    r.s.check_cs(&r.b, r.now, &intent).unwrap();
    let cs::Intent::Manage(c) = intent else {
        panic!()
    };
    assert_eq!((c.operation, c.binding), (expected, r.owner));
    assert!(r.s.closing());
    r.b.drain().for_each(drop);
    (active, second, c.serial)
}

fn receipt(r: &mut Rig, serial: u64, outcome: Outcome) -> Update<'static> {
    r.event(Event::Cs(cs::Event::Management { serial, outcome }))
        .unwrap()
}

fn ended_second(r: &mut Rig, first: Id, second: Id) {
    let u = r.frame(5, END_SECOND).unwrap();
    assert!(matches!(u.intent, Some(Intent::Cs(cs::Intent::Read(_)))));
    assert_eq!(r.state(second), Phase::Ended);
    assert_eq!(r.state(first), Phase::Active);
    let binding = r.owner;
    assert!(r.b.drain().any(|change|
        matches!(change, Change::State { id, owner, .. } if id == second && owner == binding)
    ));
}

#[test]
fn missing_or_uncertain_handoff_preserves_calls_without_authorizing_another_write() {
    for owner in [ONE, TWO] {
        for held in [false, true] {
            for (uncertain, reconcile) in [(false, false), (true, false), (true, true)] {
                let mut r = Rig::new(owner, false);
                let (active, second, serial) = closing(&mut r, held);
                if uncertain {
                    let u = receipt(&mut r, serial, Outcome::Unknown);
                    assert_eq!(u.reply.unwrap().result, Err(Error::Timeout));
                    if reconcile {
                        assert!(receipt(&mut r, serial, Outcome::Confirmed).reply.is_none());
                    }
                }
                ended_second(&mut r, active, second);
                let u = r.frame(6, ACTIVE).unwrap();
                assert!(u.intent.is_none());
                assert_eq!(r.b.unresolved(), None);
                assert!(!r.s.closing());
                assert_eq!(r.s.current_call(&r.b, owner), Ok(Some(active)));
                assert_eq!(r.state(active), Phase::Active);
                assert_eq!(
                    r.event(Event::Cs(cs::Event::Management {
                        serial,
                        outcome: Outcome::Confirmed
                    }))
                    .err(),
                    Some(Error::Stale)
                );
            }
        }
    }
}

#[test]
fn only_the_remaining_original_leg_can_end_before_both_deadlines() {
    for owner in [ONE, TWO] {
        for held in [false, true] {
            // Response first, timer second, including both exact boundaries.
            for (end, inventory, valid) in [
                (100, 1299, true),
                (100, 1300, false),
                (2100, 2999, true),
                (2100, 3000, false),
                (3001, 3002, false),
            ] {
                let mut r = Rig::new(owner, false);
                let (active, second, serial) = closing(&mut r, held);
                let start = r.now;
                let u = receipt(&mut r, serial, Outcome::Confirmed);
                assert_eq!(u.reply.unwrap().result, Ok(()));
                r.now = start + end * MS;
                ended_second(&mut r, active, second);
                if end < 3000 {
                    let limit = (end + 1200).min(3000);
                    assert_eq!(r.s.deadline_ns(), Some(start + limit * MS));
                }
                r.now = start + inventory * MS;
                let u = r.frame(6, ACTIVE).unwrap();
                if valid {
                    let Some(Intent::Cs(cs::Intent::Submit {
                        ticket,
                        serial: seq,
                        binding,
                    })) = u.intent
                    else {
                        panic!()
                    };
                    assert_eq!((ticket.object(), ticket.action()), (active, Action::Hangup));
                    assert_eq!((seq, binding), (serial, owner));
                    assert!(r.cs_write(ticket).reply.is_none());
                    assert_eq!(r.state(active), Phase::Ended);
                } else {
                    assert!(u.intent.is_none());
                    assert_eq!(r.state(active), Phase::Active);
                }
                assert!(!r.s.closing());
                assert_eq!(r.b.unresolved(), None);
                assert!(r.event(Event::Tick).unwrap().intent.is_none());
            }
        }
    }
}

#[test]
fn survivor_inventory_stays_pending_without_extending_release_authority() {
    for owner in [ONE, TWO] {
        for at_timeout in [false, true] {
            let mut r = Rig::new(owner, false);
            let (active, second, serial) = closing(&mut r, false);
            let _ = receipt(&mut r, serial, Outcome::Confirmed);
            let start = r.now;
            r.now += 800 * MS;
            assert!(matches!(
                r.event(Event::Tick).unwrap().intent,
                Some(Intent::Cs(cs::Intent::Read(_)))
            ));
            assert!(r.frame(5, END_SECOND).unwrap().intent.is_none());
            assert_eq!(r.state(second), Phase::Ended);
            r.now += 1200 * MS;
            let Some(Intent::Cs(cs::Intent::Read(read))) = r.event(Event::Tick).unwrap().intent
            else {
                panic!()
            };
            assert_eq!(read.serial, Some(serial));
            assert_eq!(r.s.cs().read_deadline(&read), Some(start + 3200 * MS));
            r.now += 1199 * MS;
            assert!(r.event(Event::Tick).unwrap().intent.is_none());
            assert!(r.s.action_pending(active) && r.s.closing());
            assert!(!r.s.action_pending(second));
            assert_eq!(r.s.deadline_ns(), Some(start + 3200 * MS));
            if at_timeout {
                r.now += MS;
                assert!(r.event(Event::Tick).unwrap().intent.is_none());
                assert!(!r.s.action_pending(active) && !r.s.closing());
            }
            // Both the in-time inventory and the late observation can
            // update state. Neither can issue a release after 3000 ms.
            assert!(r.frame(6, ACTIVE).unwrap().intent.is_none());
            assert!(!r.s.action_pending(active) && !r.s.closing());
            assert_eq!(r.state(active), Phase::Active);
            assert_eq!(r.b.unresolved(), None);
            assert_eq!(r.s.deadline_ns(), None);
        }
    }
}

#[test]
fn when_the_active_party_leaves_first_do_not_release_the_original_target_twice() {
    for owner in [ONE, TWO] {
        for held in [false, true] {
            let mut r = Rig::new(owner, false);
            let (active, second, serial) = closing(&mut r, held);
            let _ = receipt(&mut r, serial, Outcome::Confirmed);
            let _ = r.frame(5, &[2, 5, 3, 0, 0, 1, 4]).unwrap();
            let u = r.frame(6, &[2, 6, 2, 1, 0, 0, 2, 0, 1, 0, 0, 0]).unwrap();
            assert!(u.intent.is_none());
            assert_eq!(r.state(active), Phase::Ended);
            assert_eq!(r.state(second), Phase::Active);
            assert_eq!(r.b.unresolved(), None);
            assert!(!r.s.closing());
        }
    }
}

#[test]
fn prepared_single_release_cannot_write_after_conversion_to_group() {
    for owner in [ONE, TWO] {
        let mut r = Rig::new(owner, true);
        r.epoch = Some(43);
        r.online();
        let primary = r.active();
        let release = token(r.req(R::Hangup(primary)).unwrap());
        let _ = r.leg(A, LegState::Active, None);
        assert_eq!(r.s.take_ims(&r.b, release, r.now).err(), Some(Error::Stale));
        let u = r.finish(release, Outcome::Rejected);
        assert_eq!(u.reply.unwrap().result, Err(Error::Rejected));
        assert_eq!(r.b.unresolved(), None);
        assert_eq!(r.state(primary), Phase::Active);
        let next = r.waiting();
        assert_eq!(r.state(next), Phase::Waiting);
        assert_eq!(r.s.take_ims(&r.b, release, r.now).err(), Some(Error::Stale));
    }
}

fn leg(key: LegKey, state: LegState) -> N {
    N::Voice(E::Leg {
        key,
        state,
        detail: None,
    })
}

#[test]
fn prepared_drop_all_cannot_take_a_replacement_at_the_same_position() {
    for owner in [ONE, TWO] {
        let mut r = Rig::new(owner, true);
        r.epoch = Some(43);
        let first = r.group();
        let old = r.waiting();
        let t = token(r.req(R::HangupAll).unwrap());
        assert_eq!(t.operation, Operation::DropAll);
        let _ = r.worker(Some(old), leg(B, LegState::Ended), None).unwrap();
        let key = LegKey {
            serial: B.serial + 1,
            ..B
        };
        let next = r.leg(key, LegState::Waiting, None).announce[0].unwrap();
        assert_ne!(old, next);
        assert_eq!(r.s.take_ims(&r.b, t, r.now).err(), Some(Error::Stale));
        assert!(r
            .event(Event::Handoff {
                token: t,
                outcome: Outcome::Confirmed
            })
            .is_err());
        let _ = r.finish(t, Outcome::Rejected);
        assert_eq!(r.s.take_ims(&r.b, t, r.now).err(), Some(Error::Stale));
        assert!(!r.s.closing() && !r.s.action_pending(next));
        assert_eq!(r.state(first), Phase::Active);
        assert_eq!(r.state(old), Phase::Ended);
        assert_eq!(r.state(next), Phase::Waiting);
    }
}

#[test]
fn wrong_group_target_and_stale_control_cannot_mutate_an_active_leg() {
    for owner in [ONE, TWO] {
        let mut r = Rig::new(owner, true);
        r.epoch = Some(43);
        let first = r.group();
        let second = r.waiting();
        r.b.drain().for_each(drop);
        for (target, notice, serial) in [
            (second, leg(A, LegState::Held), None),
            (first, leg(A, LegState::Held), Some(781)),
            (second, N::Voice(E::MultiDone), None),
        ] {
            assert_eq!(
                r.worker(Some(target), notice, serial).err(),
                Some(Error::Stale)
            );
        }
        assert_eq!(r.b.drain().count(), 0);
        assert_eq!(r.state(first), Phase::Active);
        assert_eq!(r.state(second), Phase::Waiting);
        let _ = r.worker(Some(first), leg(A, LegState::Held), None).unwrap();
        assert_eq!(r.state(first), Phase::Held);
    }
}

#[test]
fn a_foreign_command_receipt_cannot_add_or_activate_an_incoming_call() {
    for owner in [ONE, TWO] {
        let mut r = Rig::new(owner, false);
        r.epoch = Some(43);
        r.online();
        assert_eq!(
            r.worker(None, N::Voice(E::Incoming(None)), Some(8)).err(),
            Some(Error::Stale)
        );
        assert!(r.s.shared_calls(&r.b).is_empty());
        let id = r.incoming();
        r.b.drain().for_each(drop);
        assert_eq!(
            r.worker(Some(id), N::Voice(E::Active), Some(8)).err(),
            Some(Error::Stale)
        );
        assert_eq!(r.state(id), Phase::Incoming);
        assert_eq!(r.b.drain().count(), 0);
        let answer = token(r.req(R::Answer(id)).unwrap());
        let _ = r.write(answer);
        let n = ims::Notice {
            binding: owner,
            operation: Some(ims::Operation::Pipe(ims::Key {
                binding: owner,
                serial: 19,
            })),
            serial: Some(answer.serial),
            kind: N::Voice(E::Active),
        };
        assert_eq!(
            r.s.observe_worker(&mut r.b, owner, r.now, 43, Some(id), &n)
                .err(),
            Some(Error::Stale)
        );
        assert_eq!(r.state(id), Phase::Incoming);
        assert!(r.s.action_pending(id));
        let _ = r
            .worker(Some(id), N::Voice(E::Active), Some(answer.serial))
            .unwrap();
        assert_eq!(r.state(id), Phase::Active);
        assert_eq!(r.b.unresolved(), None);
    }
}

#[test]
fn late_callback_never_redirects_new_dial_or_revokes_its_proposal() {
    for owner in [ONE, TWO] {
        let mut r = Rig::new(owner, false);
        r.epoch = Some(43);
        r.online();
        let old = r.incoming();
        let _ = r
            .worker(Some(old), N::Voice(E::Ended("remote".into())), None)
            .unwrap();
        assert_eq!(
            r.worker(Some(old), N::Voice(E::Incoming(None)), None).err(),
            Some(Error::Stale)
        );
        let (id, dial) = r.dial();
        let ringing = || {
            N::Voice(E::Outgoing {
                dial,
                event: CallEvent::Ringing,
            })
        };
        assert_eq!(
            r.worker(Some(old), ringing(), Some(dial)).err(),
            Some(Error::Stale)
        );
        assert_eq!(r.state(id), Phase::Dialing);
        let candidate = r
            .out(
                dial,
                CallEvent::Fallback(ims::client::Fallback::NotRegistered),
            )
            .candidate
            .unwrap();
        let t = token(
            r.req(Request::Fallback {
                candidate,
                allowed: true,
            })
            .unwrap(),
        );
        assert_eq!(
            r.worker(Some(old), ringing(), Some(dial)).err(),
            Some(Error::Stale)
        );
        assert_eq!(r.state(id), Phase::Dialing);
        let progress = r.worker(Some(id), ringing(), Some(dial)).unwrap();
        let reply = progress.reply.unwrap();
        assert_eq!(
            (reply.serial, reply.result),
            (t.serial, Err(Error::Aborted))
        );
        assert_eq!(r.state(id), Phase::Alerting);
        assert_eq!(r.s.take_fallback(&r.b, t, r.now).err(), Some(Error::Stale));
        assert_eq!(r.b.unresolved(), None);
    }
}
