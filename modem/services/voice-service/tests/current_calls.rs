//! D18 call ownership. No transport, filesystem, worker or real clock.
mod support;

use a22x_telephony::backend::{Action, Change};
use d18::{Args, Context, Interface, Path, Route};
use ims::client::{Fallback, MultiAction};
use support::*;

const RING: &[u8] = &[2, 2, 3];
const END: &[u8] = &[2, 5, 3, 0, 0, 7, 4];
const ACTIVE: &[u8] = &[2, 6, 2, 1, 0, 0, 7, 1, 1, 0, 0, 0];
const WAITING: &[u8] = &[2, 6, 2, 2, 0, 0, 7, 1, 1, 0, 0, 0, 0, 0, 8, 0, 6, 0, 0, 0];
const MS: u64 = 1_000_000;

fn roster(r: &Rig) -> CurrentCalls {
    r.s.current_calls(&r.b, r.owner).unwrap()
}

fn cs_active(r: &mut Rig) -> Id {
    let id = r.draft();
    assert_eq!(roster(r).current, Some(id));
    assert!(roster(r).cs_live().next().is_none());
    let t = ticket(r.req(R::Start(id)).unwrap());
    let _ = r.cs_write(t);
    assert_eq!(roster(r).cs_live().collect::<Vec<_>>(), [id]);
    assert_eq!(roster(r).by_modem_id(7), None);
    let _ = r.frame(1, ACTIVE).unwrap();
    assert_eq!(roster(r).by_modem_id(7), Some(id));
    assert_eq!(r.state(id), Phase::Active);
    id
}

fn pair(r: &mut Rig) -> (Id, Id) {
    let first = cs_active(r);
    let _ = r.frame(2, RING).unwrap();
    let other = r.frame(3, WAITING).unwrap().announce[0].unwrap();
    (first, other)
}

#[test]
fn shared_sim2_selection_requires_a_fresh_attached_cs_domain() {
    let mut r = Rig::new(TWO, false);
    for raw in [Ok(""), Ok("1"), Ok("20"), Ok("2 2"), Err(Error::Aborted)] {
        assert!(r.s.voice_sim2(&r.b, raw, Some(TWO)).is_none());
    }
    for attached in [
        None,
        Some(ONE),
        Some(Binding {
            generation: TWO.generation + 1,
            ..TWO
        }),
    ] {
        assert!(r.s.voice_sim2(&r.b, Ok("2"), attached).is_none());
    }
    for state in [LineState::Home, LineState::Roaming, LineState::Searching] {
        r.b.update_line(Line { owner: TWO, state }).unwrap();
        for cs in [false, true] {
            r.s.registration(TWO, cs, true, true).unwrap();
            let expected = (cs && state.registered()).then_some(Path::SharedVoice(TWO));
            assert!(r.s.voice_sim2(&r.b, Ok(" 2\n"), Some(TWO)) == expected);
        }
    }
    r.b.update_line(Line {
        owner: TWO,
        state: LineState::Home,
    })
    .unwrap();
    let selected = r.s.voice_sim2(&r.b, Ok("2"), Some(TWO)).unwrap();
    let Route::Voice(create) = d18::call(
        Context::default(),
        selected,
        Interface::Voice,
        "CreateCall",
        Args::Fields(&[("number", Some("00008"))]),
    )
    .unwrap() else {
        panic!()
    };
    let id =
        r.s.voice_call(&mut r.b, TWO, 1, r.now, create)
            .unwrap()
            .created
            .unwrap();
    assert_eq!(r.s.voice_lane(&r.b, id), Ok(TWO));
    assert!(r.s.voice_sim2(&r.b, Ok("1"), Some(TWO)).is_none());
    assert_eq!(r.s.current_call(&r.b, ONE), Ok(None));
    assert_eq!(r.s.current_call(&r.b, TWO), Ok(Some(id)));
    assert_eq!(r.s.interrupt(TWO), None);
    assert!(r.s.voice_sim2(&r.b, Ok("2"), Some(TWO)).is_none());
    assert_eq!(r.s.voice_lane(&r.b, id), Err(Error::NotFound));
}

#[test]
fn cs_roster_matches_only_live_modem_ids_and_cancels_tones_on_release() {
    for (owner, other) in [(ONE, TWO), (TWO, ONE)] {
        let mut r = Rig::new(owner, false);
        let (a, b) = pair(&mut r);
        let list = roster(&r);
        assert_eq!(list.binding, owner);
        assert_eq!(list.current, Some(a));
        assert!(list.multiple());
        assert!(!list.is_ims_call(a) && !list.is_ims_call(b));
        assert_eq!(list.cs_live().collect::<Vec<_>>(), [a, b]);
        assert_eq!(
            (list.by_modem_id(7), list.by_modem_id(8)),
            (Some(a), Some(b))
        );
        assert_eq!(list.by_modem_id(255), None);
        assert_eq!(r.s.current_calls(&r.b, other).unwrap().by_modem_id(7), None);
        r.b.drain().for_each(drop);
        let repeated = r.frame(4, WAITING).unwrap();
        assert!(repeated.cs_transitions.iter().all(Option::is_none));
        assert_eq!(repeated.cancel_tones, None);
        assert_eq!(r.b.drain().count(), 0);
        let u = r.req(R::Hangup(a)).unwrap();
        let Some(Intent::Cs(intent)) = u.intent else {
            panic!()
        };
        assert_eq!(u.cancel_tones, Some(a));
        assert!(matches!(&intent,cs::Intent::Manage(c) if c.operation==cs::Manage::Release(7)));
        r.s.check_cs(&r.b, r.now, &intent).unwrap();
        let _ = r
            .event(Event::Cs(cs::Event::Management {
                serial: r.serial,
                outcome: Outcome::Confirmed,
            }))
            .unwrap();
        let done = r.frame(5, END).unwrap();
        assert_eq!(done.cancel_tones, Some(a));
        assert_eq!(r.state(a), Phase::Ended);
        assert_eq!(r.why(a), Reason::Ended);
        assert!(
            matches!(r.b.drain().next(),Some(Change::State { id, owner: line, .. }) if id==a && line==owner)
        );
        assert_eq!(roster(&r).current, Some(b));
        assert_eq!(roster(&r).by_modem_id(7), None);
        assert_eq!(roster(&r).by_modem_id(8), Some(b));
        assert_eq!(r.s.voice_lane(&r.b, a), Ok(owner));
        assert!(r.req(R::Hangup(a)).unwrap().intent.is_none());
        assert_eq!(r.state(b), Phase::Waiting);
    }
}

#[test]
fn replaced_caller_cannot_inherit_a_queued_inventory_or_an_old_read_failure() {
    for owner in [ONE, TWO] {
        let mut r = Rig::new(owner, false);
        let first = r.frame(1, RING).unwrap();
        let old_id = first.cs_transitions[0].unwrap().id;
        let Some(Intent::Cs(old)) = first.intent else {
            panic!()
        };
        let cs::Intent::Read(read) = &old else {
            panic!()
        };
        assert_eq!(r.s.cs().read_deadline(read), Some(r.now + 1200 * MS));
        assert_eq!(r.s.check_cs(&r.b, r.now, &old), Ok(()));
        let _ = r.frame(2, END).unwrap();
        let new = r.frame(3, RING).unwrap();
        let id = new.cs_transitions[0].unwrap().id;
        assert_ne!(id, old_id);
        assert_eq!(roster(&r).current, Some(id));
        assert_eq!(r.s.cs().read_deadline(read), None);
        assert_eq!(r.s.check_cs(&r.b, r.now, &old), Err(Error::Stale));
        assert_eq!(
            r.event(Event::Cs(cs::Event::ReadFailed { token: read.token }))
                .err(),
            Some(Error::Stale)
        );
        let Some(Intent::Cs(fresh)) = new.intent else {
            panic!()
        };
        assert_eq!(r.s.check_cs(&r.b, r.now, &fresh), Ok(()));
        r.now += 1200 * MS;
        assert_eq!(r.s.check_cs(&r.b, r.now, &fresh), Err(Error::Timeout));
        let u = r.event(Event::Tick).unwrap();
        assert_eq!(u.announce, [Some(id), None]);
        assert!(matches!(u.intent, Some(Intent::Cs(cs::Intent::Read(_)))));
        assert_eq!(r.s.check_cs(&r.b, r.now, &fresh), Err(Error::Stale));
    }
}

#[test]
fn management_expiry_refreshes_once_even_when_the_earlier_probe_is_outstanding() {
    for owner in [ONE, TWO] {
        for receipt in [None, Some(Outcome::Confirmed), Some(Outcome::Unknown)] {
            let mut r = Rig::new(owner, false);
            let (a, b) = pair(&mut r);
            let u = r.req(R::HoldAndAccept).unwrap();
            let Some(Intent::Cs(manage)) = u.intent else {
                panic!()
            };
            r.s.check_cs(&r.b, r.now, &manage).unwrap();
            let serial = r.serial;
            if let Some(outcome) = receipt {
                let _ = r
                    .event(Event::Cs(cs::Event::Management { serial, outcome }))
                    .unwrap();
            }
            let start = r.now;
            r.now = start + 800 * MS;
            let Some(Intent::Cs(first)) = r.event(Event::Tick).unwrap().intent else {
                panic!()
            };
            assert_eq!(r.s.check_cs(&r.b, r.now, &first), Ok(()));
            let cs::Intent::Read(read) = &first else {
                panic!()
            };
            let wrong = cs::Intent::Read(cs::Read {
                binding: owner,
                token: read.token,
                serial: Some(serial + 1),
            });
            assert_eq!(r.s.check_cs(&r.b, r.now, &wrong), Err(Error::Stale));
            r.now = start + 2000 * MS;
            let Some(Intent::Cs(probe)) = r.event(Event::Tick).unwrap().intent else {
                panic!()
            };
            assert_eq!(r.s.check_cs(&r.b, r.now, &first), Err(Error::Stale));
            assert_eq!(r.s.check_cs(&r.b, r.now, &probe), Ok(()));
            r.now = start + 3000 * MS;
            let timeout = r.event(Event::Tick).unwrap();
            assert_eq!(
                timeout.reply.map(|p| (p.serial, p.result)),
                receipt.is_none().then_some((serial, Err(Error::Timeout)))
            );
            assert!(timeout.audio_changed && timeout.intent.is_none());
            assert_eq!(r.s.cs().expired_change(), Some((owner, serial)));
            let repeat = r.event(Event::Tick).unwrap();
            assert!(!repeat.audio_changed && repeat.intent.is_none() && repeat.reply.is_none());
            assert!(r.s.switching() && !r.s.closing());
            assert_eq!(r.req(R::HoldAndAccept).err(), Some(Error::InProgress));
            assert!(r.s.check_cs(&r.b, r.now, &manage).is_err());
            let mut changed = WAITING.to_vec();
            changed[8] = 2;
            changed[16] = 1;
            let update = r.frame(4, &changed).unwrap();
            assert!(update.audio_changed && update.reply.is_none());
            assert_eq!(r.s.cs().expired_change(), None);
            assert_eq!(r.state(a), Phase::Held);
            assert_eq!(r.state(b), Phase::Active);
        }
    }
}

#[test]
fn grouped_ims_prefers_active_waiting_held_and_hides_a_deleted_leg() {
    for owner in [ONE, TWO] {
        let mut r = Rig::new(owner, true);
        let a = r.group();
        let b = r.waiting();
        let calls = roster(&r);
        assert_eq!(calls.current, Some(a));
        assert!(calls.is_ims_call(a) && calls.is_ims_call(b));
        assert_eq!(calls.cs_live().count(), 0);
        let t = token(r.req(R::Answer(b)).unwrap());
        let _ = r.write(t);
        let _ = r.leg(A, LegState::Held, None);
        assert_eq!(roster(&r).current, Some(b));
        let _ = r.leg(B, LegState::Active, None);
        assert_eq!(roster(&r).current, Some(b));
        let drop = token(r.req(R::Delete(b)).unwrap());
        assert_eq!(
            drop.operation,
            Operation::Multi {
                key: B,
                action: MultiAction::Drop
            }
        );
        assert_eq!(r.write(drop).hidden, Some(b));
        assert_eq!(roster(&r).current, Some(a));
        assert_eq!(roster(&r).cs_live().count(), 0);
        assert!(!roster(&r).multiple() && !roster(&r).is_ims_call(b));
        assert_eq!(r.s.voice_lane(&r.b, b), Err(Error::NotFound));
        let _ = r.leg(B, LegState::Ended, None);
        assert!(r.b.object(b).is_err());
    }
}

#[test]
fn fallback_waits_for_an_independent_decision_and_attempts_never_cross_calls() {
    for owner in [ONE, TWO] {
        let mut r = Rig::new(owner, false);
        r.online();
        let (id, serial) = r.dial();
        assert!(roster(&r).is_ims_call(id));
        let candidate = r
            .out(serial, CallEvent::Fallback(Fallback::NotRegistered))
            .candidate
            .unwrap();
        let calls = roster(&r);
        assert!(calls.contains(candidate.id) && !calls.is_ims_call(id));
        assert_eq!(calls.cs_live().count(), 0);
        assert!(r.req(R::Hangup(id)).unwrap().intent.is_none());
        assert_eq!(r.state(id), Phase::Ended);
        assert!(r
            .req(Request::Fallback {
                candidate,
                allowed: true
            })
            .is_err());
        let next = r.draft();
        assert_ne!(id, next);
        assert!(!r.s.pending(next));
        assert!(r.req(R::Hangup(id)).unwrap().intent.is_none());
        assert_eq!(roster(&r).current, Some(next));
        let t = token(r.req(R::Start(next)).unwrap());
        assert!(matches!(t.operation,Operation::Single(ticket) if ticket.action()==Action::Start));
        let _ = r.start(t);
        let _ = r.finish(t, Outcome::Unknown);
        r.now = t.deadline_ns;
        for op in [R::Hangup(next), R::Delete(next), R::Start(next)] {
            assert!(r.req(op).is_err());
        }
        assert_eq!(r.s.uncertain(), Some(t));
        assert!(r.s.action_pending(next));
    }
}

#[test]
fn claim_is_one_shot_across_gate_changes_and_the_exact_handoff_deadline() {
    for (owner, other) in [(ONE, TWO), (TWO, ONE)] {
        let mut r = Rig::new(owner, false);
        let id = r.frame(1, RING).unwrap().cs_transitions[0].unwrap().id;
        for unavailable in [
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
            r.s.set_gate(unavailable);
            assert_eq!(r.req(R::Answer(id)).err(), Some(Error::WrongState));
            assert!(!r.s.pending(id));
            assert_eq!(r.b.unresolved(), None);
        }
        r.s.set_gate(gate());
        r.serial += 1;
        let wrong = r.s.prepare(&mut r.b, other, r.serial, r.now, R::Answer(id));
        assert_eq!(wrong.err(), Some(Error::InvalidArgs));
        assert_eq!(r.b.unresolved(), None);
        let answer = ticket(r.req(R::Answer(id)).unwrap());
        assert_eq!(answer.owner(), owner);
        assert_eq!(answer.action(), Action::Answer);
        assert_eq!(r.cs_write(answer).reply.unwrap().result, Ok(()));
        assert_eq!(r.state(id), Phase::Incoming);
        r.now = answer.deadline() - 1;
        assert_eq!(r.req(R::Answer(id)).err(), Some(Error::InProgress));
        let end = ticket(r.req(R::Hangup(id)).unwrap());
        assert_eq!(
            (end.owner(), end.object(), end.action()),
            (owner, id, Action::Hangup)
        );
        assert_eq!(r.b.unresolved(), Some(end));
        assert_eq!(r.req(R::Hangup(id)).err(), Some(Error::InProgress));
        let late = r.event(Event::Cs(cs::Event::Receipt {
            ticket: answer,
            outcome: Outcome::Confirmed,
        }));
        assert_eq!(late.err(), Some(Error::Stale));
        r.now = end.deadline();
        assert_eq!(r.req(R::Hangup(id)).err(), Some(Error::WrongState));
        assert_eq!(
            r.event(Event::Tick).unwrap().reply.unwrap().result,
            Err(Error::Timeout)
        );
        assert!(r.req(R::Hangup(id)).is_err());
        assert!(r.req(R::Delete(id)).is_err());
        assert_eq!(r.b.unresolved(), Some(end));
        assert_eq!(r.s.cs().uncertain(), Some(end));
        assert_eq!(roster(&r).current, Some(id));
        assert_eq!(r.s.current_call(&r.b, other), Ok(None));
    }
}

#[test]
fn end_and_resume_uses_the_existing_pair_action_and_waits_for_inventory() {
    for owner in [ONE, TWO] {
        for resume in [false, true] {
            let mut r = Rig::new(owner, false);
            let (held, active) = pair(&mut r);
            let mut list = WAITING.to_vec();
            list[8] = 2;
            list[16] = 1;
            let _ = r.frame(4, &list).unwrap();
            let request = if resume {
                R::HangupAndAccept
            } else {
                R::Hangup(active)
            };
            let Some(Intent::Cs(intent)) = r.req(request).unwrap().intent else {
                panic!()
            };
            r.s.check_cs(&r.b, r.now, &intent).unwrap();
            let cs::Intent::Manage(c) = &intent else {
                panic!()
            };
            assert_eq!(c.binding, owner);
            assert_eq!(
                c.operation,
                if resume {
                    cs::Manage::ReleaseAndAccept
                } else {
                    cs::Manage::Release(8)
                }
            );
            let _ = r
                .event(Event::Cs(cs::Event::Management {
                    serial: c.serial,
                    outcome: Outcome::Confirmed,
                }))
                .unwrap();
            assert!(r.req(R::HangupAndAccept).is_err());
            assert_eq!(
                (r.state(held), r.state(active)),
                (Phase::Held, Phase::Active)
            );
            r.now += 800 * MS;
            assert!(matches!(
                r.event(Event::Tick).unwrap().intent,
                Some(Intent::Cs(cs::Intent::Read(_)))
            ));
            list[16] = 7;
            if resume {
                list[8] = 1;
            }
            let result = r.frame(5, &list).unwrap();
            assert!(result.intent.is_none() && result.automatic.is_none());
            assert_eq!(r.state(active), Phase::Ended);
            assert_eq!(
                r.state(held),
                if resume { Phase::Active } else { Phase::Held }
            );
            assert_eq!(roster(&r).current, Some(held));
            assert_eq!(r.s.active(&r.b), resume.then_some((owner, held)));
            assert!(r.req(R::HangupAndAccept).is_err());
        }
    }
}

#[test]
fn ims_end_and_resume_targets_the_held_leg_and_waits_for_its_confirmation() {
    for owner in [ONE, TWO] {
        let mut r = Rig::new(owner, true);
        let held = r.group();
        let active = r.waiting();
        let answer = token(r.req(R::Answer(active)).unwrap());
        let _ = r.write(answer);
        let _ = r.leg(A, LegState::Held, None);
        let _ = r.leg(B, LegState::Active, None);
        let replace = token(r.req(R::HangupAndAccept).unwrap());
        assert_eq!(
            replace.operation,
            Operation::Multi {
                key: A,
                action: MultiAction::Replace
            }
        );
        let _ = r.write(replace);
        assert!(r.req(R::HangupAndAccept).is_err());
        let release = r.leg(B, LegState::Ended, Some("local"));
        assert!(release.intent.is_none() && release.automatic.is_none());
        assert_eq!(r.state(active), Phase::Ended);
        assert_eq!(r.state(held), Phase::Held);
        assert!(r.s.action_pending(held));
        let _ = r.leg(A, LegState::Active, None);
        assert_eq!(r.s.active(&r.b), Some((owner, held)));
        assert!(!r.s.action_pending(held));
    }
}
