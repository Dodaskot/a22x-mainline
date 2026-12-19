// In-memory call model. The same numeric call ID can occur in a fresh MM.
use super::*;
use a22x_telephony::{
    backend::Backend,
    subscription::{Line, LineState, Selection, Slot},
};
use std::num::NonZeroU32;

const WAKE: u64 = 120_000_000_000;

fn model(owner: Binding) -> (State, [Call; 2], Session) {
    let mut backend = Backend::new(NonZeroU32::MIN);
    backend
        .update_line(Line {
            owner,
            state: LineState::Home,
        })
        .unwrap();
    let calls = [Bearer::Cs, Bearer::Ims].map(|bearer| {
        let id = backend
            .create_call(Selection::Explicit(owner.slot), "0".into())
            .unwrap();
        backend.delete(owner, id).unwrap();
        Call {
            id,
            bearer,
            phase: Phase::Active,
            closing: false,
        }
    });
    let mut state = State::new(owner);
    step(&mut state, 1, roster(&calls[0]));
    let session = state.session(Helper::Voice).unwrap();
    (state, calls, session)
}

fn roster(call: &Call) -> Event<'_> {
    Event::Calls(Calls {
        list: std::slice::from_ref(call),
        volte_path: (call.bearer == Bearer::Ims).then_some(call.id),
        ..Calls::default()
    })
}

fn drain(s: &mut State, now: u64, mut update: Update) -> Vec<Command> {
    let mut out = vec![];
    while let Some(effect) = update.effect {
        assert!(out.len() < 8);
        out.push(effect.command);
        update = s
            .observe(
                s.owner,
                now,
                Event::Completed {
                    ticket: effect.ticket,
                    outcome: Outcome::Confirmed,
                    status: None,
                },
            )
            .unwrap();
        assert_eq!(update.fault, None);
    }
    out
}

fn step(s: &mut State, now: u64, event: Event<'_>) -> Vec<Command> {
    let update = s.observe(s.owner, now, event).unwrap();
    drain(s, now, update)
}

fn status(session: Session, value: &str) -> Event<'_> {
    Event::BluetoothPoll {
        session,
        status: Some(value),
    }
}

fn select(s: &mut State, now: u64, token: u64) {
    let request = Request::SetBluetooth {
        on: token != 0,
        monotonic_ns: token,
    };
    let u = s.prepare(s.owner, s.serial + 1, now, request).unwrap();
    assert!(matches!(drain(s, now, u).as_slice(), [Command::Control(_)]));
}

#[test]
fn discovery_waits_for_the_switch_then_recovers_after_sleep() {
    for slot in Slot::ALL {
        let owner = Binding {
            slot,
            generation: 1,
        };
        for flag in 0..6 {
            let (mut state, [mut leg, _], session) = model(owner);
            let current = Some((session, leg.id));
            let probe = |connected| Event::Headset {
                session,
                call: leg.id,
                connected,
                monotonic_ns: 7,
            };
            assert_eq!(state.should_probe(2, true), current);
            leg.closing = flag == 0;
            step(
                &mut state,
                3,
                Event::Calls(Calls {
                    list: &[leg],
                    cs_action: flag == 1,
                    cs_closing: flag == 2,
                    multi_pending: (flag == 3).then_some(leg.id),
                    multi_closing: flag == 4,
                    multi_draining: flag == 5,
                    ..Calls::default()
                }),
            );
            assert!(state.should_probe(4, true).is_none());
            assert!(matches!(
                state.observe(owner, 4, probe(true)),
                Err(Error::Stale)
            ));
            leg.closing = false;
            step(&mut state, 5, roster(&leg));
            assert_eq!(state.should_probe(6, true), current);
            assert!(step(&mut state, 6, probe(false)).is_empty());
            assert!(state.should_probe(5 + HFP_RESCAN_NS, true).is_none());
            assert_eq!(state.should_probe(6 + HFP_RESCAN_NS, true), current);
            assert!(matches!(
                step(&mut state, 6 + HFP_RESCAN_NS, probe(true)).as_slice(),
                [Command::Control(Some(Control { bt: Some(7), .. }))]
            ));
            // No activation while asleep. The original monotonic token is
            // needed even though the timeout clock advanced by two minutes.
            assert!(matches!(
                step(&mut state, WAKE, Event::Tick).as_slice(),
                [Command::Control(Some(Control {
                    bt_release: Some(7),
                    ..
                }))]
            ));
            for status in [None, Some("6 reverted"), Some("7 active")] {
                assert!(
                    step(&mut state, WAKE, Event::BluetoothPoll { session, status }).is_empty()
                );
                assert!(!state.local_audio_ready());
            }
            step(&mut state, WAKE + 1, status(session, "7 reverted"));
            assert!(state.local_audio_ready());
            assert!(state.should_probe(WAKE + HFP_RESCAN_NS, true).is_none());
        }
    }
}

#[test]
fn failed_or_disabled_manual_route_cannot_reconnect_on_its_own() {
    for slot in Slot::ALL {
        for off in [false, true] {
            let (mut state, [_, next], session) = model(Binding {
                slot,
                generation: 3,
            });
            select(&mut state, 8, 8);
            if off {
                step(&mut state, 9, status(session, "8 active"));
                select(&mut state, 10, 0);
            }
            step(&mut state, WAKE, status(session, "8 reverted"));
            assert!(state.local_audio_ready());
            assert!(state.should_probe(WAKE, true).is_none());
            step(&mut state, WAKE + 1, roster(&next));
            assert_eq!(state.should_probe(WAKE + 2, true), Some((session, next.id)));
        }
    }
}

#[test]
fn ownership_loss_cancels_the_old_route_before_a_new_generation() {
    for slot in Slot::ALL {
        let owner = Binding {
            slot,
            generation: 4,
        };
        let (mut old, _, session) = model(owner);
        select(&mut old, 8, 8);
        let cancel = old.interrupt(owner).unwrap();
        assert!(matches!(drain(&mut old, WAKE, cancel).as_slice(), [
            Command::Control(None), Command::Ringback(false),
            Command::Stop { session: stopped, grace_ms: HFP_STOP_MS },
            Command::Stop { grace_ms: WAKE_STOP_MS, .. }
        ] if *stopped == session));
        assert!(old.released() && old.should_probe(WAKE, true).is_none());
        let next = Binding {
            slot,
            generation: 5,
        };
        let (mut fresh, _, current) = model(next);
        select(&mut fresh, WAKE, 9);
        let late = status(session, "8 reverted");
        assert!(matches!(fresh.observe(next, WAKE, late), Err(Error::Stale)));
        step(&mut fresh, WAKE, status(current, "8 reverted"));
        assert!(fresh.properties().bluetooth_requested);
        step(&mut fresh, WAKE, status(current, "9 active"));
        assert!(fresh.properties().bluetooth_active);
    }
}
