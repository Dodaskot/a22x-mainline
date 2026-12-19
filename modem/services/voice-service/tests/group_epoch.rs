//! All receipts are in-memory. The worker generation and call object are
//! independent of the externally assigned MM request number.
mod support;
use a22x_telephony::backend::Change;
use ims::client::MultiAction;
use support::*;

const EPOCH: u64 = 20;

fn notice(owner: Binding, serial: Option<u64>, event: E) -> ims::Notice {
    ims::Notice {
        binding: owner,
        serial,
        operation: None,
        kind: N::Voice(event),
    }
}

fn leg(owner: Binding, key: LegKey, state: LegState, serial: Option<u64>) -> ims::Notice {
    notice(
        owner,
        serial,
        E::Leg {
            key,
            state,
            detail: None,
        },
    )
}

fn target(r: &Rig, n: &ims::Notice) -> Result<Option<Id>, Error> {
    r.s.group_target(r.owner, EPOCH, n)
}

fn deliver(r: &mut Rig, n: &ims::Notice) -> Update<'static> {
    let id = target(r, n).unwrap();
    r.s.observe_worker(&mut r.b, r.owner, r.now, EPOCH, id, n)
        .unwrap()
}

fn group(owner: Binding) -> (Rig, Id, Id) {
    let mut r = Rig::new(owner, true);
    r.epoch = Some(EPOCH);
    r.online();
    let a = r.active();
    let first = leg(owner, A, LegState::Active, None);
    assert_eq!(target(&r, &first), Ok(Some(a)));
    let _ = deliver(&mut r, &first);
    let wait = leg(owner, B, LegState::Waiting, None);
    assert_eq!(target(&r, &wait), Ok(None));
    let b = deliver(&mut r, &wait).announce[0].unwrap();
    assert_eq!(target(&r, &wait), Ok(Some(b)));
    (r, a, b)
}

#[test]
fn management_profile_and_live_ims_hold_are_independent_for_both_slots() {
    for owner in [ONE, TWO] {
        for cs in [false, true] {
            for ims in [false, true] {
                let mut r = Rig::with_groups(owner, cs, ims);
                r.epoch = Some(EPOCH);
                assert_eq!(r.s.call_management(cs), cs || ims);
                r.online();
                let a = r.active();
                assert!(!r.s.can_hold(&r.b, a));
                let active = leg(owner, A, LegState::Active, None);
                if !ims {
                    assert_eq!(target(&r, &active), Err(Error::Stale));
                    assert!(r.req(R::SetHeld(a, true)).is_err());
                    continue;
                }
                let _ = deliver(&mut r, &active);
                assert!(r.s.can_hold(&r.b, a));
                let t = token(r.req(R::SetHeld(a, true)).unwrap());
                assert_eq!(r.s.group_command_target(t, EPOCH), Ok(Some((a, a))));
                assert!(matches!(
                    r.start(t),
                    ims::Command::Multi {
                        key: A,
                        action: MultiAction::Hold
                    }
                ));
                let _ = r.finish(t, Outcome::Confirmed);
                assert!(!r.s.can_hold(&r.b, a));
                let _ = deliver(&mut r, &leg(owner, A, LegState::Failed, Some(t.serial)));
                assert!(r.s.can_hold(&r.b, a));
                let waiting =
                    deliver(&mut r, &leg(owner, B, LegState::Waiting, None)).announce[0].unwrap();
                assert!(!r.s.can_hold(&r.b, a) && !r.s.can_hold(&r.b, waiting));
                assert!(r.req(R::SetHeld(a, true)).is_err());
                assert!(r.s.call_management(cs));
            }
        }
    }
}

#[test]
fn legacy_hangup_can_overtake_first_active_but_only_done_releases_it() {
    for owner in [ONE, TWO] {
        for hide in [false, true] {
            let mut r = Rig::new(owner, true);
            r.epoch = Some(EPOCH);
            r.online();
            let a = r.active();
            let t = token(
                r.req(if hide { R::Delete(a) } else { R::Hangup(a) })
                    .unwrap(),
            );
            assert!(matches!(t.operation, Operation::Single(_)));
            let _ = r.write(t);
            r.b.drain().for_each(drop);
            let active = leg(owner, A, LegState::Active, None);
            let done = notice(owner, None, E::MultiDone);
            assert_eq!(target(&r, &active), Ok(Some(a)));
            assert_eq!(
                target(&r, &leg(owner, A, LegState::Active, Some(t.serial))),
                Err(Error::Stale)
            );
            assert_eq!(
                target(&r, &leg(owner, B, LegState::Waiting, None)),
                Err(Error::Stale)
            );
            assert_eq!(
                r.s.group_target(owner, EPOCH + 1, &active),
                Err(Error::Stale)
            );
            let u = deliver(&mut r, &active);
            assert!(!u.audio_changed && u.intent.is_none() && u.automatic.is_none());
            assert_eq!(u.announce, [None; 2]);
            assert_eq!(r.b.drain().count(), 0);
            assert!(!r.s.owns_ims());
            assert_eq!(r.b.object(a).is_err(), hide);
            if !hide {
                assert_eq!(r.state(a), Phase::Ended);
            }
            assert_eq!(target(&r, &done), Ok(Some(a)));
            let _ = deliver(&mut r, &done);
            assert_eq!(target(&r, &done), Err(Error::Stale));
            assert_eq!(target(&r, &active), Err(Error::Stale));
            assert_eq!(r.b.drain().count(), 0);
            let next = r.active();
            assert_ne!(a, next);
            assert_eq!(target(&r, &active), Err(Error::Stale));
            let fresh = leg(
                owner,
                LegKey {
                    serial: A.serial + 1,
                    ..A
                },
                LegState::Active,
                None,
            );
            assert_eq!(target(&r, &fresh), Ok(Some(next)));
            let _ = deliver(&mut r, &fresh);
            assert!(r.s.can_hold(&r.b, next));
        }
        let mut r = Rig::new(owner, true);
        r.epoch = Some(EPOCH);
        r.online();
        let (a, _) = r.dial();
        let t = token(r.req(R::Hangup(a)).unwrap());
        let _ = r.write(t);
        assert_eq!(
            target(&r, &leg(owner, A, LegState::Active, None)),
            Err(Error::Stale)
        );
        assert_eq!(
            target(&r, &notice(owner, None, E::MultiDone)),
            Err(Error::Stale)
        );
    }
}

#[test]
fn crossed_hold_does_not_consume_a_drop_even_after_delete() {
    for owner in [ONE, TWO] {
        for hide in [false, true] {
            let (mut r, a, b) = group(owner);
            let t = token(
                r.req(if hide { R::Delete(a) } else { R::Hangup(a) })
                    .unwrap(),
            );
            assert_eq!(r.s.group_command_target(t, EPOCH), Ok(Some((a, a))));
            let mut writes = 0;
            let drop =
                r.s.dispatch_ims(&mut r.b, t, r.now, |line, serial, command| {
                    writes += 1;
                    assert_eq!((line, serial), (owner, t.serial));
                    assert!(matches!(
                        command,
                        ims::Command::Multi {
                            key: A,
                            action: MultiAction::Drop
                        }
                    ));
                    Ok(ims::Receipt {
                        key: ims::Key {
                            binding: line,
                            serial: 200,
                        },
                        serial: Some(serial),
                        delivery: ims::Delivery::Written,
                    })
                })
                .unwrap();
            assert_eq!(writes, 1);
            assert_eq!(drop.hidden, hide.then_some(a));
            assert_eq!(drop.cancel_tones, Some(a));
            let held = deliver(&mut r, &leg(owner, A, LegState::Held, None));
            assert_eq!(held.cancel_tones, Some(a));
            assert_eq!(r.state(a), Phase::Held);
            assert!(r.s.closing());
            if !hide {
                assert!(r.req(R::Hangup(a)).unwrap().intent.is_none());
            }
            assert_eq!(
                target(&r, &leg(owner, A, LegState::Ended, Some(t.serial + 1))),
                Err(Error::Stale)
            );
            let end = leg(owner, A, LegState::Ended, Some(t.serial));
            assert_eq!(target(&r, &end), Ok(Some(a)));
            let u = deliver(&mut r, &end);
            assert_eq!(u.cancel_tones, Some(a));
            assert_eq!(u.mm_finish.map(|f| f.id), (!hide).then_some(a));
            assert_eq!(r.b.object(a).is_err(), hide);
            assert_eq!(target(&r, &end), Err(Error::Stale));
            assert_eq!(r.state(b), Phase::Waiting);
            assert!(!r.s.closing());
            let _ = deliver(&mut r, &leg(owner, B, LegState::Active, None));
            assert_eq!(r.s.active(&r.b), Some((owner, b)));
        }
    }
}

#[test]
fn a_changed_peer_invalidates_switches_but_not_an_exact_single_drop() {
    for owner in [ONE, TWO] {
        for req in [R::HoldAndAccept, R::HangupAndAccept, R::HangupAll] {
            let (mut r, a, b) = group(owner);
            let t = token(r.req(req).unwrap());
            assert!(r.s.group_command_target(t, EPOCH).is_ok());
            let _ = deliver(&mut r, &leg(owner, A, LegState::Ended, None));
            assert_eq!(r.state(a), Phase::Ended);
            assert_eq!(r.state(b), Phase::Waiting);
            assert_eq!(r.s.group_command_target(t, EPOCH), Err(Error::Stale));
            let _ = r.finish(t, Outcome::Rejected);
            assert!(!r.s.switching() && !r.s.closing());
        }
        let (mut r, a, b) = group(owner);
        let t = token(r.req(R::Hangup(a)).unwrap());
        let _ = deliver(&mut r, &leg(owner, B, LegState::Ended, None));
        let fresh = LegKey {
            serial: B.serial + 1,
            ..B
        };
        let c = deliver(&mut r, &leg(owner, fresh, LegState::Waiting, None)).announce[0].unwrap();
        assert_ne!(b, c);
        assert_eq!(r.s.group_command_target(t, EPOCH), Ok(Some((a, a))));
        assert_eq!(r.write(t).cancel_tones, Some(a));
        let _ = deliver(&mut r, &leg(owner, A, LegState::Ended, Some(t.serial)));
        assert_eq!(r.state(c), Phase::Waiting);
        assert!(!r.s.closing());
    }
}

#[test]
fn late_drop_all_does_not_target_a_replacement_or_authorize_another_write() {
    for owner in [ONE, TWO] {
        for promoted in [false, true] {
            let (mut r, a, b) = group(owner);
            let t = token(r.req(R::HangupAll).unwrap());
            assert_eq!(r.s.group_command_target(t, EPOCH), Ok(Some((a, a))));
            assert!(matches!(r.start(t), ims::Command::DropAll));
            let _ = deliver(&mut r, &leg(owner, B, LegState::Ended, None));
            let fresh = LegKey {
                serial: B.serial + 1,
                ..B
            };
            let c =
                deliver(&mut r, &leg(owner, fresh, LegState::Waiting, None)).announce[0].unwrap();
            assert_ne!(b, c);
            assert!(!r.s.action_pending(c));
            let _ = deliver(&mut r, &leg(owner, A, LegState::Held, None));
            if promoted {
                let _ = deliver(&mut r, &leg(owner, fresh, LegState::Active, None));
            }
            let u = r.finish(t, Outcome::Confirmed);
            assert_eq!(u.cancel_tones, None);
            assert!(r.s.closing());
            assert!(r.req(R::HangupAll).unwrap().intent.is_none());
            assert_eq!(r.req(R::Hangup(c)).err(), Some(Error::WrongState));
            let _ = deliver(&mut r, &leg(owner, fresh, LegState::Active, None));
            assert_eq!(
                r.state(c),
                if promoted {
                    Phase::Active
                } else {
                    Phase::Waiting
                }
            );
            let u = deliver(&mut r, &notice(owner, Some(t.serial), E::MultiDone));
            assert_eq!(u.cancel_tones, promoted.then_some(c));
            assert!(!r.s.owns_ims());
        }
    }
}

#[test]
fn done_retires_surviving_leg_before_recycled_first_position() {
    for owner in [ONE, TWO] {
        let (mut r, a, b) = group(owner);
        let t = token(r.req(R::HoldAndAccept).unwrap());
        let _ = r.write(t);
        let _ = deliver(&mut r, &leg(owner, A, LegState::Held, None));
        let _ = deliver(&mut r, &leg(owner, B, LegState::Active, Some(t.serial)));
        let _ = deliver(&mut r, &leg(owner, A, LegState::Ended, None));
        let fresh = LegKey {
            serial: B.serial + 1,
            ..A
        };
        let c = deliver(&mut r, &leg(owner, fresh, LegState::Waiting, None)).announce[0].unwrap();
        r.b.drain().for_each(drop);
        let done = notice(owner, None, E::MultiDone);
        assert_eq!(target(&r, &done), Ok(Some(a)));
        assert_eq!(deliver(&mut r, &done).cancel_tones, Some(b));
        let order: Vec<_> =
            r.b.drain()
                .map(|change| match change {
                    Change::State {
                        id, owner: line, ..
                    } => (line, id),
                    _ => panic!("unexpected group teardown notification"),
                })
                .collect();
        assert_eq!(order, [(owner, b), (owner, c)]);
        assert_eq!(
            (r.why(a), r.why(b), r.why(c)),
            (Reason::Ended, Reason::Failed, Reason::Failed)
        );
        assert_eq!(target(&r, &done), Err(Error::Stale));
        assert!(!r.s.owns_ims());
    }
}

#[test]
fn attributes_exact_leg_across_handoff_replacement_and_group_end() {
    for (owner, foreign) in [(ONE, TWO), (TWO, ONE)] {
        let (mut r, a, b) = group(owner);
        let prior = leg(owner, B, LegState::Ended, None);
        assert_eq!(target(&r, &prior), Ok(Some(b)));
        assert_eq!(
            r.s.group_target(owner, EPOCH + 1, &prior),
            Err(Error::Stale)
        );
        assert_eq!(
            target(&r, &leg(foreign, B, LegState::Ended, None)),
            Err(Error::Stale)
        );
        let t = token(r.req(R::HoldAndAccept).unwrap());
        assert_eq!(r.s.group_command_target(t, EPOCH), Ok(Some((a, b))));
        assert_eq!(r.s.group_command_target(t, EPOCH + 1), Err(Error::Stale));
        let _ = r.write(t);
        assert_eq!(r.s.group_command_target(t, EPOCH), Err(Error::Stale));
        let _ = deliver(&mut r, &leg(owner, A, LegState::Held, None));
        assert!(r.s.switching());
        assert_eq!(
            target(&r, &leg(owner, B, LegState::Active, Some(t.serial + 1))),
            Err(Error::Stale)
        );
        let _ = deliver(&mut r, &leg(owner, B, LegState::Active, Some(t.serial)));
        assert_eq!(r.s.active(&r.b), Some((owner, b)));
        assert!(!r.s.switching());
        let _ = deliver(&mut r, &prior);
        let next = LegKey {
            serial: B.serial + 1,
            ..B
        };
        let new = deliver(&mut r, &leg(owner, next, LegState::Waiting, None)).announce[0].unwrap();
        assert_ne!(b, new);
        assert_eq!(target(&r, &prior), Err(Error::Stale));
        assert_eq!(r.state(new), Phase::Waiting);
        let _ = deliver(&mut r, &leg(owner, A, LegState::Ended, None));
        let done = notice(owner, None, E::MultiDone);
        assert_eq!(target(&r, &done), Ok(Some(a)));
        let _ = deliver(&mut r, &done);
        assert!(!r.s.owns_ims());
        assert_eq!(target(&r, &done), Err(Error::Stale));
    }
}

#[test]
fn worker_revocation_blocks_prepared_commands_and_old_events() {
    for owner in [ONE, TWO] {
        for all in [false, true] {
            let (mut r, a, b) = group(owner);
            let t = token(
                r.req(if all { R::HangupAll } else { R::Hangup(b) })
                    .unwrap(),
            );
            assert_eq!(
                r.s.group_command_target(t, EPOCH),
                Ok(Some((a, if all { a } else { b })))
            );
            let n = leg(owner, A, LegState::Held, None);
            let reply = r.s.interrupt(owner).unwrap();
            assert_eq!(
                (reply.binding, reply.serial, reply.result),
                (owner, t.serial, Err(Error::Aborted))
            );
            assert_eq!(r.s.group_command_target(t, EPOCH), Err(Error::Stale));
            assert!(matches!(r.s.take_ims(&r.b, t, r.now), Err(Error::Stale)));
            assert_eq!(target(&r, &n), Err(Error::Stale));
            assert!(r
                .s
                .observe_worker(&mut r.b, owner, r.now, EPOCH, Some(a), &n)
                .is_err());
        }
    }
}

#[test]
fn enable_is_separate_from_cs_management_and_bound_to_one_worker() {
    for owner in [ONE, TWO] {
        for allowed in [false, true] {
            let mut r = Rig::with_groups(owner, true, allowed);
            r.epoch = Some(EPOCH);
            let u = r.notice(N::Publish(E::Ready), None).unwrap();
            assert_eq!(u.automatic, allowed.then_some(Automatic::EnableMulti));
            if let Some(op) = u.automatic {
                let t = token(r.req(Request::Automatic(op)).unwrap());
                assert_eq!(r.s.group_command_target(t, EPOCH), Ok(None));
                assert_eq!(r.s.group_command_target(t, EPOCH + 1), Err(Error::Stale));
                let _ = r.write(t);
                assert_eq!(r.s.group_command_target(t, EPOCH), Err(Error::Stale));
            }
        }
    }
}

fn sync(r: &Rig, media: &mut audio::State) {
    let mut u =
        r.s.audio_roster(&r.b)
            .unwrap()
            .apply(media, r.owner, r.now)
            .unwrap();
    for _ in 0..12 {
        let Some(e) = u.effect else { return };
        assert!(!matches!(e.command, audio::Command::Dtmf { .. }));
        u = media
            .observe(
                r.owner,
                r.now,
                audio::Event::Completed {
                    ticket: e.ticket,
                    outcome: Outcome::Confirmed,
                    status: None,
                },
            )
            .unwrap();
    }
    panic!("media did not settle");
}

#[test]
fn uncertain_switch_cancels_the_gap_even_when_notifications_are_coalesced() {
    for owner in [ONE, TWO] {
        for outcome in [Outcome::Rejected, Outcome::Unknown, Outcome::Confirmed] {
            let (mut r, a, _) = group(owner);
            let mut media = audio::State::new(owner);
            sync(&r, &mut media);
            let i = r
                .req(Request::SendDtmf {
                    call: a,
                    tones: "12",
                })
                .unwrap()
                .intent
                .unwrap();
            let serial = r.serial;
            let first =
                r.s.send_tone(&r.b, &mut media, r.now, i)
                    .unwrap()
                    .effect
                    .unwrap();
            assert!(
                matches!(first.command,audio::Command::Dtmf{call,signal:audio::Signal::Ims{event:1}} if call==a)
            );
            let _ = media
                .observe(
                    owner,
                    r.now,
                    audio::Event::Completed {
                        ticket: first.ticket,
                        outcome: Outcome::Confirmed,
                        status: None,
                    },
                )
                .unwrap();
            r.now += 150_000_000;
            assert!(media
                .observe(owner, r.now, audio::Event::Tick)
                .unwrap()
                .effect
                .is_none());
            let t = token(r.req(R::HoldAndAccept).unwrap());
            let _ = r.start(t);
            let u = r.finish(t, outcome);
            assert_eq!(u.cancel_tones, (outcome != Outcome::Rejected).then_some(a));
            // Only the final roster reaches the audio owner on this turn.
            sync(&r, &mut media);
            r.now += 100_000_000;
            let tick = media.observe(owner, r.now, audio::Event::Tick).unwrap();
            if outcome == Outcome::Rejected {
                let e = tick.effect.unwrap();
                assert_eq!((e.ticket.binding(), e.serial), (owner, Some(serial)));
                assert!(
                    matches!(e.command,audio::Command::Dtmf{call,signal:audio::Signal::Ims{event:2}} if call==a)
                );
            } else {
                assert!(tick.effect.is_none());
                assert_eq!(media.deadline_ns(), None);
                assert_eq!(r.s.uncertain(), (outcome == Outcome::Unknown).then_some(t));
                assert!(r.s.take_ims(&r.b, t, r.now).is_err());
            }
        }
    }
}
