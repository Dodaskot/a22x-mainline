//! D18 watch_sim / sim_props: a retained modem can lose its SIM object
//! and see one again while neither view has authority for any operation.
use super::*;
use tests::roster;

fn display(slot: Slot, present: bool) -> Radios {
    let mut radios = roster([Some(1), Some(1)]);
    let radio = radios.get_mut(&slot).unwrap();
    radio.key.generation = 0;
    radio.release_after_answer = false;
    radio.view.registered = false;
    radio.view.lte = false;
    if !present {
        radio.view.sim = "/".into();
    }
    radio.view.properties = BTreeMap::from([
        (
            OF_MODEM,
            Fields::from([("Interfaces", Field::List(vec![OF_SIM.into()]))]),
        ),
        (OF_SIM, Fields::from([("Present", Field::Flag(present))])),
    ]);
    radios
}

#[test]
fn passive_sim_presence_changes_only_the_correct_public_slot() {
    for slot in Slot::ALL {
        for present in [true, false] {
            let old = display(slot, !present);
            let new = display(slot, present);
            let mut events = Vec::new();
            let high = transition(
                &old,
                &new,
                [1, 1],
                |prior, continuing| {
                    assert_eq!(prior.path(), continuing.unwrap().path());
                    Ok(())
                },
                |radio, previous| {
                    radio.publish(previous, |event| {
                        events.push(event);
                        Ok(())
                    })
                },
            )
            .unwrap();
            assert_eq!(high, [1, 1]);
            assert_eq!(events.len(), 1);
            let event = &events[0];
            assert_eq!(event.path().unwrap(), new[&slot].path());
            assert_eq!(event.interface().as_deref(), Some(OF_SIM));
            assert_eq!(event.member().as_deref(), Some("PropertyChanged"));
            let (field, flag) = event.read2::<String, dbus::arg::Variant<bool>>().unwrap();
            assert_eq!((field.as_str(), flag.0), ("Present", present));
            let props = new[&slot].view.map(OF_SIM).unwrap();
            assert_eq!(
                props["Present"].0.as_any().downcast_ref::<bool>(),
                Some(&present)
            );
            new[&slot]
                .publish(Some(&new[&slot]), |_| panic!("duplicate signal"))
                .unwrap();
            // Presence does not reset the last authorized generation.
            let stale = roster([Some(1), Some(1)]);
            assert_eq!(
                transition(&new, &stale, high, |_, _| panic!(), |_, _| panic!()),
                Err(Fail::Stale)
            );
        }
    }
}

#[test]
fn passive_presence_does_not_allow_rebinding_or_a_service_grant() {
    for slot in Slot::ALL {
        for fault in [
            "modem",
            "owner",
            "sim",
            "service",
            "grant",
            "registered",
            "flag",
            "live",
        ] {
            let mut old = display(slot, fault == "sim");
            let mut new = display(slot, true);
            let next = new.get_mut(&slot).unwrap();
            match fault {
                "modem" => next.view.modem = "/org/freedesktop/ModemManager1/Modem/3".into(),
                "owner" => next.epoch += 1,
                "sim" => next.view.sim = "/org/freedesktop/ModemManager1/SIM/3".into(),
                "service" => next.add(OF_VOICE, None, Fields::new()).unwrap(),
                "grant" => next.release_after_answer = true,
                "registered" => next.view.registered = true,
                "flag" => {
                    next.view
                        .properties
                        .get_mut(OF_SIM)
                        .unwrap()
                        .insert("Present", Field::Flag(false));
                }
                "live" => {
                    old.get_mut(&slot).unwrap().key.generation = 1;
                    next.key.generation = 1;
                }
                _ => unreachable!(),
            }
            let expected = if fault == "owner" {
                Fail::Owner
            } else {
                Fail::Stale
            };
            assert_eq!(
                transition(&old, &new, [1, 1], |_, _| panic!(), |_, _| panic!()),
                Err(expected),
                "{fault}"
            );
        }
    }
}
