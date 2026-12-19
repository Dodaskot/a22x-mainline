use a22x_data_service::*;

mod common;
use common::*;

// D18 disconnect() resets MMS only when _internet_held() is false. Use
// the public reply and reset projection, without opening a connection.
fn assert_primary_hold(service: &mut Service, b: Binding, serial: u64, now: u64, held: bool) {
    let update = service
        .prepare(b, serial, now, Request::BearerDisconnect, ":1.1")
        .unwrap();
    assert!(update.effects.is_empty());
    assert_eq!(update.replies.len(), 1);
    assert!(update.replies[0].result.is_ok());
    assert_eq!(update.reset_mms, !held);
    println!(
        "HELD\t{}\t{now}\t{:?}\t{:?}\t{held}\t{}",
        b.generation,
        service.selected(),
        service.primary_removed_ms(),
        update.reset_mms
    );
}

#[test]
fn primary_hold_is_independent_of_selected_and_physical_slot() {
    for selected in [ONE, TWO] {
        for physical in [ONE, TWO] {
            for (managed, held) in [(false, false), (true, false), (false, true)] {
                let mut service = service();
                let mut s = cut(S, selected, physical);
                let l = s.lines[0].as_mut().unwrap();
                l.managed = managed;
                l.held = held;
                l.mms_present = true;
                let _ = service.observe(ONE, S, s).unwrap();
                assert_eq!(service.primary_removed_ms(), None);
                assert_primary_hold(&mut service, ONE, 1, S, managed || held);
            }
        }
    }
}

#[test]
fn primary_removal_at_zero_survives_repeat_missing_reset_and_legacy_interrupt() {
    let mut service = service();
    for now in [0, S] {
        let mut s = cut(now, ONE, ONE);
        let l = s.lines[0].as_mut().unwrap();
        l.present = false;
        l.ready = false;
        let _ = service.observe(ONE, now, s).unwrap();
        assert_eq!(service.primary_removed_ms(), Some(0));
    }
    let _ = service.reset(S).unwrap();
    let _ = service.observe(ONE, S, cut(S, ONE, ONE)).unwrap();
    assert_primary_hold(&mut service, ONE, 1, S, true);
    let _ = service.interrupt(ONE).unwrap();
    assert_eq!(service.primary_removed_ms(), Some(0));
}

#[test]
fn replacement_releases_hold_only_on_the_same_cut_as_a_new_ready_pdn() {
    let mut service = service();
    let _ = service.observe(ONE, S, cut(S, ONE, ONE)).unwrap();
    assert_eq!(service.primary_removed_ms(), None);
    // The peer has already invalidated current. A timer from the previous
    // sample would whitelist a PDN established before this tray event.
    let _ = service.interrupt_at(TWO, 1100).unwrap();
    assert_eq!(service.primary_removed_ms(), None);
    assert_eq!(service.interrupt_at(ONE, 1099).err(), Some(Error::Stale));
    let _ = service.interrupt_at(ONE, 1500).unwrap();
    assert_eq!(service.primary_removed_ms(), Some(1500));
    let next = Binding {
        generation: 8,
        ..ONE
    };
    let _ = service.bind(next).unwrap();
    assert_eq!(service.interrupt_at(ONE, 1900).err(), Some(Error::Stale));
    for (i, case) in [
        "old",
        "equal",
        "pdn-down",
        "no-alias",
        "not-ready",
        "managed",
        "fault",
        "fresh",
    ]
    .into_iter()
    .enumerate()
    {
        let now = 2 * S + i as u64 * 1_000_000;
        let mut s = cut(now, ONE, ONE);
        s.lines[1] = None;
        let line = s.lines[0].as_mut().unwrap();
        line.binding = next;
        line.registration.as_mut().unwrap().binding = next;
        line.profile = net::ProfileWork::Resolved(next);
        line.mms_present = true;
        let f = &mut s.files;
        f.status.stamps_ms = [1490, 11, 12, 13, 14].map(Some);
        match case {
            "old" => f.status.stamps_ms[0] = Some(1200),
            "equal" => f.status.stamps_ms[1] = Some(10),
            "pdn-down" => f.status.pdn = Some(0),
            "no-alias" => f.session = None,
            "not-ready" => line.ready = false,
            "managed" => line.managed = true,
            "fault" => f.status.faults[0] = Some(1),
            "fresh" => (),
            _ => unreachable!(),
        }
        assert_eq!(service.primary_removed_ms(), Some(1500));
        let _ = service.observe(next, now, s).unwrap();
        let held = case != "fresh";
        assert_eq!(service.primary_removed_ms(), held.then_some(1500));
        assert_primary_hold(&mut service, next, i as u64 + 1, now, held);
    }
    let _ = service.interrupt(next).unwrap();
    assert_eq!(service.primary_removed_ms(), Some(2007));
}

#[test]
fn no_fallback_on_missing_choice_or_absent_selected_card() {
    let mut service = service();
    let mut s = cut(S, ONE, TWO);
    s.files.explicit = None;
    let u = service.observe(ONE, S, s.clone()).unwrap();
    assert!(u.effects.is_empty());
    assert!(service.confirm(ONE, S, s, None).unwrap().effects.is_empty());
    let _ = service.interrupt(TWO).unwrap();
    let mut s = cut(2 * S, TWO, ONE);
    s.lines[1] = None;
    let u = service.observe(ONE, 2 * S, s).unwrap();
    assert!(u.effects.is_empty());
    assert_eq!(service.selected(), Some(Slot::Two));
    assert_eq!(service.owner(), None);
    assert_eq!(
        service
            .prepare(ONE, 1, 2 * S, Request::BearerConnect, ":1.1")
            .err(),
        Some(Error::WrongState)
    );
}

#[test]
fn stale_binding_wrong_witness_and_mixed_cuts_never_advance_the_clock() {
    let mut service = service();
    let stale = Binding {
        slot: Slot::Two,
        generation: 1,
    };
    assert_eq!(service.bind(stale).err(), Some(Error::Stale));
    assert_eq!(
        service.observe(stale, S, cut(S, TWO, TWO)).err(),
        Some(Error::Stale)
    );
    let mut bad = cut(S, TWO, TWO);
    bad.lines[1]
        .as_mut()
        .unwrap()
        .registration
        .as_mut()
        .unwrap()
        .binding = ONE;
    assert_eq!(service.observe(ONE, S, bad).err(), Some(Error::Stale));
    let mut bad = cut(S, TWO, ONE);
    bad.files.owner = Some(Slot::Two);
    assert_eq!(service.observe(TWO, S, bad).err(), Some(Error::Stale));
    assert_eq!(
        service.observe(TWO, 2 * S, cut(S, TWO, TWO)).err(),
        Some(Error::Stale)
    );
    let _ = service.observe(TWO, S, cut(S, TWO, TWO)).unwrap();
    assert_eq!(
        service.observe(TWO, 0, cut(0, TWO, TWO)).err(),
        Some(Error::Stale)
    );
    let newer = Binding {
        generation: 10,
        ..TWO
    };
    let _ = service.bind(newer).unwrap();
    assert_eq!(service.bind(TWO).err(), Some(Error::Stale));
    assert_eq!(
        service.observe(newer, 2 * S, cut(2 * S, TWO, TWO)).err(),
        Some(Error::Stale)
    );
    assert_eq!(service.selected(), None);
}

#[test]
fn duplicate_switch_attempt_and_wrong_completions_are_fenced() {
    let mut service = service();
    let _ = service.observe(ONE, S, cut(S, ONE, TWO)).unwrap();
    let mut u = service.confirm(ONE, S, cut(S, ONE, TWO), None).unwrap();
    let Some(Effect::Switch { op, .. }) = u.effects.pop() else {
        panic!("switch")
    };
    assert!(op.serial > i64::MAX as u64);
    assert!(service
        .confirm(ONE, 2 * S, cut(2 * S, ONE, TWO), None)
        .unwrap()
        .effects
        .is_empty());
    let wrong = Operation { binding: TWO, ..op };
    assert_eq!(
        service
            .complete(wrong, 2 * S, Outcome::Confirmed, cut(2 * S, ONE, ONE))
            .err(),
        Some(Error::Stale)
    );
    assert_eq!(service.pending(), Some(op));
    let _ = service
        .complete(op, 2 * S, Outcome::Unknown, cut(2 * S, ONE, TWO))
        .unwrap();
    assert_eq!(service.uncertain(), Some(op));
    assert!(service
        .confirm(ONE, 100 * S, cut(100 * S, ONE, TWO), None)
        .unwrap()
        .effects
        .is_empty());
    assert_eq!(
        service
            .complete(op, 100 * S, Outcome::Confirmed, cut(100 * S, ONE, ONE))
            .err(),
        Some(Error::Stale)
    );
    assert_eq!(
        service
            .reconciled(wrong, 100 * S, Outcome::Confirmed, cut(100 * S, ONE, ONE))
            .err(),
        Some(Error::Stale)
    );
    let u = service
        .reconciled(op, 100 * S, Outcome::Confirmed, cut(100 * S, ONE, ONE))
        .unwrap();
    assert!(u.resample && u.effects.is_empty());
    assert!(service.uncertain().is_none());
}

#[test]
fn cancellation_before_first_probe_preserves_both_serials_and_target_validation() {
    let mut service = service();
    let _ = service.observe(TWO, S, cut(S, TWO, TWO)).unwrap();
    let _ = service
        .prepare(
            TWO,
            1,
            S,
            Request::SimpleConnect(Default::default()),
            ":1.4",
        )
        .unwrap();
    assert_eq!(
        service
            .prepare(TWO, 1, S, Request::BearerDisconnect, ":1.4")
            .err(),
        Some(Error::Stale)
    );
    let other = Request::SimpleDisconnect(bearer::target(bearer::path(Slot::One)));
    assert_eq!(
        service.prepare(TWO, 2, S, other, ":1.4").err(),
        Some(Error::InvalidArgs)
    );
    assert_eq!(
        service.pending(),
        Some(Operation {
            binding: TWO,
            serial: 1
        })
    );
    let u = service
        .prepare(TWO, 3, S, Request::BearerDisconnect, ":1.4")
        .unwrap();
    assert_eq!(
        u.replies,
        [
            Reply {
                binding: TWO,
                serial: 1,
                result: Err(Error::WrongState)
            },
            Reply {
                binding: TWO,
                serial: 3,
                result: Ok(bearer::Success::Empty)
            }
        ]
    );
    assert!(service.pending().is_none() && service.uncertain().is_none());
}

#[test]
fn idle_lane_zero_needs_ten_seconds_after_a_failed_secondary_confirmation() {
    let roaming = |at: u64, physical: Binding, session: bool| {
        let mut s = cut(at, TWO, physical);
        s.files.lane.as_mut().unwrap().switches = u64::from(physical == TWO);
        if !session {
            s.files.status.pdn = None;
            s.files.session = None;
        }
        s.lines[1].as_mut().unwrap().registration = Some(bearer::Registration {
            binding: TWO,
            packet: 6,
            advertised: 5,
        });
        s
    };
    let apn = || Some(net::Apn::new(6, "data.test", "", "").unwrap());
    for loss in 0..3 {
        let mut svc = service().with_staged_links();
        let _ = svc.observe(ONE, S, roaming(S, ONE, true)).unwrap();
        // The last good sample is old enough. The immediate second
        // sample is not a witness for any part of the next dwell.
        let mut second = roaming(11 * S, ONE, true);
        let line = second.lines[1].as_mut().unwrap();
        match loss {
            0 => line.registration = None,
            1 => line.profile = net::ProfileWork::Pending,
            _ => line.ready = false,
        }
        let rejected = svc.confirm(TWO, 11 * S, second, apn()).unwrap();
        assert!(rejected.effects.is_empty() && svc.pending().is_none());
        // PS only returns at 20 s. No NM Simple.Connect, no current
        // owner and no active PDN are needed to select the new lane.
        for at in [20 * S, 21 * S, 30 * S - 1, 30 * S] {
            let first = svc.observe(ONE, at, roaming(at, ONE, false)).unwrap();
            assert!(first.effects.is_empty() && svc.pending().is_none());
            assert!(svc.owner().is_none() && svc.retained().is_none());
            let update = svc
                .confirm(TWO, at, roaming(at, ONE, false), apn())
                .unwrap();
            assert!(update.replies.is_empty());
            if at < 30 * S {
                assert!(update.effects.is_empty(), "at {at}, loss {loss}");
                continue;
            }
            let [Effect::Switch { op, from }] = update.effects.as_slice() else {
                panic!("expected exactly one lane request");
            };
            assert_eq!(op.binding, TWO);
            assert_eq!((from.slot, from.switches), (Slot::One, 0));
            let done = svc
                .complete(*op, at, Outcome::Confirmed, roaming(at, TWO, false))
                .unwrap();
            assert!(done.resample && done.effects.is_empty());
            assert_eq!(svc.owner(), Some(Slot::Two));
            // Only a session on the new lane may queue the +3 s NM read.
            for (time, session) in [(33 * S - 1, true), (33 * S, loss != 0), (34 * S, true)] {
                let out = svc.observe(ONE, time, roaming(time, TWO, session)).unwrap();
                assert!(out.effects.is_empty() && out.replies.is_empty());
                if time < 33 * S || !session {
                    assert!(svc.pending().is_none());
                } else {
                    let queued = svc.pending().unwrap();
                    assert_ne!(queued, *op);
                    assert_eq!(queued.binding, TWO);
                    assert!(svc.retained().is_none());
                    break;
                }
            }
        }
    }
}

#[test]
fn suspend_is_not_part_of_the_secondary_packet_registration_window() {
    let mut svc = service().with_staged_links();
    let _ = svc.observe(ONE, S, cut(S, TWO, ONE)).unwrap();
    // Suspend consumed 9 seconds. Both the original BOOTTIME deadline
    // and a full 10 seconds on CLOCK_MONOTONIC are necessary.
    for (time, awake_ms) in [(11 * S, 2_000), (20 * S - 1, 10_999), (20 * S, 11_000)] {
        let mut sample = cut(time, TWO, ONE);
        sample.files.monotonic_ms = awake_ms;
        let first = svc.observe(ONE, time, sample.clone()).unwrap();
        assert!(first.effects.is_empty() && svc.pending().is_none());
        let approved = net::Apn::new(6, "data.test", "", "").unwrap();
        let next = svc.confirm(TWO, time, sample, Some(approved)).unwrap();
        assert!(next.replies.is_empty());
        if time < 20 * S {
            assert!(next.effects.is_empty() && svc.pending().is_none());
        } else {
            assert!(matches!(
                next.effects.as_slice(),
                [Effect::Switch { op, from }] if op.binding == TWO && from.slot == Slot::One
            ));
        }
    }
}

#[test]
fn stale_profile_binding_resets_secondary_dwell() {
    let mut service = service();
    let _ = service.observe(TWO, S, cut(S, TWO, ONE)).unwrap();
    let mut stale = cut(10 * S, TWO, ONE);
    stale.lines[1].as_mut().unwrap().profile = net::ProfileWork::Resolved(ONE);
    let _ = service.observe(TWO, 10 * S, stale).unwrap();
    let _ = service.observe(TWO, 11 * S, cut(11 * S, TWO, ONE)).unwrap();
    for (time, wanted) in [(21 * S - 1, false), (21 * S, true)] {
        let apn = net::Apn::new(6, "example", "", "").unwrap();
        let u = service
            .confirm(TWO, time, cut(time, TWO, ONE), Some(apn))
            .unwrap();
        assert_eq!(u.effects.len(), usize::from(wanted));
    }
}
#[test]
fn public_slot_markers_are_never_sim_identifiers_or_peer_device_ids() {
    for b in [ONE, TWO] {
        let i = b.slot as usize;
        let mut service = service();
        for change in 0..3 {
            let mut s = cut(S, b, b);
            let m = &mut s.lines[i].as_mut().unwrap().modem;
            match change {
                0 => m.sim_id = "a22x-slot2".into(),
                1 => m.device_id = DEVICE_IDS[1 - i].into(),
                _ => m.device_id = Box::default(),
            }
            assert_eq!(service.observe(b, S, s).err(), Some(Error::InvalidArgs));
        }
        let _ = service.observe(b, S, cut(S, b, b)).unwrap();
        assert_eq!(service.owner(), Some(b.slot));
    }
}

#[test]
fn a_new_card_must_not_reuse_the_previous_automatic_profile() {
    let mut service = service();
    let _ = service.observe(TWO, S, cut(S, TWO, ONE)).unwrap();
    let replacement = Binding {
        generation: 10,
        ..TWO
    };
    let _ = service.bind(replacement).unwrap();
    let mut s = cut(2 * S, TWO, ONE);
    let line = s.lines[1].as_mut().unwrap();
    line.binding = replacement;
    line.registration.as_mut().unwrap().binding = replacement;
    let _ = service.observe(replacement, 2 * S, s.clone()).unwrap();
    s.files.now_ns = 15 * S;
    s.files.monotonic_ms = 15_000;
    let apn = || Some(net::Apn::new(6, "example", "", "").unwrap());
    assert!(service
        .confirm(replacement, 15 * S, s.clone(), apn())
        .unwrap()
        .effects
        .is_empty());
    s.lines[1].as_mut().unwrap().profile = net::ProfileWork::Resolved(replacement);
    let _ = service.observe(replacement, 15 * S, s.clone()).unwrap();
    s.files.now_ns = 25 * S;
    s.files.monotonic_ms = 25_000;
    let mut u = service.confirm(replacement, 25 * S, s, apn()).unwrap();
    assert!(matches!(u.effects.pop(),Some(Effect::Switch{op,..}) if op.binding==replacement));
}
