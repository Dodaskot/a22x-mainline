mod support;
use a22x_telephony::backend::{Action, Change, Start};
use support::*;

const RING: &[u8] = &[2, 2, 3];
const UP: &[u8] = &[2, 5, 3, 0, 0, 1, 3];
const DOWN: &[u8] = &[2, 5, 3, 0, 0, 1, 4];
const LIVE: &[u8] = &[2, 6, 2, 1, 0, 0, 1, 1, 1, 0, 0, 0];
const WAIT: &[u8] = &[
    2, 6, 2, 2, 0, 0, 1, 1, 1, 0, 0, 0, 0, 0, 2, 0, 6, 0, 3, 0, b'5', b'5', b'5',
];

#[test]
fn media_roster_retains_pending_guards_and_rejects_foreign_leases() {
    for (owner, other) in [(ONE, TWO), (TWO, ONE)] {
        let mut r = Rig::new(owner, false);
        assert_eq!(r.s.audio_roster(&r.b).unwrap(), AudioSnapshot::default());
        let id = r.draft();
        let draft = r.s.audio_roster(&r.b).unwrap();
        assert!(!draft.calls().cs_action);
        let t = ticket(r.req(R::Start(id)).unwrap());
        let claimed = r.s.audio_roster(&r.b).unwrap();
        assert_ne!(draft, claimed);
        assert!(claimed.calls().cs_action);
        assert_eq!(
            claimed
                .apply(&mut audio::State::new(other), other, r.now)
                .err(),
            Some(Error::Stale)
        );
        let _ = r.cs_write(t);
        let _ = r.frame(1, LIVE).unwrap();
        let confirmed = r.s.audio_roster(&r.b).unwrap();
        assert!(!confirmed.calls().cs_action && r.s.pending(id));
        assert_eq!(confirmed.owner, Some(owner));
        assert_ne!(claimed, confirmed);
        assert_eq!(confirmed, r.s.audio_roster(&r.b).unwrap());

        let mut r = Rig::new(owner, true);
        let id = r.group();
        let active = r.s.audio_roster(&r.b).unwrap();
        let t = token(r.req(R::SetHeld(id, true)).unwrap());
        let before_write = r.s.audio_roster(&r.b).unwrap();
        assert_ne!(active, before_write);
        assert!(before_write.calls().cs_action && !before_write.calls().multi_closing);
        let _ = r.start(t);
        let _ = r.finish(t, Outcome::Unknown);
        let disputed = r.s.audio_roster(&r.b).unwrap();
        assert!(disputed.calls().cs_action && !disputed.calls().multi_closing);
        assert_eq!(disputed.calls().volte_path, Some(id));
        assert_eq!(r.s.uncertain(), Some(t));
        assert!(r.req(R::SetHeld(id, true)).is_err());
    }
}

#[test]
fn submitted_cs_ticket_and_pair_action_publish_exact_changes_on_both_lines() {
    for owner in [ONE, TWO] {
        for release in [false, true] {
            for outcome in [Outcome::Confirmed, Outcome::Unknown] {
                let mut r = Rig::new(owner, false);
                let a = r.draft();
                let Start::Submit(t) = r.b.begin(a, Action::Start, r.now).unwrap() else {
                    panic!()
                };
                assert_eq!(ticket(r.req(R::Submit(t)).unwrap()), t);
                assert!(r.s.action_pending(a));
                assert!(r.req(R::Submit(t)).is_err());
                let _ = r.cs_write(t);
                assert!(r.s.action_pending(a));
                let _ = r.frame(1, LIVE).unwrap();
                assert!(r.s.pending(a) && !r.s.action_pending(a));
                assert!(r.req(R::Start(a)).is_err());
                let _ = r.frame(2, RING).unwrap();
                let b = r.frame(3, WAIT).unwrap().announce[0].unwrap();
                assert!(!r.s.action_pending(b));
                let request = || {
                    if release {
                        R::HangupAndAccept
                    } else {
                        R::HoldAndAccept
                    }
                };
                let u = r.req(request()).unwrap();
                assert!(u.audio_changed && u.reply.is_none());
                assert_eq!(u.cancel_tones, Some(a));
                let Some(Intent::Cs(intent)) = u.intent else {
                    panic!()
                };
                r.s.check_cs(&r.b, r.now, &intent).unwrap();
                let cs::Intent::Manage(c) = &intent else {
                    panic!()
                };
                assert_eq!((c.binding, c.serial), (owner, r.serial));
                assert_eq!(
                    c.operation,
                    if release {
                        cs::Manage::ReleaseAndAccept
                    } else {
                        cs::Manage::HoldAndAccept
                    }
                );
                assert!([a, b].iter().all(|id| r.s.action_pending(*id)));
                let _ = r.b.drain().count();
                let ack = || {
                    Event::Cs(cs::Event::Management {
                        serial: c.serial,
                        outcome,
                    })
                };
                let reply = r.event(ack()).unwrap().reply.unwrap();
                assert_eq!(r.s.check_cs(&r.b, r.now, &intent), Err(Error::Stale));
                assert_eq!((reply.binding, reply.serial), (owner, c.serial));
                assert_eq!(
                    reply.result,
                    if outcome == Outcome::Unknown {
                        Err(Error::Timeout)
                    } else {
                        Ok(())
                    }
                );
                assert_eq!(r.event(ack()).err(), Some(Error::Stale));
                assert_eq!(r.req(request()).err(), Some(Error::InProgress));
                assert!([a, b].iter().all(|id| r.s.action_pending(*id)));
                assert_eq!(r.b.drain().count(), 0);
                r.now += 800_000_000;
                let read = r.event(Event::Tick).unwrap();
                assert!(matches!(read.intent, Some(Intent::Cs(cs::Intent::Read(_)))));
                let mut table = WAIT.to_vec();
                table[8] = if release { 7 } else { 2 };
                table[16] = 1;
                let done = r.frame(4, &table).unwrap();
                assert!(done.audio_changed && done.reply.is_none());
                assert_eq!(r.s.active(&r.b), Some((owner, b)));
                assert_eq!(r.state(a), if release { Phase::Ended } else { Phase::Held });
                assert!([a, b].iter().all(|id| !r.s.action_pending(*id)));
                let changed =
                    r.b.drain()
                        .filter_map(|change| match change {
                            Change::State {
                                id, owner: line, ..
                            } if line == owner => Some(id),
                            _ => None,
                        })
                        .collect::<Vec<_>>();
                assert_eq!(changed, [a, b]);
            }
        }
    }
}

#[test]
fn answer_waits_for_active_and_failed_release_stays_fenced() {
    for owner in [ONE, TWO] {
        let mut r = Rig::new(owner, false);
        let _ = r.frame(1, RING).unwrap();
        let a = r.s.list(&r.b, owner).unwrap()[0];
        let t = ticket(r.req(R::Answer(a)).unwrap());
        let intent = cs::Intent::Submit {
            binding: owner,
            serial: r.serial,
            ticket: t,
        };
        assert_eq!(r.s.check_cs(&r.b, r.now, &intent), Ok(()));
        let _ = r.cs_write(t);
        assert!(r.s.action_pending(a));
        assert_eq!(r.s.check_cs(&r.b, r.now, &intent), Err(Error::Stale));
        let _ = r.frame(2, UP).unwrap();
        assert!(!r.s.action_pending(a) && r.s.pending(a));
        let release = ticket(r.req(R::Hangup(a)).unwrap());
        let receipt = |outcome| {
            Event::Cs(cs::Event::Receipt {
                ticket: release,
                outcome,
            })
        };
        let _ = r.event(receipt(Outcome::Unknown)).unwrap();
        assert_eq!(r.s.cs().uncertain(), Some(release));
        assert!(r.s.action_pending(a));
        assert!(r.req(R::Hangup(a)).is_err());
        let u = r.event(receipt(Outcome::Rejected)).unwrap();
        assert!(u.reply.is_none());
        assert!(!r.s.action_pending(a) && r.s.pending(a));
        assert!(r.req(R::Hangup(a)).is_err());
    }
}

#[test]
fn fresh_gate_serial_operation_and_roster_are_required_before_handoff() {
    for owner in [ONE, TWO] {
        let mut r = Rig::new(owner, false);
        let id = r.draft();
        let t = ticket(r.req(R::Start(id)).unwrap());
        let altered = cs::Intent::Submit {
            binding: owner,
            serial: r.serial + 1,
            ticket: t,
        };
        assert_eq!(r.s.check_cs(&r.b, r.now, &altered), Err(Error::Stale));
        let _ = r.cs_write(t);
        let _ = r.frame(1, LIVE).unwrap();
        let _ = r.frame(2, RING).unwrap();
        let _ = r.frame(3, WAIT).unwrap();
        let Some(Intent::Cs(intent)) = r.req(R::HangupAndAccept).unwrap().intent else {
            panic!()
        };
        for (serial, operation) in [
            (r.serial + 1, cs::Manage::ReleaseAndAccept),
            (r.serial, cs::Manage::HoldAndAccept),
        ] {
            let altered = cs::Intent::Manage(cs::Change {
                binding: owner,
                serial,
                operation,
            });
            assert_eq!(r.s.check_cs(&r.b, r.now, &altered), Err(Error::Stale));
        }
        r.s.set_gate(Gate {
            tone_on: true,
            ..gate()
        });
        assert_eq!(r.s.check_cs(&r.b, r.now, &intent), Err(Error::InProgress));
        r.s.set_gate(Gate {
            local_audio_ready: false,
            ..gate()
        });
        assert_eq!(r.s.check_cs(&r.b, r.now, &intent), Err(Error::WrongState));
        r.s.set_gate(gate());
        assert_eq!(r.s.check_cs(&r.b, r.now, &intent), Ok(()));
        r.now += 3 * SECOND;
        assert_eq!(r.s.check_cs(&r.b, r.now, &intent), Err(Error::Timeout));
        r.b.call_observed(owner, id, Phase::Ended, Reason::Ended)
            .unwrap();
        assert_eq!(r.s.check_cs(&r.b, r.now, &intent), Err(Error::Stale));
    }
}

#[test]
fn poll_missing_reseeds_transient_keeps_and_bad_row_does_not_skip_the_next() {
    for owner in [ONE, TWO] {
        let mut r = Rig::new(owner, false);
        let seed = [Row {
            sequence: 2,
            bytes: RING,
        }];
        let rows = [
            Row {
                sequence: 1,
                bytes: UP,
            },
            Row {
                sequence: 3,
                bytes: &[2],
            },
            Row {
                sequence: 3,
                bytes: UP,
            },
            Row {
                sequence: 4,
                bytes: RING,
            },
        ];
        for p in [Poll::Missing, Poll::Rows(&seed), Poll::Transient] {
            assert_eq!(
                r.s.call_poll(&mut r.b, owner, r.now, p, |_| panic!())
                    .unwrap(),
                0
            );
        }
        let mut results = vec![];
        let count =
            r.s.call_poll(&mut r.b, owner, r.now, Poll::Rows(&rows), |u| {
                results.push(u.map(|v| v.intent))
            })
            .unwrap();
        assert_eq!(count, 2);
        assert!(matches!(results[0], Err(Error::Protocol)));
        assert!(matches!(
            results[1],
            Ok(Some(Intent::Cs(cs::Intent::Read(_))))
        ));
        assert_eq!(r.s.cursor(owner), Ok(Some(4)));
        assert_eq!(r.frame(4, DOWN).err(), Some(Error::Stale));
        let id = r.s.list(&r.b, owner).unwrap()[0];
        r.now += 700_000_000;
        assert_eq!(r.event(Event::Tick).unwrap().announce[0], Some(id));
        assert_eq!(r.event(Event::Tick).unwrap().announce[0], None);
        r.owner = if owner == ONE { TWO } else { ONE };
        let _ = r.frame(1, UP).unwrap();
        let _ = r.frame(2, RING).unwrap();
        assert_eq!(r.state(id), Phase::Incoming);
        assert!(r.s.list(&r.b, r.owner).unwrap().is_empty());
        r.owner = owner;
        let t = ticket(r.req(R::Answer(id)).unwrap());
        let reply = r.cs_write(t).reply.unwrap();
        assert_eq!((reply.binding, reply.serial), (owner, r.serial));
        let _ = r.frame(5, UP).unwrap();
        assert_eq!(r.s.active(&r.b), Some((owner, id)));
        assert_eq!(r.frame(6, DOWN).unwrap().cancel_tones, Some(id));
    }
}

#[test]
fn shared_sequence_across_cs_and_ims_and_no_cross_bearer_release() {
    let mut r = Rig::new(TWO, false);
    r.online();
    for _ in 0..5 {
        let id = r.incoming();
        let _ = r.send(E::Ended("remote".into()));
        let _ = r.req(R::Delete(id)).unwrap();
    }
    let _ = r.frame(1, RING).unwrap();
    let a = r.s.list(&r.b, TWO).unwrap()[0];
    let _ = r.frame(2, DOWN).unwrap();
    let b = r.incoming();
    assert_ne!(a, b);
    let _ = r.frame(3, DOWN).unwrap();
    assert_eq!(r.state(b), Phase::Incoming);
    let _ = r.send(E::Ended("remote".into()));
    assert_eq!(r.frame(3, RING).err(), Some(Error::Stale));
}

#[test]
fn hangup_all_only_completes_after_the_same_survivor() {
    for owner in [ONE, TWO] {
        let mut r = Rig::new(owner, false);
        let a = r.draft();
        let t = ticket(r.req(R::Start(a)).unwrap());
        let _ = r.cs_write(t);
        let _ = r.frame(1, LIVE).unwrap();
        let _ = r.frame(2, RING).unwrap();
        let b = r.frame(3, WAIT).unwrap().announce[0].unwrap();
        assert!(!r.s.can_hold(&r.b, a));
        let u = r.req(R::HangupAll).unwrap();
        let Some(Intent::Cs(cs::Intent::Manage(c))) = u.intent else {
            panic!()
        };
        assert_eq!(c.binding, owner);
        assert_eq!(c.operation, cs::Manage::DropWaiting);
        let reply = r
            .event(Event::Cs(cs::Event::Management {
                serial: c.serial,
                outcome: Outcome::Confirmed,
            }))
            .unwrap()
            .reply
            .unwrap();
        assert_eq!((reply.binding, reply.serial), (owner, c.serial));
        assert!(r.req(R::HangupAll).unwrap().intent.is_none());
        let _ = r.frame(4, &[2, 5, 3, 0, 0, 2, 4]).unwrap();
        assert_eq!(r.state(b), Phase::Ended);
        let Some(Intent::Cs(cs::Intent::Submit {
            serial,
            binding,
            ticket,
        })) = r.frame(5, LIVE).unwrap().intent
        else {
            panic!()
        };
        assert_eq!((serial, binding, ticket.object()), (c.serial, owner, a));
        assert!(r.cs_write(ticket).reply.is_none());
        assert_eq!(r.state(a), Phase::Ended);
    }
}

#[test]
fn full_media_snapshot_drives_real_audio_state_and_correct_dtmf_bearer() {
    for multi in [false, true] {
        let mut r = Rig::new(TWO, multi);
        let id = if multi {
            r.group()
        } else {
            let id = r.draft();
            let t = ticket(r.req(R::Start(id)).unwrap());
            let _ = r.cs_write(t);
            let _ = r.frame(1, UP).unwrap();
            id
        };
        let mut media = audio::State::new(TWO);
        let snap = r.s.audio_snapshot(&r.b).unwrap();
        assert!(snap.apply(&mut media, ONE, r.now).is_err());
        let mut step = snap.apply(&mut media, TWO, r.now).unwrap();
        for _ in 0..8 {
            let Some(effect) = step.effect.take() else {
                break;
            };
            step = media
                .observe(
                    TWO,
                    r.now,
                    audio::Event::Completed {
                        ticket: effect.ticket,
                        outcome: Outcome::Confirmed,
                        status: None,
                    },
                )
                .unwrap();
        }
        assert!(step.effect.is_none());
        let intent = r
            .req(Request::SendDtmf {
                call: id,
                tones: "5",
            })
            .unwrap()
            .intent
            .unwrap();
        let step = r.s.send_tone(&r.b, &mut media, r.now, intent).unwrap();
        let e = step.effect.unwrap();
        assert_eq!(e.serial, Some(r.serial));
        let audio::Command::Dtmf { call, signal } = e.command else {
            panic!()
        };
        assert_eq!(call, id);
        assert!(
            signal
                == if multi {
                    audio::Signal::Ims { event: 5 }
                } else {
                    audio::Signal::CsStart { ascii: b'5' }
                }
        );
        let reply = media
            .observe(
                TWO,
                r.now,
                audio::Event::Completed {
                    ticket: e.ticket,
                    outcome: Outcome::Confirmed,
                    status: None,
                },
            )
            .unwrap()
            .reply
            .unwrap();
        assert_eq!((reply.binding, reply.serial), (TWO, r.serial));
    }
}

#[test]
fn cs_permission_and_domain_are_fresh_before_submission() {
    let mut r = Rig::new(TWO, false);
    let id = r.draft();
    let Some(Intent::Cs(intent)) = r.req(R::Start(id)).unwrap().intent else {
        panic!()
    };
    assert_eq!(r.s.check_cs(&r.b, r.now, &intent), Ok(()));
    r.s.set_gate(Gate {
        owns_bus_name: false,
        ..gate()
    });
    assert_eq!(r.s.check_cs(&r.b, r.now, &intent), Err(Error::WrongState));
    r.s.set_gate(gate());
    r.s.registration(TWO, false, false, false).unwrap();
    assert_eq!(r.s.check_cs(&r.b, r.now, &intent), Err(Error::WrongState));
    let cs::Intent::Submit { ticket, .. } = intent else {
        panic!()
    };
    let _ = r
        .event(Event::Cs(cs::Event::Receipt {
            ticket,
            outcome: Outcome::Rejected,
        }))
        .unwrap();
    assert_eq!(r.why(id), Reason::Failed);
}
