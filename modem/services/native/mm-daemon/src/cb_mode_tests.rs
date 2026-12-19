//! Synthetic R1 profile lines and in-memory MM events. No bus or helper.
use super::tests::{passive_fixture, OWNER};
use super::*;
use AdmissionState::{Live, Lost, Waiting};

const NEXT: Binding = Binding {
    generation: 2,
    ..OWNER
};

#[test]
fn omitted_and_unknown_cb_modes_preserve_passive_reception_only() {
    let pinned = include_str!("../profile/a22x-modemd-r1.service.in");
    assert!(passive_profile(pinned));
    for mode in ["", "unknown", "LOCAL-V1", "local-v10", "local-v1 "] {
        assert!(passive_profile(&format!(
            "{pinned}\nEnvironment=A22X_CB_PROFILE={mode}"
        )));
    }
    // D18's sole explicit channel policy cannot be selected by R1.
    assert!(!passive_profile(&format!(
        "{pinned}\nEnvironment=A22X_CB_PROFILE=local-v1"
    )));
}

#[test]
fn only_the_current_sim1_gets_one_interface_when_pairing_completes() {
    let (mut cb, _) = passive_fixture();
    assert!(!cb.active(Live, None));
    assert!(!cb.active(Live, Some(OWNER)));
    cb.bind(OWNER, Witness::Primary(1)).unwrap();
    for owner in [
        None,
        Some(NEXT),
        Some(Binding {
            slot: Slot::Two,
            ..OWNER
        }),
        Some(Binding {
            generation: 0,
            ..OWNER
        }),
    ] {
        assert!(!cb.active(Live, owner));
    }
    for _ in 0..2 {
        assert!(!cb.active(Waiting, Some(OWNER)));
        assert!(cb.take_events(Waiting, Some(OWNER)).is_empty());
    }
    assert!(cb.active(Live, Some(OWNER)));
    let added = cb.take_events(Live, Some(OWNER));
    assert_eq!(added.len(), 1);
    assert_eq!(added[0].path().as_deref(), Some(ROOT));
    assert_eq!(added[0].interface().as_deref(), Some(OM));
    assert_eq!(added[0].member().as_deref(), Some("InterfacesAdded"));
    let (path, fields) = added[0].read2::<ObjectPath, Interfaces>().unwrap();
    assert_eq!(path, modem(Slot::One));
    assert_eq!(fields.len(), 1);
    let props = &fields[CELL];
    assert_eq!(props.len(), 2);
    for (name, signature) in [("CellBroadcasts", "ao"), ("Channels", "a(uu)")] {
        assert_eq!(&*props[name].0.signature(), signature);
        assert_eq!(props[name].0.as_iter().unwrap().count(), 0);
    }
    assert!(cb.take_events(Live, Some(OWNER)).is_empty());
    assert!(!cb.active(Lost, Some(OWNER)));
    assert!(cb.take_events(Lost, Some(OWNER)).is_empty());
}

#[test]
fn a_stale_body_cannot_follow_a_withdrawal_or_lost_service_owner() {
    for lost in [false, true] {
        let (mut cb, _) = passive_fixture();
        cb.bind(OWNER, Witness::Primary(1)).unwrap();
        let id = (42, 50);
        cb.messages.publish(id, None, &mut cb.outgoing).unwrap();
        let path = cb.messages.paths().pop().unwrap();
        let added = cb.take_events(Live, Some(OWNER));
        assert_eq!(added.len(), 2);
        assert_eq!(added[1].read1::<ObjectPath>().unwrap(), path);
        cb.messages
            .publish(id, Some("A".into()), &mut cb.outgoing)
            .unwrap();
        assert_eq!(cb.outgoing.len(), 1);
        assert_eq!(cb.outgoing[0].path().as_deref(), Some(&*path));
        let state = if lost { Lost } else { Live };
        let current = if lost { OWNER } else { NEXT };
        assert!(!cb.active(state, Some(current)));
        assert!(cb.take_events(state, Some(current)).is_empty());
        assert!(!cb.busy());
        cb.interrupt(OWNER).unwrap();
        assert!(cb.messages.discover(&path).is_none());
        if lost {
            assert!(cb.take_events(Lost, None).is_empty());
        } else {
            // A card withdrawal while MM still owns the name clears
            // the list, then deletes the old path, before parent removal.
            let batch = cb.take_events(Live, None);
            assert_eq!(batch.len(), 2);
            let (iface, fields, _) = batch[0].read3::<String, Props, Vec<String>>().unwrap();
            assert_eq!(iface, CELL);
            assert_eq!(fields.len(), 1);
            assert_eq!(fields["CellBroadcasts"].0.as_iter().unwrap().count(), 0);
            assert_eq!(batch[1].member().as_deref(), Some("Deleted"));
            assert_eq!(batch[1].read1::<ObjectPath>().unwrap(), path);
            cb.bind(NEXT, Witness::Primary(2)).unwrap();
            assert!(cb.active(Live, Some(NEXT)));
            assert!(cb.take_events(Live, Some(NEXT)).is_empty());
            assert!(cb.messages.paths().is_empty());
        }
        assert!(!cb.busy());
    }
}

#[test]
fn changing_card_during_pairing_leaves_addition_to_the_parent_snapshot() {
    let (mut cb, _) = passive_fixture();
    cb.bind(OWNER, Witness::Primary(1)).unwrap();
    assert!(cb.take_events(Waiting, Some(OWNER)).is_empty());
    cb.interrupt(OWNER).unwrap();
    cb.bind(NEXT, Witness::Primary(2)).unwrap();
    assert!(!cb.active(Live, Some(OWNER)));
    assert!(cb.active(Live, Some(NEXT)));
    assert!(cb.take_events(Live, Some(NEXT)).is_empty());
}
