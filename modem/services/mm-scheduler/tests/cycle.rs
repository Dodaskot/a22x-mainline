use a22x_mm_scheduler::{cycle::*, *};
const A: Binding = Binding {
    slot: Slot::One,
    generation: 7,
};
const B: Binding = Binding {
    slot: Slot::Two,
    generation: 3,
};
const SEC: u64 = 1_000_000_000;
fn now(ns: u64) -> Clock {
    Clock {
        boot_ns: ns,
        monotonic_ns: ns,
    }
}
fn owner() -> Scheduler {
    let mut scheduler = Scheduler::default();
    scheduler
        .start_owned(
            1,
            now(0),
            Config {
                secondary: true,
                secondary_data: true,
                radio_events: true,
                ..Config::default()
            },
        )
        .unwrap();
    scheduler.bind(A).unwrap();
    scheduler.bind(B).unwrap();
    scheduler
}

fn frame(ns: u64) -> Frame<'static> {
    Frame {
        epoch: 1,
        primary: A,
        secondary: Some(B),
        now: now(ns),
        present: true,
        connected: true,
        recovery_bound: true,
        old_state: 8,
        sample: Some(Sample {
            status: Status {
                pdn: Some(5),
                registered: Some(12),
                state: Some(6),
                ..Status::default()
            },
            act: 33,
            scg: 1,
            rsrp: Some(-112),
            nr_rsrp: Some(-88),
            operator: Some(("00101", "Fixture")),
            unlock: 1,
            ready: true,
            alias: true,
            addresses: true,
            authority_current: true,
            ..Sample::default()
        }),
    }
}
fn pass(s: &mut Scheduler, p: &mut Primary, f: Frame<'static>) -> (View<'static>, Vec<Step>) {
    let mut order = Vec::new();
    let view = s
        .dispatch_poll(f, p, |_, step, _| {
            order.push(step);
            Ok(Reply::Done)
        })
        .unwrap();
    (view, order)
}

#[test]
fn standalone_nr_needs_the_packet_report_even_when_both_domains_are_registered() {
    for (domain, mask, code, expected) in [
        (None, 12, 2, 0),
        (Some(2), 12, 2, 0),
        (Some(3), 4, 2, 0),
        (Some(3), 8, 1, 0),
        (Some(3), 8, 2, 1 << 15),
        (Some(3), 12, 6, 1 << 15),
    ] {
        let mut f = frame(SEC);
        let sample = f.sample.as_mut().unwrap();
        sample.domain = domain;
        sample.status.registered = Some(mask);
        sample.status.state = Some(code);
        sample.act = 36;
        sample.rsrp = Some(-82);
        sample.nr_rsrp = Some(-116);
        let result = pass(&mut owner(), &mut Primary::default(), f)
            .0
            .properties
            .unwrap();
        assert_eq!(result.technologies, expected);
        if expected != 0 {
            assert_eq!(result.quality, (10, true));
        }
    }
}

#[test]
fn fresh_measurements_registration_and_missing_source_never_reuse_properties() {
    let mut s = owner();
    let mut p = Primary::default();
    let mut registered = frame(SEC);
    registered.sample.as_mut().unwrap().domain = Some(3);
    let (observed, order) = pass(&mut s, &mut p, registered);
    assert_eq!(
        observed.properties,
        Some(Properties {
            unlock: 1,
            state: 11,
            technologies: 49152,
            quality: (80, true),
            registration: 5,
            operator_code: "00101",
            operator_name: "Fixture",
            packet: 2
        })
    );
    assert_eq!(observed.transition, Some((8, 11, 0)));
    assert!(order.contains(&Step::Remember));
    let mut next = frame(SEC);
    let sample = next.sample.as_mut().unwrap();
    sample.scg = 0;
    sample.rsrp = None;
    let v = pass(&mut s, &mut p, next).0.properties.unwrap();
    assert_eq!((v.technologies, v.quality), (16384, (0, false)));
    let mut missing = frame(2 * SEC);
    missing.sample = None;
    let (v, order) = pass(&mut s, &mut p, missing);
    assert!(!v.present && v.properties.is_none() && v.session.is_none());
    assert_eq!(
        order,
        [
            Step::RadioEvents,
            Step::BluetoothPoll,
            Step::BluetoothAuto,
            Step::State,
            Step::SecondaryUnavailable,
            Step::StopIms,
            Step::Hide
        ]
    );
    let mut locked = frame(3 * SEC);
    locked.sample.as_mut().unwrap().unlock = 2;
    let (v, order) = pass(&mut s, &mut p, locked);
    assert!(v.present && v.transition.is_none());
    assert!(order.contains(&Step::Locked) && !order.contains(&Step::StateChanged));
}

#[test]
fn alias_grace_and_strict_delayed_recovery_after_changed_address() {
    let mut s = owner();
    let mut p = Primary::default();
    for (delta, active) in [(0, false), (SEC - 1, false), (SEC, true)] {
        let mut f = frame(SEC + delta);
        f.present = false;
        f.connected = false;
        f.sample.as_mut().unwrap().addresses = false;
        let (v, order) = pass(&mut s, &mut p, f);
        assert_eq!(v.session, Some(active));
        assert_eq!(order.contains(&Step::Show), active);
    }
    let mut changed = frame(30 * SEC);
    changed.sample.as_mut().unwrap().addresses_changed = true;
    let (v, order) = pass(&mut s, &mut p, changed);
    assert_eq!((v.session, v.connected), (Some(true), false));
    assert!(order.contains(&Step::WithdrawChanged));
    assert!(!order.contains(&Step::Remember) && !order.contains(&Step::NetworkUp));
    for (at, due) in [
        (34 * SEC, false),
        (34 * SEC + 1, true),
        (34 * SEC + 2, false),
        (54 * SEC + 1, false),
        (54 * SEC + 2, true),
    ] {
        let mut f = frame(at);
        f.connected = false;
        assert_eq!(pass(&mut s, &mut p, f).1.contains(&Step::NetworkUp), due);
    }
}

#[test]
fn policy_revocation_and_optional_faults_reread_the_effective_connection() {
    let mut s = owner();
    let mut p = Primary::default();
    let mut order = Vec::new();
    let v = s
        .dispatch_poll(frame(30 * SEC), &mut p, |_, step, _| {
            order.push(step);
            match step {
                Step::BluetoothAuto => Err(Fault::Key),
                Step::SecondaryData
                | Step::SecondaryReady
                | Step::SecondaryHome
                | Step::SelectData => Err(Fault::Other),
                Step::Authority => Err(Fault::Bus),
                Step::DataPolicy => Ok(Reply::Revoked),
                _ => Ok(Reply::Done),
            }
        })
        .unwrap();
    assert!(!v.connected);
    assert!(order.contains(&Step::NetworkUp) && !order.contains(&Step::Remember));
    assert_eq!(order.last(), Some(&Step::Authority));
    assert_eq!(
        s.dispatch_poll(frame(31 * SEC), &mut p, |_, step, _| {
            if step == Step::Authority {
                Err(Fault::Other)
            } else {
                Ok(Reply::Done)
            }
        }),
        Err(Error::Protocol)
    );
}

#[test]
fn stale_and_nested_passes_never_consume_callbacks_or_future_time() {
    for target in [A, B] {
        let mut s = owner();
        let mut p = Primary::default();
        let mut stale = frame(100 * SEC);
        stale.epoch = 42;
        assert_eq!(
            s.dispatch_poll(stale, &mut p, |_, _, _| unreachable!()),
            Err(Error::Stale)
        );
        let mut last = None;
        let r = s.dispatch_poll(frame(SEC), &mut p, |s, step, _| {
            last = Some(step);
            if step == Step::SimIdentity {
                assert_eq!(s.turn(now(SEC), Input::default()), Err(Error::InProgress));
                assert_eq!(
                    s.dispatch_poll(
                        frame(SEC),
                        &mut Primary::default(),
                        |_, _, _| unreachable!()
                    ),
                    Err(Error::InProgress)
                );
                s.bind(Binding {
                    generation: target.generation + 1,
                    ..target
                })
                .unwrap();
            }
            Ok(Reply::Done)
        });
        assert_eq!(r, Err(Error::Stale));
        assert_eq!(last, Some(Step::SimIdentity));
        assert_eq!(
            s.dispatch_poll(frame(2 * SEC), &mut p, |_, _, _| unreachable!()),
            Err(Error::Stale)
        );
    }
}

#[test]
fn unknown_delivery_closes_the_owner_even_in_an_optional_callback() {
    let mut s = owner();
    let mut p = Primary::default();
    s.schedule(A, Engine::Voice, 1, 1).unwrap();
    let due = s.turn(now(1), Input::default()).unwrap().due;
    let mut last = None;
    let r = s.dispatch_poll(frame(SEC), &mut p, |_, step, _| {
        last = Some(step);
        if step == Step::SecondaryData {
            Err(Fault::Unknown)
        } else {
            Ok(Reply::Done)
        }
    });
    assert_eq!(r, Err(Error::Aborted));
    assert_eq!(last, Some(Step::SecondaryData));
    assert!(!s.current(&due[0]));
    assert_eq!(
        s.dispatch_poll(frame(2 * SEC), &mut p, |_, _, _| unreachable!()),
        Err(Error::WrongState)
    );
    assert_eq!(s.wait(now(SEC)), Ok(None));
    assert!(s
        .bind(Binding {
            generation: 99,
            ..A
        })
        .is_err());
    assert!(s.shutdown(Exit::StartupFailed).is_some());
}

#[test]
fn profile_deadlines_are_independent_and_expired_receipts_cannot_rearm() {
    let mut s = owner();
    let mut p = Primary::default();
    let deadline = 17 * SEC;
    assert_eq!(s.profile_deadline(A, Some(deadline)), Ok(Some(1)));
    assert_eq!(s.profile_deadline(A, Some(deadline)), Ok(Some(1)));
    assert_eq!(s.profile_deadline(B, Some(deadline)), Ok(Some(1)));
    assert_eq!(s.profile_deadline(B, None), Ok(None));
    assert_eq!(s.profile_deadline(B, Some(deadline)), Ok(Some(2)));
    let mut resumed = frame(13 * SEC);
    resumed.now.boot_ns = deadline;
    assert_eq!(
        s.dispatch_poll(resumed, &mut p, |_, _, _| unreachable!()),
        Err(Error::Stale)
    );
    let plan = s
        .turn(
            Clock {
                boot_ns: deadline,
                monotonic_ns: 13 * SEC,
            },
            Input::default(),
        )
        .unwrap();
    assert!(plan.resumed && plan.refresh_before);
    assert_eq!(plan.due.len(), 2);
    assert_eq!(s.profile_deadline(A, Some(deadline)), Err(Error::Stale));
    assert_eq!(s.profile_deadline(A, Some(21 * SEC)), Ok(Some(2)));
    assert!(!s.current(&plan.due[0]) && s.current(&plan.due[1]));
    assert_eq!(s.profile_deadline(B, None), Ok(None));
    assert!(!s.current(&plan.due[1]));
    s.interrupt(B).unwrap();
    assert!(!s.current(&plan.due[1]));
    assert_eq!(s.profile_deadline(B, Some(21 * SEC)), Err(Error::Stale));
}

#[test]
fn first_pass_uses_the_same_bindings_and_failure_is_terminal() {
    use launch::{Completion, Launch, Options};
    for fail in [false, true] {
        let (mut owner, _) = Launch::begin(Options {
            automatic: true,
            data: true,
            ..Options::default()
        });
        assert_eq!(owner.acquired(1).unwrap().count(), 3);
        let mut step = owner.name_acquired(1).unwrap();
        while step != Start::Poll {
            let receipt = match step {
                Start::SampleBlock => Completion::Blocked(false),
                Start::ReadWwan => Completion::Wwan(None),
                _ => Completion::Done,
            };
            step = owner.complete(1, step, receipt, now(0)).unwrap().unwrap();
        }
        let mut primary = Primary::default();
        let mut ims_count = 0;
        let result = owner.first_poll(frame(SEC), &mut primary, |_, step, _| {
            if step == Step::ImsPoll {
                ims_count += 1;
                if fail {
                    return Err(Fault::Unknown);
                }
            }
            Ok(Reply::Done)
        });
        assert_eq!(ims_count, 1);
        assert!(owner
            .first_poll(frame(SEC), &mut primary, |_, _, _| unreachable!())
            .is_err());
        if fail {
            assert_eq!(result, Err(Error::Aborted));
            assert!(owner.running(1).is_err());
            assert_eq!(owner.finish(Exit::Terminate).unwrap().code, 1);
        } else {
            assert_eq!(result.unwrap().1, Start::ImsPoll);
            assert_eq!(
                owner
                    .complete(1, Start::ImsPoll, Completion::Done, now(SEC))
                    .unwrap(),
                None
            );
            let scheduler = owner.running(1).unwrap();
            assert_eq!(scheduler.binding(Slot::One), Some(A));
            assert_eq!(scheduler.binding(Slot::Two), Some(B));
        }
    }
}

#[test]
fn nsa_needs_a_current_lte_packet_domain() {
    for code in [2, 6] {
        for (domain, mask, expected) in [
            (None, 12, 1 << 14),
            (Some(2), 4, 1 << 14),
            (Some(2), 12, 1 << 14),
            (Some(3), 8, 3 << 14),
            (Some(3), 12, 3 << 14),
        ] {
            let mut f = frame(SEC);
            let sample = f.sample.as_mut().unwrap();
            sample.domain = domain;
            sample.status.registered = Some(mask);
            sample.status.state = Some(code);
            let result = pass(&mut owner(), &mut Primary::default(), f)
                .0
                .properties
                .unwrap();
            assert_eq!(result.technologies, expected);
        }
    }
}
