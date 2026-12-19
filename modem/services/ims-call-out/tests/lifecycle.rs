mod common;
use common::*;
use ims_call_out::*;

#[test]
fn generation_serial_step_and_clock_protect_each_line() {
    let mut d = Driver::new(Slot::Two);
    let stale = Binding {
        generation: 2,
        ..d.owner
    };
    let other = profile(Slot::One, 1);
    assert!(matches!(
        d.state
            .prepare(d.owner, 1, 0, start(&other, WB, true, true)),
        Err(Error::Stale)
    ));
    assert!(matches!(
        d.state.prepare(stale, 1, 0, idle()),
        Err(Error::Stale)
    ));
    let first = d.begin(activity(true));
    assert!(matches!(
        d.state.prepare(d.owner, 2, 0, idle()),
        Err(Error::Busy)
    ));
    assert!(matches!(
        d.state.observe(stale, 0, Event::SendFailed(first.token)),
        Err(Error::Stale)
    ));
    let wrong = Token {
        step: 1,
        ..first.token
    };
    assert!(matches!(
        d.state.observe(d.owner, 0, Event::Tick(wrong)),
        Err(Error::Stale)
    ));
    d.now = 10;
    assert!(matches!(d.sent(first.token), Update::Pending));
    assert!(matches!(
        d.state.observe(d.owner, 9, Event::Tick(first.token)),
        Err(Error::Stale)
    ));
    assert!(matches!(
        d.state.observe(d.owner, 10, Event::SendFailed(first.token)),
        Err(Error::InvalidEvent)
    ));
    assert_eq!(d.state.interrupt(stale), Err(Error::Stale));
    let interrupted = d.state.interrupt(d.owner).unwrap().unwrap();
    assert_eq!(interrupted.failure.unwrap().verdict, Verdict::Interrupted);
    assert!(matches!(
        d.state.observe(d.owner, 10, Event::Tick(first.token)),
        Err(Error::Stale)
    ));
    assert!(matches!(
        d.state.prepare(d.owner, d.serial, 10, idle()),
        Err(Error::Stale)
    ));
    assert_eq!(d.state.deadline_ns(), None);
    assert!(d.state.interrupt(d.owner).unwrap().is_none());
}

#[test]
fn verdict_requires_exact_port_command_type_and_fresh_sequence() {
    let mut d = Driver::new(Slot::Two);
    let intent = d.begin(activity(true));
    let token = intent.token;
    assert!(matches!(d.sent(token), Update::Pending));
    assert_eq!(d.state.deadline_ns(), Some(1_500_000_000));
    let valid = record(&intent, 11, true);
    for line in [
        record(&intent, 10, true),
        valid.replace("ipc1", "ipc0"),
        valid.replace("8001/2", "8001/1"),
        valid.replace("1612", "1606"),
        valid.replace("030080", "050080"),
        valid.replace("030080", "03xx80"),
        valid.replace("030080", "0300"),
        valid.replace("030080", "٠٣٠٠٨٠"),
        valid.replace("11", "bad"),
        valid.replace("11", "+11"),
        valid.replace(" test ", "\ntest "),
        format!("{valid}a"),
        format!("{valid}zz"),
        format!("{valid} extra"),
    ] {
        assert!(matches!(
            d.event(Event::Record { token, line: &line }),
            Update::Pending
        ));
    }
    let Update::Complete(report) = d.event(Event::Record {
        token,
        line: &valid,
    }) else {
        panic!()
    };
    assert_eq!(report.results().next().unwrap().verdict, Verdict::Accepted);
    let next = d.begin(activity(false));
    assert!(matches!(d.sent(next.token), Update::Pending));
    assert!(matches!(
        d.event(Event::Record {
            token: next.token,
            line: &valid
        }),
        Update::Pending
    ));
    d.now = d.state.deadline_ns().unwrap();
    let line = record(&next, 12, true);
    let Update::Complete(report) = d.event(Event::Record {
        token: next.token,
        line: &line,
    }) else {
        panic!()
    };
    assert_eq!(report.results().next().unwrap().verdict, Verdict::Timeout);
}

#[test]
fn quick_preparation_stops_before_publication() {
    let p = profile(Slot::One, 10);
    for strict in [true, false] {
        for failed in [0, 1] {
            for refusal in [
                Verdict::Refused,
                Verdict::Timeout,
                Verdict::SendUnknown,
                Verdict::SendFailed,
            ] {
                let mut d = Driver::new(Slot::One);
                let r = d.drive(incoming_prepare(&p, LOCAL, strict), |intent| {
                    let wait = intent.wait;
                    assert_eq!(wait.poll_delay_ns(15), Some(1_000_000));
                    assert_eq!(wait.poll_delay_ns(16), Some(4_000_000));
                    assert_eq!(wait.poll_delay_ns(21), Some(4_000_000));
                    assert_eq!(wait.poll_delay_ns(22), Some(20_000_000));
                    if intent.token.step == failed {
                        refusal
                    } else {
                        Verdict::Accepted
                    }
                });
                assert_eq!(r.failure.unwrap().verdict, refusal);
                assert_eq!(r.results().count(), usize::from(failed) + 1);
            }
        }
    }
}

#[test]
fn incoming_offer_queued_immediately_other_notifications_require_delay() {
    for (incoming, state, immediate) in [
        (true, Some(5), true),
        (true, Some(1), false),
        (false, Some(5), false),
        (true, None, false),
    ] {
        let mut d = Driver::new(Slot::One);
        let intent = d.begin(call_list("+000", state, incoming).unwrap());
        assert_eq!(intent.message_type(), 3);
        if state.is_none() {
            assert_eq!(intent.data, [0]);
        }
        let sent = d.sent(intent.token);
        if immediate {
            assert!(matches!(sent, Update::Complete(_)));
        } else {
            assert!(matches!(sent, Update::Pending));
            assert_eq!(d.state.deadline_ns(), Some(50_000_000));
            d.now = 49_999_999;
            assert!(matches!(
                d.event(Event::Tick(intent.token)),
                Update::Pending
            ));
            d.now += 1;
            assert!(matches!(
                d.event(Event::Tick(intent.token)),
                Update::Complete(_)
            ));
        }
        assert_eq!(d.state.deadline_ns(), None);
    }
}

#[test]
fn stop_drains_all_steps_even_after_strict_errors() {
    let p = profile(Slot::Two, 0x1234);
    let mut d = Driver::new(Slot::Two);
    let r = d.drive(start(&p, WB, true, true), |intent| {
        if intent.token.step == 2 {
            Verdict::Refused
        } else {
            Verdict::Accepted
        }
    });
    assert_eq!(r.failure.unwrap().token.step, 2);
    assert_eq!(d.state.media(), MediaState::Unconfirmed);
    let changed = profile(Slot::Two, 0x7777);
    let stop = d.drive(media_stop(&changed, true), |intent| {
        match intent.token.step {
            0 => {
                assert_eq!(intent.data, [2, 8, 3, 1]);
                Verdict::SendUnknown
            }
            1 => {
                assert_eq!(&intent.data[45..], &[0x34, 0x12]);
                Verdict::Refused
            }
            _ => {
                assert_eq!(intent.command, Command::Activity);
                Verdict::Timeout
            }
        }
    });
    assert_eq!(stop.results().count(), 3);
    assert_eq!(stop.failure.unwrap().verdict, Verdict::SendUnknown);
    assert_eq!(d.state.media(), MediaState::Unconfirmed);
    let clean = d.drive(media_stop(&changed, true), |intent| {
        if intent.command == Command::Channel {
            assert_eq!(&intent.data[45..], &[0, 0]);
        }
        Verdict::Accepted
    });
    assert!(clean.all_ok());
    assert_eq!(d.state.media(), MediaState::Idle);
}

#[test]
fn ordinary_stop_propagates_transport_failure_and_retains_end() {
    let p = profile(Slot::One, 0x4321);
    let mut d = Driver::new(Slot::One);
    assert!(d
        .drive(start(&p, WB, false, false), |_| Verdict::Accepted)
        .all_ok());
    let report = d.drive(media_stop(&p, false), |_| Verdict::SendFailed);
    assert_eq!(report.results().count(), 1);
    assert!(report.failure.is_some());
    d.drive(media_stop(&p, false), |i| {
        if i.command == Command::Channel {
            assert_eq!(&i.data[45..], &[0x21, 0x43]);
        }
        Verdict::Accepted
    });
}

#[test]
fn every_failure_boundary_for_start_and_no_replay_after_unknown() {
    for incoming in [true, false] {
        for strict in [true, false] {
            for failure in [Verdict::Refused, Verdict::Timeout, Verdict::SendUnknown] {
                for step in 0..7 {
                    let p = profile(Slot::One, 7);
                    let mut d = Driver::new(Slot::One);
                    let r = d.drive(start(&p, NB, incoming, strict), |intent| {
                        if intent.token.step == step {
                            failure
                        } else {
                            Verdict::Accepted
                        }
                    });
                    let abort = incoming || strict || failure == Verdict::SendUnknown;
                    assert_eq!(
                        r.results().count(),
                        if abort { usize::from(step) + 1 } else { 7 }
                    );
                    assert_eq!(r.failure.is_some(), abort);
                    assert!(!r.all_ok());
                    assert_eq!(d.state.media(), MediaState::Unconfirmed);
                    assert!(matches!(
                        d.state.prepare(d.owner, 1, d.now, idle()),
                        Err(Error::Stale)
                    ));
                }
            }
        }
    }
}

#[test]
fn interleaved_calls_have_independent_session_codecs_and_end_templates() {
    let mut one = Driver::new(Slot::One);
    let mut two = Driver::new(Slot::Two);
    let a = profile(Slot::One, 0x1234);
    let b = profile(Slot::Two, 0x5678);
    let mut first = one.begin(start(&a, WB, true, true));
    let mut second = two.begin(start(&b, NB, false, true));
    for n in 0..7 {
        assert_eq!((first.token.step, second.token.step), (n, n));
        if n == 1 || n == 2 {
            assert_eq!(first.data[0], 0);
            assert_eq!(second.data[0], 8);
            assert_eq!(&first.data[45..], &[0x34, 0x12]);
            assert_eq!(&second.data[45..], &[0x78, 0x56]);
        }
        assert!(matches!(
            one.state
                .observe(two.owner, 0, Event::SendUnknown(second.token)),
            Err(Error::Stale)
        ));
        match (
            one.apply(&first, Verdict::Accepted),
            two.apply(&second, Verdict::Accepted),
        ) {
            (Update::Next(i), Update::Next(j)) => {
                first = i;
                second = j;
            }
            (Update::Complete(x), Update::Complete(y)) if n == 6 => {
                assert!(x.all_ok() && y.all_ok())
            }
            _ => panic!("incorrect handshake"),
        }
    }
    assert!(matches!(
        one.state.media(),
        MediaState::Active(Some(Selection { rate: 16000, .. }))
    ));
    assert!(matches!(
        two.state.media(),
        MediaState::Active(Some(Selection { rate: 8000, .. }))
    ));
    one.drive(media_stop(&a, true), |_| Verdict::Accepted);
    assert_eq!(one.state.media(), MediaState::Idle);
    assert!(matches!(two.state.media(), MediaState::Active(Some(_))));
    assert!(two
        .drive(start(&b, "", false, true), |_| Verdict::Accepted)
        .all_ok());
    assert_eq!(two.state.media(), MediaState::Active(None));
    two.drive(media_stop(&b, true), |i| {
        if i.command == Command::Channel {
            assert_eq!(&i.data[45..], &[0x78, 0x56]);
        }
        Verdict::Accepted
    });
}

#[test]
fn registration_and_mo_setup_preserve_order_and_mandatory_final_acceptance() {
    let mut d = Driver::new(Slot::Two);
    let p = profile(Slot::Two, 123);
    for (plan, expected) in [
        (
            ims_state(Registration::ApplicationStart, 0).unwrap(),
            vec![Command::Registration],
        ),
        (
            ims_state(Registration::SetRegistered(false), 0x0102_0304_0506).unwrap(),
            vec![
                Command::Network,
                Command::Timestamp,
                Command::Activity,
                Command::Status,
                Command::Access,
            ],
        ),
        (
            ims_state(Registration::SetRegistered(true), 0).unwrap(),
            vec![Command::Access, Command::Status, Command::Registration],
        ),
        (
            outgoing_prepare(&p, LOCAL),
            vec![Command::Status, Command::CallInfo, Command::Activity],
        ),
        (
            ims_state(Registration::ApplicationStop { stopped: false }, 0).unwrap(),
            vec![Command::Registration],
        ),
        (
            ims_state(Registration::ApplicationStop { stopped: true }, 0).unwrap(),
            vec![Command::Registration, Command::Status],
        ),
    ] {
        let r = d.drive(plan, |i| {
            assert_eq!(
                i.message_type(),
                if i.command == Command::Status { 5 } else { 3 }
            );
            if i.command == Command::Timestamp {
                assert_eq!(i.data, [2, 6, 5, 4, 3, 2, 1, 0, 0, 0]);
            }
            Verdict::Accepted
        });
        assert!(r.all_ok());
        assert_eq!(r.results().map(|x| x.command).collect::<Vec<_>>(), expected);
    }
    let failed = d.drive(
        ims_state(Registration::SetRegistered(true), 0).unwrap(),
        |_| Verdict::Refused,
    );
    assert_eq!(failed.failure.unwrap().command, Command::Registration);
    assert_eq!(failed.receipts[0].unwrap().verdict, Verdict::Refused);
    assert_eq!(failed.receipts[1].unwrap().verdict, Verdict::Queued);
}

#[test]
fn wall_clock_sampled_after_preceding_registration_ack() {
    let mut d = Driver::new(Slot::Two);
    let mut setup = d.begin(ims_state(Registration::SetRegistered(false), 1200).unwrap());
    assert_eq!(setup.stamp(u64::MAX), Ok(()));
    assert!(matches!(d.sent(setup.token), Update::Pending));
    d.now = 340_000_000;
    let line = record(&setup, d.seq + 1, true);
    let Update::Next(mut stamp) = d.event(Event::Record {
        token: setup.token,
        line: &line,
    }) else {
        panic!("no timestamp intent")
    };
    assert_eq!(stamp.command, Command::Timestamp);
    assert_eq!(stamp.stamp(1540), Ok(()));
    assert_eq!(stamp.stamp(1 << 48), Err(Error::InvalidTimestamp));
    assert_eq!(&stamp.data[1..7], &[4, 6, 0, 0, 0, 0]);
}

#[test]
fn interruption_keeps_only_the_bound_cleanup_and_cannot_restart_a_step() {
    let p = profile(Slot::Two, 0x8888);
    let mut d = Driver::new(Slot::Two);
    let first = d.begin(start(&p, WB, true, true));
    let Update::Next(reset) = d.apply(&first, Verdict::Accepted) else {
        panic!()
    };
    let Update::Next(configure) = d.apply(&reset, Verdict::Accepted) else {
        panic!()
    };
    assert_eq!(reset.command, configure.command);
    assert!(matches!(d.sent(configure.token), Update::Pending));
    let old = record(&reset, d.seq, true);
    assert!(matches!(
        d.event(Event::Record {
            token: configure.token,
            line: &old
        }),
        Update::Pending
    ));
    let report = d.state.interrupt(d.owner).unwrap().unwrap();
    assert_eq!(report.failure.unwrap().verdict, Verdict::Interrupted);
    assert_eq!(d.state.media(), MediaState::Unconfirmed);
    let stale = d.state.observe(
        d.owner,
        d.now,
        Event::Record {
            token: configure.token,
            line: &record(&configure, d.seq + 1, true),
        },
    );
    assert!(matches!(stale, Err(Error::Stale)));
    d.drive(media_stop(&p, true), |i| {
        if i.command == Command::Channel {
            assert_eq!(&i.data[45..], &[0x88, 0x88]);
        }
        Verdict::Accepted
    });
    let pending = d.begin(media_stop(&p, true));
    assert!(matches!(d.sent(pending.token), Update::Pending));
    let report = d.state.interrupt(d.owner).unwrap().unwrap();
    assert_eq!(report.results().count(), 1);
    assert_eq!(report.failure.unwrap().verdict, Verdict::Interrupted);
}
