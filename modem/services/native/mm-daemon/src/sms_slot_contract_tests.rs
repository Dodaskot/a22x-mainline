//! D18 PerSim.__init__ with explicit modems and the selected local inbox.
use super::*;
use crate::{
    bus::{messaging_fields, voice_fields},
    engine::Work,
};
use a22x_telephony::backend::Change;

fn install(b: &mut Backend, slot: Slot, generation: u64) -> Binding {
    let owner = Binding { slot, generation };
    let state = match slot {
        Slot::One => LineState::Home,
        Slot::Two => LineState::Roaming,
    };
    b.update_line(Line { owner, state }).unwrap();
    owner
}

// Use the backend's committed events. Supply both slots' paths together to
// exercise the publisher's owner check even without Manager::paths filtering.
fn batch<const N: usize>(b: &mut Backend, p: &mut Published, expected: [(Binding, Id, bool); N]) {
    let paths = b.objects().map(|o| path(o.id)).collect::<Vec<_>>();
    let changes = b.drain().collect::<Vec<_>>();
    let mut expected = expected.into_iter();
    for change in changes {
        let (owner, id, add) = match change {
            Change::Line { .. } => continue,
            Change::Added {
                owner,
                id,
                direction,
                ..
            } => (owner, id, Some(direction)),
            Change::Removed { owner, id, .. } => (owner, id, None),
            _ => panic!("unexpected SMS transition"),
        };
        let current = b.line(owner.slot).owner;
        let signals = p.membership(Some(current), owner, id, add, paths.clone());
        if current != owner {
            assert!(signals.is_none());
            continue;
        }
        let (line, target, incoming) = expected.next().unwrap();
        assert_eq!((owner, id), (line, target));
        let signals = signals.unwrap();
        let [changed, added] = signals.as_slice() else {
            panic!("expected Messages followed by Added");
        };
        listing(changed, line, &[target]);
        assert_eq!(added.path().unwrap(), modem(line.slot));
        assert_eq!(added.member().as_deref(), Some("Added"));
        assert_eq!(
            added.read2::<ObjectPath, bool>().unwrap(),
            (path(target), incoming)
        );
    }
    assert!(expected.next().is_none());
    assert_eq!(p.rows.len(), 2);
}

#[test]
fn explicit_modems_start_empty_and_change_both_cards_in_one_batch() {
    // Work without a transport supplies the initial voice and USSD state.
    // The chosen profile advertises ME only after successful inbox attach.
    let work = Work::new(None);
    let mut b = Backend::new(NonZeroU32::MIN);
    let mut p = Published::default();
    assert!(p.rows.is_empty() && p.lists.iter().all(Option::is_none));
    assert!(b.objects().next().is_none());
    let [one, two] = Slot::ALL.map(|slot| {
        assert_eq!(b.line(slot).state, LineState::Absent);
        let owner = install(&mut b, slot, 1);
        let paths = |service| {
            b.objects()
                .filter(|o| o.owner == owner && o.state.service() == service)
                .map(|o| child(o.id, o.state))
                .collect()
        };
        let voice = voice_fields(work.voice.call_management(work.cs_multi), None, || {
            paths(Service::Voice)
        });
        assert_eq!(voice["Calls"].0.as_iter().unwrap().count(), 0);
        assert_eq!(voice["EmergencyOnly"].0.as_u64(), Some(0));
        assert_eq!(voice["A22xCallManagement"].0.as_u64(), Some(0));
        let msg = messaging_fields(Some(STORAGE_ME), None, || paths(Service::Messaging));
        assert_eq!(msg["Messages"].0.as_iter().unwrap().count(), 0);
        assert_eq!(msg["DefaultStorage"].0.as_u64(), Some(2));
        let stores = msg["SupportedStorages"].0.as_iter().unwrap();
        assert_eq!(stores.map(|n| n.as_u64()).collect::<Vec<_>>(), [Some(2)]);
        let ussd = work.ussd.properties(slot);
        assert_eq!(ussd.state.mm(), 1);
        assert!(ussd.network_request.is_empty() && ussd.network_notification.is_empty());
        owner
    });

    // Equal generations must never turn a SIM2 message into a Modem/0 child.
    assert_eq!(&*modem(one.slot), "/org/freedesktop/ModemManager1/Modem/0");
    assert_eq!(&*modem(two.slot), "/org/freedesktop/ModemManager1/Modem/1");
    let draft = create(&mut b, one); // helper explicitly prefers the other SIM
    let received = b
        .incoming(two, 1, String::new(), Some("test".into()))
        .unwrap();
    batch(&mut b, &mut p, [(one, draft, false), (two, received, true)]);

    // A queued arrival and both removals at the old generation drain together
    // with the replacement cards. The first sequence is again valid on SIM2.
    let late = b
        .incoming(two, 2, String::new(), Some("test".into()))
        .unwrap();
    let [next_one, next_two] = Slot::ALL.map(|slot| install(&mut b, slot, 2));
    let new_sms = b
        .incoming(next_two, 1, String::new(), Some("test".into()))
        .unwrap();
    let next_draft = create(&mut b, next_one);
    batch(
        &mut b,
        &mut p,
        [(next_two, new_sms, true), (next_one, next_draft, false)],
    );

    for id in [draft, received, late] {
        assert!(!p.rows.contains_key(&id));
        assert_eq!(b.object(id).err(), Some(Error::NotFound));
    }
    let delete = |slot, id| {
        Message::new_method_call(MM, modem(slot), MESSAGING, "Delete")
            .unwrap()
            .append1(path(id))
    };
    assert_eq!(
        decode(&b, &delete(Slot::One, new_sms)).err(),
        Some(Error::InvalidArgs)
    );
    assert_eq!(
        decode(&b, &delete(Slot::Two, new_sms)).unwrap().owner,
        next_two
    );
    assert_eq!(
        decode(&b, &delete(Slot::Two, next_draft)).err(),
        Some(Error::InvalidArgs)
    );
    // A later primary-only replacement must not republish or copy the
    // unchanged SIM2 child on the new primary generation.
    let third = install(&mut b, Slot::One, 3);
    let third_draft = create(&mut b, third);
    batch(&mut b, &mut p, [(third, third_draft, false)]);
    assert_eq!(p.lists[0], Some((third, vec![third_draft])));
    assert_eq!(p.lists[1], Some((next_two, vec![new_sms])));
    assert!(b.unresolved().is_none());
}
