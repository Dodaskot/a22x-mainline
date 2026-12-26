// SPDX-License-Identifier: GPL-2.0-or-later
use super::*;
use crate::bus::MM;
use dbus::arg::ArgType;

#[test]
fn current_registration_has_independent_rows_for_both_sims() {
    let states = [None, Some(None), Some(Some(false)), Some(Some(true))];
    for first in states {
        for second in states {
            let pair = [first, second];
            let seen = observe(
                |slot| {
                    let i = slot as usize;
                    pair[i].map(|_| {
                        (
                            Binding {
                                slot,
                                generation: 4,
                            },
                            8 + i as u64,
                        )
                    })
                },
                |owner| pair[owner.slot as usize].unwrap(),
            );
            let mut query = Message::new_method_call(MM, ROOT, EXT, "GetImsRegistration").unwrap();
            query.set_serial(6);
            let reply = query.method_return().append2(1u32, encode(seen));
            let (version, rows) = reply.read2::<u32, Rows>().unwrap();
            assert_eq!(version, 1);
            assert_eq!(rows.len(), pair.iter().flatten().count());
            for slot in Slot::ALL {
                let i = slot as usize;
                if let Some(state) = pair[i] {
                    let expected = state.map_or(0, |v| 1 + u32::from(v));
                    assert_eq!(
                        rows[&modem(slot)],
                        (sim(slot), u32::from(slot.number()), 8 + i as u64, expected)
                    );
                } else {
                    assert!(!rows.contains_key(&modem(slot)));
                }
            }
        }
    }
}

#[test]
fn registration_does_not_consult_an_unbound_line() {
    for case in 0..4 {
        let view = observe(
            |slot| {
                let b = Binding {
                    slot,
                    generation: 1,
                };
                match case {
                    0 => None,
                    1 => Some((Binding { generation: 0, ..b }, 3)),
                    2 => Some((b, 0)),
                    _ => Some((
                        Binding {
                            slot: Slot::ALL[1 - slot as usize],
                            ..b
                        },
                        3,
                    )),
                }
            },
            |_| panic!("not a published line"),
        );
        assert_eq!(view, [None, None]);
    }
}

#[test]
fn registration_signals_only_a_new_observation_or_identity() {
    let mut cache = Published::default();
    let up = Some((1, Some(true)));
    let down = Some((1, Some(false)));
    let changed = Some((2, Some(true)));
    let unknown = Some((1, None));
    assert!(cache.update([None, None]).is_none());
    for transition in [
        [up, None],
        [up, up],
        [up, changed],
        [down, changed],
        [unknown, changed],
        [None, changed],
        [None, None],
    ] {
        let signal = cache.update(transition).unwrap();
        assert_eq!(signal.member().as_deref(), Some("ImsRegistrationChanged"));
        assert_eq!(signal.path().as_deref(), Some(ROOT));
        assert_eq!(signal.interface().as_deref(), Some(EXT));
        assert_eq!(signal.iter_init().arg_type(), ArgType::Invalid);
        for _ in 0..512 {
            assert!(cache.update(transition).is_none());
        }
    }
}
