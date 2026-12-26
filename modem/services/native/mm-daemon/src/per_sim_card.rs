//! Validate the fresh card sample against the line retained by Wire.
use crate::source::{Radio, Witness};
use a22x_n084_io::{Binding, Error, Slot};
use a22x_profile_native::Status;

pub(super) fn card_now(
    owner: Binding,
    expected: Witness,
    fresh: Option<Radio>,
) -> Result<Radio, Error> {
    let radio = fresh.ok_or(Error::Stale)?;
    let same = match (owner.slot, expected, radio.owner) {
        (Slot::One, Witness::Primary(a), Witness::Primary(b)) => a != 0 && a == b,
        (Slot::Two, Witness::Secondary(a), Witness::Secondary(b)) => {
            // The new sampler has its own local serial. Wire::current already
            // checked the exact public binding before taking the sample.
            // A matching empty or impossible card key is not a witness.
            // These are the bounds of a READY registration::Snapshot.
            a.serial != 0
                && b.serial != 0
                && a.card == b.card
                && !matches!(a.card.run_ns, 0 | u64::MAX)
                && a.card.epoch != 0
                && a.card.epoch <= a.card.card_event
                && a.card.card_event < u64::MAX
        }
        _ => false,
    };
    if owner.generation == 0
        || !same
        || radio.card != Status::Ready
        || radio.unlock != 1
        || !radio.status.unlocked()
    {
        return Err(Error::Stale);
    }
    Ok(radio)
}

#[cfg(test)]
mod tests {
    use super::*;
    use a22x_profile_native::{CardKey, Generation};
    use a22x_telephony::subscription::LineState;

    fn ready(owner: Witness) -> Radio {
        Radio {
            owner,
            card: Status::Ready,
            status: LineState::Searching,
            unlock: 1,
            registration: 4,
            access: 0,
            packet: 0,
            packet_code: None,
            packet_act: None,
            circuit: false,
            quality: (0, false),
            modem_state: None,
        }
    }

    #[test]
    fn primary_requires_the_same_ready_event_in_its_own_slot() {
        let owner = Binding {
            slot: Slot::One,
            generation: 1,
        };
        for event in [1, u32::MAX] {
            let expected = Witness::Primary(event);
            let r = ready(expected);
            assert_eq!(card_now(owner, expected, Some(r)), Ok(r));
            for bad in [
                None,
                Some(ready(Witness::Primary(event.wrapping_add(1)))),
                Some(Radio {
                    card: Status::Pin,
                    ..r
                }),
                Some(Radio { unlock: 2, ..r }),
                Some(Radio {
                    status: LineState::Absent,
                    ..r
                }),
            ] {
                assert_eq!(card_now(owner, expected, bad), Err(Error::Stale));
            }
            for unavailable in [
                Binding {
                    generation: 0,
                    ..owner
                },
                Binding {
                    slot: Slot::Two,
                    ..owner
                },
            ] {
                assert_eq!(card_now(unavailable, expected, Some(r)), Err(Error::Stale));
            }
        }
        let zero = Witness::Primary(0);
        assert_eq!(card_now(owner, zero, Some(ready(zero))), Err(Error::Stale));
    }

    #[test]
    fn secondary_matches_the_whole_witness_across_independent_samplers() {
        let owner = Binding {
            slot: Slot::Two,
            generation: 4,
        };
        let card = CardKey {
            run_ns: 50,
            epoch: 2,
            card_event: 8,
        };
        let expected = Witness::Secondary(Generation { card, serial: 3 });
        let fresh = |card, serial| ready(Witness::Secondary(Generation { card, serial }));
        let r = fresh(card, 1);
        assert_eq!(card_now(owner, expected, Some(r)), Ok(r));
        for bad in [
            fresh(CardKey { run_ns: 51, ..card }, 3),
            fresh(CardKey { epoch: 3, ..card }, 3),
            fresh(
                CardKey {
                    card_event: 9,
                    ..card
                },
                3,
            ),
            fresh(card, 0),
            ready(Witness::Primary(8)),
            Radio {
                card: Status::Puk,
                ..r
            },
        ] {
            assert_eq!(card_now(owner, expected, Some(bad)), Err(Error::Stale));
        }
    }

    #[test]
    fn matching_placeholder_keys_do_not_identify_a_ready_secondary() {
        let owner = Binding {
            slot: Slot::Two,
            generation: 1,
        };
        for run_ns in [0, 1, u64::MAX] {
            for epoch in [0, 1, 2, u64::MAX] {
                for card_event in [0, 1, 2, u64::MAX - 1, u64::MAX] {
                    let card = CardKey {
                        run_ns,
                        epoch,
                        card_event,
                    };
                    let make = |serial| Witness::Secondary(Generation { card, serial });
                    let sample = ready(make(1));
                    let valid = run_ns == 1 && epoch > 0 && (epoch..u64::MAX).contains(&card_event);
                    assert_eq!(
                        card_now(owner, make(7), Some(sample)),
                        if valid { Ok(sample) } else { Err(Error::Stale) }
                    );
                    assert_eq!(card_now(owner, make(0), Some(sample)), Err(Error::Stale));
                }
            }
        }
    }
}
