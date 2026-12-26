mod common;
use a22x_ims_adapters::{
    confirmation, control_plan,
    worker::registration::{Action, Kind, ResultOf, Ticket},
};
use a22x_ims_cp_driver::{
    cp, Binding, Driver, Error, Outcome, Output, MAX_QUEUED, SEND_TIMEOUT_NS,
};
use common::*;

#[test]
fn no_admission_for_missing_generations_cross_line_or_backward_clock() {
    assert!(matches!(
        Driver::new(Binding {
            generation: 0,
            ..ONE
        }),
        Err(Error::InvalidArgs)
    ));
    let mut d = Driver::new(ONE).unwrap();
    let newer = Binding {
        generation: 2,
        ..ONE
    };
    assert_eq!(d.enqueue(ONE, 0, 0, cp::idle()), Err(Error::InvalidArgs));
    for owner in [TWO, newer] {
        assert_eq!(d.enqueue(owner, 1, 0, cp::idle()), Err(Error::Stale));
        assert!(matches!(d.step(owner, 0, 0, None), Err(Error::Stale)));
        assert_eq!(d.interrupt(owner), Err(Error::Stale));
    }
    d.enqueue(
        ONE,
        10,
        100,
        cp::incoming_prepare(&profile(TWO), LOCAL, true),
    )
    .unwrap();
    assert!(matches!(d.step(ONE, 99, 0, None), Err(Error::Stale)));
    assert_eq!(d.enqueue(ONE, 11, 99, cp::idle()), Err(Error::Stale));
    assert!(matches!(
        one(d.step(ONE, 100, 0, None).unwrap()),
        Output::Failed {
            serial: 10,
            error: Error::Stale,
            uncertain: false
        }
    ));
    for serial in [1, 9, 10] {
        assert_eq!(d.enqueue(ONE, serial, 100, cp::idle()), Err(Error::Stale));
    }
    assert_eq!(d.uncertain(), None);
    assert_eq!(d.deadline_ns(), None);
}

#[test]
fn one_in_flight_plus_32_waiting_plans_keep_fifo_order() {
    let mut t = Link::new(ONE);
    let first = t.begin(cp::activity(true));
    for _ in 0..MAX_QUEUED {
        t.enqueue(cp::call_list("", Some(5), true).unwrap());
    }
    assert_eq!(
        t.driver.enqueue(ONE, 34, 0, cp::idle()),
        Err(Error::TooMany)
    );
    assert_eq!(t.driver.deadline_ns(), Some(SEND_TIMEOUT_NS));
    assert!(t.pump(None).is_empty());
    assert!(report(t.answer(&first, cp::Verdict::Accepted), 1).all_ok());
    for serial in 2..=33 {
        assert_eq!(t.driver.deadline_ns(), Some(t.now));
        let next = submit(t.pump(None));
        assert_eq!(next.token.serial, serial);
        assert!(t.pump(None).is_empty());
        let r = report(t.sent(next.token), serial);
        assert_eq!(r.results().next().unwrap().verdict, cp::Verdict::Queued);
    }
    assert_eq!(t.driver.deadline_ns(), None);
    assert!(t.pump(None).is_empty());
    assert_eq!(t.enqueue(cp::idle()), 34);
}

#[test]
fn stale_and_wrong_phase_events_cannot_complete_or_extend_deadline() {
    let mut t = Link::new(TWO);
    let intent = t.begin(cp::activity(false));
    let token = intent.token;
    for fake in [
        cp::Token { serial: 2, ..token },
        cp::Token { step: 1, ..token },
    ] {
        assert!(matches!(
            t.driver
                .step(TWO, 100, 0, Some(cp::Event::SendUnknown(fake))),
            Err(Error::Stale)
        ));
    }
    assert!(matches!(
        t.driver
            .step(ONE, 1, 0, Some(cp::Event::SendUnknown(token))),
        Err(Error::Stale)
    ));
    assert!(matches!(
        t.driver
            .step(TWO, 1, 0, Some(cp::Event::Record { token, line: "" })),
        Err(Error::Protocol)
    ));
    assert!(t.sent(token).is_empty());
    let deadline = t.driver.deadline_ns().unwrap();
    assert_eq!(deadline, 1_500_000_000);
    assert!(matches!(
        t.driver.step(
            TWO,
            1,
            0,
            Some(cp::Event::Sent {
                token,
                before_seq: 10
            })
        ),
        Err(Error::Protocol)
    ));
    let valid = record(&intent, 11, true);
    for line in [
        valid.replace("ipc1", "ipc0"),
        valid.replace("1612", "1606"),
        valid.replace("8001/2", "8001/1"),
        record(&intent, 10, true),
        String::new(),
    ] {
        t.now += 1;
        assert!(t
            .pump(Some(cp::Event::Record { token, line: &line }))
            .is_empty());
        assert_eq!(t.driver.deadline_ns(), Some(deadline));
    }
    assert!(report(t.receipt(&intent, true), 1).all_ok());
    assert!(matches!(
        t.driver
            .step(TWO, 3_000_000_000, 0, Some(cp::Event::Tick(token))),
        Err(Error::Stale)
    ));
    assert_eq!(t.driver.uncertain(), None);
}

#[test]
fn enqueue_clock_and_wall_clock_are_independent_and_stamp_at_dispatch() {
    let mut t = Link::new(ONE);
    let network = t.begin(control_plan(&Action::ClearRegistered, 0).unwrap().unwrap());
    assert_eq!(network.command, cp::Command::Network);
    assert!(t.sent(network.token).is_empty());
    t.now = 111_000_000;
    t.wall = 0x0102_0304_0506;
    let timestamp = submit(t.receipt(&network, true));
    assert_eq!(timestamp.command, cp::Command::Timestamp);
    assert_eq!(timestamp.data, [2, 6, 5, 4, 3, 2, 1, 0, 0, 0]);
    assert_eq!(t.driver.deadline_ns(), Some(SEND_TIMEOUT_NS + t.now));
    assert!(matches!(
        t.driver
            .step(ONE, t.now, 0, Some(cp::Event::SendFailed(network.token))),
        Err(Error::Stale)
    ));
    let mut bad = Link::new(TWO);
    let network = bad.begin(control_plan(&Action::ClearRegistered, 0).unwrap().unwrap());
    bad.wall = 1 << 48;
    assert!(matches!(
        one(bad.answer(&network, cp::Verdict::Accepted)),
        Output::Failed {
            serial: 1,
            error: Error::InvalidArgs,
            uncertain: false
        }
    ));
    assert_eq!(bad.driver.uncertain(), None);
    assert!(bad.pump(None).is_empty());
    bad.now = u64::MAX - SEND_TIMEOUT_NS + 1;
    bad.enqueue(cp::idle());
    assert!(matches!(
        one(bad.pump(None)),
        Output::Failed {
            serial: 2,
            error: Error::Timeout,
            uncertain: false
        }
    ));
}

#[test]
fn unknown_or_missing_send_latches_only_the_exact_plan_and_never_resumes_its_tail() {
    for mode in 0..3 {
        for resolution in [Outcome::Confirmed, Outcome::Rejected] {
            let mut t = Link::new(ONE);
            let first = t.begin(control_plan(&Action::ClearRegistered, 0).unwrap().unwrap());
            t.enqueue(cp::idle());
            let token = first.token;
            t.now = SEND_TIMEOUT_NS - 1;
            assert!(t.pump(Some(cp::Event::Tick(token))).is_empty());
            let failed = match mode {
                0 => t.pump(Some(cp::Event::SendUnknown(token))),
                1 => t.due(),
                _ => {
                    t.now += 1;
                    t.sent(token)
                }
            };
            assert!(matches!(
                one(failed),
                Output::Failed {
                    serial: 1,
                    error: Error::Timeout,
                    uncertain: true
                }
            ));
            assert_eq!(t.driver.uncertain(), Some((ONE, 1)));
            assert_eq!(t.driver.uncertain_step(), Some(token));
            assert_eq!(t.driver.deadline_ns(), None);
            assert!(t.pump(None).is_empty());
            assert_eq!(
                t.driver.enqueue(ONE, 3, t.now, cp::idle()),
                Err(Error::InProgress)
            );
            assert_eq!(t.driver.reconcile(TWO, 1, resolution), Err(Error::Stale));
            assert_eq!(t.driver.reconcile(ONE, 2, resolution), Err(Error::Stale));
            assert_eq!(
                t.driver.reconcile(ONE, 1, Outcome::Unknown),
                Err(Error::Timeout)
            );
            assert_eq!(t.driver.uncertain(), Some((ONE, 1)));
            t.driver.reconcile(ONE, 1, resolution).unwrap();
            assert_eq!(t.driver.reconcile(ONE, 1, resolution), Err(Error::Stale));
            assert_eq!(
                t.driver.enqueue(ONE, 1, t.now, cp::idle()),
                Err(Error::Stale)
            );
            let next = submit(t.pump(None));
            assert_eq!(
                (next.token.serial, next.token.step, next.command),
                (2, 0, cp::Command::Status)
            );
            assert!(matches!(
                t.driver
                    .step(ONE, t.now, 0, Some(cp::Event::SendUnknown(token))),
                Err(Error::Stale)
            ));
        }
    }
}

#[test]
fn a_late_proof_of_no_write_fails_the_plan_without_a_doubt() {
    // The phone slept through the deadline, or the owner's loop was held:
    // its SendFailed comes late, and only then, or after the clock jumped.
    for jump in [0, 1, 40 * SEND_TIMEOUT_NS] {
        let mut t = Link::new(ONE);
        let first = t.begin(control_plan(&Action::ClearRegistered, 0).unwrap().unwrap());
        t.enqueue(cp::idle());
        let token = first.token;
        t.now = SEND_TIMEOUT_NS + jump;
        assert!(matches!(
            one(t.pump(Some(cp::Event::SendFailed(token)))),
            Output::Failed {
                serial: 1,
                error: Error::Timeout,
                uncertain: false
            }
        ));
        assert_eq!(t.driver.uncertain(), None);
        // The rest of the failed plan never follows; the next plan does.
        let next = submit(t.pump(None));
        assert_eq!((next.token.serial, next.token.step), (2, 0));
        assert!(matches!(
            t.driver
                .step(ONE, t.now, 0, Some(cp::Event::SendFailed(token))),
            Err(Error::Stale)
        ));
    }
}

#[test]
fn exact_verdict_deadline_blocks_even_permissive_and_strict_cleanup_plans() {
    for plan in [
        cp::outgoing_prepare(&profile(ONE), LOCAL),
        cp::media_stop(&profile(ONE), true),
    ] {
        let mut t = Link::new(ONE);
        let mut intent = t.begin(plan);
        if intent.wait == cp::Wait::Delay {
            assert!(t.sent(intent.token).is_empty());
            t.now = 49_999_999;
            assert!(t.pump(None).is_empty());
            intent = submit(t.due());
        }
        assert!(t.sent(intent.token).is_empty());
        t.now = t.driver.deadline_ns().unwrap();
        let late = t.receipt(&intent, true);
        assert!(matches!(
            one(late),
            Output::Failed {
                serial: 1,
                error: Error::Timeout,
                uncertain: true
            }
        ));
        assert_eq!(t.driver.uncertain_step(), Some(intent.token));
        t.driver.reconcile(ONE, 1, Outcome::Confirmed).unwrap();
        assert!(t.pump(None).is_empty());
        assert_eq!(t.driver.deadline_ns(), None);
    }
}

#[test]
fn interrupt_returns_one_result_for_every_cancelled_serial_and_fences_only_unknown() {
    for mode in 0..4 {
        let mut t = Link::new(TWO);
        let first = match mode {
            0 => {
                t.enqueue(cp::idle());
                None
            }
            1 => Some(t.begin(cp::activity(false))),
            2 => {
                let item = t.begin(cp::activity(false));
                assert!(t.sent(item.token).is_empty());
                Some(item)
            }
            _ => {
                let item = t.begin(cp::idle());
                assert!(t.sent(item.token).is_empty());
                Some(item)
            }
        };
        t.enqueue(cp::activity(true));
        t.enqueue(cp::idle());
        t.driver.interrupt(TWO).unwrap();
        t.driver.interrupt(TWO).unwrap();
        assert_eq!(t.driver.deadline_ns(), Some(t.now));
        let cancelled = t.pump(None);
        assert_eq!(cancelled.len(), 3);
        let unknown = matches!(mode, 1 | 2);
        for (i, outcome) in cancelled.into_iter().enumerate() {
            assert!(
                matches!(outcome, Output::Failed { serial, error: Error::Aborted, uncertain }
                if serial == (i+1) as u64 && uncertain == (i == 0 && unknown))
            );
        }
        assert_eq!(t.driver.uncertain(), unknown.then_some((TWO, 1)));
        assert!(t.pump(None).is_empty());
        if let Some(first) = first {
            assert!(matches!(
                t.driver
                    .step(TWO, t.now, 0, Some(cp::Event::SendFailed(first.token))),
                Err(Error::Stale)
            ));
        }
        if unknown {
            t.driver.reconcile(TWO, 1, Outcome::Rejected).unwrap();
        }
        assert_eq!(t.driver.enqueue(TWO, 3, 0, cp::idle()), Err(Error::Stale));
    }
}

#[test]
fn adapter_confirmation_consumes_only_the_final_observed_verdict() {
    for owner in [ONE, TWO] {
        for verdict in [
            cp::Verdict::Accepted,
            cp::Verdict::Refused,
            cp::Verdict::SendFailed,
        ] {
            let mut t = Link::new(owner);
            let ticket = Ticket {
                owner,
                serial: 17,
                kind: Kind::Confirm,
            };
            let plan = control_plan(
                &Action::Confirm {
                    ticket,
                    deadline_ns: u64::MAX,
                },
                0,
            )
            .unwrap()
            .unwrap();
            let terminal = t.run(plan, |i| {
                if i.command == cp::Command::Registration {
                    verdict
                } else {
                    cp::Verdict::Accepted
                }
            });
            let Output::Complete { serial, report } = terminal else {
                panic!("missing receipts")
            };
            assert_eq!(report.results().count(), 3);
            assert!(matches!(
                confirmation(owner, ticket, serial + 1, &report),
                Err(Error::Stale)
            ));
            let observed = confirmation(owner, ticket, serial, &report).unwrap();
            assert!(matches!(
                (verdict, observed),
                (cp::Verdict::Accepted, ResultOf::Confirmed)
                    | (cp::Verdict::Refused, ResultOf::Refused)
                    | (cp::Verdict::SendFailed, ResultOf::Unknown)
            ));
        }
    }
}

#[test]
fn application_start_times_the_verdict_from_sent_and_never_resumes_after_timeout() {
    // All times are synthetic. The optional 110 ms here is delivery of
    // Sent to the queue, not an extension of the verdict deadline.
    for binding in [ONE, TWO] {
        for handoff in [0, 110_000_000] {
            for wait in [1_499_999_999, 1_500_000_000, 1_610_000_000] {
                let mut t = Link::new(binding);
                let cmd = t.begin(cp::ims_state(cp::Registration::ApplicationStart, 0).unwrap());
                assert_eq!(cmd.command, cp::Command::Registration);
                assert_eq!(cmd.token.step, 0);
                assert_eq!(t.driver.deadline_ns(), Some(SEND_TIMEOUT_NS));
                t.now = handoff;
                assert!(t.sent(cmd.token).is_empty());
                assert_eq!(t.driver.deadline_ns(), Some(handoff + 1_500_000_000));
                t.now += wait;
                let output = t.receipt(&cmd, true);
                if wait < 1_500_000_000 {
                    let result = report(output, 1);
                    assert_eq!(result.results().count(), 1);
                    assert_eq!(t.driver.uncertain(), None);
                } else {
                    assert!(matches!(
                        one(output),
                        Output::Failed {
                            serial: 1,
                            error: Error::Timeout,
                            uncertain: true
                        }
                    ));
                    assert_eq!(t.driver.uncertain_step(), Some(cmd.token));
                    assert_eq!(t.driver.deadline_ns(), None);
                    assert!(t.pump(None).is_empty());
                    assert_eq!(
                        t.driver.enqueue(binding, 2, t.now, cp::idle()),
                        Err(Error::InProgress)
                    );
                }
            }
        }
    }
}
