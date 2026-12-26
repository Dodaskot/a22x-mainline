use a22x_ims_client::*;
use std::io;

const A: Binding = Binding {
    slot: Slot::One,
    generation: 7,
};
const B: Binding = Binding {
    slot: Slot::Two,
    generation: 7,
};
const NEXT: Binding = Binding {
    slot: Slot::One,
    generation: 8,
};
const START: &str = "1 7 exchange 1 initial 7200 9000000000 2001:db8::1 2001:db8::2 -";
fn written(data: &[u8]) -> io::Result<usize> {
    Ok(data.len())
}
fn forbidden(_: &[u8]) -> io::Result<usize> {
    panic!("a rejected operation wrote to the pipe")
}
fn ready() -> State {
    let mut s = State::new(A, 0).unwrap();
    assert!(matches!(
        s.action(A, 0, "1 7 ready 1").unwrap().unwrap().kind,
        EventKind::Ready
    ));
    s
}
fn ticket(serial: u64, kind: Kind) -> Ticket {
    Ticket {
        owner: A,
        serial,
        kind,
    }
}
fn grant() -> Grant {
    Grant {
        lifetime: 60,
        peer: "2001:db8::2".parse().unwrap(),
        sole_aor: true,
        subscribe: true,
    }
}
fn confirmed() -> State {
    let mut s = ready();
    s.action(A, 0, START).unwrap();
    s.observe(
        A,
        1,
        0,
        Observation::Complete {
            ticket: ticket(1, Kind::Initial),
            result: ResultOf::Granted(grant()),
        },
        |line| {
            assert_eq!(line, b"1 7 complete 1 grant 60 2001:db8::2 1 1\n");
            written(line)
        },
    )
    .unwrap();
    s.action(A, 0, "1 7 subscribe 1").unwrap();
    s.action(A, 0, "1 7 confirm 2 8000000000").unwrap();
    s.observe(
        A,
        2,
        0,
        Observation::Complete {
            ticket: ticket(2, Kind::Confirm),
            result: ResultOf::Confirmed,
        },
        written,
    )
    .unwrap();
    assert_eq!(
        s.action(A, 0, "1 7 registered 1").unwrap().unwrap().serial,
        Some(2)
    );
    assert!(!s.registered());
    assert_eq!(
        s.legacy(A, 0, "registered").unwrap().unwrap().serial,
        Some(2)
    );
    s
}
#[test]
fn no_replay_for_any_ambiguous_pipe_result() {
    for n in 0..6 {
        let mut s = confirmed();
        let mut count = 0;
        let result = s.send(A, 3, 0, Command::Dial("100"), |bytes| {
            assert_eq!(bytes, b"call @3 100\n");
            count += 1;
            match n {
                0 => Ok(0),
                1 => Ok(bytes.len() - 1),
                2 => Err(io::ErrorKind::Interrupted.into()),
                3 => Err(io::ErrorKind::WouldBlock.into()),
                4 => Err(io::ErrorKind::BrokenPipe.into()),
                _ => Err(io::ErrorKind::Other.into()),
            }
        });
        assert_eq!(result, Ok(Delivery::Unknown));
        assert_eq!(s.uncertain(), Some((A, 3)));
        for serial in [3, 4] {
            assert_eq!(
                s.send(A, serial, 1, Command::Dial("100"), forbidden),
                Err(Error::WrongState)
            );
        }
        assert_eq!(s.reconcile(B, 3, Outcome::Confirmed), Err(Error::Stale));
        assert_eq!(s.reconcile(NEXT, 3, Outcome::Confirmed), Err(Error::Stale));
        assert_eq!(s.reconcile(A, 2, Outcome::Confirmed), Err(Error::Stale));
        assert_eq!(s.reconcile(A, 3, Outcome::Unknown), Err(Error::InvalidArgs));
        assert_eq!(s.uncertain(), Some((A, 3)));
        s.reconcile(A, 3, Outcome::Rejected).unwrap();
        assert_eq!(s.reconcile(A, 3, Outcome::Confirmed), Err(Error::Stale));
        assert!(!s.ready());
        s.action(
            A,
            1,
            "1 7 exchange 3 withdraw 0 1000 2001:db8::1 2001:db8::2 -",
        )
        .unwrap();
        assert_eq!(
            s.observe(
                A,
                4,
                1,
                Observation::Complete {
                    ticket: ticket(3, Kind::Withdraw),
                    result: ResultOf::Withdrawn
                },
                forbidden
            ),
            Err(Error::InProgress)
        );
        assert_eq!(count, 1);
    }
}
#[test]
fn pending_dial_and_pre_invite_are_both_fenced_on_interruption() {
    let mut s = confirmed();
    s.send(A, 3, 0, Command::Dial("100"), written).unwrap();
    assert_eq!(
        s.action(A, 0, "1 7 voice 1 dial 0 100")
            .unwrap()
            .unwrap()
            .serial,
        Some(3)
    );
    s.observe(A, 4, 0, Observation::Inviting { dialog: 1 }, written)
        .unwrap();
    s.interrupt(A).unwrap();
    s.interrupt(A).unwrap();
    assert_eq!(s.uncertain_all().collect::<Vec<_>>(), [(A, 3), (A, 4)]);
    assert!(s.action(A, 1, "1 7 permit 1").unwrap().is_none());
    assert!(s
        .legacy(A, 1, "out 3 fallback not-registered")
        .unwrap()
        .is_none());
    s.action(
        A,
        1,
        "1 7 exchange 3 withdraw 0 1000 2001:db8::1 2001:db8::2 -",
    )
    .unwrap();
    let receipt = || Observation::Complete {
        ticket: ticket(3, Kind::Withdraw),
        result: ResultOf::Withdrawn,
    };
    assert_eq!(
        s.observe(A, 5, 1, receipt(), written),
        Ok(Delivery::Written)
    );
    assert_eq!(s.observe(A, 6, 1, receipt(), forbidden), Err(Error::Stale));
    s.reconcile(A, 4, Outcome::Rejected).unwrap();
    assert_eq!(s.uncertain(), Some((A, 3)));
}
#[test]
fn failed_observation_fences_both_commands_and_receipts() {
    let mut s = ready();
    s.action(A, 0, START).unwrap();
    let e = || Observation::Complete {
        ticket: ticket(1, Kind::Initial),
        result: ResultOf::Granted(grant()),
    };
    assert_eq!(s.observe(A, 1, 0, e(), |_| Ok(1)), Ok(Delivery::Unknown));
    assert_eq!(s.uncertain(), Some((A, 1)));
    assert_eq!(s.observe(A, 2, 0, e(), forbidden), Err(Error::WrongState));
    assert_eq!(
        s.send(A, 3, 0, Command::EnableMulti, forbidden),
        Err(Error::WrongState)
    );
}
#[test]
fn generations_ticket_provenance_deadline_and_epoch() {
    assert!(matches!(
        State::new(Binding { generation: 0, ..A }, 0),
        Err(Error::InvalidArgs)
    ));
    let mut s = ready();
    for line in [
        "2 7 start",
        "1 8 start",
        "2 7 exchange 1 initial 7200 42 2001:db8::1 2001:db8::2 -",
    ] {
        assert!(matches!(s.action(A, 0, line), Err(Error::Stale)));
    }
    assert!(matches!(s.action(B, 0, START), Err(Error::Stale)));
    assert_eq!(s.interrupt(NEXT), Err(Error::Stale));
    assert!(s.ready());
    s.action(A, 0, START).unwrap();
    for wrong in [
        ticket(1, Kind::Withdraw),
        ticket(2, Kind::Initial),
        Ticket {
            owner: B,
            ..ticket(1, Kind::Initial)
        },
    ] {
        assert_eq!(
            s.observe(
                A,
                1,
                0,
                Observation::Complete {
                    ticket: wrong,
                    result: ResultOf::Refused
                },
                forbidden
            ),
            Err(Error::Stale)
        );
    }
    assert_eq!(
        s.observe(A, 1, 0, Observation::Incoming { epoch: 2 }, forbidden),
        Err(Error::Stale)
    );
    assert_eq!(
        s.observe(
            A,
            1,
            0,
            Observation::Complete {
                ticket: ticket(1, Kind::Initial),
                result: ResultOf::Granted(Grant {
                    peer: "2001:db8::5".parse().unwrap(),
                    ..grant()
                })
            },
            forbidden
        ),
        Err(Error::InvalidArgs)
    );
    assert_eq!(
        s.observe(
            A,
            1,
            9 * SECOND,
            Observation::Complete {
                ticket: ticket(1, Kind::Initial),
                result: ResultOf::Refused
            },
            forbidden
        ),
        Err(Error::Timeout)
    );
    assert_eq!(
        s.observe(A, 2, 0, Observation::Error { epoch: 1 }, forbidden),
        Err(Error::Stale)
    );
    assert!(
        matches!(s.action(A,9*SECOND,"1 7 cancel 1").unwrap().unwrap().kind,EventKind::Registration(Action::CancelExchange{ticket:t}) if t==ticket(1,Kind::Initial))
    );
    assert!(matches!(
        s.action(A, 9 * SECOND, "1 7 cancel 1"),
        Err(Error::Stale)
    ));
}
#[test]
fn private_frames_cannot_create_an_unconfirmed_registration() {
    let mut s = ready();
    assert!(matches!(s.legacy(A, 0, "registered"), Err(Error::Protocol)));
    s.action(A, 0, START).unwrap();
    assert!(matches!(
        s.action(A, 0, "1 7 confirm 2 50"),
        Err(Error::Stale)
    ));
    assert!(matches!(
        s.action(A, 0, "1 7 subscribe 2"),
        Err(Error::Stale)
    ));
    assert!(matches!(
        s.action(A, 0, "1 7 ready 1"),
        Err(Error::Protocol)
    ));
    for malformed in [
        "1 7 ready 2",
        "1 7 hold radio 4",
        "1 7 start junk",
        "1 7 ussi 1 batch 1 0 257",
        "1 7 voice 1 multi drop 3-2",
        "1 7 close 1 2",
        "1 7 decline 1 500",
    ] {
        assert!(s.action(A, 0, malformed).is_err());
    }
    assert!(!s.registered());
}
#[test]
fn no_fallback_after_permit_and_no_reuse_of_command_id() {
    let mut s = confirmed();
    for invalid in [
        "",
        "123\nquit",
        "+12 3",
        "++1234",
        "1\r",
        "123456789012345678901234567890123",
    ] {
        assert_eq!(
            s.send(A, 3, 0, Command::Dial(invalid), forbidden),
            Err(Error::InvalidArgs)
        );
    }
    s.send(A, 3, 0, Command::Dial("100"), written).unwrap();
    s.action(A, 0, "1 7 voice 1 dial 0 100").unwrap();
    assert!(s.legacy(A, 0, "out 2 active").unwrap().is_none());
    assert_eq!(
        s.observe(A, 4, 0, Observation::Inviting { dialog: 2 }, forbidden),
        Err(Error::Stale)
    );
    s.observe(A, 4, 0, Observation::Inviting { dialog: 1 }, written)
        .unwrap();
    assert_eq!(
        s.observe(
            A,
            5,
            0,
            Observation::Voice {
                dialog: 1,
                report: Report::Fallback(Fallback::NotRegistered)
            },
            forbidden
        ),
        Err(Error::WrongState)
    );
    assert_eq!(
        s.action(A, 0, "1 7 permit 1").unwrap().unwrap().serial,
        Some(4)
    );
    assert!(matches!(
        s.legacy(A, 0, "out 3 fallback not-registered"),
        Err(Error::Protocol)
    ));
    s.legacy(A, 0, "out 3 ended local").unwrap();
    assert!(!s.owns_voice());
    assert_eq!(
        s.send(A, 4, 0, Command::Dial("100"), forbidden),
        Err(Error::Stale)
    );
    s.send(A, 5, 0, Command::Dial("100"), written).unwrap();
    assert!(matches!(
        s.legacy(A, 0, "out 5 fallback not-a-full-number")
            .unwrap()
            .unwrap()
            .kind,
        EventKind::Outgoing {
            dial: 5,
            event: CallEvent::Fallback(Fallback::NotFullNumber)
        }
    ));
}
#[test]
fn correlated_multi_legs_require_fresh_position_and_serial() {
    let mut s = confirmed();
    s.send(A, 3, 0, Command::EnableMulti, written).unwrap();
    s.legacy(A, 0, "multi ready").unwrap();
    s.send(A, 4, 0, Command::Dial("100"), written).unwrap();
    s.action(A, 0, "1 7 voice 1 dial 1 100").unwrap();
    s.observe(A, 5, 0, Observation::Inviting { dialog: 1 }, written)
        .unwrap();
    s.action(A, 0, "1 7 permit 1").unwrap();
    s.legacy(A, 0, "out 4 active").unwrap();
    let first = LegKey {
        position: 1,
        serial: 8,
    };
    let second = LegKey {
        position: 2,
        serial: 9,
    };
    assert!(s.legacy(A, 0, "multi 1-8 active").unwrap().is_some());
    assert!(s.legacy(A, 0, "multi 2-7 waiting").unwrap().is_none());
    assert!(s.legacy(A, 0, "multi 2-9 waiting").unwrap().is_some());
    let hold = |key| Command::Multi {
        action: MultiAction::Hold,
        key,
    };
    assert_eq!(
        s.send(
            A,
            6,
            0,
            hold(LegKey {
                position: 2,
                serial: 7
            }),
            forbidden
        ),
        Err(Error::WrongState)
    );
    s.send(A, 6, 0, hold(first), |bytes| {
        assert_eq!(bytes, b"multi hold 1-8\n");
        written(bytes)
    })
    .unwrap();
    assert_eq!(
        s.send(A, 7, 0, hold(second), forbidden),
        Err(Error::WrongState)
    );
    assert_eq!(
        s.action(A, 0, "1 7 voice 1 multi hold 1-8")
            .unwrap()
            .unwrap()
            .serial,
        Some(6)
    );
    assert_eq!(
        s.legacy(A, 0, "multi 1-8 held").unwrap().unwrap().serial,
        Some(6)
    );
    s.send(
        A,
        7,
        0,
        Command::Multi {
            action: MultiAction::Accept,
            key: second,
        },
        written,
    )
    .unwrap();
    assert_eq!(
        s.legacy(A, 0, "multi 2-9 active").unwrap().unwrap().serial,
        Some(7)
    );
    s.legacy(A, 0, "multi 2-9 ended remote").unwrap();
    assert!(s.legacy(A, 0, "multi 2-9 waiting").unwrap().is_none());
    assert!(s.legacy(A, 0, "multi 2-10 waiting").unwrap().is_some());
    s.send(A, 8, 0, Command::DropAll, written).unwrap();
    assert_eq!(
        s.legacy(A, 0, "multi done").unwrap().unwrap().serial,
        Some(8)
    );
    assert!(!s.owns_voice());
}
fn ussi_state() -> State {
    let mut s = confirmed();
    s.legacy(A, 0, "ussi ready 0000000000000001 online")
        .unwrap();
    s
}
fn start<'a>(cookie: u64, deadline_ms: u64) -> Command<'a> {
    Command::Ussi(UssiCommand::Start {
        cookie,
        token: 2,
        deadline_ms,
        text: "*0000000#",
    })
}
#[test]
fn ussi_batched_cancel_correlates_each_command_once() {
    let mut s = ussi_state();
    assert_eq!(
        s.send(A, 3, 0, start(9, 100), forbidden),
        Err(Error::WrongState)
    );
    assert_eq!(s.send(A, 3, 0, start(1, 0), forbidden), Err(Error::Timeout));
    assert_eq!(
        s.send(A, 3, 0, start(1, 31_001), forbidden),
        Err(Error::Timeout)
    );
    let mut commands = Vec::new();
    let mut remember = |buf: &[u8]| {
        let text = std::str::from_utf8(buf)
            .unwrap()
            .strip_prefix("ussi ")
            .unwrap()
            .strip_suffix('\n')
            .unwrap();
        commands.push(format!("1 7 ussi 1 command {text}"));
        written(buf)
    };
    s.send(A, 3, 0, start(1, 100), &mut remember).unwrap();
    let cancel = || {
        Command::Ussi(UssiCommand::Cancel {
            cookie: 1,
            token: 2,
        })
    };
    s.send(A, 4, 0, cancel(), &mut remember).unwrap();
    assert_eq!(s.send(A, 5, 0, cancel(), forbidden), Err(Error::WrongState));
    assert!(s.action(A, 0, "1 7 ussi 1 batch 1 0 2").unwrap().is_none());
    assert!(s.action(A, 0, &commands[0]).unwrap().is_none());
    assert!(
        matches!(s.action(A,0,&commands[1]).unwrap().unwrap(),Event{serial:Some(4),kind:EventKind::UssiBatch{serials,commands,..},..} if serials==[3,4] && commands.len()==2)
    );
    assert!(s
        .legacy(A, 0, "ussi 0000000000000002 need eA==")
        .unwrap()
        .is_none());
    assert!(s
        .legacy(A, 0, "ussi 0000000000000003 cancelled -")
        .unwrap()
        .is_none());
    assert_eq!(
        s.legacy(A, 0, "ussi 0000000000000002 cancelled -")
            .unwrap()
            .unwrap()
            .serial,
        Some(4)
    );
    assert!(s
        .legacy(A, 0, "ussi 0000000000000002 cancelled -")
        .unwrap()
        .is_none());
}
#[test]
fn ussi_malformed_payload_preserves_token_and_rejects_foreign_batch() {
    let mut s = ussi_state();
    s.send(A, 3, 0, start(1, 100), written).unwrap();
    assert!(matches!(
        s.legacy(A, 0, "ussi 0000000000000002 need ----")
            .unwrap()
            .unwrap()
            .kind,
        EventKind::Ussi(UssiEvent::Invalid { token: 2 })
    ));
    assert_eq!(
        s.observe(
            A,
            4,
            0,
            Observation::Ussi {
                epoch: 1,
                event: &WireUssi::Need {
                    token: 2,
                    text: String::new()
                }
            },
            forbidden
        ),
        Err(Error::InvalidArgs)
    );
    s.send(A, 4, 0, start(1, 100), written).unwrap();
    assert!(matches!(
        s.action(A, 0, "1 7 ussi 2 batch 1 0 1"),
        Err(Error::Stale)
    ));
    s.action(A, 0, "1 7 ussi 1 batch 1 0 1").unwrap();
    assert!(matches!(
        s.action(
            A,
            0,
            "1 7 ussi 1 command cancel 0000000000000001 0000000000000009"
        ),
        Err(Error::Stale)
    ));
}

#[test]
#[ignore = "supply the fixture generated by tests/differential.py"]
fn python_single_call_projection() {
    use mm::{transition, CallState, Transition};
    let path = std::env::var_os("A22X_TEST_ORACLE").unwrap();
    let oracle = std::fs::read_to_string(path).unwrap();
    let mut count = 0;
    for row in oracle.lines() {
        let mut words = row.split('\t');
        let current = match words.next().unwrap() {
            "1" => CallState::Dialing,
            "2" => CallState::Alerting,
            "3" => CallState::Incoming,
            "4" => CallState::Active,
            "7" => CallState::Ended,
            _ => panic!("invalid state"),
        };
        let eligible = words.next().unwrap() == "1";
        let line = words.next().unwrap();
        let expected = words.next().unwrap();
        let mut s = confirmed();
        s.send(A, 3, 0, Command::Dial("100"), written).unwrap();
        let effect = s
            .legacy(A, 0, line)
            .unwrap()
            .and_then(|event| transition(&event.kind, current, eligible));
        let actual = match effect {
            Some(Transition::Candidate(_)) => "candidate".to_owned(),
            Some(t) => {
                let (phase, reason) = t.publication().unwrap();
                format!("{}:{reason}", phase.mm())
            }
            None => "none".to_owned(),
        };
        assert_eq!(actual, expected, "row {count}");
        count += 1
    }
    assert_eq!(count, 240);
}

#[test]
fn report_direction_and_sequence_do_not_depend_on_stdout_timing() {
    let mut s = confirmed();
    s.observe(A, 3, 0, Observation::Incoming { epoch: 1 }, written)
        .unwrap();
    s.action(A, 0, "1 7 voice 1 incoming 0").unwrap();
    let report = |report| Observation::Voice { dialog: 1, report };
    for wrong in [
        Report::Ringing,
        Report::Active,
        Report::Fallback(Fallback::NotRegistered),
        Report::MultiDone,
    ] {
        assert_eq!(
            s.observe(A, 4, 0, report(wrong), forbidden),
            Err(Error::WrongState)
        );
    }
    s.observe(A, 4, 0, report(Report::Incoming(None)), written)
        .unwrap();
    assert_eq!(
        s.observe(A, 5, 0, Observation::Unannounced { dialog: 1 }, forbidden),
        Err(Error::Stale)
    );
    s.observe(A, 5, 0, report(Report::Active), written).unwrap();
    assert_eq!(
        s.observe(A, 6, 0, report(Report::Active), forbidden),
        Err(Error::WrongState)
    );
    s.observe(A, 6, 0, report(Report::Ended("remote")), written)
        .unwrap();
    assert_eq!(
        s.observe(A, 7, 0, report(Report::Ended("remote")), forbidden),
        Err(Error::WrongState)
    );
    for status in ["incoming", "active", "ended remote"] {
        assert!(s.legacy(A, 0, status).unwrap().is_some());
    }
    assert!(!s.owns_voice());
}

fn ringing() -> State {
    let mut s = confirmed();
    s.observe(A, 3, 0, Observation::Incoming { epoch: 1 }, written)
        .unwrap();
    s.action(A, 0, "1 7 voice 1 incoming 0").unwrap();
    s.observe(
        A,
        4,
        0,
        Observation::Voice {
            dialog: 1,
            report: Report::Incoming(None),
        },
        written,
    )
    .unwrap();
    assert!(matches!(
        s.legacy(A, 0, "incoming").unwrap().unwrap().kind,
        EventKind::Incoming(None)
    ));
    s
}
#[test]
fn one_hangup_can_supersede_answer_but_never_another_hangup() {
    let mut s = ringing();
    assert_eq!(
        s.send(A, 5, 0, Command::Answer, written),
        Ok(Delivery::Written)
    );
    assert_eq!(
        s.send(A, 6, 0, Command::Answer, forbidden),
        Err(Error::WrongState)
    );
    assert_eq!(
        s.send(A, 6, 0, Command::Hangup, written),
        Ok(Delivery::Written)
    );
    assert_eq!(
        s.send(A, 7, 0, Command::Hangup, forbidden),
        Err(Error::WrongState)
    );
    assert!(s.action(A, 0, "1 7 voice 1 answer").unwrap().is_none());
    assert_eq!(
        s.action(A, 0, "1 7 voice 1 hangup")
            .unwrap()
            .unwrap()
            .serial,
        Some(6)
    );
    assert!(s.legacy(A, 0, "active").unwrap().is_none());
    assert!(s.owns_voice());
    assert_eq!(
        s.send(A, 7, 0, Command::Dial("555"), forbidden),
        Err(Error::WrongState)
    );
    assert_eq!(
        s.legacy(A, 0, "ended local").unwrap().unwrap().serial,
        Some(6)
    );
    assert!(!s.owns_voice());
    let mut s = ringing();
    s.send(A, 5, 0, Command::Busy, written).unwrap();
    assert_eq!(
        s.send(A, 6, 0, Command::Hangup, forbidden),
        Err(Error::WrongState)
    );
}
#[test]
fn ambiguous_release_does_not_replace_the_unresolved_answer() {
    let mut s = ringing();
    s.send(A, 5, 0, Command::Answer, written).unwrap();
    assert_eq!(
        s.send(A, 6, 0, Command::Hangup, |_| Ok(1)),
        Ok(Delivery::Unknown)
    );
    assert_eq!(s.uncertain_all().collect::<Vec<_>>(), vec![(A, 6), (A, 5)]);
    assert!(s.send(A, 7, 0, Command::Hangup, forbidden).is_err());
}
#[test]
fn original_mm_supersession() {
    let t = include_str!("answer.tsv");
    assert_eq!(t.lines().count(), 10);
    for line in t.lines() {
        let mut s = ringing();
        let mut writes = String::new();
        let mut active = 0;
        let seq = line.split_once('|').unwrap().0;
        for (i, c) in seq.chars().enumerate() {
            match c {
                'a' | 'h' => {
                    let cmd = if c == 'a' {
                        Command::Answer
                    } else {
                        Command::Hangup
                    };
                    let result = s.send(A, 5 + i as u64, 0, cmd, |bytes| {
                        writes.push(bytes[0] as char);
                        written(bytes)
                    });
                    assert!(matches!(
                        result,
                        Ok(Delivery::Written) | Err(Error::WrongState)
                    ));
                }
                'v' => active += usize::from(s.legacy(A, 0, "active").unwrap().is_some()),
                'e' => {
                    s.legacy(A, 0, "ended local").unwrap();
                }
                _ => unreachable!(),
            }
        }
        assert_eq!(
            line,
            format!("{seq}|{writes}|{active}|{}", s.owns_voice() as u8)
        );
    }
}

#[test]
fn short_failures_are_bound_to_one_live_epoch_and_dialog() {
    let fault = |epoch, dialog| Observation::Failure {
        epoch,
        dialog,
        cause: Failure::Invalid,
    };
    let mut s = confirmed();
    assert_eq!(
        s.observe(B, 3, 0, fault(1, None), forbidden),
        Err(Error::Stale)
    );
    assert_eq!(
        s.observe(A, 3, 0, fault(2, None), forbidden),
        Err(Error::Stale)
    );
    assert_eq!(
        s.observe(A, 3, 0, fault(1, Some(1)), forbidden),
        Err(Error::Stale)
    );
    assert_eq!(
        s.observe(A, 3, 0, fault(1, None), |line| {
            assert_eq!(line, b"1 7 failure 1 - invalid\n");
            written(line)
        }),
        Ok(Delivery::Written)
    );
    assert_eq!(
        s.observe(A, 4, 0, fault(1, None), forbidden),
        Err(Error::Stale)
    );

    assert!(!s.registered());
    assert!(s.send(A, 5, 0, Command::Dial("100"), forbidden).is_err());
    let mut s = confirmed();
    s.send(A, 3, 0, Command::Dial("100"), written).unwrap();
    s.action(A, 0, "1 7 voice 1 dial 0 100").unwrap();
    assert_eq!(
        s.observe(A, 4, 0, fault(1, None), forbidden),
        Err(Error::Stale)
    );
    assert_eq!(
        s.observe(A, 4, 0, fault(1, Some(2)), forbidden),
        Err(Error::Stale)
    );
    assert_eq!(
        s.observe(A, 4, 0, fault(1, Some(1)), |line| {
            assert_eq!(line, b"1 7 failure 1 1 invalid\n");
            written(line)
        }),
        Ok(Delivery::Written)
    );
    assert_eq!(
        s.observe(A, 5, 0, fault(1, Some(1)), forbidden),
        Err(Error::Stale)
    );
    let event = s
        .legacy(A, 0, "out 3 ended failed:ValueError")
        .unwrap()
        .unwrap();
    assert_eq!(event.serial, Some(3));
    assert!(
        matches!(event.kind,EventKind::Outgoing{dial:3,event:CallEvent::Ended(reason)} if reason=="failed:ValueError")
    );

    let mut s = confirmed();
    assert_eq!(
        s.observe(A, 3, 0, fault(1, None), |_| Ok(1)),
        Ok(Delivery::Unknown)
    );
    assert_eq!(s.uncertain(), Some((A, 3)));
    assert_eq!(
        s.observe(A, 4, 0, fault(1, None), forbidden),
        Err(Error::WrongState)
    );
}

fn invalid_ussi(input: &str) -> State {
    let mut s = ussi_state();
    s.send(A, 3, 0, start(1, 100), written).unwrap();
    let line = format!("ussi 0000000000000002 {input}");
    assert!(matches!(
        s.legacy(A, 0, &line).unwrap(),
        Some(Event {
            serial: Some(3),
            kind: EventKind::Ussi(UssiEvent::Invalid { token: 2 }),
            ..
        })
    ));
    assert!(s.legacy(A, 0, &line).unwrap().is_none());
    s
}

fn cleanup_ussi(cookie: u64, token: u64) -> Command<'static> {
    Command::Ussi(UssiCommand::Cancel { cookie, token })
}

#[test]
fn invalid_ussi_permits_only_one_matching_cleanup_even_when_late_events_arrive() {
    for input in ["need ----", "result AA=="] {
        let mut s = invalid_ussi(input);
        assert!(s
            .legacy(A, 0, "ussi 0000000000000002 need eA==")
            .unwrap()
            .is_none());
        assert_eq!(
            s.send(B, 4, 0, cleanup_ussi(1, 2), forbidden),
            Err(Error::Stale)
        );
        for (cookie, token) in [(2, 2), (1, 3)] {
            assert_eq!(
                s.send(A, 4, 0, cleanup_ussi(cookie, token), forbidden),
                Err(Error::WrongState)
            );
        }
        let reply = Command::Ussi(UssiCommand::Reply {
            cookie: 1,
            token: 2,
            deadline_ms: 100,
            text: "2",
        });
        assert_eq!(s.send(A, 4, 0, reply, forbidden), Err(Error::WrongState));
        assert_eq!(
            s.send(A, 4, 0, cleanup_ussi(1, 2), |bytes| {
                assert_eq!(bytes, b"ussi cancel 0000000000000001 0000000000000002\n");
                written(bytes)
            }),
            Ok(Delivery::Written)
        );
        assert!(s.action(A, 0, "1 7 ussi 1 batch 1 0 1").unwrap().is_none());
        assert!(
            matches!(s.action(A,0,"1 7 ussi 1 command cancel 0000000000000001 0000000000000002").unwrap(),
            Some(Event{serial:Some(4),kind:EventKind::UssiBatch{serials,..},..}) if serials == [4])
        );
        assert_eq!(
            s.send(A, 5, 0, cleanup_ussi(1, 2), forbidden),
            Err(Error::WrongState)
        );
        s.legacy(A, 0, "ussi 0000000000000002 result AA==").unwrap();
        assert_eq!(
            s.send(A, 5, 0, cleanup_ussi(1, 2), forbidden),
            Err(Error::WrongState)
        );
    }
}

#[test]
fn invalid_ussi_cleanup_is_revoked_by_replacement_withdrawal_or_terminal_result() {
    for op in 0..8 {
        let mut s = invalid_ussi("need ----");
        match op {
            0 => {
                let fresh = Command::Ussi(UssiCommand::Start {
                    cookie: 1,
                    token: 5,
                    deadline_ms: 100,
                    text: "*00#",
                });
                assert_eq!(s.send(A, 4, 0, fresh, written), Ok(Delivery::Written));
            }
            1 => {
                s.interrupt(A).unwrap();
                assert_eq!(s.uncertain(), None);
            }
            2 => {
                assert!(s
                    .legacy(A, 0, "ussi 0000000000000002 result -")
                    .unwrap()
                    .is_none());
            }
            3 => {
                assert!(s
                    .legacy(A, 0, "ussi 0000000000000002 lost -")
                    .unwrap()
                    .is_none());
            }
            4 => {
                s.legacy(A, 0, "unregistered crashed").unwrap();
            }
            5 => {
                s.legacy(A, 0, "unregistered stopped").unwrap();
            }
            6 => {
                s.action(A, 0, "1 7 close 1 1").unwrap();
            }
            _ => {
                s.action(A, 0, "1 7 unregistered 1 stopped").unwrap();
            }
        }
        assert_eq!(
            s.send(A, 5, 0, cleanup_ussi(1, 2), forbidden),
            Err(Error::WrongState)
        );
    }
}

#[test]
fn invalid_ussi_short_or_failed_cleanup_is_never_replayed() {
    for mode in 0..3 {
        let mut s = invalid_ussi("result AA==");
        let mut writes = 0;
        assert_eq!(
            s.send(A, 4, 0, cleanup_ussi(1, 2), |bytes| {
                writes += 1;
                match mode {
                    0 => Ok(bytes.len() - 1),
                    1 => Err(io::ErrorKind::Interrupted.into()),
                    _ => Err(io::ErrorKind::WouldBlock.into()),
                }
            }),
            Ok(Delivery::Unknown)
        );
        assert_eq!(writes, 1);
        assert_eq!(s.uncertain_all().collect::<Vec<_>>(), [(A, 4)]);
        assert!(s.send(A, 5, 0, cleanup_ussi(1, 2), forbidden).is_err());
        s.reconcile(A, 4, Outcome::Rejected).unwrap();
        assert_eq!(s.uncertain(), None);
        assert!(s.send(A, 5, 0, cleanup_ussi(1, 2), forbidden).is_err());
    }
}

#[path = "state/mt.rs"]
mod mt;

#[test]
fn a_second_dial_is_answered_by_its_leg_or_by_a_refusal() {
    let mut s = confirmed();
    s.send(A, 3, 0, Command::EnableMulti, written).unwrap();
    s.legacy(A, 0, "multi ready").unwrap();
    assert_eq!(
        s.send(A, 4, 0, Command::DialLeg("200"), forbidden),
        Err(Error::WrongState)
    );
    s.send(A, 4, 0, Command::Dial("100"), written).unwrap();
    s.action(A, 0, "1 7 voice 1 dial 1 100").unwrap();
    s.observe(A, 5, 0, Observation::Inviting { dialog: 1 }, written)
        .unwrap();
    s.action(A, 0, "1 7 permit 1").unwrap();
    s.legacy(A, 0, "out 4 active").unwrap();
    s.legacy(A, 0, "multi 1-8 active").unwrap();
    // Without a request neither a new outgoing leg nor a refusal is ours.
    assert!(s.legacy(A, 0, "multi 2-9 dialing").unwrap().is_none());
    assert!(s.legacy(A, 0, "multi refused busy").unwrap().is_none());
    for bad in ["", "sip:x", "2 0", "+", "1\n"] {
        assert_eq!(
            s.send(A, 6, 0, Command::DialLeg(bad), forbidden),
            Err(Error::InvalidArgs)
        );
    }
    s.send(A, 6, 0, Command::DialLeg("+200"), |bytes| {
        assert_eq!(bytes, b"multi dial +200\n");
        written(bytes)
    })
    .unwrap();
    assert_eq!(
        s.send(A, 7, 0, Command::DropAll, forbidden),
        Err(Error::WrongState)
    );
    let action = s
        .action(A, 0, "1 7 voice 1 multi dial +200")
        .unwrap()
        .unwrap();
    assert_eq!(action.serial, Some(6));
    assert!(s.action(A, 0, "1 7 voice 1 multi dial x").is_err());
    let refused = s.legacy(A, 0, "multi refused busy").unwrap().unwrap();
    assert_eq!(refused.serial, Some(6));
    assert!(matches!(refused.kind, EventKind::MultiRefused(why) if why == "busy"));

    s.send(A, 7, 0, Command::DialLeg("200"), written).unwrap();
    // The first call may leave before the new leg is named.
    assert_eq!(
        s.legacy(A, 0, "multi 1-8 held").unwrap().unwrap().serial,
        None
    );
    for (line, serial) in [
        ("multi 2-10 dialing", Some(7)),
        ("multi 2-10 alerting", None),
        ("multi 2-10 active", None),
    ] {
        assert_eq!(s.legacy(A, 0, line).unwrap().unwrap().serial, serial);
    }
    assert_eq!(
        s.send(A, 8, 0, Command::DialLeg("300"), forbidden),
        Err(Error::WrongState)
    );
    let key = LegKey {
        position: 2,
        serial: 10,
    };
    let drop = Command::Multi {
        action: MultiAction::Drop,
        key,
    };
    s.send(A, 8, 0, drop, written).unwrap();
    assert_eq!(
        s.legacy(A, 0, "multi 2-10 ended local")
            .unwrap()
            .unwrap()
            .serial,
        Some(8)
    );
}
