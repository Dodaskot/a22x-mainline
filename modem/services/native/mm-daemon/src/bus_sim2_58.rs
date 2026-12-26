//! D18 AutomaticCard and observation-only MM properties, without a bus.
use super::*;
use crate::{mm_properties, startup_tests::ready};
use a22x_telephony::subscription::{Binding, LineState};
use dbus::Message;

fn read(slot: Slot, fields: Interfaces, key: Option<&str>) -> Message {
    let member = if key.is_some() { "Get" } else { "GetAll" };
    let mut request = Message::new_method_call(MM, modem(slot), PROPS, member)
        .unwrap()
        .append1(MODEM);
    if let Some(key) = key {
        request = request.append1(key);
    }
    request.set_serial(1);
    validate_with(&request, PROPS, member, methods).unwrap();
    mm_properties::property(&request, member, fields).unwrap()
}

fn identity(slot: Slot, fields: impl Fn() -> Interfaces, model: &str, plugin: &str) -> Props {
    let all = read(slot, fields(), None).read1::<Props>().unwrap();
    for (key, expected) in [("Model", model), ("Plugin", plugin)] {
        let single = read(slot, fields(), Some(key)).read1::<Value>().unwrap();
        for value in [&single, &all[key]] {
            assert_eq!(&*value.0.signature(), "s");
            assert_eq!(value.0.as_str(), Some(expected));
        }
    }
    all
}

fn check(slot: Slot, radio: Radio, current: u32, supported: &[u64]) {
    let fields = || device(slot, radio);
    let all = match slot {
        Slot::One => identity(slot, fields, "MT6833", "a22x"),
        #[cfg(all(feature = "service", not(feature = "guest")))]
        Slot::Two => identity(slot, fields, "MT6833", "a22x-ipc1"),
        #[cfg(any(not(feature = "service"), feature = "guest"))]
        Slot::Two => identity(slot, fields, "MT6833", "a22x-observer"),
    };
    for key in ["CurrentCapabilities", "SupportedCapabilities"] {
        let single = read(slot, fields(), Some(key)).read1::<Value>().unwrap();
        for v in [&single, &all[key]] {
            if key == "CurrentCapabilities" {
                assert_eq!(&*v.0.signature(), "u");
                assert_eq!(v.0.as_u64(), Some(current.into()));
            } else {
                assert_eq!(&*v.0.signature(), "au");
                let values = v.0.as_iter().unwrap();
                let caps: Vec<_> = values.map(|n| n.as_u64().unwrap()).collect();
                assert_eq!(caps, supported);
            }
        }
    }
    assert_eq!(
        all["AccessTechnologies"].0.as_u64(),
        Some(radio.access.into())
    );
    assert_eq!(all["Sim"].0.as_str(), Some(&*sim(slot)));
    assert_eq!(all["MaxBearers"].0.as_u64(), Some(0));
    assert_eq!(all["MaxActiveBearers"].0.as_u64(), Some(0));
    assert_eq!(all["PrimaryPort"].0.as_str(), Some(""));
    for key in ["Ports", "Bearers"] {
        assert_eq!(all[key].0.as_iter().unwrap().count(), 0);
    }
    // Each modem lists both holders and points at its own one.
    let slots: Vec<_> = all["SimSlots"]
        .0
        .as_iter()
        .unwrap()
        .map(|p| p.as_str().unwrap().to_owned())
        .collect();
    let own = sim(slot).to_string();
    let expected = match slot {
        Slot::One => [own.as_str(), "/"],
        Slot::Two => ["/", own.as_str()],
    };
    assert_eq!(slots, expected);
    assert_eq!(
        all["PrimarySimSlot"].0.as_u64(),
        Some(u64::from(slot.number()))
    );
    if slot == Slot::Two {
        assert_eq!(all["DeviceIdentifier"].0.as_str(), Some("a22x-slot2"));
    }
}

#[test]
fn get_and_get_all_distinguish_automatic_sim2_from_observer_and_guest() {
    let rows = ready();
    check(Slot::One, rows[0].unwrap(), 8, &[8]);
    for (status, registration, access) in [
        (LineState::Searching, 4, 0),
        (LineState::Roaming, 5, 16),
        (LineState::Home, 1, 1 << 14),
    ] {
        let radio = Radio {
            status,
            registration,
            access,
            ..rows[1].unwrap()
        };
        #[cfg(all(feature = "service", not(feature = "guest")))]
        check(Slot::Two, radio, 4, &[4]);
        #[cfg(any(not(feature = "service"), feature = "guest"))]
        check(Slot::Two, radio, 0, &[]);
    }
}

#[test]
fn enabled_data_view_keeps_an_empty_bearer_list_and_a_distinct_nm_identity() {
    let slot = Slot::Two;
    let radio = ready()[1].unwrap();
    let view = crate::bearers::View {
        owner: Binding {
            slot,
            generation: 1,
        },
        config: Default::default(),
        state: radio.state(),
    };
    assert!(view.list().is_empty());
    let model = "MT6833";
    for services in [false, true] {
        let fields = || {
            let mut out = device(slot, radio);
            view.modem(&mut out);
            // Match both inputs to per_sim::overlay in Manager::projection.
            let voice = services.then(Props::new);
            crate::api::per_sim::overlay(slot, &mut out, voice, Props::new(), Props::new());
            assert_eq!(out.contains_key(VOICE), services);
            out
        };
        let all = identity(slot, fields, model, "a22x-ipc1");
        assert_eq!(all["MaxBearers"].0.as_u64(), Some(1));
        assert_eq!(all["MaxActiveBearers"].0.as_u64(), Some(1));
        assert_eq!(all["Bearers"].0.as_iter().unwrap().count(), 0);
        let port = all["PrimaryPort"].0.as_str().unwrap();
        let device_id = all["DeviceIdentifier"].0.as_str().unwrap();
        let plugin = all["Plugin"].0.as_str().unwrap();
        assert_eq!(port, "a22x-sim2");
        let sim = card(slot);
        let id = sim[SIM]["SimIdentifier"].0.as_str().unwrap();
        assert_eq!(
            a22x_network_core::profile_slot(device_id, port, id),
            Some(slot)
        );
        assert_eq!(a22x_network_core::profile_slot(plugin, port, id), None);
        #[cfg(all(feature = "service", not(feature = "guest")))]
        assert_eq!(all["CurrentCapabilities"].0.as_u64(), Some(4));
    }
}

#[test]
fn the_phone_book_lives_outside_the_modemmanager_tree() {
    use crate::bus::{mm_interface, phonebook, phonebook_slot, PHONEBOOK};
    for slot in Slot::ALL {
        let path = phonebook(slot);
        assert_eq!(&*path, format!("/org/a22x/SimPhonebook/{}", slot.number()));
        assert!(!path.starts_with("/org/freedesktop/ModemManager1"));
        assert_eq!(phonebook_slot(&path), Some(slot));
        assert_eq!(phonebook_slot(&modem(slot)), None);
    }
    assert_eq!(phonebook_slot("/org/a22x/SimPhonebook/3"), None);
    assert!(!mm_interface(PHONEBOOK));
    for name in [MODEM, REG, SIMPLE, VOICE, MESSAGING, USSD, PROPS] {
        assert!(mm_interface(name), "{name}");
    }
    for name in [EXT, AUDIO, "org.a22x.Modem.SimPhonebook"] {
        assert!(!mm_interface(name), "{name}");
    }
}
