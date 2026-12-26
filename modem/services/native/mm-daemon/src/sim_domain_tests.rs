//! Only in-memory public MM messages. No profile writes or radio actions.
use super::super::publish::{RadioFields, RadioUpdates};
use super::*;
use crate::bus::{card, device, modem, Props, MODEM, REG, SIM};
use a22x_telephony::subscription::Binding;

fn owner(generation: u64) -> Binding {
    Binding {
        slot: Slot::Two,
        generation,
    }
}

fn view(radio: Radio, network: Network) -> RadioFields {
    let mut fields = RadioFields::base(radio, radio.state());
    fields.network = network;
    fields
}

fn unregistered(serial: u64) -> Radio {
    Radio {
        status: LineState::Searching,
        registration: 4,
        modem_state: Some(6),
        ..super::tests::ready(serial)
    }
}

fn display(registration: u32) -> DisplayDomains {
    DisplayDomains {
        modem_state: 8,
        registration,
        access_technologies: 1 << 14,
        active: true,
    }
}

#[test]
fn the_two_public_snapshots_and_signals_share_one_registration_view() -> Result<()> {
    for registration in [1, 5] {
        let radio = unregistered(1);
        let mut published = Published::default();
        assert_eq!(published.observe(radio, Some(0)), None);
        let raw = published.network(radio, 6);
        let mut updates = RadioUpdates::default();
        updates
            .update(Slot::Two, Some((owner(1), view(radio, raw))))
            .emit(Slot::Two, true, |_| panic!("unexpected initial signal"))?;
        published.supplement = Some(display(registration));
        let confirmed = published.network(radio, 6);
        assert_eq!(confirmed.registration, registration);
        // Removing the extra observation restores the source's actual
        // values, including data-state overrides, without granting service.
        published.invalidate_domains();
        let reverted = published.network(radio, 6);
        assert_eq!(reverted, raw);
        for (old, new) in [(raw, confirmed), (confirmed, reverted)] {
            let mut fields = device(Slot::Two, radio);
            view(radio, new)
                .delta(RadioFields::base(radio, radio.state()))
                .project(&mut fields);
            assert_eq!(fields[MODEM]["State"].0.as_i64(), Some(new.state.into()));
            assert_eq!(
                fields[MODEM]["AccessTechnologies"].0.as_u64(),
                Some(new.access.into())
            );
            assert_eq!(
                fields[REG]["RegistrationState"].0.as_u64(),
                Some(new.registration.into())
            );
            assert_eq!(fields[REG]["PacketServiceState"].0.as_u64(), Some(0));
            assert_eq!(card(Slot::Two)[SIM]["Active"].0.as_i64(), Some(1));
            let mut events = Vec::new();
            let current = Some((owner(1), view(radio, new)));
            updates
                .update(Slot::Two, current)
                .emit(Slot::Two, true, |event| {
                    events.push(event);
                    Ok(())
                })?;
            updates
                .update(Slot::Two, current)
                .emit(Slot::Two, true, |_| panic!("duplicate"))?;
            assert_eq!(events.len(), 3);
            for (event, name, size) in [(&events[0], MODEM, 2), (&events[1], REG, 1)] {
                assert_eq!(event.path().as_deref(), Some(&*modem(Slot::Two)));
                let (interface, changed, invalidated) =
                    event.read3::<String, Props, Vec<String>>().unwrap();
                assert_eq!(interface, name);
                assert_eq!(changed.len(), size);
                assert!(invalidated.is_empty());
                for (key, value) in changed {
                    let actual = &fields[name][&key].0;
                    assert_eq!(actual.signature(), value.0.signature());
                    assert_eq!(actual.as_i64(), value.0.as_i64());
                    assert_eq!(actual.as_u64(), value.0.as_u64());
                }
            }
            assert_eq!(events[2].member().as_deref(), Some("StateChanged"));
            assert_eq!(
                events[2].read3::<i32, i32, u32>().unwrap(),
                (old.state, new.state, 0)
            );
        }
        assert!(!radio.status.registered());
        assert_eq!(published.measured(radio), Some(false));
    }
    Ok(())
}

#[test]
fn a_new_owner_real_domain_or_bearer_always_takes_precedence() {
    let source = unregistered(1);
    let mut published = Published::default();
    let _ = published.observe(source, Some(1));
    published.supplement = Some(display(1));
    let active = published.network(source, 6);
    assert_eq!(active.state, 8);
    assert_ne!(active.registration, source.registration);
    let mut updates = RadioUpdates::default();
    updates
        .update(Slot::Two, Some((owner(1), view(source, active))))
        .emit(Slot::Two, true, |_| panic!("unexpected initial signal"))
        .unwrap();
    for radio in [
        unregistered(2),
        Radio {
            packet: 1,
            ..source
        },
        Radio {
            packet_code: Some(6),
            packet_act: None,
            ..source
        },
        Radio {
            circuit: true,
            ..source
        },
        Radio {
            access: 16,
            ..source
        },
        Radio {
            unlock: 2,
            ..source
        },
        Radio {
            owner: Witness::Primary(7),
            ..source
        },
        Radio {
            status: LineState::Roaming,
            registration: 5,
            access: 8,
            ..source
        },
    ] {
        let state = radio.state();
        assert_eq!(
            published.network(radio, state),
            Network {
                state,
                registration: radio.registration,
                access: radio.access
            }
        );
    }
    assert_eq!(published.network(source, 11).state, 11);
    assert_eq!(published.network(source, 11).registration, 4);
    let next = unregistered(2);
    updates
        .update(
            Slot::Two,
            Some((owner(2), view(next, published.network(next, 6)))),
        )
        .emit(Slot::Two, true, |_| panic!("cross-owner signal"))
        .unwrap();
    assert_eq!(published.observe(source, None), Some(0));
    assert_ne!(published.network(source, 6), active);
}
