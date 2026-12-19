//! A confirmed drop targets exactly one IMS leg. Keep tone admission and
//! playback bound to the active object through worker and audio transitions.
mod support;
use support::*;

fn keys(call: Id) -> Request<'static> {
    Request::SendDtmf { call, tones: "56" }
}

fn roster(r: &Rig, media: &mut audio::State) {
    let mut u =
        r.s.audio_roster(&r.b)
            .unwrap()
            .apply(media, r.owner, r.now)
            .unwrap();
    for _ in 0..12 {
        let Some(e) = u.effect else { return };
        assert_eq!(e.ticket.binding(), r.owner);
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

fn assert_key(e: &audio::Effect, owner: Binding, serial: u64, id: Id, key: u8) {
    assert_eq!((e.ticket.binding(), e.serial), (owner, Some(serial)));
    let audio::Command::Dtmf {
        call,
        signal: audio::Signal::Ims { event },
    } = e.command
    else {
        panic!("expected an IMS tone");
    };
    assert_eq!((call, event), (id, key));
}

fn replace_waiting(r: &mut Rig, old: Id) {
    let _ = r.leg(B, LegState::Ended, None);
    let key = LegKey {
        serial: B.serial + 1,
        ..B
    };
    let new = r.leg(key, LegState::Waiting, Some("+555")).announce[0].unwrap();
    assert_ne!(old, new);
    let _ = r.leg(A, LegState::Held, None);
    let _ = r.leg(key, LegState::Active, None);
    assert_eq!(r.s.active(&r.b), Some((r.owner, new)));
}

fn start(r: &mut Rig, media: &mut audio::State, id: Id, outcome: Outcome) {
    let intent = r.req(keys(id)).unwrap().intent.unwrap();
    let e =
        r.s.send_tone(&r.b, media, r.now, intent)
            .unwrap()
            .effect
            .unwrap();
    assert_key(&e, r.owner, r.serial, id, 5);
    let u = media
        .observe(
            r.owner,
            r.now,
            audio::Event::Completed {
                ticket: e.ticket,
                outcome,
                status: None,
            },
        )
        .unwrap();
    assert!(u.effect.is_none());
    assert_eq!(u.reply.unwrap().accepted, outcome == Outcome::Confirmed);
}

#[test]
fn confirmed_drop_of_waiting_or_held_leg_preserves_active_tones() {
    for owner in [ONE, TWO] {
        for swapped in [false, true] {
            for hide in [false, true] {
                let mut r = Rig::new(owner, true);
                let a = r.group();
                let b = r.waiting();
                let (active, other) = if swapped {
                    let _ = r.leg(A, LegState::Held, None);
                    let _ = r.leg(B, LegState::Active, None);
                    (b, a)
                } else {
                    (a, b)
                };
                let op = if hide {
                    R::Delete(other)
                } else {
                    R::Hangup(other)
                };
                let t = token(r.req(op).unwrap());
                assert_eq!(r.write(t).cancel_tones, Some(other));
                assert!(r.s.closing() && !r.s.switching());
                assert!(r.req(keys(other)).is_err());
                let wrong = if owner == ONE { TWO } else { ONE };
                r.serial += 1;
                assert!(matches!(
                    r.s.prepare(&mut r.b, wrong, r.serial, r.now, keys(active)),
                    Err(Error::WrongState)
                ));
                let mut media = audio::State::new(owner);
                roster(&r, &mut media);
                start(&mut r, &mut media, active, Outcome::Confirmed);
                let serial = r.serial;
                let update = r.leg(if swapped { A } else { B }, LegState::Ended, None);
                assert_eq!(update.cancel_tones, Some(other));
                assert!(media
                    .observe(owner, r.now, audio::Event::CancelTones(other))
                    .unwrap()
                    .effect
                    .is_none());
                roster(&r, &mut media);
                r.now += 150_000_000;
                assert!(media
                    .observe(owner, r.now, audio::Event::Tick)
                    .unwrap()
                    .effect
                    .is_none());
                r.now += 100_000_000;
                let e = media
                    .observe(owner, r.now, audio::Event::Tick)
                    .unwrap()
                    .effect
                    .unwrap();
                assert_key(&e, owner, serial, active, 6);
            }
        }
    }
}

#[test]
fn own_drop_drain_switch_and_unresolved_receipt_block_admission() {
    for owner in [ONE, TWO] {
        for op in 0..7 {
            let mut r = Rig::new(owner, true);
            let active = r.group();
            let other = r.waiting();
            if op == 6 {
                let pending = token(r.req(R::HoldAndAccept).unwrap());
                let _ = r.write(pending);
            }
            let t = token(
                r.req(match op {
                    0 => R::Hangup(active),
                    1 => R::Delete(active),
                    2 => R::HangupAll,
                    3 => R::HoldAndAccept,
                    _ => R::Hangup(other),
                })
                .unwrap(),
            );
            if op < 4 || op == 6 {
                let _ = r.write(t);
                if op == 6 {
                    assert!(r.s.switching() && r.s.closing());
                }
            } else {
                let _ = r.start(t);
                if op == 5 {
                    let _ = r.finish(t, Outcome::Unknown);
                    assert_eq!(r.s.uncertain(), Some(t));
                }
            }
            assert!(matches!(
                r.req(keys(active)),
                Err(Error::InProgress | Error::WrongState)
            ));
            assert!(r.req(keys(other)).is_err());
        }
    }
}

#[test]
fn prepared_tone_is_rechecked_after_leg_or_generation_change() {
    for owner in [ONE, TWO] {
        for generation in [false, true] {
            let mut r = Rig::new(owner, true);
            let a = r.group();
            let b = r.waiting();
            let t = token(r.req(R::Hangup(b)).unwrap());
            let _ = r.write(t);
            let mut media = audio::State::new(owner);
            roster(&r, &mut media);
            let intent = r.req(keys(a)).unwrap().intent.unwrap();
            if generation {
                let _ = r.s.interrupt(owner);
                let next = Binding {
                    generation: owner.generation + 1,
                    ..owner
                };
                r.b.update_line(Line {
                    owner: next,
                    state: LineState::Home,
                })
                .unwrap();
                r.s.seed(next, 0).unwrap();
            } else {
                replace_waiting(&mut r, b);
            }
            // Even a stale audio roster that still lists A cannot authorize it.
            assert!(matches!(
                r.s.send_tone(&r.b, &mut media, r.now, intent),
                Err(Error::WrongState | Error::Stale)
            ));
            assert!(!media.tone_on());
        }
    }
}

#[test]
fn no_queued_tone_survives_transfer_or_uncertain_delivery() {
    for owner in [ONE, TWO] {
        for outcome in [Outcome::Confirmed, Outcome::Unknown] {
            let mut r = Rig::new(owner, true);
            let a = r.group();
            let b = r.waiting();
            let t = token(r.req(R::Hangup(b)).unwrap());
            let _ = r.write(t);
            let mut media = audio::State::new(owner);
            roster(&r, &mut media);
            start(&mut r, &mut media, a, outcome);
            replace_waiting(&mut r, b);
            roster(&r, &mut media);
            for delta in [150_000_000, 100_000_000, SECOND] {
                r.now += delta;
                assert!(media
                    .observe(owner, r.now, audio::Event::Tick)
                    .unwrap()
                    .effect
                    .is_none());
            }
            assert_eq!(media.uncertain(), outcome == Outcome::Unknown);
        }
    }
}
