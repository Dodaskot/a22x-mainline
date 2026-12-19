use crate::cases::{flight, Edge, Follow, Row, FOLLOW, NOW};
use a22x_radio_core::*;

fn owner(slot: Slot, generation: u64) -> Binding {
    Binding { slot, generation }
}

fn confirmed(reverse: bool) -> (State, u64, u64, Power, Vec<String>) {
    let mut machine = State::default();
    let mut actions = vec![];
    let mut at = NOW;
    let mut generation = 1;
    let mut power = Power::Off;
    for serial in 1..=if reverse { 2 } else { 1 } {
        let off = serial == 1;
        let a = owner(Slot::One, serial);
        let b = owner(Slot::Two, serial);
        let before = Snapshot {
            idle: false,
            monotonic_ns: at,
            data_off: off,
            change: DataChange::None,
            blocked: off,
            radio: if off { Power::On } else { Power::Off },
        };
        machine.observe(b, at, Event::Sample(before)).unwrap();
        machine
            .observe(
                a,
                at,
                Event::Sample(Snapshot {
                    change: if off {
                        DataChange::Disable
                    } else {
                        DataChange::Enable
                    },
                    ..before
                }),
            )
            .unwrap();
        let request = Request::Flight {
            ims: Ims::Down,
            automatic_second: true,
        };
        let Intent::Switch {
            power: wanted,
            reason: Reason::Flight,
            ..
        } = machine.prepare(a, serial, at, request).unwrap()
        else {
            panic!("no flight edge")
        };
        assert_eq!(wanted, if off { Power::Off } else { Power::On });
        let result = Event::Result {
            serial,
            outcome: Outcome::Confirmed,
        };
        let Update::FlightChanged {
            serial: edge,
            power: actual,
            follow_ns: Some(due),
            ..
        } = machine.observe(a, at, result).unwrap()
        else {
            panic!("transition not recorded")
        };
        assert_eq!((edge, actual, due), (serial, wanted, at + FOLLOW));
        assert_eq!(machine.deadline_ns(), Some(due));
        assert!(machine.needs_generation(Slot::One) && machine.needs_generation(Slot::Two));
        actions.push("retire-both".into());
        actions.push(format!("timer={}:{}", due - at, edge));
        generation = edge;
        power = actual;
        if reverse && off {
            at += 1;
        }
    }
    (machine, generation, at, power, actions)
}

pub fn changed(edge: Edge) -> Row {
    let (state, serial, _, power, actions) = confirmed(edge == Edge::Reverse);
    Row {
        observable: flight(&actions, serial, state.deadline_ns()),
        detail: format!("power={power:?};profile_and_receiver_hooks=not_exposed;run=absent"),
    }
}

pub fn follow(f: Follow) -> Row {
    use Follow::*;
    let (mut state, serial, at, power, _) = confirmed(matches!(f, Reverse | Replaced));
    let now = at + f.age();
    let b = owner(Slot::Two, serial + 1);
    let stale = f == Replaced;
    let request = Request::Follow {
        edge: serial - u64::from(stale),
        owns_name: f != NoOwner,
        port_ready: f != NoPort,
    };
    let mut actions = vec![];
    let detail = if matches!(f, ReadFailed | MissingGeneration) {
        // With no new sample/generation there is no dispatch permission.
        // Do not synthesize a fresh generation for a failed read.
        let retired = owner(Slot::Two, serial);
        let result = state.prepare(retired, serial + 1, now, request);
        assert_eq!(result, Err(Error::Stale));
        format!("{result:?};sample=absent")
    } else {
        let snapshot = Snapshot {
            idle: false,
            monotonic_ns: now,
            data_off: power == Power::Off,
            change: DataChange::None,
            blocked: power == Power::Off,
            radio: if f == MarkerChanged { Power::On } else { power },
        };
        state.observe(b, now, Event::Sample(snapshot)).unwrap();
        let result = state.prepare(b, serial + 1, now, request);
        let detail = match result {
            Ok(Intent::Switch {
                power: actual,
                reason: Reason::Follow,
                serial: token,
                ..
            }) => {
                assert_eq!(actual, power);
                actions.push(if power == Power::Off { "off" } else { "on" }.into());
                assert_eq!(
                    state.prepare(b, token + 1, now, request),
                    Err(Error::InProgress)
                );
                // No physical dispatch. An uncertain synthetic completion
                // remains fenced even when a late confirmation arrives.
                let event = Event::Result {
                    serial: token,
                    outcome: Outcome::Unknown,
                };
                let update = state.observe(b, now, event).unwrap();
                assert!(matches!(update, Update::Uncertain { .. }));
                let late = Event::Result {
                    serial: token,
                    outcome: Outcome::Confirmed,
                };
                assert!(state.observe(b, now, late).is_err());
                assert_eq!(state.uncertain(), Some((b, token)));
                assert!(state.prepare(b, token + 1, now, request).is_err());
                "switch;late=fenced;repeat=fenced;second_check=external".to_owned()
            }
            Err(error) => {
                if !stale {
                    assert_eq!(
                        state.prepare(b, serial + 2, now, request),
                        Err(Error::Stale)
                    );
                }
                format!("{error:?}")
            }
            _ => panic!("unexpected follow action"),
        };
        assert_eq!(state.deadline_ns().is_some(), stale);
        detail
    };
    Row {
        observable: flight(&actions, serial, state.deadline_ns()),
        detail,
    }
}
