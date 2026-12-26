//! Synthetic independent owner, file, card and policy changes.
use super::*;
use crate::source::Radio;
use a22x_profile_native::{Generation, Status};
use a22x_telephony::subscription::LineState;

#[test]
fn call_or_sim_replacement_on_either_line_cancels_both_switch_directions() {
    use a22x_telephony::{backend::Backend, subscription::Selection};
    use std::num::NonZeroU32;
    for selected in Slot::ALL {
        for changed in Slot::ALL {
            for change_call in [true, false] {
                let mut core = Backend::new(NonZeroU32::new(1).unwrap());
                for slot in Slot::ALL {
                    core.update_line(Line {
                        owner: Binding {
                            slot,
                            generation: 1,
                        },
                        state: LineState::Home,
                    })
                    .unwrap();
                }
                let owner = core.line(selected).owner;
                let mut work = Work::new(None);
                let turn = work.profile_turn(&core);
                assert!(Context::selection_quiet(&core, &work, &turn, owner));
                if change_call {
                    core.create_call(Selection::Explicit(changed), "555".into())
                        .unwrap();
                } else {
                    let mut line = core.line(changed);
                    line.owner.generation += 1;
                    core.update_line(line).unwrap();
                }
                assert!(!Context::selection_quiet(&core, &work, &turn, owner));
                let next = work.profile_turn(&core);
                assert_eq!(
                    Context::selection_quiet(&core, &work, &next, owner),
                    !change_call && selected != changed
                );
            }
        }
    }
}

const SECOND: Binding = Binding {
    slot: Slot::Two,
    generation: 8,
};
const INPUTS: profile::Inputs<'static> = profile::Inputs {
    data: profile::File::Bytes(
        br#"{"data_profiles_v1":{"00101":["ip","first.test"],"00102":["ipv4v6","second.test"]}}"#,
    ),
    initial: profile::File::Missing,
    mbpi: b"<r/>",
    android: br#"<apns><apn mcc="001" mnc="02" apn="second.test" type="default,supl"/></apns>"#,
    override_exists: false,
};

fn observation() -> profile::Observation {
    profile::Observation::parse(b"version=2 run_ns=1000000000 channel=195 boundary=1 card_event=3 cs_event=4 ps_event=5 epoch=1 events=5 status=READY cs=2 ps=2 cs_act=3 ps_act=3\n").unwrap()
}

fn file() -> io::Snapshot<'static> {
    io::Snapshot {
        binding: SECOND,
        card: observation().key(),
        clocks: profile::Clocks {
            boottime_ns: 3_000_000_000,
            monotonic_ns: 2_000_000_000,
        },
        inputs: INPUTS,
        lookup: profile::Lookup::Existing(profile::Pair {
            serial: 1,
            event: 8,
            source: 2_000_000_000,
            control: 1,
        }),
        attach_exists: false,
        data_enabled: true,
    }
}

#[test]
fn separate_home_rows_never_alias_the_visited_network_or_an_override() {
    let a = profile::Home::new("00101").unwrap();
    let b = profile::Home::new("00102").unwrap();
    let first = Selected::from(INPUTS, a).unwrap();
    let second = Selected::from(INPUTS, b).unwrap();
    let first = first.apn().unwrap();
    let second = second.apn().unwrap();
    assert_eq!(first.fields(), ("ip", "first.test", None));
    assert_eq!(second.fields(), ("ipv4v6", "second.test", None));
    assert!(!Selected::confirms(INPUTS, b, &first));
    assert!(!Selected::confirms(INPUTS, a, &second));
    for raw in [
        Apn::new(5, "second.test", "", "").unwrap(),
        Apn::new(6, "second.test", "test", "").unwrap(),
        Apn::new(6, "second.test", "", "test").unwrap(),
        Apn::new(6, "first.test", "", "").unwrap(),
    ] {
        assert!(!Selected::confirms(INPUTS, b, &raw));
    }
}

#[test]
fn matching_after_reserve_requires_same_pair_slot_home_and_data_policy() {
    let home = profile::Home::new("00102").unwrap();
    let key = observation().key();
    let apn = Apn::new(6, "second.test", "", "").unwrap();
    for case in 0..15 {
        let mut next = file();
        let mut owner = SECOND;
        assert!(Selected::secondary(&next, owner, key, home, &apn));
        match case {
            0 => next.inputs.override_exists = true,
            1 => next.inputs.data = profile::File::Missing,
            2 => next.inputs.data = profile::File::Invalid,
            3 => next.inputs.data = profile::File::Bytes(br#"{"data_profiles_v1":{"00102":null}}"#),
            4 => {
                next.inputs.data =
                    profile::File::Bytes(br#"{"data_profiles_v1":{"00102":["ip","second.test"]}}"#)
            }
            5 => next.data_enabled = false,
            6 => next.lookup = profile::Lookup::Unpaired,
            7 => next.lookup = profile::Lookup::Absent,
            8 => next.card.epoch += 1,
            9 => next.card.run_ns += 1,
            10 => next.card.card_event += 1,
            11 => next.binding.generation += 1,
            12 => next.binding.slot = Slot::One,
            13 => {
                owner.slot = Slot::One;
                next.binding = owner;
            }
            _ => {
                owner.generation = 0;
                next.binding = owner;
            }
        }
        assert!(
            !Selected::secondary(&next, owner, key, home, &apn),
            "case {case}"
        );
    }
}

fn lines() -> ([Line; 2], Lines) {
    let live = Slot::ALL.map(|slot| {
        let owner = Binding {
            slot,
            generation: 7 + slot as u64,
        };
        Line {
            owner,
            state: LineState::Home,
        }
    });
    let views = live.map(|l| {
        Some(Radio {
            owner: if l.owner.slot == Slot::One {
                Witness::Primary(7)
            } else {
                Witness::Secondary(Generation {
                    card: observation().key(),
                    serial: 1,
                })
            },
            card: Status::Ready,
            status: l.state,
            unlock: 1,
            registration: 1,
            access: 1 << 14,
            packet: 2,
            packet_code: Some(2),
            packet_act: None,
            circuit: true,
            quality: (0, false),
            modem_state: None,
        })
    });
    (live, views)
}

#[test]
fn both_current_owners_are_required_even_for_read_only_home() {
    let current = observation();
    let run = current.key().run_ns;
    let (baseline, radio) = lines();
    let pair = Owners::validated(baseline, radio, current, run).unwrap();
    assert!(pair.observes(SECOND, current));
    assert!(!pair.observes(
        Binding {
            generation: 9,
            ..SECOND
        },
        current
    ));
    assert!(!pair.observes(SECOND, profile::Observation::parse(b"version=2 run_ns=1000000000 channel=195 boundary=1 card_event=3 cs_event=4 ps_event=6 epoch=1 events=6 status=READY cs=2 ps=6 cs_act=3 ps_act=3\n").unwrap()));
    assert!(Owners::validated(baseline, radio, current, run + 1).is_none());
    for slot in Slot::ALL {
        let i = slot as usize;
        for case in 0..8 {
            let (mut live, mut view) = lines();
            let lane = view[i].as_mut().unwrap();
            match case {
                0 => live[i].owner.generation = 0,
                1 => live[i].state = LineState::Pin,
                2 => lane.unlock = 2,
                3 => lane.card = Status::Absent,
                4 => lane.owner = radio[1 - i].unwrap().owner,
                5 => live[i].owner.slot = baseline[1 - i].owner.slot,
                6 => match &mut lane.owner {
                    Witness::Primary(event) => *event = 0,
                    Witness::Secondary(g) => g.card.card_event += 1,
                },
                _ => view[i] = None,
            }
            assert!(
                Owners::validated(live, view, current, run).is_none(),
                "slot {i} case {case}"
            );
        }
    }
}

#[test]
fn retained_nr_requires_both_the_observed_packet_and_the_published_radio() {
    use a22x_radio_core::access::{LTE, NR};
    for (state, code, advertised) in [(LineState::Home, 2, 1), (LineState::Roaming, 6, 5)] {
        let row = format!("version=2 run_ns=1000000000 channel=195 boundary=1 card_event=3 cs_event=4 ps_event=6 epoch=1 events=6 status=READY cs={code} ps={code} cs_act=33 ps_act=36\n");
        let current = profile::Observation::parse(row.as_bytes()).unwrap();
        let run = current.key().run_ns;
        for case in 0..9 {
            let (mut live, mut radio) = lines();
            let second = radio[1].as_mut().unwrap();
            live[1].state = state;
            second.status = state;
            second.access = NR;
            second.packet_code = Some(code);
            second.registration = advertised;
            match case {
                0 => {}
                1 => second.access = LTE | NR,
                2 => second.access = LTE,
                3 => second.access = 0,
                4 => second.registration = 4,
                5 => second.packet = 1,
                6 => second.packet_code = None,
                7 => second.packet_code = Some(8 - code),
                _ => second.registration = 6 - advertised,
            }
            let pair = Owners::validated(live, radio, current, run).unwrap();
            assert_eq!(pair.observes_nr(SECOND, current), case == 0);
            assert!(!pair.observes_nr(live[0].owner, current));
            assert!(!pair.observes_nr(SECOND, observation()));
            assert!(!pair.observes_nr(
                Binding {
                    generation: 9,
                    ..SECOND
                },
                current
            ));
            assert!(Owners::validated(live, radio, current, run + 1).is_none());
        }
    }
}
