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

fn drain(s: &mut State, now: u64, update: Update) -> Vec<Command> {
    drain_stop(s, now, update, None)
}

/// `last` is what the voice helper leaves behind when it stops.
fn drain_stop(s: &mut State, now: u64, mut update: Update, last: Option<&str>) -> Vec<Command> {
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
                    status: last.filter(|_| matches!(effect.command, Command::Stop { .. })),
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
            // One failure is no refusal: the headset may just not be ready.
            assert!(state.should_probe(WAKE + HFP_RESCAN_NS, true).is_none());
            assert_eq!(state.should_probe(WAKE + 1 + HFP_RESCAN_NS, true), current);
        }
    }
}

fn found(session: Session, call: Id, token: u64) -> Event<'static> {
    Event::Headset {
        session,
        call,
        connected: true,
        monotonic_ns: token,
    }
}

/// The voice goes to the headset at `now` and is back on the phone at once.
fn attempt(state: &mut State, session: Session, call: Id, now: u64) {
    assert_eq!(state.should_probe(now, true), Some((session, call)));
    assert!(matches!(
        step(state, now, found(session, call, now)).as_slice(),
        [Command::Control(Some(Control { bt: Some(_), .. }))]
    ));
    let text = format!("{now} reverted");
    step(state, now, status(session, &text));
}

#[test]
fn a_headset_which_is_not_ready_gets_more_time_and_then_rest() {
    for slot in Slot::ALL {
        {
            let (mut state, [_, leg], session) = model(Binding {
                slot,
                generation: 3,
            });
            step(&mut state, 2, roster(&leg));
            let mut now = 10;
            for n in 1..=HFP_ATTEMPTS {
                attempt(&mut state, session, leg.id, now);
                assert_eq!(state.headset_failures(), n);
                let wait = HFP_RESCAN_NS << (n - 1);
                assert!(state.should_probe(now + wait - 1, true).is_none());
                now += wait;
            }
            assert!(state.should_probe(now + WAKE, true).is_none());
            // It disconnects and connects again: a new chance at once.
            state.headset_gone();
            attempt(&mut state, session, leg.id, now + 1);
            assert_eq!(state.headset_failures(), 1);
        }
    }
}

/// Log of 24.12.2026: the bridge ended in the middle of a conversation, and
/// the voice was away from the headset for three seconds and a half.
#[test]
fn a_headset_which_carried_the_voice_gets_it_back_at_once() {
    let (mut state, [_, leg], session) = model(Binding {
        slot: Slot::One,
        generation: 3,
    });
    step(&mut state, 2, roster(&leg));
    let mut now = 10;
    for (n, wait) in [(1, 300_000_000), (2, 2 * HFP_RESCAN_NS)] {
        step(&mut state, now, found(session, leg.id, now));
        step(
            &mut state,
            now + 1,
            status(session, &format!("{now} active")),
        );
        assert!(state.properties().bluetooth_active);
        step(
            &mut state,
            now + 2,
            status(session, &format!("{now} reverted")),
        );
        assert_eq!(state.headset_failures(), n);
        assert!(state.should_probe(now + 1 + wait, true).is_none());
        now += 2 + wait;
        assert!(state.should_probe(now, true).is_some());
    }
    // The pause belongs to this call only.
    attempt(&mut state, session, leg.id, now);
    let ended = state.observe(state.owner, now + 1, Event::Calls(Calls::default()));
    drain_stop(&mut state, now + 1, ended.unwrap(), None);
    step(&mut state, now + 2, roster(&leg));
    assert!(state.should_probe(now + 3, true).is_some());
}

#[test]
fn the_word_of_the_person_counts_for_the_whole_call() {
    for slot in Slot::ALL {
        for speaker in [false, true] {
            let (mut state, [_, leg], session) = model(Binding {
                slot,
                generation: 3,
            });
            step(&mut state, 2, roster(&leg));
            select(&mut state, 8, 8);
            step(&mut state, 9, status(session, "8 active"));
            if speaker {
                for on in [true, false] {
                    let at = state.last_time + 1;
                    let u = state
                        .prepare(state.owner, state.serial + 1, at, Request::SetSpeaker(on))
                        .unwrap();
                    drain(&mut state, at, u);
                    step(&mut state, at, status(session, "8 reverted"));
                }
            } else {
                select(&mut state, 10, 0);
                step(&mut state, 11, status(session, "8 reverted"));
            }
            assert!(state.local_audio_ready());
            // No headset takes the voice back, whatever connects.
            state.headset_gone();
            assert!(state.should_probe(WAKE, true).is_none());
            // Unless the person says so. Then a failure is tried again.
            select(&mut state, WAKE, WAKE);
            let back = format!("{WAKE} reverted");
            step(&mut state, WAKE, status(session, &back));
            let later = WAKE + HFP_RESCAN_NS;
            assert_eq!(state.should_probe(later, true), Some((session, leg.id)));
        }
    }
}

#[test]
fn a_held_call_gets_its_headset_back_and_a_proved_one_starts_anew() {
    for slot in Slot::ALL {
        let (mut state, [_, mut leg], session) = model(Binding {
            slot,
            generation: 3,
        });
        step(&mut state, 2, roster(&leg));
        for _ in 0..3 {
            let now = state.last_time + 60_000_000_000;
            attempt(&mut state, session, leg.id, now);
        }
        assert_eq!(state.headset_failures(), 3);
        let now = state.last_time + 60_000_000_000;
        step(&mut state, now, found(session, leg.id, now));
        let (on, off) = (format!("{now} active"), format!("{now} reverted"));
        step(&mut state, now, status(session, &on));
        leg.phase = Phase::Held;
        let held = state.observe(state.owner, now + 1, roster(&leg)).unwrap();
        drain_stop(&mut state, now + 1, held, Some(&off));
        assert!(state.local_audio_ready());
        assert_eq!(state.headset_failures(), 3, "holding is no failure");
        leg.phase = Phase::Active;
        step(&mut state, now + 3, roster(&leg));
        let session = state.session(Helper::Voice).unwrap();
        assert_eq!(
            state.should_probe(now + HFP_RESCAN_NS, true),
            Some((session, leg.id))
        );
        // Half a minute of conversation, then the connection breaks.
        let now = now + HFP_RESCAN_NS;
        step(&mut state, now, found(session, leg.id, now));
        let (on, off) = (format!("{now} active"), format!("{now} reverted"));
        step(&mut state, now, status(session, &on));
        step(&mut state, now + 30_000_000_000, status(session, &off));
        assert_eq!(state.headset_failures(), 1);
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
