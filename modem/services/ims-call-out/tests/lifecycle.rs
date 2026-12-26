mod common;
use common::*;
use ims_call_out::*;

#[test]
fn receive_event_is_specific_to_a_fresh_armed_answer() {
    for (slot, port, session, other) in [
        (Slot::One, "ipc0", "0600", "0608"),
        (Slot::Two, "ipc1", "0608", "0600"),
    ] {
        let p = profile(slot, 7);
        let mut d = Driver::new(slot);
        let (config, activation) = start(&p, NB, true, false).stage_answer().unwrap();
        let r = d.drive(config, |i| {
            assert_ne!(i.command, Command::Media);
            Verdict::Accepted
        });
        assert!(r.all_ok());
        assert_eq!(r.results().count(), 6);
        assert_eq!(d.state.media(), MediaState::Changing);
        let i = d.begin(activation);
        assert!(i.awaits_first_rtp());
        let token = i.token;
        let peer = if slot == Slot::One { "ipc1" } else { "ipc0" };
        assert!(matches!(d.sent(token), Update::Pending));
        for line in [
            format!("{} 1 {port} 1605/3 {session}", d.seq),
            format!("99 1 {peer} 1605/3 {other}"),
            format!("99 1 {peer} 8001/2 1603030080"),
            format!("99 1 {peer} 1605/3 {session}"),
            format!("99 1 {port} 1605/3 {other}"),
            format!("99 1 {port} 1605/3 {session}00"),
            format!("99 1 {port} 1605/3 {session} other"),
            format!("99 1 {port} 1605/2 {session}"),
            format!("99 x {port} 1605/3 {session}"),
            format!("99 1 {port} 1605/3 0500"),
            format!("99 1 {port} 1605/3 0708"),
            format!("4294967295 1 {port} 1605/3 {session}"),
        ] {
            assert!(matches!(
                d.event(Event::Record { token, line: &line }),
                Update::Pending
            ));
        }
        let correct = format!("100 2 {port} 1605/3 {session}");
        let Update::Complete(report) = d.event(Event::Record {
            token,
            line: &correct,
        }) else {
            panic!()
        };
        assert!(report.all_ok());
        assert_eq!(report.results().next().unwrap().verdict, Verdict::FirstRtp);
        assert!(matches!(d.state.media(), MediaState::Active(_)));
        let stop = d.begin(media_stop(&p, false));
        assert!(!stop.awaits_first_rtp());
        assert!(matches!(d.sent(stop.token), Update::Pending));
        let later = format!("101 3 {port} 1605/3 {session}");
        assert!(matches!(
            d.event(Event::Record {
                token: stop.token,
                line: &later
            }),
            Update::Pending
        ));
    }
}

#[test]
fn no_activation_after_refusal_replacement_interruption_or_a_different_plan() {
    for slot in Slot::ALL {
        let p = profile(slot, 7);
        assert!(start(&p, NB, false, true).stage_answer().is_err());
        assert!(media_stop(&p, true).stage_answer().is_err());
        for failure in 0..=9 {
            let mut d = Driver::new(slot);
            let (setup, activate) = start(&p, NB, true, false).stage_answer().unwrap();
            if failure == 8 {
                let _first = d.begin(setup);
                d.state.interrupt(d.owner).unwrap();
            } else {
                let r = d.drive(setup, |i| {
                    if i.token.step == failure {
                        Verdict::Refused
                    } else {
                        Verdict::Accepted
                    }
                });
                assert_eq!(r.all_ok(), failure >= 6);
            }
            if failure == 6 {
                d.drive(activity(false), |_| Verdict::Accepted);
            }
            if failure == 7 {
                let (replacement, _) = start(&p, NB, true, false).stage_answer().unwrap();
                d.drive(replacement, |_| Verdict::Accepted);
            }
            if failure == 9 {
                d.state = State::new(d.owner);
            }
            assert!(matches!(
                d.state.prepare(d.owner, d.serial + 1, d.now, activate),
                Err(Error::Stale)
            ));
        }
    }
}

#[test]
fn a_negative_verdict_or_expired_start_is_not_repaired_by_rtp() {
    for slot in Slot::ALL {
        for late in [false, true] {
            let mut d = Driver::new(slot);
            let (setup, activate) = start(&profile(slot, 7), NB, true, false)
                .stage_answer()
                .unwrap();
            d.drive(setup, |_| Verdict::Accepted);
            let i = d.begin(activate);
            let token = i.token;
            assert!(matches!(d.sent(token), Update::Pending));
            let line = if slot == Slot::One {
                "100 2 ipc0 1605/3 0600"
            } else {
                "100 2 ipc1 1605/3 0608"
            };
            let refusal = record(&i, 99, false);
            if late {
                d.now = d.state.deadline_ns().unwrap();
            }
            let Update::Complete(r) = d.event(Event::Record {
                token,
                line: if late { line } else { &refusal },
            }) else {
                panic!()
            };
            assert_eq!(
                r.failure.unwrap().verdict,
                if late {
                    Verdict::Timeout
                } else {
                    Verdict::Refused
                }
            );
            assert!(d
                .state
                .observe(d.owner, d.now, Event::Record { token, line })
                .is_err());
            assert_eq!(d.state.media(), MediaState::Unconfirmed);
        }
    }
}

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

const SETUP: [Command; 7] = [
    Command::CallInfo,
    Command::Channel,
    Command::Channel,
    Command::Codec,
    Command::Dtmf,
    Command::Rtcp,
    Command::Media,
];

/// A return from hold with another address or codec. Started on top of itself
/// the modem fails an assertion and the phone loses both cards.
#[test]
fn a_running_channel_is_stopped_before_it_starts_again() {
    for slot in Slot::ALL {
        for incoming in [false, true] {
            let p = profile(slot, 7);
            let mut d = Driver::new(slot);
            let mut seen = vec![];
            d.drive(start(&p, NB, incoming, false), |i| {
                seen.push(i.command);
                Verdict::Accepted
            });
            assert_eq!(seen, SETUP);

            let mut seen = vec![];
            let mut armed = vec![];
            let r = d.drive(start(&p, NB, incoming, false), |i| {
                seen.push((i.command, i.data[0]));
                armed.push(i.outgoing_start.is_some());
                Verdict::Accepted
            });
            assert!(r.all_ok());
            assert_eq!(seen[0], (Command::Media, 2));
            assert_eq!(seen[1].0, Command::Channel);
            // As from one call to the next, which the modem is used to.
            assert_eq!(seen[2], (Command::Activity, 0));
            assert_eq!(seen[3].0, Command::CallInfo);
            assert_eq!(seen[4], (Command::Activity, 1));
            assert!(seen[5..].iter().map(|(c, _)| *c).eq(SETUP));
            assert_eq!(seen[11], (Command::Media, 1));
            // The evidence of an outgoing start stays with the last step.
            assert_eq!(armed.iter().position(|a| *a), (!incoming).then_some(11));
            assert!(matches!(d.state.media(), MediaState::Active(_)));

            // An ordinary end, and the next call begins without a stop.
            d.drive(media_stop(&p, false), |_| Verdict::Accepted);
            let mut first = None;
            d.drive(start(&p, NB, incoming, false), |i| {
                first.get_or_insert(i.command);
                Verdict::Accepted
            });
            assert_eq!(first, Some(Command::CallInfo));
        }
    }
}

#[test]
fn nothing_starts_behind_a_stop_the_modem_did_not_confirm() {
    for verdict in [Verdict::Refused, Verdict::Timeout] {
        for step in 0..=2 {
            let p = profile(Slot::Two, 7);
            let mut d = Driver::new(Slot::Two);
            d.drive(start(&p, NB, false, false), |_| Verdict::Accepted);
            let mut seen = vec![];
            let r = d.drive(start(&p, NB, false, false), |i| {
                seen.push(i.command);
                if i.token.step == step {
                    verdict
                } else {
                    Verdict::Accepted
                }
            });
            assert_eq!(r.failure.unwrap().verdict, verdict);
            assert_eq!(seen.len(), usize::from(step) + 1);
            assert!(!seen.contains(&Command::CallInfo));
            assert_eq!(d.state.media(), MediaState::Unconfirmed);
        }
    }
}

/// SIM1, 24.12.2026, 23:44:28: "Media step 0 not sent Timeout", then "Channel
/// step 1 Written". The modem deleted the channel under the session, and the
/// next call took it down.
#[test]
fn the_channel_stays_until_the_modem_has_the_stop() {
    for slot in Slot::ALL {
        for strict in [false, true] {
            for (at, times) in [(0, 1), (0, 40), (1, 1), (1, 40), (2, 1), (2, 40)] {
                let p = profile(slot, 7);
                let mut d = Driver::new(slot);
                d.drive(start(&p, NB, true, false), |_| Verdict::Accepted);
                let mut sent = vec![];
                let mut left = times;
                let mut plan = Some(media_stop(&p, strict));
                while let Some(next) = plan.take() {
                    assert!(next.closes() && !next.opens());
                    d.drive(next, |i| {
                        assert!(i.closes);
                        if sent.len() == at && left > 0 {
                            left -= 1;
                            return Verdict::SendFailed;
                        }
                        if i.command == Command::Channel {
                            assert_eq!(&i.data[45..], &[7, 0]);
                        }
                        sent.push((i.command, i.data[0]));
                        Verdict::Accepted
                    });
                    plan = d.state.take_unsent();
                    // Owed to the modem for as long as a part is missing.
                    assert_eq!(d.state.channel().owed(false), plan.is_some());
                }
                assert_eq!(left, 0);
                assert_eq!(sent.len(), 3, "{at} {times}");
                assert_eq!(sent[0], (Command::Media, 2));
                assert_eq!(sent[1].0, Command::Channel);
                assert_eq!(sent[2], (Command::Activity, 0));
                assert_eq!(d.state.media(), MediaState::Idle);
                assert!(!d.state.channel().owed(true));
            }
        }
    }
}

/// The client is gone before the end of its call is through. What is missing
/// goes with the card to the next one, which begins with it.
#[test]
fn the_next_client_closes_only_what_is_still_open() {
    for slot in Slot::ALL {
        for at in 0..=3 {
            let p = profile(slot, 7);
            let mut old = Driver::new(slot);
            old.drive(start(&p, NB, true, false), |_| Verdict::Accepted);
            assert!(old.state.channel().owed(true) && !old.state.channel().owed(false));
            old.drive(media_stop(&p, true), |i| {
                if usize::from(i.token.step) == at {
                    Verdict::SendFailed
                } else {
                    Verdict::Accepted
                }
            });
            let mut next = Driver::new(slot);
            next.state.inherit(old.state.channel());
            let rest = next.state.settle();
            assert_eq!(rest.is_some(), at < 3);
            let Some(rest) = rest else { continue };
            assert!(next.state.channel().owed(false));
            let mut seen = vec![];
            next.drive(rest, |i| {
                assert!(i.closes);
                if i.command == Command::Channel {
                    assert_eq!(&i.data[45..], &[7, 0]);
                }
                seen.push(i.command);
                Verdict::Accepted
            });
            let all = [Command::Media, Command::Channel, Command::Activity];
            assert_eq!(seen, all[at..], "{at}");
            assert!(!next.state.channel().owed(true));
            let mut first = None;
            next.drive(start(&p, NB, false, false), |i| {
                first.get_or_insert(i.command);
                Verdict::Accepted
            });
            assert_eq!(first, Some(Command::CallInfo));
        }
    }
}

/// A refused detail does not mean that the channel is silent.
#[test]
fn a_start_with_a_refused_detail_still_counts_as_running() {
    let p = profile(Slot::One, 7);
    let mut d = Driver::new(Slot::One);
    d.drive(start(&p, NB, false, false), |i| {
        if i.command == Command::Dtmf {
            Verdict::Refused
        } else {
            Verdict::Accepted
        }
    });
    assert_eq!(d.state.media(), MediaState::Unconfirmed);
    let mut first = None;
    d.drive(start(&p, NB, false, false), |i| {
        first.get_or_insert((i.command, i.data[0]));
        Verdict::Accepted
    });
    assert_eq!(first, Some((Command::Media, 2)));
}

/// The client of a line ends while the modem owes an answer to a sound
/// command. The next one knows only this much: silence has to be proved.
#[test]
fn the_next_client_stops_a_channel_which_may_still_run() {
    for slot in Slot::ALL {
        for (stops, unanswered) in [(false, false), (false, true), (true, false), (true, true)] {
            let p = profile(slot, 7);
            let mut old = Driver::new(slot);
            let answer = |i: &Intent| {
                let sound = i.command == Command::Media && (i.data[0] == 2) == stops;
                if sound && unanswered {
                    Verdict::Timeout
                } else {
                    Verdict::Accepted
                }
            };
            if stops {
                old.drive(start(&p, NB, false, false), |_| Verdict::Accepted);
                old.drive(media_stop(&p, false), answer);
            } else {
                old.drive(start(&p, NB, false, false), answer);
            }
            let mut next = Driver::new(slot);
            next.state.inherit(old.state.channel());
            let mut first = None;
            next.drive(start(&p, NB, false, false), |i| {
                first.get_or_insert((i.command, i.data[0]));
                Verdict::Accepted
            });
            // Only an answered stop is a proof.
            let quiet = stops && !unanswered;
            assert_eq!(
                first == Some((Command::Media, 2)),
                !quiet,
                "{stops} {unanswered}"
            );
        }
    }
}
