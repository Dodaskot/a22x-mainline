// SPDX-License-Identifier: MIT
mod support;
use a22x_mm_sim_state::*;
use support::*;

fn offer(state: &mut State, slot: Slot) -> ExportTicket {
    let _ = state.set_present(true, None).unwrap();
    let up = state.observe(EPOCH, NOW, ready(slot)).unwrap();
    let ticket = up.export_ticket.unwrap();
    assert_eq!(up.export_sim, Some(ticket.owner()));
    ticket
}

#[test]
fn retry_only_on_fresh_observation_after_definitive_rejection() {
    for slot in Slot::ALL {
        let mut s = State::default();
        let first = offer(&mut s, slot);
        assert!(s
            .observe(EPOCH, NOW, ready(slot))
            .unwrap()
            .export_ticket
            .is_none());
        let failed = s
            .publish_sim(first, Publication::Vacant(slot), || Outcome::Rejected)
            .unwrap();
        assert!(!failed.notify && !failed.new.unwrap().sim_exposed);
        assert!(s.uncertain_export(slot).is_none());
        assert!(s
            .publish_sim(first, Publication::Vacant(slot), || panic!())
            .is_err());
        assert!(s.observe(EPOCH + 1, NOW + 1, ready(slot)).is_err());
        assert!(s.observe(EPOCH, NOW - 1, ready(slot)).is_err());
        let next = s.observe(EPOCH, NOW + 1, ready(slot)).unwrap();
        let retry = next.export_ticket.unwrap();
        assert_eq!(retry.owner(), first.owner());
        assert_eq!(retry.attempt(), first.attempt() + 1);
        assert!(!next.inserted);
        assert!(s.confirm_export(first.owner(), true).is_err());
        assert!(s
            .publish_sim(first, Publication::Vacant(slot), || panic!())
            .is_err());
        let linked = s
            .publish_sim(retry, Publication::Vacant(slot), || Outcome::Confirmed)
            .unwrap();
        assert!(linked.changes == [Change::Active(true), Change::Link(true)]);
        assert!(s
            .observe(EPOCH, NOW + 2, ready(slot))
            .unwrap()
            .export_sim
            .is_none());
        assert!(s
            .publish_sim(retry, Publication::Vacant(slot), || panic!())
            .is_err());
    }
}

#[test]
fn existing_publication_is_linked_without_registering_again() {
    let mut s = State::default();
    let first = offer(&mut s, Slot::One);
    let sibling = offer(&mut s, Slot::Two);
    for actual in [
        Publication::Unknown,
        Publication::Vacant(Slot::Two),
        Publication::Published(sibling.owner()),
        Publication::Published(Binding {
            generation: first.owner().generation + 1,
            ..first.owner()
        }),
    ] {
        assert!(s.publish_sim(first, actual, || panic!()).is_err());
    }
    let linked = s
        .publish_sim(first, Publication::Published(first.owner()), || panic!())
        .unwrap();
    assert!(linked.notify && linked.new.unwrap().sim_exposed);
    assert!(!s.current(sibling.owner()).unwrap().sim_exposed);
    assert!(
        s.publish_sim(
            sibling,
            Publication::Published(sibling.owner()),
            || panic!()
        )
        .unwrap()
        .notify
    );
}

#[test]
fn ambiguous_result_is_a_hold_across_retirement_and_modem_loss() {
    let mut s = State::default();
    let ticket = offer(&mut s, Slot::One);
    let up = s
        .publish_sim(ticket, Publication::Vacant(Slot::One), || Outcome::Unknown)
        .unwrap();
    assert!(!up.notify && !up.new.unwrap().sim_exposed);
    assert!(s.uncertain_export(Slot::One) == Some(ticket));
    assert!(s
        .observe(EPOCH, NOW + 1, ready(Slot::One))
        .unwrap()
        .export_ticket
        .is_none());
    let _ = s.set_present(false, None).unwrap();
    let _ = s.set_present(true, None).unwrap();
    let fresh = input(Witness::Primary(5), Status::Ready);
    let observed = s.observe(EPOCH, NOW + 2, fresh).unwrap();
    let owner = observed.new.unwrap().owner;
    assert_ne!(owner, ticket.owner());
    assert!(observed.export_ticket.is_none());
    for actual in [
        Publication::Unknown,
        Publication::Vacant(Slot::Two),
        Publication::Published(owner),
        Publication::Published(ticket.owner()),
    ] {
        assert!(s.reconcile_export(ticket, actual).is_err());
        assert!(s.uncertain_export(Slot::One) == Some(ticket));
    }
    assert!(s
        .reconcile_export(ticket, Publication::Vacant(Slot::One))
        .unwrap()
        .is_none());
    assert!(s.uncertain_export(Slot::One).is_none());
    let replacement = s
        .observe(EPOCH, NOW + 3, fresh)
        .unwrap()
        .export_ticket
        .unwrap();
    assert_eq!(replacement.owner(), owner);
    assert!(s
        .publish_sim(ticket, Publication::Vacant(Slot::One), || panic!())
        .is_err());
    assert!(
        s.publish_sim(replacement, Publication::Published(owner), || panic!())
            .unwrap()
            .notify
    );
}

#[test]
fn uncertain_confirmation_requires_independent_matching_readback() {
    let mut s = State::default();
    let t = offer(&mut s, Slot::One);
    let _ = s.confirm_export(t.owner(), false).unwrap();
    assert!(s.uncertain_export(Slot::One) == Some(t));
    assert!(s.confirm_export(t.owner(), true).is_err());
    let up = s
        .reconcile_export(t, Publication::Published(t.owner()))
        .unwrap()
        .unwrap();
    assert!(up.notify && up.new.unwrap().sim_exposed);
    assert!(s
        .reconcile_export(t, Publication::Published(t.owner()))
        .is_err());
    assert!(s.uncertain_export(Slot::One).is_none());
}

#[test]
fn publication_ticket_cannot_cross_bus_incarnation_or_witness() {
    let mut a = State::default();
    let t = offer(&mut a, Slot::One);
    for n in 0..3 {
        let mut b = State::default();
        let _ = b.set_present(true, None).unwrap();
        let mut x = ready(Slot::One);
        if n == 0 {
            x.run_ns += 1;
        }
        if n == 1 {
            x.witness = Witness::Primary(4);
        }
        let other = b
            .observe(EPOCH + u32::from(n == 2), NOW, x)
            .unwrap()
            .export_ticket
            .unwrap();
        assert_eq!(t.owner(), other.owner());
        assert!(b
            .publish_sim(t, Publication::Vacant(Slot::One), || panic!())
            .is_err());
        assert!(
            b.publish_sim(other, Publication::Published(other.owner()), || panic!())
                .unwrap()
                .notify
        );
    }
}
