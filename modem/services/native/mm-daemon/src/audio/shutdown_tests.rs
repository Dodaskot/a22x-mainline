//! A real mixer with synthetic calls and receipts. No descriptors or helpers.
use super::{
    cleanup, interrupt, Binding, Command, Error, Event, Helper, Outcome, Request, Signal, State,
    Update,
};
use crate::voice_fixture::{Rig, ONE, TWO};
use a22x_audio_core::{Bearer, Call, Calls, Phase, Ticket};

fn completed(state: &mut State, owner: Binding, ticket: Ticket, outcome: Outcome) -> Update {
    state
        .observe(
            owner,
            100,
            Event::Completed {
                ticket,
                outcome,
                status: None,
            },
        )
        .unwrap()
}

fn start(owner: Binding, phase: Phase) -> (State, Call) {
    let call = Call {
        id: Rig::new(owner, false).draft(),
        phase,
        bearer: Bearer::Cs,
        closing: false,
    };
    let mut state = State::new(owner);
    let mut update = state
        .observe(
            owner,
            100,
            Event::Calls(Calls {
                list: &[call],
                ..Default::default()
            }),
        )
        .unwrap();
    while let Some(effect) = update.effect {
        if matches!(effect.command, Command::Start(_)) {
            assert!(!cleanup(effect.command));
        }
        update = completed(&mut state, owner, effect.ticket, Outcome::Confirmed);
    }
    (state, call)
}

#[test]
fn owned_voice_bt_and_inhibit_keep_d18_grace_and_stop_order() {
    for (owner, other) in [(ONE, TWO), (TWO, ONE)] {
        for (phase, bt, voice_ms) in [
            (Phase::RingingIn, false, None),
            (Phase::Active, false, Some(2500)),
            (Phase::Active, true, Some(7500)),
        ] {
            let (mut state, call) = start(owner, phase);
            if bt {
                let effect = state
                    .prepare(
                        owner,
                        1,
                        100,
                        Request::SetBluetooth {
                            on: true,
                            monotonic_ns: 90,
                        },
                    )
                    .unwrap()
                    .effect
                    .unwrap();
                assert!(!cleanup(effect.command));
                let _ = completed(&mut state, owner, effect.ticket, Outcome::Confirmed);
            }
            assert_eq!(
                interrupt(&mut state, other, false).err(),
                Some(Error::Stale)
            );
            let mut expected = Vec::new();
            if let Some(grace) = voice_ms {
                expected.push((state.session(Helper::Voice).unwrap(), grace));
            }
            expected.push((state.session(Helper::Inhibit).unwrap(), 500));
            let mut seen = Vec::new();
            let mut update = interrupt(&mut state, owner, false).unwrap();
            while let Some(effect) = update.effect {
                assert!(cleanup(effect.command));
                assert_eq!(effect.ticket.binding(), owner);
                if let Command::Stop { session, grace_ms } = effect.command {
                    seen.push((session, grace_ms));
                }
                update = completed(&mut state, owner, effect.ticket, Outcome::Confirmed);
            }
            assert_eq!(seen, expected);
            assert!(state.released());
            assert!(interrupt(&mut state, owner, false)
                .unwrap()
                .effect
                .is_none());
            for signal in [Signal::CsStart { ascii: b'8' }, Signal::Ims { event: 8 }] {
                assert!(!cleanup(Command::Dtmf {
                    call: call.id,
                    signal
                }));
            }
            assert!(!cleanup(Command::Ringback(true)));
        }
    }
}

#[test]
fn shutdown_during_a_pending_stop_keeps_its_ticket_and_never_resends() {
    for owner in [ONE, TWO] {
        for outcome in [Outcome::Confirmed, Outcome::Unknown] {
            let (mut state, _) = start(owner, Phase::Active);
            let mut u = state
                .observe(owner, 100, Event::Calls(Calls::default()))
                .unwrap();
            let voice = loop {
                let effect = u.effect.unwrap();
                assert!(cleanup(effect.command));
                if let Command::Stop { session, .. } = effect.command {
                    assert_eq!(session.helper, Helper::Voice);
                    break effect.ticket;
                }
                u = completed(&mut state, owner, effect.ticket, Outcome::Confirmed);
            };
            assert!(interrupt(&mut state, owner, true).unwrap().effect.is_none());
            let next = completed(&mut state, owner, voice, outcome).effect.unwrap();
            let Command::Stop { session, grace_ms } = next.command else {
                panic!("unexpected repeated removal")
            };
            assert_eq!((session.helper, grace_ms), (Helper::Inhibit, 500));
            assert_ne!(voice, next.ticket);
            assert_eq!(
                state
                    .observe(
                        owner,
                        100,
                        Event::Completed {
                            ticket: voice,
                            outcome: Outcome::Confirmed,
                            status: None
                        }
                    )
                    .err(),
                Some(Error::Stale)
            );
            assert!(
                completed(&mut state, owner, next.ticket, Outcome::Confirmed)
                    .effect
                    .is_none()
            );
            assert_eq!(state.quiescent(), outcome == Outcome::Confirmed);
            assert_eq!(state.uncertain(), outcome == Outcome::Unknown);
        }
    }
}

#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
fn no_audio_owner_needs_no_transport_or_stop() {
    let mut work = crate::engine::Work::new(None);
    assert_eq!(crate::audio::shutdown(&mut work), Ok(true));
    assert!(work.audio.is_none());
}

#[test]
fn retire_held_roster_before_consuming_the_voice_stop_receipt() {
    for owner in [ONE, TWO] {
        let (mut state, active) = start(owner, Phase::Active);
        let held = Call {
            phase: Phase::Held,
            ..active
        };
        let off = state
            .observe(
                owner,
                100,
                Event::Calls(Calls {
                    list: &[held],
                    ..Default::default()
                }),
            )
            .unwrap()
            .effect
            .unwrap();
        assert!(matches!(off.command, Command::Ringback(false)));
        let stop = completed(&mut state, owner, off.ticket, Outcome::Confirmed)
            .effect
            .unwrap();
        let Command::Stop { session, .. } = stop.command else {
            panic!("missing stop")
        };
        assert_eq!(session.helper, Helper::Voice);
        assert!(interrupt(&mut state, owner, false)
            .unwrap()
            .effect
            .is_none());
        let mut u = completed(&mut state, owner, stop.ticket, Outcome::Confirmed);
        let mut stops = vec![];
        while let Some(effect) = u.effect {
            assert!(cleanup(effect.command));
            if let Command::Stop { session, .. } = effect.command {
                stops.push(session.helper);
            }
            u = completed(&mut state, owner, effect.ticket, Outcome::Confirmed);
        }
        assert_eq!(stops, [Helper::Inhibit]);
        assert!(state.released());
    }
}

#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
fn fatal_stop_accepts_only_the_committed_local_ringing_out_voice() {
    for (owner, other) in [(ONE, TWO), (TWO, ONE)] {
        let call = Call {
            id: Rig::new(owner, false).draft(),
            phase: Phase::RingingOut,
            bearer: Bearer::Ims,
            closing: false,
        };
        let calls = Calls {
            list: &[call],
            volte_path: Some(call.id),
            ..Default::default()
        };
        let mut state = State::new(owner);
        let mut update = state.observe(owner, 100, Event::Calls(calls)).unwrap();
        while let Some(effect) = update.effect {
            assert!(super::local_ringback(&state, owner, calls).is_none());
            update = completed(&mut state, owner, effect.ticket, Outcome::Confirmed);
        }
        let voice = state.session(Helper::Voice).unwrap();
        assert_eq!(super::local_ringback(&state, owner, calls), Some(voice));
        for wrong in [
            other,
            Binding {
                generation: owner.generation + 1,
                ..owner
            },
        ] {
            assert!(super::local_ringback(&state, wrong, calls).is_none());
        }
        for invalid in [
            Calls { list: &[], ..calls },
            Calls {
                list: &[call, call],
                ..calls
            },
            Calls {
                volte_path: None,
                ..calls
            },
            Calls {
                cs_action: true,
                ..calls
            },
            Calls {
                multi_draining: true,
                ..calls
            },
        ] {
            assert!(super::local_ringback(&state, owner, invalid).is_none());
        }
        for invalid in [
            Call {
                phase: Phase::Active,
                ..call
            },
            Call {
                phase: Phase::RingingIn,
                ..call
            },
            Call {
                phase: Phase::Dialing,
                ..call
            },
            Call {
                bearer: Bearer::Cs,
                ..call
            },
            Call {
                bearer: Bearer::MultiIms,
                ..call
            },
            Call {
                closing: true,
                ..call
            },
        ] {
            assert!(super::local_ringback(
                &state,
                owner,
                Calls {
                    list: &[invalid],
                    ..calls
                }
            )
            .is_none());
        }
        let effect = state
            .prepare(owner, 1, 100, Request::SetMute(true))
            .unwrap()
            .effect
            .unwrap();
        assert!(super::local_ringback(&state, owner, calls).is_none());
        let _ = completed(&mut state, owner, effect.ticket, Outcome::Unknown);
        assert!(state.uncertain());
        assert!(super::local_ringback(&state, owner, calls).is_none());
    }
}
