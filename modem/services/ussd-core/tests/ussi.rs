use a22x_ussd_core::*;

const OWNER: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};
const OTHER: Binding = Binding {
    slot: Slot::Two,
    generation: 1,
};
const MS: u64 = 1_000_000;
const REFUSED: Sec<'static> = Sec::Verdict(&[12, 8, 1, 0x24, 0x81]);
const UNSUPPORTED: Sec<'static> = Sec::Indication(&[5, 15, 0]);
const READY: Availability = Availability {
    registered: true,
    worker_available: true,
    in_call: false,
    connected: true,
    switching: false,
    act: Some(33),
};
fn setup(mode: Mode, available: Availability) -> State {
    let mut s = State::default();
    s.bind(OWNER).unwrap();
    s.bind(OTHER).unwrap();
    s.availability(OWNER, available).unwrap();
    let _u = s
        .observe(OWNER, 0, Event::Ussi(UssiEvent::Ready { cookie: 7, mode }))
        .unwrap();
    s
}
fn confirm(s: &mut State, serial: u64, now: u64) {
    s.check_dispatch(OWNER, serial, now).unwrap();
    let u = s
        .observe(
            OWNER,
            now,
            Event::Dispatch {
                serial,
                outcome: Outcome::Confirmed,
            },
        )
        .unwrap();
    assert!(u.completed.is_none() && s.bound(OWNER));
}
fn begin(s: &mut State, now_ms: u64) {
    s.boundary(OWNER, 0, now_ms as u32).unwrap();
    let intent = s
        .prepare(OWNER, 1, now_ms * MS, Request::Initiate("*00#"))
        .unwrap();
    assert!(matches!(intent.action, Action::Cs(_)));
    confirm(s, 1, now_ms * MS);
}
fn sec(s: &mut State, seq: u32, now: u64, stamp: u32, kind: Sec<'_>) -> Update {
    s.observe(
        OWNER,
        now * MS,
        Event::Sec {
            sequence: seq,
            stamp_ms: stamp,
            kind,
        },
    )
    .unwrap()
}
fn selected() -> State {
    let mut s = setup(Mode::Online, READY);
    begin(&mut s, 0);
    assert!(sec(&mut s, 1, 1, 1, REFUSED).completed.is_none());
    let refused = sec(&mut s, 2, 2, 2, UNSUPPORTED);
    assert_eq!(refused.completed.unwrap().result, Err(Failure::Unsupported));
    assert!(refused.cleanup.is_none() && s.ussi_selected());
    assert_eq!(s.owner(), None);
    s
}
fn active() -> State {
    let mut s = selected();
    s.ussi_token(OWNER, 9).unwrap();
    let i = s
        .prepare(OWNER, 2, 3 * MS, Request::Initiate("*00#"))
        .unwrap();
    assert!(matches!(
        i.action,
        Action::Ussi(UssiCommand::Start {
            cookie: 7,
            token: 9,
            deadline_ms: 30003,
            text: "*00#"
        })
    ));
    confirm(&mut s, 2, 3 * MS);
    s
}
fn menu() -> State {
    let mut s = active();
    let u = s
        .observe(
            OWNER,
            4 * MS,
            Event::Ussi(UssiEvent::Need {
                token: 9,
                text: "Menu".into(),
            }),
        )
        .unwrap();
    assert_eq!(u.completed.unwrap().result.as_deref(), Ok("Menu"));
    assert!(u.changed.network_request && u.changed.state);
    assert_eq!(s.properties(OWNER.slot).state, Phase::UserResponse);
    assert_eq!(s.deadline_ns(), Some(120_004 * MS));
    s
}

#[test]
fn matching_refusals_in_either_order_enable_only_a_future_explicit_start() {
    for (first, second) in [(REFUSED, UNSUPPORTED), (UNSUPPORTED, REFUSED)] {
        let mut s = setup(Mode::Online, READY);
        let sent = u64::from(u32::MAX) - 2;
        begin(&mut s, sent);
        assert!(sec(&mut s, 1, sent + 1, u32::MAX - 1, first)
            .completed
            .is_none());
        assert_eq!(s.deadline_ns(), Some((sent + 1501) * MS));
        assert!(sec(&mut s, 2, sent + 2, u32::MAX, Sec::Other)
            .completed
            .is_none());
        let u = sec(&mut s, 3, sent + 4, 1, second);
        assert_eq!(u.completed.unwrap().result, Err(Failure::Unsupported));
        assert!(s.ussi_selected() && s.owner().is_none());
        assert!(matches!(
            s.prepare(OWNER, 2, (sent + 5) * MS, Request::Initiate("*00#")),
            Err(Error::WrongState)
        ));
        assert_eq!(s.ussi_token(OTHER, 9), Err(Error::WrongState));
        s.boundary(OTHER, 3, 2).unwrap();
        let other = s
            .prepare(OTHER, 2, (sent + 5) * MS, Request::Initiate("*00#"))
            .unwrap();
        assert!(matches!(other.action, Action::Cs(_)));
    }
}

#[test]
fn no_escalation_on_gaps_duplicates_stale_or_reordered_timestamps_and_late_poll() {
    for (seq, now, stamp, kind, reason) in [
        (3, 12, 12, UNSUPPORTED, Failure::Network(5)),
        (2, 12, 12, REFUSED, Failure::Inconclusive),
        (2, 12, 9, UNSUPPORTED, Failure::Inconclusive),
        (2, 12, 13, UNSUPPORTED, Failure::Inconclusive),
        (2, 1510, 1510, UNSUPPORTED, Failure::Inconclusive),
        (2, 1511, 12, UNSUPPORTED, Failure::Inconclusive),
        (
            2,
            12,
            12,
            Sec::Verdict(&[12, 8, 1, 1, 128]),
            Failure::Refused(0x8001),
        ),
    ] {
        let mut s = setup(Mode::Online, READY);
        begin(&mut s, 0);
        assert!(sec(&mut s, 1, 10, 10, REFUSED).completed.is_none());
        let result = sec(&mut s, seq, now, stamp, kind);
        assert_eq!(result.completed.unwrap().result, Err(reason));
        assert!(!s.ussi_selected());
    }
    let mut s = setup(Mode::Online, READY);
    begin(&mut s, 0);
    assert!(sec(&mut s, 1, 1600, 10, REFUSED).completed.is_none());
    let late = sec(&mut s, 2, 1600, 1510, UNSUPPORTED);
    assert_eq!(late.completed.unwrap().result, Err(Failure::Inconclusive));
    assert!(!s.ussi_selected());
    let mut s = setup(Mode::Online, READY);
    begin(&mut s, 0);
    assert!(sec(&mut s, 1, 1600, 10, REFUSED).completed.is_none());
    let valid = sec(&mut s, 2, 1600, 1509, UNSUPPORTED);
    assert_eq!(valid.completed.unwrap().result, Err(Failure::Unsupported));
    assert!(s.ussi_selected());
}

#[test]
fn single_evidence_expires_without_retry() {
    for (proof, reason) in [
        (REFUSED, Failure::Refused(0x8124)),
        (UNSUPPORTED, Failure::Network(5)),
    ] {
        let mut s = setup(Mode::Online, READY);
        begin(&mut s, 0);
        assert!(sec(&mut s, 1, 5, 5, proof).completed.is_none());
        let u = s.observe(OWNER, 1505 * MS, Event::Tick).unwrap();
        assert_eq!(u.completed.unwrap().result, Err(reason));
        assert!(u.cleanup.is_none() && !s.ussi_selected());
        assert_eq!(s.deadline_ns(), None);
    }
}

#[test]
fn policy_is_rechecked_before_enrollment_and_every_write() {
    for evidence in [
        Availability {
            in_call: true,
            ..READY
        },
        Availability { act: None, ..READY },
        Availability {
            act: Some(1),
            ..READY
        },
        Availability {
            switching: true,
            ..READY
        },
        Availability {
            connected: false,
            ..READY
        },
        Availability {
            registered: false,
            ..READY
        },
        Availability {
            worker_available: false,
            ..READY
        },
    ] {
        let mut s = setup(Mode::Online, READY);
        begin(&mut s, 0);
        let _u = sec(&mut s, 1, 1, 1, REFUSED);
        s.availability(OWNER, evidence).unwrap();
        let _u = sec(&mut s, 2, 2, 2, UNSUPPORTED);
        assert!(!s.ussi_selected());
        let mut s = selected();
        s.ussi_token(OWNER, 9).unwrap();
        let _intent = s
            .prepare(OWNER, 2, 3 * MS, Request::Initiate("*00#"))
            .unwrap();
        s.availability(OWNER, evidence).unwrap();
        assert_eq!(s.check_dispatch(OWNER, 2, 4 * MS), Err(Error::WrongState));
        let u = s
            .observe(
                OWNER,
                4 * MS,
                Event::Dispatch {
                    serial: 2,
                    outcome: Outcome::Rejected,
                },
            )
            .unwrap();
        assert_eq!(
            u.completed.unwrap().result,
            Err(Failure::ControlUnavailable)
        );
        assert!(u.cleanup.is_none() && s.uncertain().is_none());
    }
    let mut s = setup(
        Mode::Exempt,
        Availability {
            switching: true,
            connected: false,
            ..READY
        },
    );
    begin(&mut s, 0);
    let _u = sec(&mut s, 1, 1, 1, UNSUPPORTED);
    let _u = sec(&mut s, 2, 2, 2, REFUSED);
    assert!(s.ussi_selected());
}

#[test]
fn interactive_unicode_and_final_reply() {
    let mut s = menu();
    let stale = s.observe(
        OWNER,
        5 * MS,
        Event::Ussi(UssiEvent::Result {
            token: 11,
            text: String::new(),
        }),
    );
    assert!(matches!(stale, Err(Error::Stale)));
    assert!(matches!(
        s.observe(
            OWNER,
            5 * MS,
            Event::Ussi(UssiEvent::Need {
                token: 9,
                text: "new".into()
            })
        ),
        Err(Error::Stale)
    ));
    assert!(matches!(
        s.prepare(OWNER, 3, 6 * MS, Request::Respond("bad\x7f")),
        Err(Error::InvalidArgs)
    ));
    let i = s
        .prepare(OWNER, 3, 6 * MS, Request::Respond("Так"))
        .unwrap();
    assert!(matches!(
        i.action,
        Action::Ussi(UssiCommand::Reply {
            cookie: 7,
            token: 9,
            deadline_ms: 30006,
            text: "Так"
        })
    ));
    confirm(&mut s, 3, 6 * MS);
    assert!(s.properties(OWNER.slot).network_request.is_empty());
    assert!(sec(&mut s, 3, 7, 7, UNSUPPORTED).completed.is_none());
    let u = s
        .observe(
            OWNER,
            8 * MS,
            Event::Ussi(UssiEvent::Result {
                token: 9,
                text: "Готово".into(),
            }),
        )
        .unwrap();
    let reply = u.completed.unwrap();
    assert_eq!(
        (reply.owner, reply.serial, reply.result.as_deref()),
        (OWNER, 3, Ok("Готово"))
    );
    assert!(!s.bound(OWNER));
    assert_eq!(s.ussi_token(OWNER, 9), Err(Error::WrongState));
}

#[test]
fn invalid_inputs_or_late_replies_cancel_once_but_never_retry() {
    for (event, now, reason) in [
        (
            UssiEvent::Invalid { token: 9 },
            5,
            Failure::InvalidImsResponse,
        ),
        (
            UssiEvent::Need {
                token: 9,
                text: String::new(),
            },
            5,
            Failure::InvalidImsResponse,
        ),
        (
            UssiEvent::Result {
                token: 9,
                text: "A\0B".into(),
            },
            5,
            Failure::InvalidImsResponse,
        ),
        (
            UssiEvent::Result {
                token: 9,
                text: "x".repeat(2050),
            },
            5,
            Failure::InvalidImsResponse,
        ),
        (
            UssiEvent::Result {
                token: 9,
                text: String::new(),
            },
            30003,
            Failure::LateResponse,
        ),
    ] {
        let mut s = active();
        let u = s.observe(OWNER, now * MS, Event::Ussi(event)).unwrap();
        let cleanup = u.cleanup.unwrap();
        assert_eq!((cleanup.owner, cleanup.serial), (OWNER, 2));
        assert!(matches!(
            cleanup.command,
            UssiCommand::Cancel {
                cookie: 7,
                token: 9
            }
        ));
        assert_eq!(u.completed.unwrap().result, Err(reason));
        assert!(s
            .observe(OWNER, now * MS, Event::Tick)
            .unwrap()
            .cleanup
            .is_none());
    }
    let mut s = menu();
    let u = s.observe(OWNER, 120004 * MS, Event::Tick).unwrap();
    assert!(u.completed.is_none() && u.cleanup.is_some());
    assert_eq!(s.owner(), None);
}

#[test]
fn registration_and_binding_loss_do_not_send_anything_to_a_successor() {
    let mut s = active();
    let u = s.observe(OWNER, 4 * MS, Event::RegistrationEnded).unwrap();
    assert_eq!(u.completed.unwrap().result, Err(Failure::Ims(Reason::Lost)));
    assert!(u.cleanup.is_none() && !s.ussi_selected());
    let mut s = active();
    let u = s.interrupt_at(OWNER, (4 * MS).into()).unwrap();
    assert_eq!(u.completed.unwrap().result, Err(Failure::OwnerChanged));
    assert!(u.cleanup.is_none() && !s.ussi_selected());
    let replacement = Binding {
        generation: 2,
        ..OWNER
    };
    s.bind(replacement).unwrap();
    assert!(matches!(
        s.observe(
            replacement,
            5 * MS,
            Event::Ussi(UssiEvent::Result {
                token: 9,
                text: "late".into()
            })
        ),
        Err(Error::Stale)
    ));
    assert!(s
        .observe(replacement, WAIT_NS * 2, Event::Tick)
        .unwrap()
        .cleanup
        .is_none());
}

#[test]
fn worker_errors_and_unsupported_disable_only_future_ims() {
    for reason in [
        Reason::Busy,
        Reason::Cancelled,
        Reason::Expired,
        Reason::Protocol,
        Reason::Failed,
        Reason::Lost,
        Reason::Unsupported,
        Reason::Network(1),
        Reason::Network(2),
        Reason::Network(3),
        Reason::Network(4),
        Reason::Network(5),
    ] {
        let mut s = active();
        let u = s
            .observe(
                OWNER,
                4 * MS,
                Event::Ussi(UssiEvent::Error { token: 9, reason }),
            )
            .unwrap();
        assert_eq!(u.completed.unwrap().result, Err(Failure::Ims(reason)));
        assert_eq!(s.ussi_selected(), reason != Reason::Unsupported);
        assert!(u.cleanup.is_none() && s.owner().is_none());
        if reason == Reason::Unsupported {
            s.boundary(OWNER, 2, 4).unwrap();
            assert!(matches!(
                s.prepare(OWNER, 3, 5 * MS, Request::Initiate("*00#"))
                    .unwrap()
                    .action,
                Action::Cs(_)
            ));
        }
    }
}

#[test]
fn start_validation_and_explicit_cancel() {
    let mut s = selected();
    s.ussi_token(OWNER, 9).unwrap();
    for bad in [
        "",
        "##",
        "00#",
        "*0",
        "*x#",
        "*\n#",
        "*１#",
        &format!("*{}#", "1".repeat(181)),
    ] {
        assert!(matches!(
            s.prepare(OWNER, 2, 3 * MS, Request::Initiate(bad)),
            Err(Error::InvalidArgs)
        ));
    }
    let mut s = active();
    let i = s.prepare(OWNER, 3, 4 * MS, Request::Cancel).unwrap();
    assert!(matches!(
        i.action,
        Action::Ussi(UssiCommand::Cancel {
            cookie: 7,
            token: 9
        })
    ));
    s.check_dispatch(OWNER, 3, 4 * MS).unwrap();
    let u = s
        .observe(
            OWNER,
            4 * MS,
            Event::Dispatch {
                serial: 3,
                outcome: Outcome::Confirmed,
            },
        )
        .unwrap();
    assert_eq!(u.completed.unwrap().result, Err(Failure::Cancelled));
    assert_eq!(u.cancel_reply.unwrap().result, Ok(()));
}

#[test]
fn refusal_does_not_extend_original_request_deadline() {
    let mut s = setup(Mode::Online, READY);
    begin(&mut s, 0);
    assert!(sec(&mut s, 1, 29_900, 29_900, REFUSED).completed.is_none());
    assert_eq!(s.deadline_ns(), Some(WAIT_NS));
    let update = s.observe(OWNER, WAIT_NS, Event::Tick).unwrap();
    assert_eq!(update.completed.unwrap().result, Err(Failure::Timeout));
    assert!(!s.ussi_selected());
}

#[test]
fn ussi_clock_truncates_before_modem_rollover_and_counts_suspend_only_on_boot() {
    let rollover = (u64::from(u32::MAX) + 1) * MS;
    for (offset, stamp) in [(0, u32::MAX), (1, 0), (MS, 0), (MS + 1, 1)] {
        let monotonic_ns = rollover - 1 + offset;
        let now = Clock {
            boot_ns: monotonic_ns + 75_000 * MS,
            monotonic_ns,
        };
        assert_eq!(now.mono_ms(), stamp);
        assert_eq!(now.boot_ms(), monotonic_ns / MS + 75_000);
    }

    // Both rows were created on the modem before suspend. A resumed
    // process may collect them together, but cannot extend the pair.
    for (late, delay) in [(false, 1_500 * MS - 1), (true, 1_500 * MS)] {
        let mut s = setup(Mode::Online, READY);
        let sent = rollover - 1;
        s.boundary(OWNER, 0, u32::MAX).unwrap();
        let intent = s
            .prepare(OWNER, 1, sent, Request::Initiate("*00#"))
            .unwrap();
        assert_eq!(intent.deadline_ns, sent + WAIT_NS);
        confirm(&mut s, 1, sent);
        assert_eq!(s.deadline_ns(), Some(rollover - MS + WAIT_NS));
        let first = Clock {
            boot_ns: rollover + MS - 1,
            monotonic_ns: rollover,
        };
        let row = |sequence, kind| Event::Sec {
            sequence,
            stamp_ms: 0,
            kind,
        };
        let u = s.observe_at(OWNER, first, row(1, REFUSED)).unwrap();
        assert!(u.completed.is_none());
        assert_eq!(s.deadline_ns(), Some(rollover + 1_500 * MS));
        let second = Clock {
            boot_ns: rollover + delay,
            ..first
        };
        let u = s.observe_at(OWNER, second, row(2, UNSUPPORTED)).unwrap();
        assert_eq!(
            u.completed.unwrap().result,
            Err(if late {
                Failure::Inconclusive
            } else {
                Failure::Unsupported
            })
        );
        assert_eq!(s.ussi_selected(), !late);
        assert!(u.cleanup.is_none() && s.owner().is_none());
    }
}

#[test]
fn ussi_dispatch_cannot_outlive_the_deadline_sent_to_the_worker() {
    let mut s = selected();
    s.ussi_token(OWNER, 9).unwrap();
    let intent = s
        .prepare(OWNER, 2, 4 * MS - 1, Request::Initiate("*00#"))
        .unwrap();
    let Action::Ussi(UssiCommand::Start { deadline_ms, .. }) = intent.action else {
        panic!("USSI start expected");
    };
    assert_eq!(deadline_ms, 30_003);
    assert_eq!(intent.deadline_ns, deadline_ms * MS);
    assert_eq!(
        s.check_dispatch(OWNER, 2, deadline_ms * MS),
        Err(Error::Timeout)
    );
    let u = s.observe(OWNER, deadline_ms * MS, Event::Tick).unwrap();
    assert_eq!(
        u.completed.unwrap().result,
        Err(Failure::ControlUnavailable)
    );
    assert!(s.uncertain().is_none() && u.cleanup.is_none());
}

#[test]
fn all_ussi_conditions_apply_in_both_modes_except_the_exempt_bearer() {
    for bits in 0u8..32 {
        for act in [None, Some(0), Some(33), Some(0x4000)] {
            for mode in [Mode::Online, Mode::Exempt] {
                let evidence = Availability {
                    registered: bits & 1 != 0,
                    worker_available: bits & 2 != 0,
                    in_call: bits & 4 != 0,
                    connected: bits & 8 != 0,
                    switching: bits & 16 != 0,
                    act,
                };
                let eligible =
                    bits & 7 == 3 && act == Some(33) && (mode == Mode::Exempt || bits & 24 == 8);
                assert_eq!(evidence.usable(mode), eligible);
                let mut s = setup(mode, READY);
                begin(&mut s, 0);
                assert!(sec(&mut s, 1, 1, 1, REFUSED).completed.is_none());
                s.availability(OWNER, evidence).unwrap();
                let u = sec(&mut s, 2, 2, 2, UNSUPPORTED);
                assert_eq!(u.completed.unwrap().result, Err(Failure::Unsupported));
                assert_eq!(s.ussi_selected(), eligible);
                assert!(u.cleanup.is_none());
            }
        }
    }
}
