mod support;
use a22x_ims_dispatch::*;
use client::{Action, EventKind, Kind, Slot, Voice, SECOND};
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
                Output::Declined(f) => panic!("failed {f:?}"),
                _ => panic!("unexpected voice output"),
            }
        }
        assert!(invite && permit && active && group);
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
