//! D18 Modemd.__init__ (5083), PerSim.__init__ (4514) and ussd_poll.
//! Feed decoded SEC rows into the shared dispatch path without a transport.
use super::*;
use crate::transport::SecFrame;
use a22x_telephony::subscription::{Line, LineState};
use std::num::NonZeroU32;
use ussd::{Phase, Slot};

fn attach(work: &mut Work, backend: &mut Backend, owner: Binding, head: u32) {
    backend
        .update_line(Line {
            owner,
            state: LineState::Home,
        })
        .unwrap();
    work.bind_ussd(owner, head, clocks().unwrap()).unwrap();
    let fields = work.ussd.properties(owner.slot);
    assert_eq!(fields.state, Phase::Idle);
    assert!(fields.network_request.is_empty() && fields.network_notification.is_empty());
}

fn notification(owner: Binding, sequence: u32, text: u8) -> Event {
    Event {
        sec: Some(SecFrame::Indication),
        owner,
        tag: 0,
        kind: 3,
        command: 0x0c08,
        sequence,
        stamp_ms: sequence,
        data: vec![1, 0x44, 1, text],
    }
}

fn lines(first: Slot) -> (Binding, Binding) {
    let slot = Slot::ALL[1 - first as usize];
    (
        Binding {
            slot: first,
            generation: 1,
        },
        Binding {
            slot,
            generation: 1,
        },
    )
}

#[test]
fn joining_idle_line_keeps_unread_indications_on_the_first_line() {
    for first in Slot::ALL {
        for head in [0, 17] {
            let (a, b) = lines(first);
            let mut work = Work::new(None);
            let mut backend = Backend::new(NonZeroU32::MIN);
            attach(&mut work, &mut backend, a, head);
            // B joins between the two reads. The SEC head used to exclude
            // history on B also covers a fresh, as yet unread row for A.
            attach(&mut work, &mut backend, b, head + 2);
            assert!(work.ussd.owner().is_none());
            work.event(&mut backend, notification(a, head, b'X'))
                .unwrap();
            work.event(&mut backend, notification(a, head + 1, b'A'))
                .unwrap();
            assert_eq!(work.ussd.properties(a.slot).network_notification, "A");
            assert!(work.ussd_changed[a.slot as usize].network_notification);
            assert_eq!(work.sec_high_water(), head + 2);
            work.event(&mut backend, notification(b, head + 2, b'X'))
                .unwrap();
            assert!(work.ussd.properties(b.slot).network_notification.is_empty());
            assert!(!work.ussd_changed[b.slot as usize].network_notification);
            work.event(&mut backend, notification(b, head + 3, b'B'))
                .unwrap();
            // Replaying the same shared sequence on the other lane must
            // neither replace its property nor create a reply grant.
            work.event(&mut backend, notification(a, head + 3, b'X'))
                .unwrap();
            assert_eq!(work.ussd.properties(a.slot).network_notification, "A");
            assert_eq!(work.ussd.properties(b.slot).network_notification, "B");
            assert_eq!(work.ussd.cursor(), Some(head + 3));
            assert!(!work.ussd.bound(a) && !work.ussd.bound(b));
            assert!(work.completed.is_empty() && work.operation_deadline().is_none());
        }
    }
}

#[test]
fn replacement_retires_only_its_properties_and_keeps_the_shared_write_boundary() {
    for first in Slot::ALL {
        let (a, old) = lines(first);
        let new = Binding {
            generation: 2,
            ..old
        };
        let mut work = Work::new(None);
        let mut backend = Backend::new(NonZeroU32::MIN);
        attach(&mut work, &mut backend, a, 8);
        attach(&mut work, &mut backend, old, 8);
        work.event(&mut backend, notification(old, 9, b'O'))
            .unwrap();
        assert_eq!(work.ussd.properties(old.slot).network_notification, "O");
        let update = work.ussd.interrupt_at(old, clocks().unwrap()).unwrap();
        work.ussd_update(old, update);
        attach(&mut work, &mut backend, new, 12);
        let before = work.sec_floor;
        // A late event from the retired generation must not consume
        // even one sequence number on either of the current SIMs.
        work.event(&mut backend, notification(old, 20, b'X'))
            .unwrap();
        assert_eq!(work.sec_floor, before);
        work.event(&mut backend, notification(a, 10, b'A')).unwrap();
        assert_eq!(work.ussd.properties(a.slot).network_notification, "A");
        assert_eq!(work.sec_high_water(), 12);
        work.event(&mut backend, notification(new, 11, b'X'))
            .unwrap();
        assert!(work
            .ussd
            .properties(new.slot)
            .network_notification
            .is_empty());
        work.event(&mut backend, notification(new, 13, b'N'))
            .unwrap();
        assert_eq!(work.ussd.properties(new.slot).network_notification, "N");
        assert_eq!(work.sec_floor, [13; 2]);
        assert!(work.ussd.owner().is_none() && work.ussd.pending().is_none());
        assert!(work.completed.is_empty() && backend.unresolved().is_none());
    }
}

#[test]
fn joining_during_a_pending_request_does_not_turn_a_row_into_a_receipt() {
    for first in Slot::ALL {
        let (a, b) = lines(first);
        let mut work = Work::new(None);
        let mut backend = Backend::new(NonZeroU32::MIN);
        attach(&mut work, &mut backend, a, 3);
        let now = clocks().unwrap();
        work.ussd.boundary(a, 3, now.mono_ms()).unwrap();
        let intent = work
            .ussd
            .prepare_mm(a, 1, now, ussd::Request::Initiate("*00#"), false, true)
            .unwrap();
        assert!(matches!(intent.action, ussd::Action::Cs(_)));
        let attempt = work.ussd.pending().unwrap();
        attach(&mut work, &mut backend, b, 5);
        work.event(&mut backend, notification(a, 4, b'X')).unwrap();
        assert_eq!(work.sec_floor[a.slot as usize], 4);
        assert_eq!(work.sec_high_water(), 5);
        assert!(work.ussd.properties(a.slot).network_notification.is_empty());
        assert!(work.ussd.pending() == Some(attempt));
        assert!(work.completed.is_empty() && !work.ussd.bound(a));
    }
}
