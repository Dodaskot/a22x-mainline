mod support;
use a22x_ims_dispatch::*;
use client::{Action, Event, EventKind, Kind, MediaFlow, Slot, Voice, SECOND};
use support::*;

const A: Binding = Binding {
    slot: Slot::One,
    generation: 7,
};
const B: Binding = Binding {
    slot: Slot::Two,
    generation: 7,
};
const C: Binding = Binding {
    slot: Slot::One,
    generation: 8,
};

#[test]
fn bound_registration_follows_control_order() {
    for binding in [A, B, C] {
        let mut t = Test::new(binding);
        t.ready();
        assert!(t.action(Action::ApplicationStart).is_empty());
        assert!(t.action(Action::ClearRegistered).is_empty());
        let ticket = t.ticket(1, Kind::Initial);
        assert!(t
            .action(Action::Exchange {
                ticket,
                session: session(),
                requested: 7200,
                deadline_ns: 60 * SECOND
            })
            .is_empty());
        assert_eq!(t.d.deadline_ns(), Some(0));
        assert!(matches!(t.cp().as_slice(), [Output::ControlReceipt { .. }]));
        assert!(
            matches!(t.cp().as_slice(),[Output::ControlReceipt{..},Output::Prepare{ticket:x,..}] if *x==ticket)
        );
    }
}
#[test]
fn owner_and_generations_do_not_cross() {
    let mut t = Test::new(A);
    assert!(matches!(
        t.d.step(B, 0, 0, event(A, EventKind::Ready), &mut t.port),
        Err(Error::Stale)
    ));
    assert!(matches!(
        t.d.step(A, 0, 0, event(C, EventKind::Ready), &mut t.port),
        Err(Error::Stale)
    ));
    t.ready();
    let key = t.begin();
    for other in [B, C] {
        assert!(matches!(
            t.d.step(
                A,
                0,
                0,
                Input::Delivery {
                    key: Key {
                        binding: other,
                        ..key
                    },
                    outcome: Outcome::Confirmed
                },
                &mut t.port
            ),
            Err(Error::Stale)
        ));
        assert_eq!(t.d.interrupt(other), Err(Error::Stale));
    }
    t.take(Input::Delivery {
        key,
        outcome: Outcome::Confirmed,
    });
    assert!(matches!(
        t.d.step(
            A,
            0,
            0,
            Input::Delivery {
                key,
                outcome: Outcome::Confirmed
            },
            &mut t.port
        ),
        Err(Error::Stale)
    ));
    let ticket = t.ticket(1, Kind::Initial);
    assert!(t
        .take(response(
            ticket,
            9,
            &register("SIP/2.0 401 Challenge", 1, "")
        ))
        .is_empty());
    assert!(t
        .take(response(
            ticket,
            1,
            &register("SIP/2.0 401 Challenge", 19, "")
        ))
        .is_empty());
}
#[test]
fn no_repeat_after_unknown_late_or_expired_handoff() {
    for mode in 0..3 {
        let mut t = Test::new(A);
        t.ready();
        let key = t.begin();
        assert_eq!(t.d.deadline_ns(), Some(5 * SECOND));
        if mode != 0 {
            t.now = 5 * SECOND
        }
        let result = match mode {
            0 => t.take(Input::Delivery {
                key,
                outcome: Outcome::Unknown,
            }),
            1 => t.take(Input::Delivery {
                key,
                outcome: Outcome::Confirmed,
            }),
            _ => t.take(Input::Tick),
        };
        assert!(matches!(
            result.as_slice(),
            [
                Output::Declined(Failure {
                    uncertain: true,
                    ..
                }),
                Output::Observe {
                    value: Feedback::Complete {
                        result: client::ResultOf::Unknown,
                        ..
                    },
                    ..
                }
            ]
        ));
        assert_eq!(t.d.uncertain(), Some((A, key.serial)));
        assert_eq!(t.d.deadline_ns(), None);
        assert_eq!(
            t.d.reconcile(B, key.serial, Outcome::Confirmed),
            Err(Error::Stale)
        );
        assert_eq!(
            t.d.reconcile(A, key.serial, Outcome::Unknown),
            Err(Error::InvalidArgs)
        );
        assert!(matches!(
            t.d.step(A, 20 * SECOND, 0, Input::Tick, &mut t.port),
            Err(Error::WrongState)
        ));
        t.d.reconcile(A, key.serial, Outcome::Rejected).unwrap();
        assert!(matches!(
            t.d.step(A, 30 * SECOND, 0, Input::Tick, &mut t.port),
            Err(Error::WrongState)
        ));
        assert_eq!(t.d.uncertain(), None);
    }
}
#[test]
fn a_late_refusal_is_known_and_leaves_no_doubt() {
    // The owner never wrote the REGISTER and says so only after the
    // deadline: the phone slept, or the owner's loop was held.
    for late in [5 * SECOND, 45 * SECOND] {
        let mut t = Test::new(A);
        t.ready();
        let key = t.begin();
        t.now = late;
        assert!(matches!(
            t.take(Input::Delivery {
                key,
                outcome: Outcome::Rejected
            })
            .as_slice(),
            [
                Output::Declined(Failure {
                    error: Error::Timeout,
                    uncertain: false,
                    ..
                }),
                Output::Observe {
                    value: Feedback::Complete {
                        result: client::ResultOf::Refused,
                        ..
                    },
                    ..
                }
            ]
        ));
        assert_eq!(t.d.uncertain(), None);
        assert!(t.take(Input::Tick).is_empty());
    }
}
#[test]
fn a_renewal_which_never_left_the_phone_is_no_refusal_of_the_network() {
    let mut t = Test::new(B);
    t.online();
    for (serial, late) in [(3, false), (4, true), (5, false)] {
        let ticket = t.ticket(serial, Kind::Refresh);
        let v = t.action(Action::Exchange {
            ticket,
            deadline_ns: t.now + 32 * SECOND,
            requested: 7200,
            session: session(),
        });
        let [Output::Prepare { key, .. }] = v.as_slice() else {
            panic!("no renewal")
        };
        let key = *key;
        if late {
            t.now += 31 * SECOND;
        }
        assert!(matches!(
            t.take(Input::Delivery {
                key,
                outcome: Outcome::Rejected
            })
            .as_slice(),
            [
                Output::Declined(Failure {
                    source: Source::Registration,
                    uncertain: false,
                    ..
                }),
                Output::Observe {
                    value: Feedback::Complete {
                        ticket: done,
                        result: client::ResultOf::Later,
                    },
                    ..
                }
            ] if *done == ticket
        ));
        assert!(t.d.online() && t.d.uncertain().is_none());
        t.now += SECOND;
    }
}
#[test]
fn explicit_refusal_finishes_once_without_a_timer() {
    let mut t = Test::new(B);
    t.ready();
    let key = t.begin();
    assert!(matches!(
        t.take(Input::Delivery {
            key,
            outcome: Outcome::Rejected
        })
        .as_slice(),
        [
            Output::Declined(Failure {
                uncertain: false,
                ..
            }),
            Output::Observe {
                value: Feedback::Complete {
                    result: client::ResultOf::Refused,
                    ..
                },
                ..
            }
        ]
    ));
    assert_eq!(t.d.deadline_ns(), None);
    assert_eq!(t.d.uncertain(), None);
    t.now += 100 * SECOND;
    assert!(t.take(Input::Tick).is_empty());
}
#[test]
fn cp_unknown_stops_remaining_queue() {
    let mut t = Test::new(A);
    t.ready();
    t.action(Action::ApplicationStart);
    t.action(Action::ClearRegistered);
    let mut v = t.take(Input::Tick);
    let Output::Cp(intent) = v.pop().unwrap() else {
        panic!("CP")
    };
    let v = t.take(Input::Cp(cp::Event::SendUnknown(intent.token)));
    assert!(matches!(
        v.as_slice(),
        [Output::Declined(Failure {
            source: Source::Control,
            uncertain: true,
            ..
        })]
    ));
    assert_eq!(t.d.uncertain(), Some((A, intent.token.serial)));
    t.d.reconcile(A, intent.token.serial, Outcome::Confirmed)
        .unwrap();
    assert_eq!(t.d.deadline_ns(), None);
}
#[test]
fn subscription_failure_blocks_after_unknown_only() {
    for verdict in [Outcome::Confirmed, Outcome::Unknown] {
        let mut t = Test::new(B);
        t.ready();
        t.grant();
        t.port.verdict = verdict;
        let v = t.action(Action::Subscribe { epoch: 1 });
        assert!(v.iter().any(|e| matches!(
            e,
            Output::InlineReceipt {
                source: Source::Subscription,
                ..
            }
        )));
        assert_eq!(t.port.inline.len(), 1);
        assert!(t.port.inline[0].3.starts_with("SUBSCRIBE "));
        if verdict == Outcome::Unknown {
            assert!(t.d.uncertain().is_some());
            assert_eq!(t.d.deadline_ns(), None)
        } else {
            assert!(t.d.deadline_ns().is_some());
        }
    }
}
#[test]
fn unsupported_ports_refuse_voice_without_sending() {
    let mut t = Test::new(A);
    t.online();
    let v =
        t.d.step(
            A,
            t.now,
            1,
            event(
                A,
                EventKind::Voice {
                    dialog: 1,
                    action: Voice::Dial {
                        number: "100".into(),
                        multi: false,
                    },
                },
            ),
            &mut (),
        )
        .unwrap();
    assert!(matches!(
        v.as_slice(),
        [
            Output::Declined(Failure {
                error: Error::Unsupported,
                uncertain: false,
                ..
            }),
            Output::Observe {
                value: Feedback::Voice {
                    report: VoiceReport::Ended(_),
                    ..
                },
                ..
            }
        ]
    ));
}
#[test]
fn ussi_cancel_wins_in_same_batch() {
    let mut t = Test::new(B);
    t.online();
    let commands = [
        ussi::wire::Command::Start {
            cookie: 9,
            token: 7,
            deadline_ms: t.now / 1_000_000 + 1000,
            text: "*0000000#",
        },
        ussi::wire::Command::Cancel {
            cookie: 9,
            token: 7,
        },
    ]
    .into_iter()
    .map(|cmd| cmd.encode().unwrap()[5..].to_string())
    .collect();
    let v = t.take(Input::Worker(client::Event {
        binding: B,
        serial: Some(9),
        kind: EventKind::UssiBatch {
            epoch: 1,
            usable: true,
            voice: false,
            commands,
            serials: vec![8, 9],
        },
    }));
    assert!(matches!(
        v.as_slice(),
        [Output::Observe {
            value: Feedback::Ussi {
                event: client::WireUssi::Error {
                    token: 7,
                    reason: ussi::wire::Reason::Cancelled
                },
                ..
            },
            ..
        }]
    ));
    assert!(t.port.inline.is_empty());
}
#[test]
fn idle_replies_are_one_shot() {
    let mut t = Test::new(B);
    t.online();
    let packet="OPTIONS sip:test@ims.invalid SIP/2.0\r\nVia: SIP/2.0/UDP [2001:db8::2]:5060;branch=z9hG4bK1\r\nFrom: <sip:test@ims.invalid>;tag=1\r\nTo: <sip:other@ims.invalid>\r\nCall-ID: options@ims.invalid\r\nCSeq: 1 OPTIONS\r\nContent-Length: 0\r\n\r\n";
    let v = t.take(Input::Packet {
        epoch: 1,
        text: packet,
    });
    let [Output::Send {
        key,
        source: Source::Idle,
        transmission: Transmission::Packet {
            text, answer: true, ..
        },
        ..
    }] = v.as_slice()
    else {
        panic!("idle")
    };
    assert!(text.starts_with("SIP/2.0 200 OK"));
    let key = *key;
    assert!(t
        .take(Input::Delivery {
            key,
            outcome: Outcome::Confirmed
        })
        .is_empty());
    assert!(matches!(
        t.d.step(
            B,
            t.now,
            0,
            Input::Delivery {
                key,
                outcome: Outcome::Confirmed
            },
            &mut t.port
        ),
        Err(Error::Stale)
    ));
}

fn accepted_invite(invite: &str) -> String {
    use adapters::sip::header;
    let offer = invite.split_once("\r\n\r\n").unwrap().1;
    let body = adapters::voice::answer_sdp(PEER.parse().unwrap(), 10, offer).unwrap();
    format!("SIP/2.0 200 OK\r\nVia: {}\r\nFrom: {}\r\nTo: {};tag=remote\r\nCall-ID: {}\r\nCSeq: 1 INVITE\r\nContact: <sip:remote@[{PEER}]:5081>\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{body}",header(invite,"Via"),header(invite,"From"),header(invite,"To"),header(invite,"Call-ID"),body.len())
}
#[test]
fn outgoing_to_group_requires_permit_and_matching_receipts() {
    use std::collections::VecDeque;
    for binding in [A, B] {
        let mut t = Test::new(binding);
        t.online();
        let expected = 100 + u64::from(binding.slot.number());
        t.port.version = expected;
        let mut version_seen = false;
        let mut work: VecDeque<Output> = t
            .worker(EventKind::Voice {
                dialog: 1,
                action: Voice::Dial {
                    number: "+12025550123".into(),
                    multi: true,
                },
            })
            .into();
        let (mut permit, mut invite, mut active, mut group) = (false, false, false, false);
        let mut sound = vec![];
        for _ in 0..96 {
            if group {
                break;
            }
            let Some(output) = work.pop_front() else {
                t.now = t.d.deadline_ns().expect("voice progress");
                work.extend(t.take(Input::Tick));
                continue;
            };
            match output {
                Output::ControlReceipt { report, .. } => assert!(report.all_ok()),
                Output::Cp(i) => work.extend(t.accept(i)),
                Output::Observe {
                    value: Feedback::Inviting { dialog: 1 },
                    ..
                } => {
                    assert!(!permit);
                    permit = true;
                    work.extend(t.worker(EventKind::Permit { dialog: 1 }));
                }
                Output::Send {
                    key,
                    transmission: Transmission::Packet { text, .. },
                    ..
                } => {
                    assert!(permit);
                    if text.starts_with("INVITE ") {
                        assert!(!invite);
                        invite = true;
                        let answer = accepted_invite(&text);
                        // The inbound final precedes the local write receipt.
                        assert!(t
                            .take(Input::Packet {
                                epoch: 1,
                                text: &answer
                            })
                            .is_empty());
                    }
                    work.extend(t.take(Input::Delivery {
                        key,
                        outcome: Outcome::Confirmed,
                    }));
                }
                Output::Observe {
                    value:
                        Feedback::Voice {
                            dialog: 1,
                            report: VoiceReport::Active,
                        },
                    ..
                } => active = true,
                Output::Observe {
                    value:
                        Feedback::Voice {
                            dialog: 1,
                            report:
                                VoiceReport::Leg {
                                    key,
                                    state: client::LegState::Active,
                                    ..
                                },
                        },
                    ..
                } => {
                    assert!(active && version_seen);
                    assert_eq!(key.serial, 1);
                    group = true;
                }
                Output::SdpVersion {
                    binding: b,
                    dialog: 1,
                    version,
                } => {
                    assert!(!version_seen);
                    assert_eq!((b, version), (binding, expected));
                    version_seen = true;
                }
                Output::Publish(Event {
                    kind: EventKind::Media(flow),
                    ..
                }) => sound.push(flow),
                Output::Declined(f) => panic!("failed {f:?}"),
                _ => panic!("unexpected voice output"),
            }
        }
        assert!(invite && permit && active && group);
        assert!(matches!(
            sound[..],
            [MediaFlow::Changing, MediaFlow::Running(Some(8000 | 16000))]
        ));
        assert_eq!(t.port.acquired, 0);
        let v = t.worker(EventKind::Voice {
            dialog: 1,
            action: Voice::Multi("drop-all".into()),
        });
        assert!(v.iter().any(|o| matches!(
            o,
            Output::Observe {
                value: Feedback::Voice {
                    report: VoiceReport::MultiDone,
                    ..
                },
                ..
            }
        )));
        assert_eq!(t.port.released, 1);
        assert!(t.port.discarded.is_empty());
        assert!(!v.iter().any(|o| matches!(o, Output::SdpVersion { .. })));
    }
}
#[path = "support/process.rs"]
mod process;
#[test]
fn explicit_subscription_refusal_cannot_rearm_or_resend() {
    let mut t = Test::new(B);
    t.ready();
    t.grant();
    t.port.verdict = Outcome::Rejected;
    let v = t.action(Action::Subscribe { epoch: 1 });
    assert!(matches!(
        v.as_slice(),
        [
            Output::InlineReceipt {
                outcome: Outcome::Rejected,
                ..
            },
            Output::Declined(Failure {
                uncertain: false,
                ..
            })
        ]
    ));
    assert_eq!(t.d.deadline_ns(), None);
    t.now += 120 * SECOND;
    assert!(t.take(Input::Tick).is_empty());
    assert_eq!(t.port.inline.len(), 1);
}
#[test]
fn notify_reports_only_matching_explicit_removal_once() {
    use adapters::sip::header;
    let mut t = Test::new(A);
    t.ready();
    t.grant();
    t.action(Action::Subscribe { epoch: 1 });
    let subscribe = &t.port.inline[0].3;
    let uri = CONTACT.trim_matches(['<', '>']);
    let xml=format!("<reginfo xmlns=\"urn:ietf:params:xml:ns:reginfo\" version=\"1\" state=\"full\"><registration id=\"r\" aor=\"{AOR}\" state=\"terminated\"><contact id=\"c\" state=\"terminated\" event=\"deactivated\"><uri>{uri}</uri></contact></registration></reginfo>");
    let text=format!("NOTIFY {uri} SIP/2.0\r\nv: SIP/2.0/UDP peer.example.invalid;branch=b1\r\nf: <{AOR}>;tag=peer\r\nt: {}\r\ni: {}\r\nCSeq: 1 NOTIFY\r\no: reg\r\nSubscription-State: active;expires=3600\r\nm: <sip:remote.example.invalid>\r\nc: application/reginfo+xml\r\nl: {}\r\n\r\n{xml}",header(subscribe,"From"),header(subscribe,"Call-ID"),xml.len());
    let v = t.take(Input::Packet {
        epoch: 1,
        text: &text,
    });
    assert!(v.iter().any(|o| matches!(
        o,
        Output::Observe {
            value: Feedback::Removed {
                epoch: 1,
                event: client::Loss::Deactivated,
                matches: true
            },
            ..
        }
    )));
    assert!(t.port.inline[1].2);
    assert!(t.port.inline[1].3.starts_with("SIP/2.0 200"));
    assert!(!t
        .take(Input::Packet {
            epoch: 1,
            text: &text
        })
        .iter()
        .any(|o| matches!(
            o,
            Output::Observe {
                value: Feedback::Removed { .. },
                ..
            }
        )));
    let ticket = t.ticket(2, Kind::Confirm);
    assert!(matches!(
        t.d.step(
            A,
            t.now,
            0,
            event(
                A,
                EventKind::Registration(Action::Confirm {
                    ticket,
                    deadline_ns: 10 * SECOND
                })
            ),
            &mut t.port
        ),
        Err(Error::Stale)
    ));
}
fn mt_packet(method: &str) -> String {
    let sdp = if method == "INVITE" {
        "v=0\r\no=- 100 1 IN IP6 2001:db8::8\r\ns=-\r\nc=IN IP6 2001:db8::8\r\nt=0 0\r\nm=audio 2304 RTP/AVP 96\r\na=rtpmap:96 AMR/8000\r\na=sendrecv\r\n"
    } else {
        ""
    };
    let content = if sdp.is_empty() {
        ""
    } else {
        "Content-Type: application/sdp\r\n"
    };
    format!("{method} sip:test@ims.invalid SIP/2.0\r\nVia: SIP/2.0/UDP peer.invalid;branch=z9hG4bK1\r\nFrom: <sip:456@example.invalid>;tag=peer\r\nTo: <sip:test@ims.invalid>\r\nContact: <sip:contact@example.invalid>\r\nCall-ID: mt@ims.invalid\r\nCSeq: 1 {method}\r\n{content}Content-Length: {}\r\n\r\n{sdp}",sdp.len())
}

#[test]
fn both_ims_ports_answer_the_offer_during_reliable_ringing() {
    use std::collections::VecDeque;
    for owner in [A, B] {
        for supported in [false, true] {
            let mut t = Test::new(owner);
            t.online();
            let mut first = mt_packet("INVITE");
            if supported {
                first = first.replace("Content-Type:", "Supported: 100rel\r\nContent-Type:");
            }
            assert!(matches!(
                t.take(Input::Packet {
                    epoch: 1,
                    text: &first
                })
                .as_slice(),
                [Output::Observe {
                    value: Feedback::Incoming { epoch: 1 },
                    ..
                }]
            ));
            let mut queue: VecDeque<_> = t
                .worker(EventKind::Voice {
                    dialog: 1,
                    action: Voice::Incoming { multi: false },
                })
                .into();
            let mut ringing = false;
            for _ in 0..48 {
                match queue.pop_front() {
                    None => {
                        t.now = t.d.deadline_ns().expect("pending incoming receipt");
                        queue.extend(t.take(Input::Tick));
                    }
                    Some(Output::Cp(i)) => queue.extend(t.accept(i)),
                    Some(Output::ControlReceipt { .. }) => (),
                    Some(Output::Send {
                        key,
                        source: Source::Voice(1),
                        transmission: Transmission::Packet { text, epoch: 1, .. },
                        ..
                    }) => {
                        match adapters::sip::status(&text) {
                            100 => assert!(!text.contains("m=audio")),
                            180 => {
                                assert_eq!(text.contains("\r\nm=audio "), supported);
                                assert_eq!(text.contains("\r\nRequire: 100rel\r\n"), supported);
                                assert!(!text.contains("a=des:qos"));
                                ringing = true;
                                break;
                            }
                            _ => panic!("unexpected SIP response"),
                        }
                        queue.extend(t.take(Input::Delivery {
                            key,
                            outcome: Outcome::Confirmed,
                        }));
                    }
                    _ => panic!("unexpected activity before ringing"),
                }
            }
            assert!(ringing);
        }
    }
}

/// RFC 7090. The mark arrives before the call it belongs to.
#[test]
fn a_callback_of_the_emergency_services_is_named_before_it_rings() {
    for owner in [A, B] {
        for (priority, marked) in [
            ("Priority: psap-callback\r\n", true),
            ("priority: PSAP-Callback \r\n", true),
            ("Priority: emergency\r\n", false),
            ("", false),
        ] {
            let mut t = Test::new(owner);
            t.online();
            let text = mt_packet("INVITE").replace("CSeq:", &format!("{priority}CSeq:"));
            let out = t.take(Input::Packet {
                epoch: 1,
                text: &text,
            });
            let named = matches!(
                &out[0],
                Output::Publish(Event { kind: EventKind::EmergencyCallback, binding, .. })
                    if *binding == owner
            );
            assert_eq!((named, out.len()), (marked, 1 + usize::from(marked)));
            assert!(matches!(
                out.last(),
                Some(Output::Observe {
                    value: Feedback::Incoming { epoch: 1 },
                    ..
                })
            ));
        }
    }
}

/// The peer's "add call" of 22.12.2026: an INVITE over TCP in a running
/// conversation. It got no response at all, and the network ended the call.
#[test]
fn each_invite_inside_an_answered_call_gets_its_final_response() {
    use std::collections::VecDeque;
    for owner in [A, B] {
        let mut t = Test::new(owner);
        t.online();
        t.take(Input::Packet {
            epoch: 1,
            text: &mt_packet("INVITE"),
        });
        let mut queue: VecDeque<_> = t
            .worker(EventKind::Voice {
                dialog: 1,
                action: Voice::Incoming { multi: false },
            })
            .into();
        let (mut tag, mut active, mut sent) = (String::new(), false, vec![]);
        // CP steps settle within this limit; the 200 repeats after 500 ms.
        let run = |t: &mut Test, mut queue: VecDeque<Output>, limit: u64| {
            let (mut commands, mut sent, mut holds) = (0, vec![], vec![]);
            let mut active = false;
            loop {
                let Some(output) = queue.pop_front() else {
                    let Some(at) = t.d.deadline_ns().filter(|at| *at <= t.now + limit) else {
                        break;
                    };
                    t.now = at;
                    queue.extend(t.take(Input::Tick));
                    continue;
                };
                match output {
                    Output::Cp(i) => {
                        commands += 1;
                        queue.extend(t.accept(i));
                    }
                    Output::Send {
                        key,
                        transmission: Transmission::Packet { text, .. },
                        ..
                    } => {
                        sent.push(text.to_string());
                        queue.extend(t.take(Input::Delivery {
                            key,
                            outcome: Outcome::Confirmed,
                        }));
                    }
                    Output::Observe {
                        value: Feedback::Voice { report, .. },
                        ..
                    } => {
                        assert!(!matches!(report, VoiceReport::Ended(_)));
                        active |= matches!(report, VoiceReport::Active);
                    }
                    Output::Publish(Event {
                        kind: EventKind::PeerHold(on),
                        serial: None,
                        binding,
                    }) => {
                        assert_eq!(binding, owner);
                        holds.push(on);
                    }
                    Output::Publish(Event {
                        kind: EventKind::CallerRefused(number),
                        ..
                    }) => sent.push(format!("missed {}", number.unwrap_or_default())),
                    Output::ControlReceipt { report, .. } => assert!(report.all_ok()),
                    Output::Declined(_) => panic!("declined"),
                    _ => {}
                }
            }
            (commands, sent, active, holds)
        };
        for step in 0..2 {
            let out;
            (_, out, active, _) = run(
                &mut t,
                std::mem::take(&mut queue),
                [5 * SECOND, SECOND * 2 / 5][step],
            );
            sent.extend(out);
            if step == 0 {
                queue = t
                    .worker(EventKind::Voice {
                        dialog: 1,
                        action: Voice::Control(adapters::worker::wire::Control::Answer),
                    })
                    .into();
            }
        }
        assert!(active, "{sent:?}");
        for text in &sent {
            if let Some((_, tail)) = adapters::sip::header(text, "To").split_once(";tag=") {
                tag = tail.into();
            }
        }
        let inside = |method: &str, seq: u32, mode: &str| {
            mt_packet("INVITE")
                .replace("INVITE", method)
                .replace("CSeq: 1", &format!("CSeq: {seq}"))
                .replace("z9hG4bK1", &format!("z9hG4bK{seq}"))
                .replace("SIP/2.0/UDP", "SIP/2.0/TCP")
                .replace(
                    "<sip:test@ims.invalid>\r\n",
                    &format!("<sip:test@ims.invalid>;tag={tag}\r\n"),
                )
                .replace("a=sendrecv", mode)
        };
        for (seq, mode, code, answer, told) in [
            (2, "a=sendonly", 200, "a=recvonly", Some(true)),
            (3, "a=sendrecv", 200, "a=sendrecv", Some(false)),
            (4, "a=inactive", 200, "a=inactive", Some(true)),
            (5, "a=sendonly", 200, "a=recvonly", None),
            (6, "a=sendrecv", 200, "a=sendrecv", Some(false)),
            // Same length, but no codec that this side has.
            (7, "a=sendrecv", 488, "", None),
        ] {
            let mut text = inside("INVITE", seq, mode);
            if code == 488 {
                text = text.replace("AMR/8000", "EVS/8000");
            }
            let queue = t.take(Input::Packet {
                epoch: 1,
                text: &text,
            });
            let (commands, replies, _, holds) = run(&mut t, queue.into(), 0);
            let codes: Vec<_> = replies.iter().map(|r| adapters::sip::status(r)).collect();
            assert_eq!((commands, codes), (0, vec![100, code]));
            assert_eq!(holds, Vec::from_iter(told));
            assert!(replies[1].contains(answer) && replies[1].contains("Via: SIP/2.0/TCP "));
            // Another caller meanwhile: one refusal and one missed call.
            let other = mt_packet("INVITE")
                .replace("mt@ims.invalid", &format!("other{seq}@ims.invalid"))
                .replace("sip:456@", "sip:789@");
            for expected in [vec!["SIP/2.0 486", "missed 789"], vec!["SIP/2.0 486"]] {
                let queue = t.take(Input::Packet {
                    epoch: 1,
                    text: &other,
                });
                let (commands, seen, _, _) = run(&mut t, queue.into(), 0);
                let seen: Vec<_> = seen.iter().map(|s| &s[..s.len().min(11)]).collect();
                assert_eq!((commands, seen), (0, expected));
            }
            let ack = inside("ACK", seq, mode);
            let queue = t.take(Input::Packet {
                epoch: 1,
                text: &ack,
            });
            assert_eq!(run(&mut t, queue.into(), 0).1, Vec::<String>::new());
        }
    }
}

/// Only the rate the modem confirmed is told, once per change. An offer alone
/// tells nothing.
#[test]
fn the_codec_in_use_follows_the_channel_of_the_modem() {
    use std::collections::VecDeque;
    let wide = |text: String| {
        let text = text.replace("AMR/8000", "AMR-WB/16000");
        let (head, body) = text.split_once("\r\n\r\n").unwrap();
        let head = head.split("Content-Length").next().unwrap();
        format!("{head}Content-Length: {}\r\n\r\n{body}", body.len())
    };
    for (owner, orderly) in [(A, false), (B, false), (A, true), (B, true)] {
        let mut t = Test::new(owner);
        t.online();
        t.take(Input::Packet {
            epoch: 1,
            text: &wide(mt_packet("INVITE")),
        });
        // In order: "active" and each flow, then the packets sent.
        let run = |t: &mut Test, out: Vec<Output>, limit: u64| {
            let (mut queue, mut told, mut sent) = (VecDeque::from(out), vec![], vec![]);
            loop {
                let Some(output) = queue.pop_front() else {
                    let Some(at) = t.d.deadline_ns().filter(|at| *at <= t.now + limit) else {
                        return (told, sent);
                    };
                    t.now = at;
                    queue.extend(t.take(Input::Tick));
                    continue;
                };
                match output {
                    Output::Cp(i) => queue.extend(t.accept(i)),
                    Output::Send {
                        key,
                        transmission: Transmission::Packet { text, .. },
                        ..
                    } => {
                        sent.push(text.to_string());
                        queue.extend(t.take(Input::Delivery {
                            key,
                            outcome: Outcome::Confirmed,
                        }));
                    }
                    Output::Observe {
                        value:
                            Feedback::Voice {
                                report: VoiceReport::Active,
                                ..
                            },
                        ..
                    } => told.push("active".to_owned()),
                    Output::Publish(Event {
                        kind: EventKind::Media(flow),
                        serial: None,
                        binding,
                    }) => {
                        assert_eq!(binding, owner);
                        told.push(match flow {
                            MediaFlow::Stopped => "stopped".into(),
                            MediaFlow::Changing => "changing".into(),
                            MediaFlow::Running(rate) => format!("{}", rate.unwrap_or_default()),
                        });
                    }
                    _ => {}
                }
            }
        };
        let out = t.worker(EventKind::Voice {
            dialog: 1,
            action: Voice::Incoming { multi: false },
        });
        let (told, ringing) = run(&mut t, out, 5 * SECOND);
        assert!(told.is_empty(), "ringing has no channel: {told:?}");
        let out = t.worker(EventKind::Voice {
            dialog: 1,
            action: Voice::Control(adapters::worker::wire::Control::Answer),
        });
        let (told, sent) = run(&mut t, out, SECOND * 2 / 5);
        assert_eq!(told, ["changing", "16000", "active"]);
        let tag = sent
            .iter()
            .chain(&ringing)
            .find_map(|p| Some(adapters::sip::header(p, "To").split_once(";tag=")?.1))
            .unwrap()
            .to_owned();
        let inside = |method: &str, seq: u32| {
            mt_packet(method)
                .replace("CSeq: 1", &format!("CSeq: {seq}"))
                .replace("z9hG4bK1", &format!("z9hG4bK{seq}"))
                .replace(
                    "<sip:test@ims.invalid>\r\n",
                    &format!("<sip:test@ims.invalid>;tag={tag}\r\n"),
                )
        };
        // The process can end in order before the modem has confirmed the end
        // of the channel. The line is closed then: nothing may follow on it.
        if orderly {
            let mut out: VecDeque<_> = t
                .take(Input::Packet {
                    epoch: 1,
                    text: &inside("BYE", 2),
                })
                .into();
            let mut plan = None;
            for _ in 0..24 {
                match out.pop_front() {
                    Some(Output::Cp(i)) if i.command == cp::Command::Media => plan = Some(i),
                    Some(Output::Cp(i)) => out.extend(t.accept(i)),
                    Some(Output::Send { key, .. }) => out.extend(t.take(Input::Delivery {
                        key,
                        outcome: Outcome::Confirmed,
                    })),
                    Some(_) => {}
                    None if plan.is_some() => break,
                    None => {
                        t.now = t.d.deadline_ns().expect("the end of the channel");
                        out.extend(t.take(Input::Tick));
                    }
                }
            }
            let plan = plan.expect("the channel is being closed");
            let out = t.worker(EventKind::Exited {
                code: Some(0),
                signal: None,
                planned: true,
            });
            assert!(out.iter().any(|o| matches!(
                o,
                Output::Publish(Event {
                    kind: EventKind::Exited { .. },
                    ..
                })
            )));
            let mut late: VecDeque<_> = t.accept(plan).into();
            for _ in 0..24 {
                match late.pop_front() {
                    Some(Output::Cp(i)) => late.extend(t.accept(i)),
                    Some(Output::Publish(_)) => panic!("published on a closed line"),
                    Some(_) => {}
                    None if t.d.drained() => break,
                    None => {
                        t.now = t.d.deadline_ns().expect("the last receipts");
                        late.extend(t.take(Input::Tick));
                    }
                }
            }
            assert!(t.d.drained(), "the modem still gets the whole end");
            continue;
        }
        // The same description again, then a narrow codec, then the end.
        for (text, expected) in [
            (wide(inside("INVITE", 2)), vec![]),
            (inside("INVITE", 3), vec!["changing", "8000"]),
            (inside("BYE", 4), vec!["changing", "stopped"]),
        ] {
            let ack = text.contains("INVITE sip").then(|| {
                inside(
                    "ACK",
                    text.split("CSeq: ").nth(1).unwrap()[..1].parse().unwrap(),
                )
            });
            let out = t.take(Input::Packet {
                epoch: 1,
                text: &text,
            });
            let (mut told, _) = run(&mut t, out, 0);
            if let Some(ack) = ack {
                let out = t.take(Input::Packet {
                    epoch: 1,
                    text: &ack,
                });
                told.extend(run(&mut t, out, 0).0);
            }
            assert_eq!(told, expected, "{text}");
        }
    }
}

#[test]
fn closed_mt_does_not_transfer_a_deferred_offer_to_another_epoch() {
    for owner in [A, B] {
        close_mt_with_deferred_offer(owner, true);
    }
}

#[test]
fn closed_mt_does_not_authorize_an_idle_reply_after_exit() {
    for owner in [A, B] {
        close_mt_with_deferred_offer(owner, false);
    }
}

fn close_mt_with_deferred_offer(owner: Binding, restart: bool) {
    use adapters::worker::wire::Control;
    use std::collections::VecDeque;
    let mut t = Test::new(owner);
    t.online();
    let first = mt_packet("INVITE");
    let second = first
        .replace("mt@ims.invalid", "second@ims.invalid")
        .replace("z9hG4bK1", "z9hG4bK2");
    assert!(matches!(
        t.take(Input::Packet {
            epoch: 1,
            text: &first
        })
        .as_slice(),
        [Output::Observe {
            value: Feedback::Incoming { epoch: 1 },
            ..
        }]
    ));
    let mut queue: VecDeque<_> = t
        .worker(EventKind::Voice {
            dialog: 1,
            action: Voice::Incoming { multi: false },
        })
        .into();
    let mut hung_up = false;
    let mut closed = false;
    let mut refused = false;
    let mut released = false;
    let mut prepared = false;
    let mut final_reply = false;
    for _ in 0..96 {
        let Some(output) = queue.pop_front() else {
            if released && (prepared || t.d.drained()) {
                break;
            }
            t.now = t.d.deadline_ns().expect("pending cleanup receipt");
            queue.extend(t.take(Input::Tick));
            continue;
        };
        match output {
            Output::Cp(i) => queue.extend(t.accept(i)),
            Output::ControlReceipt { .. } => (),
            Output::Send {
                key,
                source: Source::Voice(1),
                transmission: Transmission::Packet { text, epoch, .. },
                ..
            } => {
                assert_eq!(epoch, 1);
                assert!(!closed && text.contains("mt@ims.invalid"));
                if adapters::sip::status(&text) >= 300 {
                    assert!(!final_reply && hung_up);
                    final_reply = true;
                    // The reader can accept another INVITE before the
                    // pending rejection's transport receipt arrives.
                    assert!(t
                        .take(Input::Packet {
                            epoch: 1,
                            text: &second
                        })
                        .is_empty());
                }
                queue.extend(t.take(Input::Delivery {
                    key,
                    outcome: Outcome::Confirmed,
                }));
            }
            Output::Observe {
                value:
                    Feedback::Voice {
                        dialog: 1,
                        report: VoiceReport::Incoming(_),
                    },
                ..
            } => {
                assert!(!hung_up);
                hung_up = true;
                queue.extend(t.worker(EventKind::Voice {
                    dialog: 1,
                    action: Voice::Control(Control::Hangup),
                }));
            }
            Output::Observe {
                value:
                    Feedback::Voice {
                        dialog: 1,
                        report: VoiceReport::Ended(_),
                    },
                ..
            } => {
                assert!(final_reply && !closed);
                closed = true;
                queue.extend(t.action(Action::Unregistered {
                    epoch: 1,
                    reason: client::Reason::Stopped,
                }));
                queue.extend(t.action(Action::Close {
                    epoch: 1,
                    stopped: !restart,
                }));
                if restart {
                    // This sets the new epoch immediately, but the previous
                    // registration's last lifecycle receipt gates Prepare.
                    queue.extend(t.action(Action::Exchange {
                        ticket: t.ticket(3, Kind::Initial),
                        session: session(),
                        requested: 7200,
                        deadline_ns: t.now + 60 * SECOND,
                    }));
                    assert_eq!(t.d.epoch(), Some(3));
                } else {
                    assert!(matches!(
                        t.worker(EventKind::Exited {
                            code: Some(0),
                            signal: None,
                            planned: true
                        })
                        .as_slice(),
                        [Output::Publish(_)]
                    ));
                }
            }
            Output::Prepare { ticket, .. } => {
                assert!(restart && !prepared);
                assert_eq!(ticket, t.ticket(3, Kind::Initial));
                prepared = true;
            }
            Output::Declined(f) => {
                assert!(closed && !refused);
                assert_eq!(
                    (f.source, f.error, f.uncertain),
                    (Source::Idle, Error::Stale, false)
                );
                refused = true;
            }
            Output::SdpVersion { dialog: 1, .. } => {
                assert!(!released);
                released = true;
            }
            Output::Send {
                transmission: Transmission::Packet { epoch, .. },
                ..
            } => panic!("late packet for epoch {epoch}"),
            _ => panic!("unexpected action after local release"),
        }
    }
    assert!(closed && refused && released && queue.is_empty());
    assert_eq!(prepared, restart);
    assert_eq!(t.d.epoch(), restart.then_some(3));
    assert!(t.d.uncertain().is_none());
    assert_eq!(t.d.drained(), !restart);
    assert!(t.take(Input::Tick).is_empty());
}

#[test]
fn queued_cancel_preempts_incoming_preparation_before_publication() {
    use std::collections::VecDeque;
    for binding in [A, B] {
        let mut t = Test::new(binding);
        t.online();
        let invite = mt_packet("INVITE");
        let v = t.take(Input::Packet {
            epoch: 1,
            text: &invite,
        });
        assert!(matches!(
            v.as_slice(),
            [Output::Observe {
                value: Feedback::Incoming { epoch: 1 },
                ..
            }]
        ));
        assert!(t
            .take(Input::Packet {
                epoch: 1,
                text: &mt_packet("CANCEL")
            })
            .is_empty());
        let mut outputs: VecDeque<Output> = t
            .worker(EventKind::Voice {
                dialog: 1,
                action: Voice::Incoming { multi: false },
            })
            .into();
        let mut codes = Vec::new();
        let mut cleared = false;
        let mut ended = false;
        for _ in 0..96 {
            if ended {
                break;
            }
            let Some(o) = outputs.pop_front() else {
                t.now = t.d.deadline_ns().expect("incoming progress");
                outputs.extend(t.take(Input::Tick));
                continue;
            };
            match o {
                Output::ControlReceipt { .. } => {}
                Output::Cp(i) => outputs.extend(t.accept(i)),
                Output::Send {
                    key,
                    transmission:
                        Transmission::Packet {
                            text, answer: true, ..
                        },
                    ..
                } => {
                    codes.push(adapters::sip::status(&text));
                    outputs.extend(t.take(Input::Delivery {
                        key,
                        outcome: Outcome::Confirmed,
                    }));
                }
                Output::Observe {
                    value: Feedback::Unannounced { dialog: 1 },
                    ..
                } => cleared = true,
                Output::SdpVersion { .. } => ended = true,
                Output::Declined(f) => panic!("unexpected refusal {f:?}"),
                _ => panic!("cancelled MT must remain unannounced"),
            }
        }
        assert!(cleared && ended);
        assert_eq!(codes, [100, 200, 487]);
        assert!(!t
            .take(Input::Packet {
                epoch: 1,
                text: &invite
            })
            .is_empty());
    }
}
#[test]
fn cp_receipt_after_deadline_never_authorizes_next_operation() {
    let mut t = Test::new(B);
    t.ready();
    t.grant();
    let ticket = t.ticket(2, Kind::Confirm);
    t.action(Action::Confirm {
        ticket,
        deadline_ns: 100,
    });
    let mut v = t.take(Input::Tick);
    let Output::Cp(intent) = v.pop().unwrap() else {
        panic!("CP")
    };
    t.now = 100;
    let v = t.take(Input::Cp(cp::Event::Sent {
        token: intent.token,
        before_seq: 0,
    }));
    assert!(matches!(
        v.as_slice(),
        [Output::Declined(Failure {
            uncertain: true,
            ..
        })]
    ));
    assert_eq!(t.d.uncertain(), Some((B, intent.token.serial)));
    assert!(!t.d.online());
}
#[test]
fn refusal_before_materialization_still_closes_worker_epoch() {
    let mut t = Test::new(A);
    t.ready();
    let key = t.exchange();
    let v = t.take(Input::Delivery {
        key,
        outcome: Outcome::Rejected,
    });
    assert!(v.iter().any(|o| matches!(
        o,
        Output::Observe {
            value: Feedback::Complete {
                result: client::ResultOf::Refused,
                ..
            },
            ..
        }
    )));
    t.worker(EventKind::ResetUssi {
        epoch: 1,
        withdraw: false,
    });
    t.action(Action::Unregistered {
        epoch: 1,
        reason: client::Reason::NoRegistration,
    });
    t.action(Action::Close {
        epoch: 1,
        stopped: false,
    });
    assert!(matches!(t.cp().as_slice(), [Output::ControlReceipt { .. }]));
    assert_eq!(t.d.epoch(), None);
    let next = t.ticket(2, Kind::Initial);
    assert!(
        matches!(t.action(Action::Exchange{ticket:next,session:session(),requested:7200,deadline_ns:t.now+60*SECOND}).as_slice(),[Output::Prepare{ticket,..}] if *ticket==next)
    );
}
#[test]
fn unknown_ussi_delivery_does_not_create_fallback_or_repeat() {
    let mut t = Test::new(B);
    t.online();
    t.port.verdict = Outcome::Unknown;
    let cmd = ussi::wire::Command::Start {
        cookie: 9,
        token: 13,
        deadline_ms: t.now / 1_000_000 + 30_000,
        text: "*0000000#",
    }
    .encode()
    .unwrap();
    let v = t.take(Input::Worker(client::Event {
        binding: B,
        serial: Some(33),
        kind: EventKind::UssiBatch {
            epoch: 1,
            usable: true,
            voice: false,
            commands: vec![cmd[5..].to_string()],
            serials: vec![33],
        },
    }));
    assert!(matches!(
        v.as_slice(),
        [
            Output::InlineReceipt {
                outcome: Outcome::Unknown,
                ..
            },
            Output::Declined(Failure {
                uncertain: true,
                ..
            })
        ]
    ));
    assert_eq!(t.port.inline.len(), 1);
    assert!(t.d.stopped());
    assert!(matches!(
        t.d.step(B, t.now + 32 * SECOND, 0, Input::Tick, &mut t.port),
        Err(Error::WrongState)
    ));
    assert_eq!(t.port.inline.len(), 1);
}
#[test]
fn replayed_ussi_serial_is_rejected_before_forwarding() {
    let mut t = Test::new(A);
    t.online();
    let event = || {
        let cmd = ussi::wire::Command::Start {
            cookie: 9,
            token: 1,
            deadline_ms: 12_000,
            text: "*0000000#",
        }
        .encode()
        .unwrap();
        Input::Worker(client::Event {
            binding: A,
            serial: Some(44),
            kind: EventKind::UssiBatch {
                epoch: 1,
                usable: true,
                voice: false,
                commands: vec![cmd[5..].to_string()],
                serials: vec![44],
            },
        })
    };
    t.take(event());
    assert_eq!(t.port.inline.len(), 1);
    assert!(matches!(
        t.d.step(A, t.now, 0, event(), &mut t.port),
        Err(Error::Stale)
    ));
    assert_eq!(t.port.inline.len(), 1);
}
#[test]
fn only_known_sip_send_may_advance_protocol_timer() {
    let mut t = Test::new(A);
    t.ready();
    let key = t.begin();
    // The transport still owns a single unanswered send.
    t.now = SECOND;
    assert!(t.take(Input::Tick).is_empty());
    t.take(Input::Delivery {
        key,
        outcome: Outcome::Confirmed,
    });
    t.now = t.d.deadline_ns().unwrap().max(t.now);
    let v = t.take(Input::Tick);
    let [Output::Send {
        key: next,
        transmission: Transmission::Registration { attempt: 2, .. },
        ..
    }] = v.as_slice()
    else {
        panic!("known SIP timer")
    };
    assert_ne!(key, *next);
    let v = t.take(Input::Delivery {
        key: *next,
        outcome: Outcome::Rejected,
    });
    assert!(v.iter().any(|e| matches!(
        e,
        Output::Observe {
            value: Feedback::Complete {
                result: client::ResultOf::Refused,
                ..
            },
            ..
        }
    )));
    t.now += 100 * SECOND;
    assert!(t.take(Input::Tick).is_empty());
}

#[test]
fn failed_configuration_releases_only_its_reservation() {
    for owner in [A, B] {
        let mut t = Test::new(owner);
        t.online();
        for (i, version) in [0, 1, 71].into_iter().enumerate() {
            let dialog = i as u64 + 1;
            t.port.version = version;
            let out = t.worker(EventKind::Voice {
                dialog,
                action: Voice::Dial {
                    number: "111".into(),
                    multi: false,
                },
            });
            if version < 2 {
                assert!(out.iter().any(|o| matches!(o, Output::Declined(_))));
                assert!(!out.iter().any(|o| matches!(o, Output::SdpVersion { .. })));
                assert_eq!(t.port.discarded.len(), i + 1);
            } else {
                assert_eq!(out.iter().filter(|o|matches!(o,Output::SdpVersion{binding:b,dialog:d,version:v} if (*b,*d,*v)==(owner,dialog,version))).count(),1);
                assert_eq!(t.port.discarded, [1, 2]);
            }
        }
    }
}

#[test]
fn stopping_during_removed_binding_drain_only_clears_registration() {
    use client::{Loss, Reason};
    for owner in [A, B] {
        for reason in [
            Reason::Stopped,
            Reason::Removed(Loss::Rejected),
            Reason::Removed(Loss::Deactivated),
            Reason::Removed(Loss::Unregistered),
        ] {
            let mut t = Test::new(owner);
            t.online();
            t.action(Action::Unregistered { epoch: 1, reason });
            t.action(Action::Close {
                epoch: 1,
                stopped: true,
            });
            let mut v = t.take(Input::Tick);
            let mut commands = Vec::new();
            while matches!(v.as_slice(), [Output::Cp(_)]) {
                let Some(Output::Cp(intent)) = v.pop() else {
                    unreachable!()
                };
                assert_eq!(intent.binding, owner);
                commands.push((intent.command, intent.message_type(), intent.data.clone()));
                assert!(commands.len() <= 2);
                v = t.accept(intent);
            }
            assert!(matches!(v.as_slice(), [Output::ControlReceipt { .. }]));
            let mut expected = vec![(cp::Command::Registration, 3, vec![0, 0, 0, 0, 6, 2])];
            if reason == Reason::Stopped {
                expected.push((cp::Command::Status, 5, vec![2]));
            }
            assert_eq!(commands, expected, "{owner:?} {reason:?}");
            assert!(t.take(Input::Tick).is_empty());
        }
    }
}

fn initial_exchange(t: &Test, deadline_ns: u64) -> Action {
    Action::Exchange {
        ticket: t.ticket(1, Kind::Initial),
        session: session(),
        requested: 7200,
        deadline_ns,
    }
}

fn issued_start(owner: Binding) -> (Test, cp::Intent) {
    let mut t = Test::new(owner);
    t.ready();
    assert!(t.action(Action::ApplicationStart).is_empty());
    assert!(t.action(Action::ClearRegistered).is_empty());
    let mut v = t.take(Input::Tick);
    let Some(Output::Cp(intent)) = v.pop() else {
        panic!("missing ApplicationStart")
    };
    assert!(v.is_empty());
    assert_eq!(intent.command, cp::Command::Registration);
    assert_eq!(intent.token.step, 0);
    (t, intent)
}

#[test]
fn initial_preserves_every_issued_clear_step_and_opens_once() {
    for owner in [A, B] {
        for split in 0..5 {
            let (mut t, opening) = issued_start(owner);
            assert!(matches!(
                t.accept(opening).as_slice(),
                [Output::ControlReceipt { .. }]
            ));
            assert_eq!(t.d.epoch(), None);
            let mut v = t.take(Input::Tick);
            for expected in 0..5 {
                let Some(Output::Cp(intent)) = v.pop() else {
                    panic!("missing ClearRegistered step")
                };
                assert!(v.is_empty());
                assert_eq!(intent.token.step, expected);
                if expected == split {
                    assert!(t.action(initial_exchange(&t, 60 * SECOND)).is_empty());
                }
                assert_eq!(t.d.epoch(), None);
                assert!(t.d.active() && !t.d.online());
                v = t.accept(intent);
            }
            assert!(
                matches!(v.as_slice(), [Output::ControlReceipt { .. }, Output::Prepare { ticket, .. }] if *ticket == t.ticket(1, Kind::Initial))
            );
            assert_eq!(t.d.epoch(), Some(1));
            assert!(t.d.active() && !t.d.online());
            assert!(t.take(Input::Tick).is_empty());
        }
    }
}

#[test]
fn no_delay_for_unissued_lifecycle_or_gap_between_plans() {
    for owner in [A, B] {
        for issued in [false, true] {
            let mut t = Test::new(owner);
            t.ready();
            assert!(t.action(Action::ApplicationStart).is_empty());
            assert!(t.action(Action::ClearRegistered).is_empty());
            if issued {
                assert!(matches!(t.cp().as_slice(), [Output::ControlReceipt { .. }]));
            }
            assert!(t.action(initial_exchange(&t, 60 * SECOND)).is_empty());
            assert_eq!(t.d.epoch(), Some(1));
            if !issued {
                assert!(matches!(t.cp().as_slice(), [Output::ControlReceipt { .. }]));
            }
            assert!(
                matches!(t.cp().as_slice(), [Output::ControlReceipt { .. }, Output::Prepare { ticket, .. }] if *ticket == t.ticket(1, Kind::Initial))
            );
        }
    }
}

#[test]
fn initial_may_not_clear_a_missing_or_unknown_start_verdict() {
    for owner in [A, B] {
        for written in [false, true] {
            let (mut t, opening) = issued_start(owner);
            assert!(t.action(initial_exchange(&t, 60 * SECOND)).is_empty());
            assert_eq!(t.d.epoch(), None);
            let token = opening.token;
            let v = if written {
                assert!(t
                    .take(Input::Cp(cp::Event::Sent {
                        token,
                        before_seq: 10
                    }))
                    .is_empty());
                t.now = t.d.deadline_ns().unwrap();
                t.take(Input::Tick)
            } else {
                t.take(Input::Cp(cp::Event::SendUnknown(token)))
            };
            assert!(matches!(
                v.as_slice(),
                [Output::Declined(Failure {
                    source: Source::Control,
                    uncertain: true,
                    ..
                })]
            ));
            assert_eq!(t.d.uncertain(), Some((owner, token.serial)));
            assert!(t.d.stopped());
            assert_eq!(t.d.epoch(), None);
            assert_eq!(t.d.deadline_ns(), None);
            assert!(t
                .d
                .step(
                    owner,
                    t.now,
                    5000,
                    Input::Cp(cp::Event::Record {
                        token,
                        line: &record(&opening, 11, true),
                    }),
                    &mut t.port
                )
                .is_err());
            assert_eq!(t.d.uncertain(), Some((owner, token.serial)));
        }
    }
}

#[test]
fn initial_retains_its_original_deadline_and_exact_cleanup_key() {
    for owner in [A, B] {
        for cancel in [false, true] {
            let (mut t, opening) = issued_start(owner);
            let ticket = t.ticket(1, Kind::Initial);
            assert!(t.action(initial_exchange(&t, 11)).is_empty());
            assert_eq!(t.d.epoch(), None);
            assert_eq!(t.d.deadline_ns(), Some(11));
            for epoch in [0, 2] {
                let bad = Action::Close {
                    epoch,
                    stopped: true,
                };
                assert!(matches!(
                    t.d.step(
                        owner,
                        0,
                        5000,
                        event(owner, EventKind::Registration(bad)),
                        &mut t.port
                    ),
                    Err(Error::Stale)
                ));
            }
            let duplicate = initial_exchange(&t, 60 * SECOND);
            assert!(matches!(
                t.d.step(
                    owner,
                    0,
                    5000,
                    event(owner, EventKind::Registration(duplicate)),
                    &mut t.port
                ),
                Err(Error::Stale)
            ));
            if cancel {
                assert!(
                    matches!(t.action(Action::CancelExchange { ticket }).as_slice(), [Output::Cancel { ticket: x, .. }] if *x == ticket)
                );
            } else {
                t.now = 11;
                let v = t.take(Input::Tick);
                assert!(matches!(
                    v.as_slice(),
                    [Output::Declined(Failure {
                        source: Source::Registration,
                        error: Error::Timeout,
                        uncertain: false,
                        ..
                    })]
                ));
            }
            assert_eq!(t.d.epoch(), Some(1));
            assert!(!t.d.online());
            assert!(t
                .action(Action::Unregistered {
                    epoch: 1,
                    reason: client::Reason::Stopped
                })
                .is_empty());
            assert!(t
                .action(Action::Close {
                    epoch: 1,
                    stopped: true
                })
                .is_empty());
            assert_eq!(t.d.epoch(), None);
            t.d.interrupt(owner).unwrap();
            assert_eq!(t.d.uncertain(), Some((owner, opening.token.serial)));
        }
    }
}

#[test]
fn recovery_initial_cannot_invalidate_issued_clear_or_reuse_a_closing_plan() {
    for owner in [A, B] {
        for closing in [false, true] {
            let mut t = Test::new(owner);
            t.ready();
            let key = t.exchange();
            let failed = t.take(Input::Delivery {
                key,
                outcome: Outcome::Rejected,
            });
            assert!(failed.iter().any(|o| matches!(
                o,
                Output::Observe {
                    value: Feedback::Complete {
                        result: client::ResultOf::Refused,
                        ..
                    },
                    ..
                }
            )));
            t.worker(EventKind::ResetUssi {
                epoch: 1,
                withdraw: false,
            });
            t.action(Action::Unregistered {
                epoch: 1,
                reason: client::Reason::Stopped,
            });
            t.action(Action::Close {
                epoch: 1,
                stopped: false,
            });
            assert_eq!(t.d.epoch(), None);
            if !closing {
                assert!(matches!(t.cp().as_slice(), [Output::ControlReceipt { .. }]));
                t.now += 30 * SECOND;
                assert!(t.action(Action::ClearRegistered).is_empty());
            }
            let mut v = t.take(Input::Tick);
            let Some(Output::Cp(intent)) = v.pop() else {
                panic!("no lifecycle action")
            };
            assert!(v.is_empty());
            assert_eq!(
                intent.command,
                if closing {
                    cp::Command::Registration
                } else {
                    cp::Command::Network
                }
            );
            let ticket = t.ticket(2, Kind::Initial);
            assert!(t
                .action(Action::Exchange {
                    ticket,
                    session: session(),
                    requested: 7200,
                    deadline_ns: t.now + 60 * SECOND
                })
                .is_empty());
            if closing {
                // A teardown is not the opening sequence of the next epoch.
                assert_eq!(t.d.epoch(), Some(ticket.serial));
                t.d.interrupt(owner).unwrap();
                assert_eq!(t.d.uncertain(), Some((owner, intent.token.serial)));
                continue;
            }
            assert_eq!(t.d.epoch(), None);
            let mut v = t.accept(intent);
            for _ in 1..5 {
                let Some(Output::Cp(next)) = v.pop() else {
                    panic!("missing clear step")
                };
                assert!(v.is_empty());
                assert_eq!(t.d.epoch(), None);
                v = t.accept(next);
            }
            assert!(
                matches!(v.as_slice(), [Output::ControlReceipt { .. }, Output::Prepare { ticket: next, .. }] if *next == ticket)
            );
            assert_eq!(t.d.epoch(), Some(ticket.serial));
            assert!(!t.d.online());
        }
    }
}

#[test]
fn two_silent_routes_need_a_timely_terminal_result_for_definite_refusal() {
    for slot in Slot::ALL {
        let owner = Binding {
            slot,
            generation: 1,
        };
        for timely in [true, false] {
            let mut t = Test::new(owner);
            t.ready();
            let second = "2001:db8::3".parse().unwrap();
            let ticket = t.ticket(1, Kind::Initial);
            let session =
                client::Session::new(LOCAL.parse().unwrap(), PEER.parse().unwrap(), Some(second))
                    .unwrap();
            let v = t.action(Action::Exchange {
                ticket,
                session,
                requested: 7200,
                deadline_ns: 64 * SECOND,
            });
            let [Output::Prepare { key, .. }] = v.as_slice() else {
                panic!("no preparation")
            };
            let mut next = t.take(Input::Begin {
                key: *key,
                paths: &[1, 2],
                metadata: &metadata(1, 7200),
            });
            for path in [1, 2] {
                for attempt in 1..=3 {
                    let [Output::Send {
                        key,
                        transmission:
                            Transmission::Registration {
                                path: p,
                                attempt: a,
                                ..
                            },
                        ..
                    }] = next.as_slice()
                    else {
                        panic!("no pending offer")
                    };
                    assert_eq!((*p, *a), (path, attempt));
                    assert!(t
                        .take(Input::Delivery {
                            key: *key,
                            outcome: Outcome::Confirmed
                        })
                        .is_empty());
                    t.now = t.d.deadline_ns().unwrap();
                    if path == 2 && attempt == 3 && timely {
                        t.now -= SECOND / 4;
                        let refusal = register("SIP/2.0 408 Request Timeout", 1, "");
                        let Input::Response { mut response, .. } = response(ticket, path, &refusal)
                        else {
                            unreachable!()
                        };
                        response.peer = second;
                        next = t.take(Input::Response { ticket, response });
                    } else {
                        next = t.take(Input::Tick);
                    }
                }
            }
            assert_eq!(t.now, 24 * SECOND - if timely { SECOND / 4 } else { 0 });
            if timely {
                assert!(
                    matches!(next.as_slice(), [Output::Observe { value: Feedback::Complete { ticket: actual, result: client::ResultOf::Refused }, .. }] if *actual == ticket)
                );
                assert_eq!(t.d.uncertain(), None);
            } else {
                assert!(next.iter().any(|o| matches!(
                    o,
                    Output::Declined(Failure {
                        source: Source::Registration,
                        uncertain: true,
                        ..
                    })
                )));
                assert!(t.d.stopped() && t.d.uncertain().is_some());
            }
            assert_eq!(t.d.deadline_ns(), None);
        }
    }
}

#[test]
fn unplanned_exit_cannot_turn_an_unconfirmed_start_into_a_clean_restart() {
    for slot in Slot::ALL {
        let owner = Binding {
            slot,
            generation: 1,
        };
        for waiting in [false, true] {
            let mut t = Test::new(owner);
            t.ready();
            assert!(t.action(Action::ApplicationStart).is_empty());
            let mut v = t.take(Input::Tick);
            let Some(Output::Cp(intent)) = v.pop() else {
                panic!("no opening")
            };
            let token = intent.token;
            if waiting {
                assert!(t
                    .take(Input::Cp(cp::Event::Sent {
                        token,
                        before_seq: 71
                    }))
                    .is_empty());
            } else {
                assert!(matches!(
                    t.accept(intent).as_slice(),
                    [Output::ControlReceipt { .. }]
                ));
            }
            let _ = t.worker(client::EventKind::Exited {
                code: Some(1),
                signal: None,
                planned: false,
            });
            assert!(t.d.stopped());
            assert_eq!(t.d.uncertain(), waiting.then_some((owner, token.serial)));
            assert_eq!(t.d.deadline_ns(), None);
            assert!(t
                .d
                .step(owner, t.now, 5000, Input::Tick, &mut t.port)
                .is_err());
        }
    }
}
