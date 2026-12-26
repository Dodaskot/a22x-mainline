// SPDX-License-Identifier: MIT
mod support;
use a22x_mm_sim_state::*;
use support::*;

#[test]
fn visibility_is_distinct_from_line_or_card_lifetime() {
    let mut s = State::default();
    let mut backend = a22x_telephony::backend::Backend::new(EPOCH.try_into().unwrap());
    assert!(matches!(
        s.observe(EPOCH, NOW, ready(Slot::One)),
        Err(Error::WrongState)
    ));
    let on = s.set_present(true, Some(14)).unwrap();
    assert_eq!(on.restore_modes, Some(14));
    let one = start(&mut s, Slot::One);
    let two = start(&mut s, Slot::Two);
    for v in [one, two] {
        assert!(v.visible && v.sim_exposed && v.sim_identifier().is_empty());
        backend.update_line(v.line()).unwrap();
    }
    let absent = input(Witness::Primary(4), Status::Absent);
    let up = s.sync_primary_sim(EPOCH, NOW, absent).unwrap();
    assert!(up.need_withdraw == Some(one.owner) && up.unexport_sim == Some(one.owner));
    assert!(up.cleanup.withdraw_internet && up.cleanup.reset_centre_ussi_volte);
    assert_eq!(up.cleanup.cb_after_boottime_ns, Some(NOW));
    assert_eq!(s.removed_ms(), Some(NOW / 1_000_000));
    assert!(up.new.unwrap().visible && !up.new.unwrap().sim_exposed);
    assert!(up
        .changes
        .starts_with(&[Change::Active(false), Change::Link(false)]));
    backend.update_line(up.line.unwrap()).unwrap();
    assert_eq!(backend.line(Slot::Two), two.line());
    let again = s.observe(EPOCH, NOW, absent).unwrap();
    assert!(!again.notify && !again.cleanup.withdraw_internet && again.cleanup.forget_network);
    let missing = s
        .observe(EPOCH, NOW, input(Witness::Primary(5), Status::Unknown))
        .unwrap();
    assert!(!missing.inserted && missing.export_sim.is_none());
    backend.update_line(missing.line.unwrap()).unwrap();
    let returned = s
        .observe(EPOCH, NOW, input(Witness::Primary(6), Status::Ready))
        .unwrap();
    let owner = returned.export_sim.unwrap();
    assert!(returned.inserted && !returned.new.unwrap().sim_exposed);
    backend.update_line(returned.line.unwrap()).unwrap();
    assert!(matches!(
        s.confirm_export(one.owner, true),
        Err(Error::Stale)
    ));
    let linked = s.confirm_export(owner, true).unwrap();
    assert!(linked.changes == [Change::Active(true), Change::Link(true)]);
    assert!(s.confirm_export(owner, true).is_err());
    s.data_bound(owner).unwrap();
    assert!(s.removed_ms().is_none());
    let down = s.set_present(false, None).unwrap();
    assert!(down.stop_services && down.clear_data);
    for (up, old) in down.updates.iter().zip([owner, two.owner]) {
        assert!(up.need_withdraw == Some(old) && up.new.is_none());
        backend.update_line(up.line.unwrap()).unwrap();
        assert_eq!(backend.line(old.slot).state, LineState::Absent);
        assert!(s.line(old.slot).is_none());
    }
    let off = s.set_present(false, None).unwrap();
    assert!(off.clear_data && !off.stop_services && off.updates.is_empty());
    assert!(s
        .set_present(true, Some(14))
        .unwrap()
        .restore_modes
        .is_none());
}

#[test]
fn same_status_replacement_uses_new_generation_and_preserves_sibling() {
    let mut s = State::default();
    let one = start(&mut s, Slot::One);
    let two = start(&mut s, Slot::Two);
    for bad in [EPOCH + 1, 0] {
        assert!(s.observe(bad, NOW, ready(Slot::One)).is_err())
    }
    let mut wrong = ready(Slot::One);
    wrong.run_ns += 1;
    assert!(matches!(s.observe(EPOCH, NOW, wrong), Err(Error::Stale)));
    assert!(s.observe(EPOCH, NOW - 1, ready(Slot::One)).is_err());
    assert!(s
        .observe(EPOCH, NOW, input(one.witness, Status::Pin))
        .is_err());
    let up = s
        .observe(EPOCH, NOW, input(Witness::Primary(4), Status::Ready))
        .unwrap();
    assert!(up.previous == Some(one) && up.need_withdraw == Some(one.owner));
    assert!(up.new.unwrap().owner.generation > one.owner.generation);
    assert!(s.line(Slot::Two) == Some(two));
    assert!(s.current(one.owner).is_err());
    assert!(s.update(one.owner, one.radio, one.ready).is_err());
    assert!(s.observe(EPOCH, NOW, ready(Slot::One)).is_err());
    let next = s
        .observe(EPOCH, NOW, input(secondary(2, 5), Status::Ready))
        .unwrap();
    assert!(next.need_withdraw == Some(two.owner));
    assert!(s.observe(EPOCH, NOW, ready(Slot::Two)).is_err());
    assert!(s
        .observe(EPOCH, NOW, input(secondary(3, 3), Status::Ready))
        .is_err());
    assert!(s.sync_primary_sim(EPOCH, NOW, ready(Slot::Two)).is_err());
}

#[test]
fn no_report_cannot_create_or_reopen_a_card() {
    let mut s = State::default();
    let _ = s.set_present(true, None).unwrap();
    assert!(s
        .observe(EPOCH, NOW, input(Witness::Primary(0), Status::NoReport))
        .unwrap()
        .new
        .is_none());
    let up = s
        .observe(EPOCH, NOW, input(Witness::Primary(1), Status::Pin))
        .unwrap();
    let owner = up.export_sim.unwrap();
    let up = s.confirm_export(owner, false).unwrap();
    assert!(!up.notify && !up.new.unwrap().sim_exposed);
    assert!(s
        .observe(EPOCH, NOW, input(Witness::Primary(1), Status::Pin))
        .unwrap()
        .export_sim
        .is_none());
    assert!(s.sim_identity(owner, false, NOW).unwrap().is_none());
}

#[test]
fn quality_updates_only_changed_properties() {
    let mut s = State::default();
    let v = start(&mut s, Slot::One);
    let mut radio = v.radio;
    radio.primary_quality(Some(-100), Some(-90));
    let up = s.update(v.owner, radio, v.ready).unwrap();
    assert!(up.notify && up.changes == [Change::SignalQuality((75, true))]);
    assert!(s
        .update(v.owner, radio, v.ready)
        .unwrap()
        .changes
        .is_empty());
    let prior = s.line(Slot::One);
    for quality in [(101, true), (1, false)] {
        radio.quality = quality;
        assert!(matches!(
            s.update(v.owner, radio, v.ready),
            Err(Error::Protocol)
        ));
    }
    assert!(s.line(Slot::One) == prior);
    radio.quality = (0, false);
    radio.modem_state = Some(11);
    radio.registration = 5;
    radio.status = LineState::Roaming;
    radio.access = 8;
    radio.packet = 1;
    let up = s.update(v.owner, radio, v.ready).unwrap();
    assert!(
        up.changes
            == [
                Change::State(11),
                Change::AccessTechnologies(8),
                Change::SignalQuality((0, false)),
                Change::RegistrationState(5),
                Change::PacketServiceState(1)
            ]
    );
}

#[test]
fn insertion_restart_is_one_shot_with_a_checked_timer() {
    for outcome in [Outcome::Confirmed, Outcome::Unknown, Outcome::Rejected] {
        let mut s = State::default();
        let _ = s.set_present(true, None).unwrap();
        let _ = s
            .observe(EPOCH, NOW, input(Witness::Primary(2), Status::Absent))
            .unwrap();
        let v = start(&mut s, Slot::One);
        let t = s.reselect(v.owner, false, NOW).unwrap().unwrap();
        assert_eq!(s.authorize(t, guard(v)).unwrap(), Effect::RadioReselect);
        assert!(s.authorize(t, guard(v)).is_err());
        s.complete(t, outcome, NOW).unwrap();
        assert!(s.complete(t, outcome, NOW).is_err());
        assert!(s
            .reselect(v.owner, false, NOW + 3 * SECOND - 1)
            .unwrap()
            .is_none());
        let next = s.reselect(v.owner, false, NOW + 3 * SECOND).unwrap();
        assert_eq!(next.is_some(), outcome == Outcome::Confirmed);
        if let Some(t) = next {
            assert_eq!(s.authorize(t, guard(v)).unwrap(), Effect::RadioBackOn);
            s.complete(t, Outcome::Confirmed, NOW + 3 * SECOND).unwrap();
        }
        if outcome == Outcome::Unknown {
            assert!(s.uncertain(Slot::One) == Some(t));
            assert!(s.reconcile(t, Outcome::Unknown).is_err());
            s.reconcile(t, Outcome::Confirmed).unwrap();
            assert!(s
                .reselect(v.owner, false, NOW + 9 * SECOND)
                .unwrap()
                .is_none());
        }
    }
}

#[test]
fn service_requires_current_registration_and_separate_completions() {
    let mut s = State::default();
    let v = start(&mut s, Slot::Two);
    let first = sample(3, 4, 2);
    assert_eq!(frames(&mut s, v, first, NOW), 2);
    assert_eq!(frames(&mut s, v, first, NOW + 30 * SECOND), 0);
    registered(&mut s, v, false);
    assert_eq!(frames(&mut s, v, sample(3, 5, 0), NOW + 30 * SECOND), 0);
    registered(&mut s, v, true);
    assert!(s
        .sim2_service_ready(v.owner, first, clocks(NOW + 31 * SECOND))
        .is_err());
    assert_eq!(frames(&mut s, v, sample(3, 6, 6), NOW + 31 * SECOND), 2);
    assert!(s
        .sim2_service_ready(v.owner, sample(7, 8, 2), clocks(NOW + 31 * SECOND))
        .is_err());
}

#[test]
fn lost_service_or_unknown_action_never_replays() {
    for interrupted in [true, false] {
        let mut s = State::default();
        let v = start(&mut s, Slot::Two);
        let t = s
            .sim2_service_ready(v.owner, sample(3, 4, 2), clocks(NOW))
            .unwrap()
            .unwrap();
        assert_eq!(s.authorize(t, guard(v)).unwrap(), Effect::SmsDeviceReady);
        if interrupted {
            let _ = s.interrupt(v.owner).unwrap();
            assert!(s.complete(t, Outcome::Confirmed, NOW).is_err());
        } else {
            s.complete(t, Outcome::Unknown, NOW).unwrap();
            assert_eq!(frames(&mut s, v, sample(3, 4, 2), NOW + 60 * SECOND), 0);
        }
        assert!(s.uncertain(Slot::Two) == Some(t));
        s.reconcile(t, Outcome::Rejected).unwrap();
        assert!(s.reconcile(t, Outcome::Rejected).is_err());
    }
}

#[test]
fn profile_home_both_slots_wait_then_resolve_only_current_card() {
    for slot in Slot::ALL {
        let mut s = State::default();
        let v = start(&mut s, slot);
        let mut p = Port::new(slot);
        if slot == Slot::One {
            assert!(s.sim_identity(v.owner, true, NOW).unwrap().is_none());
        }
        let _begin = begin(&mut s, v, &mut p);
        assert!(s.deadline_ns().is_some());
        p.t += SECOND;
        let tick = next(&mut s, v, p.t).unwrap();
        let _ = p
            .step(&mut s, v, tick, Delivery::NotAttempted, false)
            .unwrap();
        assert!(!s.current(v.owner).unwrap().identity.received);
        p.t += SECOND;
        p.answer = Some(slot);
        let tick = next(&mut s, v, p.t).unwrap();
        let mut g = guard(v);
        g.ussd_waiting = true;
        let up = s
            .execute_home(tick, g, &mut p, |_| panic!(), |x| x == "00101", |_| true)
            .unwrap();
        assert!(up.notify && up.new.unwrap().identity.received);
        assert!(up
            .new
            .unwrap()
            .identity
            .home
            .is_some_and(|h| h.as_str() == "00101"));
        assert_eq!(up.publish_home.is_some(), slot == Slot::Two);
        assert!(next(&mut s, v, p.t + 40 * SECOND).is_none());
        assert!(s.uncertain(slot).is_none() && s.deadline_ns().is_none());
        let _ = s.interrupt(v.owner).unwrap();
        assert!(s.line(slot).is_none());
    }
}

#[test]
fn primary_status_and_dual_cards_are_bound_independently_for_every_step() {
    let mut port = Port::new(Slot::One);
    port.paired = true;
    let mut dual = [0; 1600];
    let n = port.read(a22x_profile_home::Node::Dual, &mut dual).unwrap();
    let dual = std::str::from_utf8(&dual[..n]).unwrap();
    let pair = |event, raw: &str| PrimaryPair::from_dual(event, RUN, NOW, raw.as_bytes()).unwrap();
    for event in [0, u32::MAX] {
        assert!(PrimaryPair::from_dual(event, RUN, NOW, dual.as_bytes()).is_err());
    }
    assert!(PrimaryPair::from_dual(3, RUN + 1, NOW, dual.as_bytes()).is_err());
    assert!(PrimaryPair::from_dual(3, RUN, RUN, dual.as_bytes()).is_err());
    let proof = pair(3, dual);
    assert_eq!(
        proof.cards().map(|c| (c.epoch, c.card_event)),
        [(3, 5), (5, 9)]
    );
    let other = pair(3, &dual.replace("card_event=5", "card_event=4"));
    let peer = pair(3, &dual.replace("card_event=9", "card_event=8"));

    for (drift, replacement) in [
        (None, proof),
        (Some(Effect::Inspect), other),
        (Some(Effect::Begin), pair(4, dual)),
        (Some(Effect::Drain), peer),
    ] {
        let mut s = State::default();
        let v = start(&mut s, Slot::One);
        let mut p = Port::new(Slot::One);
        p.paired = true;
        let mut begin = None;
        for step in [Effect::Inspect, Effect::Begin, Effect::Drain] {
            if step == Effect::Drain {
                p.t += SECOND;
                p.answer = Some(Slot::One);
            }
            let ticket = next(&mut s, v, p.t).unwrap();
            assert_eq!(ticket.effect(), step);
            let changed = drift == Some(step);
            let result = s.execute_paired_home(
                if changed { replacement } else { proof },
                ticket,
                guard(v),
                &mut p,
                |_| {
                    assert!(!changed && step == Effect::Begin);
                    assert!(begin.replace(ticket).is_none());
                    Delivery::Written
                },
                |prefix| prefix == "00101",
                |_| panic!(),
            );
            if changed {
                assert!(matches!(result, Err(Error::Stale)));
                assert!(s.uncertain(Slot::One) == begin);
                break;
            }
            let _ = result.unwrap();
        }
        assert_eq!(
            s.current(v.owner).unwrap().identity.received,
            drift.is_none()
        );
        assert_eq!(begin.is_some(), matches!(drift, None | Some(Effect::Drain)));
        assert_eq!(
            s.uncertain(Slot::One).is_some(),
            drift == Some(Effect::Drain)
        );
        assert!(next(&mut s, v, p.t + SECOND).is_none());
    }

    for slot in Slot::ALL {
        let mut s = State::default();
        let v = start(&mut s, slot);
        let t = next(&mut s, v, NOW).unwrap();
        let refused = if slot == Slot::One {
            port.step(&mut s, v, t, Delivery::NotAttempted, false)
        } else {
            s.execute_paired_home(
                proof,
                t,
                guard(v),
                &mut port,
                |_| panic!(),
                |_| panic!(),
                |_| panic!(),
            )
        };
        assert!(matches!(refused, Err(Error::Stale)));
    }
}

#[test]
fn wrong_receipt_timeout_and_unknown_keep_the_original_barrier() {
    for case in 0..6 {
        let mut s = State::default();
        let v = start(&mut s, Slot::Two);
        let mut p = Port::new(Slot::Two);
        let original = begin(&mut s, v, &mut p);
        p.t += SECOND;
        match case {
            0 => s.tick(NOW + 4_500_000_000).unwrap(),
            1 => {
                let _ = s.interrupt(v.owner).unwrap();
            }
            _ => {
                p.answer = Some(Slot::Two);
                p.current = case != 2;
                p.gap = case == 3;
                if case == 4 {
                    p.channel = Slot::One;
                }
                if case == 5 {
                    p.answer = Some(Slot::One);
                }
                let read = next(&mut s, v, p.t).unwrap();
                // A record that is being replaced (2) is compared again, the
                // others are refused. None of them lifts the barrier.
                assert_eq!(
                    p.step(&mut s, v, read, Delivery::NotAttempted, true)
                        .is_err(),
                    case != 2,
                    "case {case}"
                );
            }
        }
        if case == 2 {
            // Still reading: the deadline raises the same barrier.
            s.tick(NOW + 4_500_000_000).unwrap();
        }
        assert!(s.uncertain(Slot::Two) == Some(original));
        if case != 1 {
            assert!(next(&mut s, v, NOW + 100 * SECOND).is_none());
        }
    }
}

#[test]
fn withdrawing_a_primary_inspection_never_cancels_an_issued_or_uncertain_read() {
    for slot in [Slot::One, Slot::Two] {
        let mut s = State::default();
        let v = start(&mut s, slot);
        let mut p = Port::new(slot);
        assert!(!s.discard_primary_inspection(v.owner));
        let inspect = next(&mut s, v, p.t).unwrap();
        assert!(!s.discard_primary_inspection(v.owner));
        let update = p
            .step(&mut s, v, inspect, Delivery::NotAttempted, false)
            .unwrap();
        assert!(update.new == Some(v));
        let mut wrong = v.owner;
        wrong.generation += 1;
        assert!(!s.discard_primary_inspection(wrong));
        assert_eq!(s.discard_primary_inspection(v.owner), slot == Slot::One);
        if slot == Slot::One {
            assert!(!s.discard_primary_inspection(v.owner));
            assert!(next(&mut s, v, p.t).is_none());
            assert_eq!(s.rearm_lookup(v.owner), Ok(true));
            let fresh = next(&mut s, v, p.t).unwrap();
            assert_eq!(fresh.effect(), Effect::Inspect);
            let update = p
                .step(&mut s, v, fresh, Delivery::NotAttempted, false)
                .unwrap();
            assert!(update.new == Some(v));
        }
        let issue = next(&mut s, v, p.t).unwrap();
        assert_eq!(issue.effect(), Effect::Begin);
        assert!(!s.discard_primary_inspection(v.owner));
        let update = p.step(&mut s, v, issue, Delivery::Written, false).unwrap();
        assert!(update.new == Some(v));
        assert!(!s.discard_primary_inspection(v.owner));
        assert_eq!(s.rearm_lookup(v.owner), Ok(false));
        s.tick(p.t + 4_500_000_000).unwrap();
        assert!(!s.discard_primary_inspection(v.owner));
        assert!(s.uncertain(slot) == Some(issue));
    }
}

#[test]
fn a_lookup_may_start_again_only_while_nothing_is_open_or_unknown() {
    let mut s = State::default();
    let v = start(&mut s, Slot::Two);
    assert_eq!(s.rearm_lookup(v.owner), Ok(true));
    let mut p = Port::new(Slot::Two);
    let original = begin(&mut s, v, &mut p);
    assert_eq!(s.rearm_lookup(v.owner), Ok(false));
    s.tick(NOW + 4_500_000_000).unwrap();
    assert!(s.uncertain(Slot::Two) == Some(original));
    assert_eq!(s.rearm_lookup(v.owner), Ok(false));
}

#[test]
fn lookup_rejects_bad_card_held_profile_and_wrong_dispatch() {
    let mut s = State::default();
    let v = start(&mut s, Slot::Two);
    let mut profile = held(v);
    profile.card.epoch += 1;
    assert!(s.sim2_home_fallback(v.owner, profile, NOW).is_err());
    profile = held(v);
    profile.work = Work::Reading;
    assert!(s
        .sim2_home_fallback(v.owner, profile, NOW)
        .unwrap()
        .is_none());
    let mut p = Port::new(Slot::Two);
    p.wrong_card = true;
    let inspect = next(&mut s, v, NOW).unwrap();
    assert!(s.authorize(inspect, guard(v)).is_err());
    assert!(matches!(
        p.step(&mut s, v, inspect, Delivery::Written, true),
        Err(Error::Stale)
    ));
}

#[test]
fn shared_window_excludes_simultaneous_lookups_and_unknown_begin() {
    let mut s = State::default();
    let a = start(&mut s, Slot::One);
    let b = start(&mut s, Slot::Two);
    let mut p = Port::new(Slot::One);
    let inspect = next(&mut s, a, NOW).unwrap();
    assert!(next(&mut s, b, NOW).is_none());
    let _ = p
        .step(&mut s, a, inspect, Delivery::NotAttempted, false)
        .unwrap();
    let begin = next(&mut s, a, NOW).unwrap();
    assert!(p.step(&mut s, a, begin, Delivery::Unknown, true).is_err());
    assert!(s.uncertain(Slot::One) == Some(begin));
    assert!(next(&mut s, b, NOW).is_none());
    let _ = s.interrupt(a.owner).unwrap();
    assert!(next(&mut s, b, NOW).is_none());
    s.reconcile(begin, Outcome::Rejected).unwrap();
    assert!(next(&mut s, b, NOW).is_some());
}

#[test]
fn old_secondary_witness_and_republished_card_cannot_repeat_lookup() {
    let mut s = State::default();
    let v = start(&mut s, Slot::Two);
    let mut p = Port::new(Slot::Two);
    let original = begin(&mut s, v, &mut p);
    let _ = s.interrupt(v.owner).unwrap();
    assert!(matches!(
        s.observe(EPOCH, NOW, ready(Slot::Two)),
        Err(Error::Stale)
    ));
    let up = s
        .observe(EPOCH, NOW, input(secondary(2, 3), Status::Ready))
        .unwrap();
    let v = s
        .confirm_export(up.export_sim.unwrap(), true)
        .unwrap()
        .new
        .unwrap();
    assert!(s.uncertain(Slot::Two) == Some(original));
    s.reconcile(original, Outcome::Confirmed).unwrap();
    assert!(next(&mut s, v, NOW + 60 * SECOND).is_none());
    let up = s
        .observe(
            EPOCH,
            NOW + 61 * SECOND,
            input(secondary(3, 5), Status::Ready),
        )
        .unwrap();
    assert!(next(&mut s, up.new.unwrap(), NOW + 61 * SECOND).is_some());
}

#[test]
fn withdrawal_distinguishes_suspend_time_from_removed_data_timer() {
    let mut s = State::default();
    let v = start(&mut s, Slot::One);
    let mut time = clocks(NOW + 2 * SECOND);
    time.boottime_ns += 90 * SECOND;
    let up = s
        .observe_at(EPOCH, time, input(Witness::Primary(4), Status::Error))
        .unwrap();
    assert_eq!(s.removed_ms(), Some(time.monotonic_ns / 1_000_000));
    assert_eq!(up.cleanup.cb_after_boottime_ns, Some(time.boottime_ns));
    assert!(up.need_withdraw == Some(v.owner));
    let absent = up.new.unwrap();
    let refresh = s.update(absent.owner, absent.radio, absent.ready).unwrap();
    assert!(refresh.cleanup == Withdrawal::default());
}

#[test]
fn stale_permission_or_packet_loss_cancels_pending_actions() {
    for case in 0..3 {
        let mut s = State::default();
        let v = start(&mut s, Slot::Two);
        let mut p = Port::new(Slot::Two);
        let original = begin(&mut s, v, &mut p);
        p.t += SECOND;
        let drain = next(&mut s, v, p.t).unwrap();
        p.answer = Some(Slot::Two);
        match case {
            0 => registered(&mut s, v, false),
            1 => {
                let mut profile = held(v);
                profile.work = Work::Submitted;
                assert!(s
                    .sim2_home_fallback(v.owner, profile, p.t)
                    .unwrap()
                    .is_none());
            }
            _ => p.t = NOW - 1,
        }
        assert!(p
            .step(&mut s, v, drain, Delivery::NotAttempted, true)
            .is_err());
        assert!(s.uncertain(Slot::Two) == Some(original));
        assert!(s.pending(Slot::Two).is_none());
        assert!(!s.current(v.owner).unwrap().identity.received);
    }
}

#[test]
fn service_loss_invalidates_a_queued_action_without_moving_it_to_other_slot() {
    let mut s = State::default();
    let one = start(&mut s, Slot::One);
    let two = start(&mut s, Slot::Two);
    let t = s
        .sim2_service_ready(two.owner, sample(3, 4, 2), clocks(NOW))
        .unwrap()
        .unwrap();
    registered(&mut s, two, false);
    assert!(s.authorize(t, guard(two)).is_err());
    assert!(s.authorize(t, guard(one)).is_err());
    assert!(s.pending(Slot::One).is_none() && s.pending(Slot::Two).is_none());
    assert!(s.current(one.owner).unwrap() == one);
}

#[test]
fn service_uses_its_own_monotonic_clock_and_cs_only_registration() {
    let mut s = State::default();
    let v = start(&mut s, Slot::Two);
    let cs=Sample::parse(b"version=2 run_ns=1000000 channel=195 boundary=2 card_event=3 cs_event=4 ps_event=0 epoch=1 events=4 status=READY cs=6 ps=-1 cs_act=2 ps_act=-1\n").unwrap();
    let radio = Radio {
        circuit: true,
        packet: 0,
        status: LineState::Roaming,
        registration: 5,
        ..v.radio
    };
    let _ = s.update(v.owner, radio, v.ready).unwrap();
    assert_eq!(frames(&mut s, v, cs, NOW), 2);
    let mut rollback = clocks(NOW);
    rollback.monotonic_ns -= 1;
    assert!(s.sim2_service_ready(v.owner, cs, rollback).is_err());
    assert!(next(&mut s, v, NOW).is_none());
}

#[test]
fn flight_mode_revokes_unspent_reselection_ticket() {
    let mut s = State::default();
    let _ = s.set_present(true, None).unwrap();
    let _ = s
        .observe(EPOCH, NOW, input(Witness::Primary(2), Status::Absent))
        .unwrap();
    let v = start(&mut s, Slot::One);
    let reserved = s.reselect(v.owner, false, NOW).unwrap().unwrap();
    assert!(s.reselect(v.owner, true, NOW).unwrap().is_none());
    assert!(s.authorize(reserved, guard(v)).is_err());
    assert!(s.reselect(v.owner, false, NOW + SECOND).unwrap().is_none());
}

#[test]
fn a_pending_drain_keeps_only_the_timeout_deadline() {
    let mut s = State::default();
    let v = start(&mut s, Slot::One);
    let mut p = Port::new(Slot::One);
    let begin = begin(&mut s, v, &mut p);
    let _ticket = next(&mut s, v, NOW + SECOND).unwrap();
    let expiry = NOW + 4_500_000_000;
    assert_eq!(s.deadline_ns(), Some(expiry));
    s.tick(expiry).unwrap();
    assert!(s.uncertain(Slot::One) == Some(begin));
    assert!(s.deadline_ns().is_none() && s.pending(Slot::One).is_none());
}

#[test]
fn a_restarted_owner_takes_the_home_of_the_same_run_and_card_only() {
    let home = Home::new("00101").unwrap();
    let mut s = State::default();
    let v = start(&mut s, Slot::One);
    assert!(!v.identity.received);
    // Another run, another card event, or the second SIM: nothing.
    assert!(!s.restore_home(v.owner, RUN + 1, v.witness, home).unwrap());
    let other = match v.witness {
        Witness::Primary(e) => Witness::Primary(e + 1),
        w => w,
    };
    assert!(!s.restore_home(v.owner, RUN, other, home).unwrap());
    let second = start(&mut s, Slot::Two);
    assert_eq!(
        s.restore_home(second.owner, RUN, second.witness, home),
        Err(Error::InvalidArgs)
    );
    assert!(!s.current(v.owner).unwrap().identity.received);
    // The same run and card: known at once, and no lookup is scheduled.
    assert!(s.restore_home(v.owner, RUN, v.witness, home).unwrap());
    let now = s.current(v.owner).unwrap();
    assert!(now.identity.received);
    assert!(now.identity.home.is_some_and(|h| h.as_str() == "00101"));
    assert!(s.sim_identity(v.owner, false, NOW).unwrap().is_none());
    // A known home is never replaced.
    let other_home = Home::new("00102").unwrap();
    assert!(!s.restore_home(v.owner, RUN, v.witness, other_home).unwrap());
}

#[test]
fn a_slot_without_a_card_takes_its_first_generation_once() {
    for slot in Slot::ALL {
        let mut s = State::default();
        let owner = s.open_empty(slot).unwrap();
        assert_eq!((owner.slot, owner.generation), (slot, 1));
        assert!(s.line(slot).is_none());
        assert_eq!(s.open_empty(slot), Err(Error::Stale));
    }
}
