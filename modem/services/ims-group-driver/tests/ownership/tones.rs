//! Standalone rustc --test, like voice.rs. Link the locked voice service and
//! telephony libraries. Both workers and the audio executor stay in memory.
#![forbid(unsafe_code)]
#[path = "../../../voice-service/tests/support/mod.rs"]
mod support;
use support::*;

fn complete(
    r: &Rig,
    state: &mut audio::State,
    ticket: audio::Ticket,
    outcome: Outcome,
) -> audio::Update {
    assert_eq!(ticket.binding(), r.owner);
    state
        .observe(
            r.owner,
            r.now,
            audio::Event::Completed {
                ticket,
                outcome,
                status: None,
            },
        )
        .unwrap()
}

fn sync(r: &Rig, state: &mut audio::State) {
    let roster = r.s.audio_roster(&r.b).unwrap();
    let mut u = roster.apply(state, r.owner, r.now).unwrap();
    while let Some(effect) = u.effect {
        assert!(!matches!(effect.command, audio::Command::Dtmf { .. }));
        u = complete(r, state, effect.ticket, Outcome::Confirmed);
    }
}

fn press(
    r: &mut Rig,
    state: &mut audio::State,
    call: Id,
    tones: &str,
) -> Result<audio::Update, Error> {
    let intent = r.req(Request::SendDtmf { call, tones })?.intent.unwrap();
    r.s.send_tone(&r.b, state, r.now, intent)
}

fn signal(u: audio::Update, id: Id, serial: u64, event: u8) -> audio::Ticket {
    let e = u.effect.unwrap();
    assert_eq!(e.serial, Some(serial));
    assert!(matches!(e.command,audio::Command::Dtmf{
        call,signal:audio::Signal::Ims{event:n}
    } if id==call&&event==n));
    e.ticket
}

fn tick(r: &mut Rig, state: &mut audio::State, delta: u64) -> audio::Update {
    r.now += delta;
    state.observe(r.owner, r.now, audio::Event::Tick).unwrap()
}

#[test]
fn retiring_the_other_leg_cannot_take_a_queued_key_or_its_receipt() {
    for (owner, other) in [(ONE, TWO), (TWO, ONE)] {
        let mut r = Rig::new(owner, true);
        let a = r.group();
        let b = r.waiting();
        let mut state = audio::State::new(owner);
        sync(&r, &mut state);
        assert!(press(&mut r, &mut state, b, "1").is_err());
        let first = press(&mut r, &mut state, a, "a5").unwrap();
        let origin = r.serial;
        let t = signal(first, a, origin, 12);
        for stale in [
            other,
            Binding {
                generation: owner.generation + 1,
                ..owner
            },
        ] {
            assert!(matches!(
                state.observe(
                    stale,
                    r.now,
                    audio::Event::Completed {
                        ticket: t,
                        outcome: Outcome::Confirmed,
                        status: None
                    }
                ),
                Err(Error::Stale)
            ));
        }
        let u = complete(&r, &mut state, t, Outcome::Confirmed);
        assert!(u.reply.unwrap().accepted);
        let u = r.leg(B, LegState::Ended, None);
        assert_eq!(u.cancel_tones, Some(b));
        let _ = state
            .observe(owner, r.now, audio::Event::CancelTones(b))
            .unwrap();
        let newer = LegKey {
            serial: B.serial + 1,
            ..B
        };
        let c = r.leg(newer, LegState::Waiting, Some("+555")).announce[0].unwrap();
        assert_ne!(b, c);
        let stale = r.leg(B, LegState::Ended, None);
        assert!(stale.cancel_tones.is_none() && !stale.audio_changed);
        assert_eq!(r.state(c), Phase::Waiting);
        sync(&r, &mut state);
        assert!(tick(&mut r, &mut state, audio::ON_NS).effect.is_none());
        assert!(!state.tone_on());
        assert!(tick(&mut r, &mut state, audio::GAP_NS - 1).effect.is_none());
        let second = signal(tick(&mut r, &mut state, 1), a, origin, 5);
        assert_ne!(second, t);
        assert!(complete(&r, &mut state, second, Outcome::Confirmed)
            .reply
            .is_none());
        assert!(tick(&mut r, &mut state, audio::ON_NS).effect.is_none());
        assert!(!state.tone_on());
    }
}

#[test]
fn confirmed_swap_drops_the_old_queue_and_rechecks_an_unsent_intent() {
    for owner in [ONE, TWO] {
        let mut r = Rig::new(owner, true);
        let a = r.group();
        let b = r.waiting();
        let mut state = audio::State::new(owner);
        sync(&r, &mut state);
        let first = press(&mut r, &mut state, a, "12").unwrap();
        let t = signal(first, a, r.serial, 1);
        let _ = complete(&r, &mut state, t, Outcome::Confirmed);
        let intent = r
            .req(Request::SendDtmf {
                call: a,
                tones: "3",
            })
            .unwrap()
            .intent
            .unwrap();
        let u = r.leg(A, LegState::Held, None);
        assert_eq!(u.cancel_tones, Some(a));
        let _ = state
            .observe(owner, r.now, audio::Event::CancelTones(a))
            .unwrap();
        let _ = r.leg(B, LegState::Active, None);
        sync(&r, &mut state);
        assert_eq!(r.s.active(&r.b), Some((owner, b)));
        assert!(matches!(
            r.s.send_tone(&r.b, &mut state, r.now, intent),
            Err(Error::WrongState)
        ));
        assert!(tick(&mut r, &mut state, audio::ON_NS).effect.is_none());
        assert!(tick(&mut r, &mut state, audio::GAP_NS).effect.is_none());
        assert!(!state.tone_on());
        let second = press(&mut r, &mut state, b, "#").unwrap();
        let t = signal(second, b, r.serial, 11);
        let _ = complete(&r, &mut state, t, Outcome::Confirmed);
        assert!(tick(&mut r, &mut state, audio::ON_NS).effect.is_none());
        assert!(!state.tone_on());
    }
}

#[test]
fn disputed_ims_tone_never_restarts_or_sends_a_cs_stop() {
    for owner in [ONE, TWO] {
        for verdict in [Outcome::Rejected, Outcome::Unknown] {
            let mut r = Rig::new(owner, true);
            let a = r.group();
            let mut state = audio::State::new(owner);
            sync(&r, &mut state);
            let first = press(&mut r, &mut state, a, "56").unwrap();
            let t = signal(first, a, r.serial, 5);
            let failed = complete(&r, &mut state, t, verdict);
            assert!(!failed.reply.unwrap().accepted);
            assert_eq!(state.uncertain(), verdict == Outcome::Unknown);
            assert!(matches!(
                state.observe(
                    owner,
                    r.now,
                    audio::Event::Completed {
                        ticket: t,
                        outcome: Outcome::Confirmed,
                        status: None
                    }
                ),
                Err(Error::Stale)
            ));
            for delta in [audio::ON_NS, audio::GAP_NS, SECOND] {
                assert!(tick(&mut r, &mut state, delta).effect.is_none());
            }
            if verdict == Outcome::Unknown {
                assert!(matches!(
                    press(&mut r, &mut state, a, "7"),
                    Err(Error::InProgress)
                ));
                let u = state
                    .observe(owner, r.now, audio::Event::ToneIdle { ticket: t })
                    .unwrap();
                assert!(u.effect.is_none());
            }
            assert!(!state.tone_on() && !state.uncertain());
        }
    }
}

#[test]
fn multi_enable_is_bound_to_one_worker_and_one_receipt() {
    for owner in [ONE, TWO] {
        for outcome in [Outcome::Rejected, Outcome::Unknown, Outcome::Confirmed] {
            let mut r = Rig::new(owner, true);
            r.epoch = Some(7);
            let op = r
                .notice(N::Publish(E::Ready), None)
                .unwrap()
                .automatic
                .unwrap();
            assert_eq!(op, Automatic::EnableMulti);
            let t = token(r.req(Request::Automatic(op)).unwrap());
            assert!(matches!(r.start(t), ims::Command::EnableMulti));
            let _ = r.finish(t, outcome);
            assert!(r.req(Request::Automatic(op)).is_err());
            assert!(r.s.take_ims(&r.b, t, r.now).is_err());
            let notice = ims::Notice {
                binding: owner,
                serial: Some(t.serial),
                operation: None,
                kind: N::Publish(E::MultiReady),
            };
            assert!(matches!(
                r.s.observe_worker(&mut r.b, owner, r.now, 8, None, &notice),
                Err(Error::Stale)
            ));
            assert!(
                !r.notice(N::Publish(E::MultiReady), Some(t.serial + 1))
                    .unwrap()
                    .audio_changed
            );
            let u = r.notice(N::Publish(E::MultiReady), Some(t.serial)).unwrap();
            assert_eq!(u.audio_changed, outcome == Outcome::Confirmed);
            assert_eq!(r.s.uncertain(), (outcome == Outcome::Unknown).then_some(t));
        }
    }
}
