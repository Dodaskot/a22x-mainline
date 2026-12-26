use super::*;
use crate::{source::Witness, transport::Attempt};
use a22x_ims_runtime::{Decision, Demand};
use a22x_telephony::subscription::{Binding, LineState, Selection};
use std::num::NonZeroU32;

fn core() -> Backend {
    let mut b = Backend::new(NonZeroU32::new(1).unwrap());
    for slot in Slot::ALL {
        b.update_line(Line {
            owner: Binding {
                slot,
                generation: 1,
            },
            state: LineState::Home,
        })
        .unwrap();
    }
    b
}

#[test]
fn legacy_without_worker_or_backlog_remains_available_between_turns() {
    let b = core();
    let mut w = Work::new(None);
    let first = w.profile_turn(&b);
    assert!(w.profile_ready(&b, &first).idle);
    assert!(w.profile_idle(&b));
    w.profile_ims_owner(&Queue::default(), &Journal::default());
    assert!(!w.profile_ready(&b, &first).idle);
    let second = w.profile_turn(&b);
    let third = w.profile_turn(&b);
    assert!(!w.profile_ready(&b, &second).idle);
    let current = w.profile_ready(&b, &third);
    assert!(current.idle && current.ims_unregistered == [true; 2]);
    assert_eq!(current.ussd_state, 1);
    w.bind(b.line(Slot::One).owner, Witness::Primary(1))
        .unwrap();
    assert!(!w.profile_ready(&b, &third).idle);
}

#[test]
fn external_pending_or_local_marker_blocks_both_owners_until_fresh_clear() {
    for slot in Slot::ALL {
        let b = core();
        let mut w = Work::new(None);
        let q = Queue::default();
        let mut j = Journal::default();
        let a = Attempt::fixture(1, b.line(slot).owner, 1, 0);
        j.bind(1, a).unwrap();
        w.profile_ims_owner(&q, &j);
        let first = w.profile_turn(&b);
        assert!(!w.profile_ready(&b, &first).idle);
        assert!(!w.profile_idle(&b));
        j.cancel_unissued(1, a).unwrap();
        let stale = w.profile_turn(&b);
        assert!(!w.profile_ready(&b, &stale).idle);
        w.profile_ims_owner(&q, &j);
        let fresh = w.profile_turn(&b);
        assert!(w.profile_ready(&b, &fresh).idle);
        assert!(!w.profile_ready(&b, &first).idle);
        w.ims_journal.bind(1, a).unwrap();
        assert!(!w.profile_ready(&b, &fresh).idle);
        assert!(!w.profile_idle(&b));
        w.ims_journal.cancel_unissued(1, a).unwrap();
        assert!(w.profile_idle(&b));
    }
}

#[test]
fn owner_backlog_blocks_profiles_until_drained_and_observed_again() {
    use super::super::{
        ims_adapter::Route,
        ims_owner::Owner,
        ims_pump::{Owner as _, Stamp},
    };
    use a22x_telephony::Error;
    struct Closed;
    impl a22x_ims_runtime::Ports for Closed {}

    let b = core();
    let mut work = Work::new(None);
    let mut q = Queue::default();
    let mut journal = Journal::default();
    for slot in Slot::ALL {
        Owner::new(&mut Closed, &mut journal, &mut q, [None; 2]).reject(
            Stamp {
                binding: b.line(slot).owner,
                worker_epoch: 17,
                registration_epoch: Some(19),
                operation: None,
                serial: Some(22),
                route: Route::Owner,
            },
            Error::Stale,
        );
        assert!(journal.idle() && !q.idle());
        work.profile_ims_owner(&q, &journal);
        assert!(!work.profile_idle(&b));
        assert!(q.pop().is_some() && q.idle());
        let old = work.profile_turn(&b);
        assert!(!work.profile_ready(&b, &old).idle);
        work.profile_ims_owner(&q, &journal);
        let fresh = work.profile_turn(&b);
        assert!(work.profile_ready(&b, &fresh).idle);
        assert!(!work.profile_ready(&b, &old).idle);
    }
}

#[test]
fn pending_start_blocks_profile_even_before_process_ownership() {
    for slot in Slot::ALL {
        let b = core();
        let mut w = Work::new(None);
        let owner = b.line(slot).owner;
        let t = w.profile_turn(&b);
        assert_eq!(
            w.ims_update(
                &b,
                owner,
                Demand {
                    selected: true,
                    switch_on: true,
                    sim_ready: true,
                    sim2_ready: true,
                    ..Default::default()
                }
            )
            .unwrap(),
            Decision::Start
        );
        assert!(w.ims_drained());
        assert!(!w.profile_idle(&b));
        assert!(!w.profile_ready(&b, &t).idle);
        w.profile_ims_owner(&Queue::default(), &Journal::default());
        let starting = w.profile_turn(&b);
        assert!(!w.profile_ready(&b, &starting).idle);
        w.ims_stop(owner).unwrap();
        assert!(!w.profile_ready(&b, &starting).idle);
        let unverified = w.profile_turn(&b);
        assert!(!w.profile_ready(&b, &unverified).idle);
        w.profile_ims_owner(&Queue::default(), &Journal::default());
        let clear = w.profile_turn(&b);
        assert!(w.profile_ready(&b, &clear).idle && w.profile_idle(&b));
    }
}

#[test]
fn active_worker_needs_a_current_owner_drain_even_without_new_notices() {
    let b = core();
    let ports = Slot::ALL.map(|s| Port::fixture(b.line(s).owner, 17, Some(99)));
    let mut observed = Observation::default();
    assert!(!observed.take(&b, ports).current(&observed, &b, ports));
    observed.observe(ports, true);
    let first = observed.take(&b, ports);
    assert!(first.current(&observed, &b, ports));
    assert!(!observed.take(&b, ports).current(&observed, &b, ports));
    assert!(!first.current(&observed, &b, ports));
    observed.observe(ports, true);
    let fresh = observed.take(&b, ports);
    assert!(fresh.current(&observed, &b, ports));
    observed.observe(ports, false);
    assert!(!fresh.current(&observed, &b, ports));
    observed.revision = u64::MAX - 1;
    observed.observe(ports, true);
    assert!(!observed.take(&b, ports).current(&observed, &b, ports));
}

#[test]
fn either_card_registration_or_worker_change_invalidates_the_whole_turn() {
    for slot in Slot::ALL {
        let mut b = core();
        let ports = Slot::ALL.map(|s| Port::fixture(b.line(s).owner, 17, Some(99)));
        let current = b.line(slot).owner;
        let mut observed = Observation::default();
        for p in [
            Port::fixture(current, 18, Some(99)),
            Port::fixture(current, 17, Some(100)),
            Port::fixture(current, 17, None),
        ] {
            let mut changed = ports;
            changed[slot as usize] = p;
            observed.observe(ports, true);
            let turn = observed.take(&b, ports);
            assert!(!turn.current(&observed, &b, changed));
            observed.observe(ports, true);
            assert!(!observed.take(&b, changed).current(&observed, &b, changed));
        }
        observed.observe(ports, true);
        let old = observed.take(&b, ports);
        b.update_line(Line {
            owner: current,
            state: LineState::Roaming,
        })
        .unwrap();
        assert!(!old.current(&observed, &b, ports));
        observed.observe(ports, true);
        let roaming = observed.take(&b, ports);
        assert!(roaming.current(&observed, &b, ports));
        let next = Binding {
            generation: 2,
            ..current
        };
        b.update_line(Line {
            owner: next,
            state: LineState::Home,
        })
        .unwrap();
        assert!(!roaming.current(&observed, &b, ports));
        observed.observe(ports, true);
        assert!(!observed.take(&b, ports).current(&observed, &b, ports));
    }
}

#[test]
fn a_new_foreground_request_vetoes_an_earlier_approval() {
    for slot in Slot::ALL {
        let mut b = core();
        let mut w = Work::new(None);
        let turn = w.profile_turn(&b);
        assert!(w.profile_ready(&b, &turn).idle);
        b.create_call(Selection::Explicit(slot), "555".into())
            .unwrap();
        let check = w.profile_ready(&b, &turn);
        assert!(!check.idle && !check.no_call);
        assert!(!w.profile_idle(&b));
        assert!(check.outbox_empty && check.no_ussd && check.no_ussi);
    }
}

/// The loop's rest admits a quiet running client, nothing else: every veto
/// of a retirement without a worker still holds.
#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
fn a_rest_of_the_loop_keeps_every_veto_without_a_worker() {
    for slot in Slot::ALL {
        let b = core();
        let mut w = Work::new(None);
        assert!(w.profile_idle(&b) && w.profile_resting(&b));
        let q = Queue::default();
        let mut j = Journal::default();
        let a = Attempt::fixture(1, b.line(slot).owner, 1, 0);
        j.bind(1, a).unwrap();
        w.profile_ims_owner(&q, &j);
        assert!(!w.profile_resting(&b));
        j.cancel_unissued(1, a).unwrap();
        // An earlier observation is still busy. Only an inert wait is safe.
        assert!(!w.profile_resting(&b) && w.mode_wait_clear(&b));
        w.profile_ims_owner(&q, &j);
        assert!(w.profile_resting(&b));
        w.ims_journal.bind(1, a).unwrap();
        assert!(!w.profile_resting(&b));
        assert!(!w.mode_wait_clear(&b));
        w.ims_journal.cancel_unissued(1, a).unwrap();
        assert!(w.profile_resting(&b));
    }
}

#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
fn a_quiet_primary_registration_and_a_queued_result_have_different_data_gates() {
    let b = core();
    let mut work = Work::new(None);
    let primary = b.line(Slot::One).owner;
    let ports = [Port::fixture(primary, 7, Some(11)), Port::default()];
    // The lane switch consumes idle. Legacy Initial also needs unregistered.
    for quiet in [true, false] {
        work.profile_owner.observe(ports, quiet);
        let turn = work.profile_owner.take(&b, ports);
        let current = turn.current(&work.profile_owner, &b, ports);
        let ready = work.evaluate(&b, current, ports.map(|p| p.unregistered()));
        assert_eq!(ready.idle, quiet);
        // SIM1 is registered. That is no registration of SIM2.
        assert_eq!(ready.ims_unregistered, [false, quiet]);
    }
    let queue = Queue::default();
    let mut journal = Journal::default();
    let attempt = Attempt::fixture(1, primary, 1, 0);
    journal.bind(1, attempt).unwrap();
    work.profile_ims_owner(&queue, &journal);
    let turn = work.profile_turn(&b);
    assert_eq!(work.profile_wait(&b, &turn), "IMS queue or journal");
    journal.cancel_unissued(1, attempt).unwrap();
    assert!(!work.profile_ready(&b, &turn).idle);
    work.profile_ims_owner(&queue, &journal);
    let next = work.profile_turn(&b);
    assert!(work.profile_ready(&b, &next).idle);
    assert!(!work.profile_ready(&b, &turn).idle);
}

/// A message or a dialogue of the other line does not keep this one from
/// registering. Its own ones, and a call of either line, do.
#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
fn a_line_starts_beside_the_messages_and_dialogues_of_the_other_one() {
    for slot in Slot::ALL {
        let other = Slot::ALL[1 - slot as usize];
        let mut b = core();
        let mut w = Work::new(None);
        assert!(w.client_clear(&b, slot) && w.client_clear(&b, other));
        let a = Attempt::fixture(1, b.line(other).owner, 1, 0);
        w.session = Some(a);
        assert!(w.client_clear(&b, slot) && !w.client_clear(&b, other));
        // Nor from a change of its PIN.
        assert_eq!(w.line_work(&b, slot), None);
        assert!(w.line_work(&b, other).is_some());
        assert!(!w.profile_resting(&b));
        w.session = None;
        // The shared journal still goes first.
        w.ims_journal.bind(1, a).unwrap();
        assert!(!w.client_clear(&b, slot));
        assert_eq!(w.line_work(&b, other), None);
        w.ims_journal.cancel_unissued(1, a).unwrap();
        assert!(w.client_clear(&b, slot));
        let call = b
            .create_call(Selection::Explicit(other), "555".into())
            .unwrap();
        assert!(!w.client_clear(&b, slot) && !w.client_clear(&b, other));
        // A call which is not up yet, not even for the trial.
        assert!(!w.client_beside_call(&b, slot));
        let owner = b.line(other).owner;
        b.delete(owner, call).unwrap();
        let call = b.incoming(owner, 1, "555".into(), None).unwrap();
        assert!(!w.client_beside_call(&b, slot));
        b.call_observed(
            owner,
            call,
            CallState::Active,
            a22x_telephony::backend::Reason::Accepted,
        )
        .unwrap();
        assert!(w.client_beside_call(&b, slot) && !w.client_beside_call(&b, other));
        assert!(!w.client_clear(&b, slot));
    }
}

#[cfg(not(feature = "guest"))]
#[test]
fn data_moves_during_a_call_only_for_its_own_settled_line_and_with_consent() {
    for slot in Slot::ALL {
        let mut b = core();
        let owner = b.line(slot).owner;
        let peer = b.line(Slot::ALL[1 - slot as usize]).owner;
        let mut w = Work::new(None);
        w.call_data = Some(owner);
        // Without a call the ordinary rule decides.
        assert!(!w.data_in_call(&b, owner));
        let id = b.incoming(owner, 1, "0000".into(), None).unwrap();
        assert!(!w.data_in_call(&b, owner), "ringing");
        b.call_observed(
            owner,
            id,
            CallState::Active,
            a22x_telephony::backend::Reason::Accepted,
        )
        .unwrap();
        assert!(w.data_in_call(&b, owner));
        assert!(!w.data_in_call(&b, peer), "the other line");
        let turn = w.profile_turn(&b);
        assert!(!w.profile_ready(&b, &turn).idle);
        w.call_data = None;
        assert!(!w.data_in_call(&b, owner), "no consent");
        w.call_data = Some(owner);
        w.ims_journal
            .bind(1, Attempt::fixture(1, owner, 1, 0))
            .unwrap();
        assert!(!w.data_in_call(&b, owner), "an open write");
        w.ims_journal
            .cancel_unissued(1, Attempt::fixture(1, owner, 1, 0))
            .unwrap();
        // A second caller needs an answer first.
        b.incoming_waiting(owner, 2, "0001".into()).unwrap();
        assert!(!w.data_in_call(&b, owner), "a second call");
    }
}
