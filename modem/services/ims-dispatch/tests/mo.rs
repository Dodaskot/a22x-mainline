//! Private dispatcher boundary only. No bearer or telephone connection.
#[allow(dead_code)]
mod support;
use a22x_ims_dispatch::*;
use adapters::{sip::header, worker::wire::Control};
use client::{Event, EventKind, Slot, Voice, SECOND};
use std::collections::VecDeque;
use support::*;

fn worker(binding: Binding, dialog: u64, action: Voice) -> Event {
    Event {
        binding,
        serial: Some(10),
        kind: EventKind::Voice { dialog, action },
    }
}
fn hang(binding: Binding) -> Event {
    worker(binding, 1, Voice::Control(Control::Hangup))
}
fn answer(invite: &str, status: u16) -> String {
    let [via, from, to, id] = ["Via", "From", "To", "Call-ID"].map(|name| header(invite, name));
    let body = if status == 200 {
        let offer = invite.split_once("\r\n\r\n").unwrap().1;
        adapters::voice::answer_sdp(PEER.parse().unwrap(), 10, offer).unwrap()
    } else {
        String::new()
    };
    format!("SIP/2.0 {status} Example\r\nVia: {via}\r\nFrom: {from}\r\nTo: {to};tag=peer\r\nCall-ID: {id}\r\nCSeq: 1 INVITE\r\nContact: <sip:remote@[{PEER}]:5081>\r\nContent-Length: {}\r\n\r\n{body}",body.len())
}
fn send(log: &[Output]) -> (Key, &str, u64) {
    let mut sends = log.iter().filter_map(|out| match out {
        Output::Send {
            key,
            source: Source::Voice(1),
            transmission: Transmission::Packet { text, .. },
            deadline_ns,
        } => Some((*key, text.as_str(), *deadline_ns)),
        _ => None,
    });
    let packet = sends.next().unwrap();
    assert!(sends.next().is_none());
    packet
}
fn complete(t: &mut Test, key: Key, outcome: Outcome) -> Vec<Output> {
    t.take(Input::Delivery { key, outcome })
}
fn flush(t: &mut Test, outputs: Vec<Output>) -> Vec<Output> {
    let mut queue: VecDeque<_> = outputs.into();
    let mut seen = Vec::new();
    for _ in 0..96 {
        let Some(next) = queue.pop_front() else {
            if t.d.deadline_ns().is_some_and(|deadline| deadline <= t.now) {
                queue.extend(t.take(Input::Tick));
                continue;
            }
            return seen;
        };
        match next {
            Output::Cp(intent) => queue.extend(t.accept(intent)),
            _ => seen.push(next),
        }
    }
    panic!("unbounded CP sequence")
}
fn pending(slot: Slot) -> (Test, Key, String) {
    let mut t = Test::new(Binding {
        slot,
        generation: 7,
    });
    t.online();
    assert!(t
        .worker(EventKind::Voice {
            dialog: 1,
            action: Voice::Dial {
                number: "+12025550123".into(),
                multi: false
            }
        })
        .is_empty());
    t.now += 700_000_000;
    let v = flush(&mut t, vec![]);
    assert_eq!(
        v.iter()
            .filter(|o| matches!(
                o,
                Output::Observe {
                    value: Feedback::Inviting { dialog: 1 },
                    ..
                }
            ))
            .count(),
        1
    );
    let permit = t.worker(EventKind::Permit { dialog: 1 });
    let (key, invite, deadline) = send(&permit);
    assert!(invite.starts_with("INVITE "));
    assert_eq!(deadline, t.now + 5 * SECOND);
    (t, key, invite.to_owned())
}
fn connected(slot: Slot) -> Test {
    let (mut t, key, invite) = pending(slot);
    assert!(complete(&mut t, key, Outcome::Confirmed).is_empty());
    let ack = t.take(Input::Packet {
        epoch: 1,
        text: &answer(&invite, 200),
    });
    let (key, text, _) = send(&ack);
    assert!(text.starts_with("ACK "));
    let media = complete(&mut t, key, Outcome::Confirmed);
    let active = flush(&mut t, media);
    assert!(active.iter().any(|o| matches!(
        o,
        Output::Observe {
            value: Feedback::Voice {
                report: VoiceReport::Active,
                ..
            },
            ..
        }
    )));
    t
}
fn paired(t: &mut Test, epoch: u64, packet: &str) -> (Vec<Output>, bool) {
    t.d.step_worker(
        t.binding,
        t.now,
        0,
        hang(t.binding),
        Some((epoch, packet)),
        &mut t.port,
    )
    .unwrap()
}
fn local(v: &[Output]) -> usize {
    v.iter()
        .filter(|o| {
            matches!(o, Output::Observe {
            value: Feedback::Voice {dialog: 1, report: VoiceReport::Ended(reason)}, ..
        } if reason == "local")
        })
        .count()
}
/// Live 24.12.: 100 and then nothing, because the network looked for a phone
/// in a cellar. No timer between the dialog and the worker ends that call.
#[test]
fn a_call_with_a_bare_100_goes_on_until_the_other_phone_is_found() {
    for slot in Slot::ALL {
        let (mut t, key, invite) = pending(slot);
        complete(&mut t, key, Outcome::Confirmed);
        t.now += 2 * SECOND;
        let heard = t.now;
        let trying = answer(&invite, 100).replace(";tag=peer", "");
        assert!(t
            .take(Input::Packet {
                epoch: 1,
                text: &trying,
            })
            .is_empty());
        for second in 1..=60 {
            t.now = heard + second * SECOND;
            let out = t.take(Input::Tick);
            assert!(
                !out.iter().any(|o| matches!(
                    o,
                    Output::Send {
                        source: Source::Voice(1),
                        ..
                    } | Output::Observe {
                        value: Feedback::Voice { .. },
                        ..
                    }
                )),
                "{second}"
            );
            flush(&mut t, out);
        }
        let ring = t.take(Input::Packet {
            epoch: 1,
            text: &answer(&invite, 180),
        });
        let ring = flush(&mut t, ring);
        assert!(ring.iter().any(|o| matches!(
            o,
            Output::Observe {
                value: Feedback::Voice {
                    report: VoiceReport::Ringing,
                    ..
                },
                ..
            }
        )));
    }
}

/// The user was told after 10 s that nobody answered. The INVITE arrived all
/// the same: no phone may go on ringing, and no conversation may stay open.
#[test]
fn a_late_answer_to_a_silent_call_is_cancelled_or_released() {
    for slot in Slot::ALL {
        for code in [180, 200] {
            let (mut t, key, invite) = pending(slot);
            let asked = t.now;
            complete(&mut t, key, Outcome::Confirmed);
            let mut seen = Vec::new();
            while t.now < asked + 10 * SECOND {
                t.now =
                    t.d.deadline_ns()
                        .unwrap()
                        .min(asked + 10 * SECOND)
                        .max(t.now + 1);
                for out in t.take(Input::Tick) {
                    match out {
                        Output::Send { key, .. } => {
                            seen.extend(complete(&mut t, key, Outcome::Confirmed))
                        }
                        Output::Cp(intent) => seen.extend(t.accept(intent)),
                        out => seen.push(out),
                    }
                }
            }
            let seen = flush(&mut t, seen);
            let ended = |v: &[Output]| {
                v.iter()
                    .filter(|o| {
                        matches!(
                            o,
                            Output::Observe {
                                value: Feedback::Voice {
                                    report: VoiceReport::Ended(_),
                                    ..
                                },
                                ..
                            }
                        )
                    })
                    .count()
            };
            assert_eq!(ended(&seen), 1);
            t.now += 700_000_000;
            let late = t.take(Input::Packet {
                epoch: 1,
                text: &answer(&invite, code),
            });
            let (key, text, _) = send(&late);
            if code == 180 {
                assert!(text.starts_with("CANCEL "));
                assert_eq!(header(text, "Call-ID"), header(&invite, "Call-ID"));
                complete(&mut t, key, Outcome::Confirmed);
                let end = t.take(Input::Packet {
                    epoch: 1,
                    text: &answer(&invite, 487),
                });
                assert!(send(&end).1.starts_with("ACK "));
            } else {
                assert!(text.starts_with("ACK "));
                let bye = complete(&mut t, key, Outcome::Confirmed);
                assert!(send(&bye).1.starts_with("BYE "));
            }
            assert_eq!(ended(&late), 0);
        }
    }
}

#[test]
fn same_read_handles_final_or_provisional_before_the_single_report() {
    for slot in Slot::ALL {
        for code in [180, 200, 486] {
            let (mut t, key, invite) = pending(slot);
            complete(&mut t, key, Outcome::Confirmed);
            let final_response = answer(&invite, code);
            let (v, consumed) = paired(&mut t, 1, &final_response);
            assert!(consumed);
            assert_eq!(local(&v), 0);
            let (key, text, _) = send(&v);
            assert!(text.starts_with(if code < 200 { "CANCEL " } else { "ACK " }));
            let mut end = complete(&mut t, key, Outcome::Confirmed);
            if code == 200 {
                assert_eq!(local(&end), 0);
                let (bye, text, _) = send(&end);
                assert!(text.starts_with("BYE "));
                end = complete(&mut t, bye, Outcome::Confirmed);
            }
            let end = flush(&mut t, end);
            assert_eq!(local(&end), 1);
            if code == 200 {
                let dup = t.take(Input::Packet {
                    epoch: 1,
                    text: &final_response,
                });
                let (key, again, _) = send(&dup);
                assert_eq!(text, again);
                assert!(complete(&mut t, key, Outcome::Confirmed).is_empty());
            }
        }
    }
}
#[test]
fn same_time_does_not_consume_wrong_epoch_branch_call_or_malformed_packet() {
    for slot in Slot::ALL {
        for kind in 0..7 {
            let (mut t, key, invite) = pending(slot);
            complete(&mut t, key, Outcome::Confirmed);
            let mut packet = answer(&invite, 200);
            match kind {
                0 => (),
                1 => packet = packet.replace("z9hG4bK7", "z9hG4bKwrong"),
                2 => packet = packet.replace(header(&packet, "Call-ID"), "foreign@invalid"),
                3 => packet = packet.replace("1 INVITE", "2 CANCEL"),
                4 => packet = packet.replace("tag=peer", "tag=peer;tag=other"),
                5 => packet = packet.replace(";tag=peer", ""),
                6 => packet = packet.replace("Contact:", "Other:"),
                _ => unreachable!(),
            }
            let (v, consumed) = paired(&mut t, if kind == 0 { 2 } else { 1 }, &packet);
            assert!(!consumed);
            assert_eq!(local(&v), 1);
            assert!(!v.iter().any(|o| matches!(o, Output::Send { .. })));
        }
    }
}
#[test]
fn reordered_receipts_do_not_create_a_response_or_reuse_the_invite() {
    for slot in Slot::ALL {
        let (mut t, key, invite) = pending(slot);
        let packet = answer(&invite, 200);
        let wrong = Binding {
            slot,
            generation: 8,
        };
        assert!(matches!(
            t.d.step_worker(
                t.binding,
                t.now,
                0,
                hang(wrong),
                Some((1, &packet)),
                &mut t.port
            ),
            Err(Error::Stale)
        ));
        let (v, consumed) = paired(&mut t, 1, &packet);
        assert!(v.is_empty() && !consumed);
        assert!(t
            .take(Input::Packet {
                epoch: 1,
                text: &packet
            })
            .is_empty());
        let release = complete(&mut t, key, Outcome::Confirmed);
        let v = flush(&mut t, release);
        assert_eq!(local(&v), 1);
        let (ack, text, _) = send(&v);
        assert!(text.starts_with("ACK "));
        let v = complete(&mut t, ack, Outcome::Confirmed);
        let (bye, text, _) = send(&v);
        assert!(text.starts_with("BYE "));
        assert!(complete(&mut t, bye, Outcome::Confirmed).is_empty());
        assert!(matches!(
            t.d.step(
                t.binding,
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
}
/// The ACK of an answered call is refused, which still costs the registration.
/// An INVITE which never left the phone does not, see `unsent_voice`.
fn refused_ack(slot: Slot) -> (Test, Vec<Output>) {
    let (mut t, key, invite) = pending(slot);
    complete(&mut t, key, Outcome::Confirmed);
    let text = answer(&invite, 200);
    let ack = t.take(Input::Packet {
        epoch: 1,
        text: &text,
    });
    let (key, text, _) = send(&ack);
    assert!(text.starts_with("ACK "));
    let rejected = complete(&mut t, key, Outcome::Rejected);
    (t, rejected)
}
#[test]
fn failure_observation_is_unique_follows_cleanup_and_only_its_worker_owns_loss() {
    for slot in Slot::ALL {
        let (mut t, rejected) = refused_ack(slot);
        assert!(!rejected.iter().any(|o| matches!(o, Output::Observe { .. })));
        let v = flush(&mut t, rejected);
        let feedback: Vec<_> = v
            .iter()
            .filter_map(|o| match o {
                Output::Observe { value, .. } => Some(value.as_observation()),
                _ => None,
            })
            .collect();
        assert!(matches!(
            feedback.as_slice(),
            [client::Observation::Failure {
                epoch: 1,
                dialog: Some(1),
                cause: client::Failure::Runtime
            }]
        ));
        assert_eq!(
            v.iter()
                .filter(|o| matches!(o, Output::ControlReceipt { .. }))
                .count(),
            2
        );
        assert!(!t.d.online());
        assert!(matches!(
            t.d.step(
                t.binding,
                t.now,
                0,
                Input::Worker(worker(t.binding, 2, Voice::SessionLost)),
                &mut t.port
            ),
            Err(Error::Stale)
        ));
        assert!(t
            .worker(EventKind::Voice {
                dialog: 1,
                action: Voice::SessionLost
            })
            .is_empty());
        assert!(!t.d.online());
        assert!(matches!(
            t.d.step(
                t.binding,
                t.now,
                0,
                Input::Worker(worker(t.binding, 1, Voice::SessionLost)),
                &mut t.port
            ),
            Err(Error::Stale)
        ));
    }
}
#[test]
fn confirmed_rejected_and_uncertain_bye_use_the_real_two_second_limit() {
    for slot in Slot::ALL {
        for (elapsed, outcome) in [
            (0, Outcome::Rejected),
            (SECOND, Outcome::Confirmed),
            (2 * SECOND, Outcome::Confirmed),
            (0, Outcome::Unknown),
        ] {
            let mut t = connected(slot);
            let release = t.take(Input::Worker(hang(t.binding)));
            let (key, bye, due) = send(&release);
            assert!(bye.starts_with("BYE "));
            assert_eq!(due, t.now + 2 * SECOND);
            t.now += elapsed;
            let v = complete(&mut t, key, outcome);
            if elapsed >= 2 * SECOND || outcome == Outcome::Unknown {
                assert!(matches!(
                    v.as_slice(),
                    [Output::Declined(Failure {
                        uncertain: true,
                        ..
                    })]
                ));
                assert_eq!(t.d.uncertain(), Some((t.binding, key.serial)));
                assert!(t.d.stopped());
            } else if outcome == Outcome::Confirmed {
                assert!(v.is_empty());
                t.now = due;
                let v = t.take(Input::Tick);
                assert_eq!(local(&v), 1);
                assert!(!v.iter().any(|o| matches!(o, Output::Send { .. })));
            } else {
                assert_eq!(local(&v), 1);
                assert!(!v.iter().any(|o| matches!(o, Output::Send { .. })));
            }
        }
    }
}

#[test]
fn missing_or_late_failure_echo_cannot_republish_or_create_another_operation() {
    for slot in Slot::ALL {
        for late in [false, true] {
            let (mut t, rejected) = refused_ack(slot);
            let issued = flush(&mut t, rejected);
            assert_eq!(
                issued
                    .iter()
                    .filter(|o| matches!(
                        o,
                        Output::Observe {
                            value: Feedback::Failure { .. },
                            ..
                        }
                    ))
                    .count(),
                1
            );
            let due = t.now + 5 * SECOND;
            assert_eq!(t.d.deadline_ns(), Some(due));
            t.now = due - 1;
            assert!(t.take(Input::Tick).is_empty());
            t.now = due;
            let v = if late {
                t.worker(EventKind::Voice {
                    dialog: 1,
                    action: Voice::SessionLost,
                })
            } else {
                t.take(Input::Tick)
            };
            let [Output::Declined(Failure {
                key,
                source: Source::Worker,
                error: Error::Timeout,
                uncertain: true,
            })] = v.as_slice()
            else {
                panic!("no final disposition")
            };
            assert_eq!(t.d.uncertain(), Some((t.binding, key.serial)));
            assert!(t.d.stopped());
            assert_eq!(t.d.deadline_ns(), None);
            assert!(matches!(
                t.d.step(
                    t.binding,
                    t.now,
                    0,
                    Input::Worker(worker(t.binding, 1, Voice::Quit)),
                    &mut t.port
                ),
                Err(Error::WrongState)
            ));
        }
    }
}

#[test]
fn refused_mo_packets_keep_the_single_issued_key() {
    for slot in Slot::ALL {
        for method in ["INVITE", "ACK", "BYE"] {
            let (mut t, key, invite) = pending(slot);
            let key = if method == "INVITE" {
                key
            } else {
                complete(&mut t, key, Outcome::Confirmed);
                let (ack, consumed) = paired(&mut t, 1, &answer(&invite, 200));
                assert!(consumed);
                let (key, text, _) = send(&ack);
                assert!(text.starts_with("ACK "));
                if method == "ACK" {
                    key
                } else {
                    let bye = complete(&mut t, key, Outcome::Confirmed);
                    let (key, text, _) = send(&bye);
                    assert!(text.starts_with("BYE "));
                    key
                }
            };
            let v = complete(&mut t, key, Outcome::Rejected);
            let errors: Vec<_> = v
                .iter()
                .filter_map(|o| match o {
                    Output::Declined(f) => Some(*f),
                    _ => None,
                })
                .collect();
            assert_eq!(
                errors,
                [Failure {
                    key,
                    source: Source::Voice(1),
                    error: Error::Rejected,
                    uncertain: false
                }],
                "{method}"
            );
            assert!(matches!(
                t.d.step(
                    t.binding,
                    t.now,
                    0,
                    Input::Delivery {
                        key,
                        outcome: Outcome::Rejected
                    },
                    &mut t.port
                ),
                Err(Error::Stale)
            ));
            assert_eq!(t.d.uncertain(), None);
        }
    }
}

#[test]
fn closing_the_epoch_preserves_the_last_delayed_call_list_receipt() {
    for slot in Slot::ALL {
        let (mut t, key, invite) = pending(slot);
        complete(&mut t, key, Outcome::Confirmed);
        let (ack, consumed) = paired(&mut t, 1, &answer(&invite, 200));
        assert!(consumed);
        let (key, _, _) = send(&ack);
        let bye = complete(&mut t, key, Outcome::Confirmed);
        let (key, _, _) = send(&bye);
        let end = complete(&mut t, key, Outcome::Confirmed);
        assert_eq!(local(&end), 1);
        let mut v = t.take(Input::Tick);
        let Output::Cp(activity) = v.pop().unwrap() else {
            panic!("missing deactivation")
        };
        assert_eq!(activity.command, cp::Command::Activity);
        assert_eq!(activity.data.as_slice(), [0]);
        t.accept(activity);
        let mut v = t.take(Input::Tick);
        let Output::Cp(clear) = v.pop().unwrap() else {
            panic!("missing call list clear")
        };
        assert_eq!(clear.command, cp::Command::CallList);
        assert_eq!(clear.data.as_slice(), [0]);
        assert!(matches!(clear.wait, cp::Wait::Delay));
        let token = clear.token;
        assert!(t
            .take(Input::Cp(cp::Event::Sent {
                token,
                before_seq: t.seq
            }))
            .is_empty());
        t.action(client::Action::Close {
            epoch: 1,
            stopped: true,
        });
        t.now += 50_000_000;
        let v = t.take(Input::Tick);
        assert!(v.iter().any(|o|matches!(o,Output::ControlReceipt{key,report} if key.serial==token.serial&&report.all_ok())));
        assert_eq!(local(&v), 0);
        let v = flush(&mut t, v);
        assert!(!v.iter().any(|o| matches!(
            o,
            Output::Observe { .. } | Output::Send { .. } | Output::Declined(_)
        )));
        assert_eq!(t.d.deadline_ns(), None);
        assert!(matches!(
            t.d.step(
                t.binding,
                t.now,
                0,
                Input::Cp(cp::Event::Sent {
                    token,
                    before_seq: t.seq
                }),
                &mut t.port
            ),
            Err(Error::Stale)
        ));
    }
}

fn other_call(method: &str) -> String {
    let offer = if method == "INVITE" {
        "v=0\r\no=- 100 1 IN IP6 2001:db8::8\r\ns=-\r\nc=IN IP6 2001:db8::8\r\nt=0 0\r\nm=audio 2304 RTP/AVP 96\r\na=rtpmap:96 AMR/8000\r\na=sendrecv\r\n"
    } else {
        ""
    };
    let content = if offer.is_empty() {
        ""
    } else {
        "Content-Type: application/sdp\r\n"
    };
    format!("{method} sip:test@ims.invalid SIP/2.0\r\nVia: SIP/2.0/UDP peer.invalid;branch=z9hG4bKincoming\r\nFrom: <sip:456@example.invalid>;tag=caller\r\nTo: <sip:test@ims.invalid>\r\nContact: <sip:contact@example.invalid>\r\nCall-ID: incoming@ims.invalid\r\nCSeq: 1 {method}\r\n{content}Content-Length: {}\r\n\r\n{offer}",offer.len())
}

fn busy_reply(log: &[Output]) -> Key {
    let [Output::Send {
        key,
        source: Source::Idle,
        transmission:
            Transmission::Packet {
                epoch: 1,
                answer: true,
                text,
            },
        ..
    }, Output::Publish(Event {
        serial: None,
        kind: EventKind::CallerRefused(Some(caller)),
        ..
    })] = log
    else {
        panic!("one independent MT rejection and one report of it");
    };
    assert_eq!(caller, "456");
    assert!(text.starts_with("SIP/2.0 486 Busy Here\r\n"));
    assert_eq!(header(text, "Call-ID"), "incoming@ims.invalid");
    assert_eq!(header(text, "CSeq"), "1 INVITE");
    assert!(header(text, "Via").contains("z9hG4bKincoming"));
    *key
}

#[test]
fn separate_mt_during_outgoing_invite_or_active_uses_its_own_busy_receipt() {
    for slot in Slot::ALL {
        for phase in 0..4 {
            let (mut t, key, invite) = pending(slot);
            if phase > 0 {
                assert!(complete(&mut t, key, Outcome::Confirmed).is_empty());
                if phase >= 2 {
                    let answer = answer(&invite, if phase == 2 { 180 } else { 200 });
                    let mut out = t.take(Input::Packet {
                        epoch: 1,
                        text: &answer,
                    });
                    if phase == 3 {
                        let (ack, text, _) = send(&out);
                        assert!(text.starts_with("ACK "));
                        out = complete(&mut t, ack, Outcome::Confirmed);
                    }
                    let ready = flush(&mut t, out);
                    assert!(ready.iter().any(|o| matches!(
                        o,
                        Output::Observe {
                            value: Feedback::Voice { dialog: 1, .. },
                            ..
                        }
                    )));
                }
            }
            let out = t.take(Input::Packet {
                epoch: 1,
                text: &other_call("INVITE"),
            });
            let mt = busy_reply(&out);
            assert_ne!(mt, key);
            assert!(complete(&mut t, mt, Outcome::Confirmed).is_empty());
            if phase == 0 {
                assert!(complete(&mut t, key, Outcome::Confirmed).is_empty());
            }
            assert!(matches!(
                t.d.step(
                    t.binding,
                    t.now,
                    0,
                    Input::Delivery {
                        key: mt,
                        outcome: Outcome::Confirmed
                    },
                    &mut t.port
                ),
                Err(Error::Stale)
            ));
            if phase == 3 {
                let release = t.take(Input::Worker(hang(t.binding)));
                let (_, bye, _) = send(&release);
                assert!(bye.starts_with("BYE "));
                assert_eq!(header(bye, "Call-ID"), header(&invite, "Call-ID"));
            } else {
                let end = t.take(Input::Packet {
                    epoch: 1,
                    text: &answer(&invite, 486),
                });
                let (ack, text, _) = send(&end);
                assert!(text.starts_with("ACK "));
                assert_eq!(header(text, "Call-ID"), header(&invite, "Call-ID"));
                let reported = complete(&mut t, ack, Outcome::Confirmed);
                assert!(reported.iter().any(|o|matches!(o,Output::Observe{value:Feedback::Voice{dialog:1,report: VoiceReport::Ended(reason)},..} if reason=="busy")));
            }
        }
    }
}

#[test]
fn detached_mo_finishes_only_its_late_final_while_pending_mt_cancels() {
    for slot in Slot::ALL {
        for after_cleanup in [false, true] {
            let (mut t, key, invite) = pending(slot);
            complete(&mut t, key, Outcome::Confirmed);
            let mut release = t.take(Input::Worker(hang(t.binding)));
            if after_cleanup {
                release = flush(&mut t, release);
            }
            assert_eq!(local(&release), 1);
            assert_eq!(
                release
                    .iter()
                    .filter(|o| matches!(o, Output::SdpVersion { dialog: 1, .. }))
                    .count(),
                1
            );
            let mt = t.take(Input::Packet {
                epoch: 1,
                text: &other_call("INVITE"),
            });
            assert!(matches!(
                mt.as_slice(),
                [Output::Observe {
                    value: Feedback::Incoming { epoch: 1 },
                    ..
                }]
            ));
            let mut queue: VecDeque<Output> = release
                .into_iter()
                .filter(|o| matches!(o, Output::Cp(_)))
                .collect();
            queue.extend(t.take(Input::Packet {
                epoch: 1,
                text: &answer(&invite, 200),
            }));
            assert!(t
                .take(Input::Packet {
                    epoch: 1,
                    text: &other_call("CANCEL")
                })
                .is_empty());
            queue.extend(t.worker(EventKind::Voice {
                dialog: 2,
                action: Voice::Incoming { multi: false },
            }));
            let (mut mo, mut mt) = (Vec::new(), Vec::new());
            let (mut cleared, mut released) = (0, 0);
            for _ in 0..96 {
                let Some(next) = queue.pop_front() else {
                    if cleared == 1 && released == 1 && mo.len() == 2 {
                        break;
                    }
                    t.now = t.d.deadline_ns().expect("bounded MT work");
                    queue.extend(t.take(Input::Tick));
                    continue;
                };
                match next {
                    Output::Cp(intent) => queue.extend(t.accept(intent)),
                    Output::ControlReceipt { .. } => {}
                    Output::Send {
                        key,
                        source: Source::Voice(dialog),
                        transmission: Transmission::Packet { text, answer, .. },
                        ..
                    } => {
                        if dialog == 1 {
                            assert!(!answer);
                            assert_eq!(header(&text, "Call-ID"), header(&invite, "Call-ID"));
                            mo.push(text.split_whitespace().next().unwrap().to_string());
                        } else {
                            assert_eq!(dialog, 2);
                            assert!(answer);
                            assert_eq!(header(&text, "Call-ID"), "incoming@ims.invalid");
                            mt.push(adapters::sip::status(&text));
                        }
                        queue.extend(complete(&mut t, key, Outcome::Confirmed));
                    }
                    Output::Observe {
                        value: Feedback::Unannounced { dialog: 2 },
                        ..
                    } => cleared += 1,
                    Output::SdpVersion { dialog: 2, .. } => released += 1,
                    _ => panic!("crossed ownership during late final"),
                }
            }
            assert_eq!((cleared, released), (1, 1));
            assert_eq!(mo, ["ACK", "BYE"]);
            assert_eq!(mt, [100, 200, 487]);
            let repeat = t.take(Input::Packet {
                epoch: 1,
                text: &answer(&invite, 200),
            });
            let (key, packet, _) = send(&repeat);
            assert!(packet.starts_with("ACK "));
            assert!(complete(&mut t, key, Outcome::Confirmed).is_empty());
        }
    }
}

#[test]
fn incoming_offer_during_final_mo_ack_cannot_vanish_with_the_old_driver() {
    for slot in Slot::ALL {
        let (mut t, key, invite) = pending(slot);
        complete(&mut t, key, Outcome::Confirmed);
        let refusal = t.take(Input::Packet {
            epoch: 1,
            text: &answer(&invite, 486),
        });
        let (ack, text, _) = send(&refusal);
        assert!(text.starts_with("ACK "));
        let mut effects = t.take(Input::Packet {
            epoch: 1,
            text: &other_call("INVITE"),
        });
        effects.extend(complete(&mut t, ack, Outcome::Confirmed));
        let done = flush(&mut t, effects);
        let mt: Vec<_> = done
            .into_iter()
            .filter(|o| {
                matches!(
                    o,
                    Output::Send {
                        source: Source::Idle,
                        ..
                    } | Output::Observe {
                        value: Feedback::Incoming { .. },
                        ..
                    } | Output::Publish(_)
                )
            })
            .collect();
        assert_eq!(
            mt.len(),
            2,
            "incoming offer must be answered and reported despite MO cleanup"
        );
        let key = busy_reply(&mt);
        assert!(complete(&mut t, key, Outcome::Confirmed).is_empty());
    }
}

#[test]
fn unknown_busy_delivery_fences_both_sides_without_reissuing_either_packet() {
    for slot in Slot::ALL {
        let (mut t, mo, _) = pending(slot);
        let invite = other_call("INVITE");
        let malformed = invite.replace("CSeq: 1 INVITE", "CSeq: 1 UPDATE");
        assert!(matches!(
            t.d.step(
                t.binding,
                t.now,
                0,
                Input::Packet {
                    epoch: 1,
                    text: &malformed
                },
                &mut t.port
            ),
            Err(Error::Protocol)
        ));
        let mt = busy_reply(&t.take(Input::Packet {
            epoch: 1,
            text: &invite,
        }));
        assert_ne!(mo, mt);
        let uncertain = complete(&mut t, mt, Outcome::Unknown);
        assert!(
            matches!(uncertain.as_slice(),[Output::Declined(f)] if f.key==mt && f.uncertain && f.source==Source::Idle)
        );
        // Interrupt must retain the other outstanding transaction, too.
        assert_eq!(t.d.uncertain_all().collect::<Vec<_>>(), [mt, mo]);
        assert!(t.d.stopped());
        for event in [
            Input::Delivery {
                key: mo,
                outcome: Outcome::Confirmed,
            },
            Input::Delivery {
                key: mt,
                outcome: Outcome::Confirmed,
            },
            Input::Packet {
                epoch: 1,
                text: &invite,
            },
            Input::Tick,
        ] {
            assert!(matches!(
                t.d.step(t.binding, t.now, 0, event, &mut t.port),
                Err(Error::WrongState)
            ));
        }
    }
}

#[test]
fn a_caller_refused_on_the_busy_line_is_reported_once_per_attempt() {
    for slot in Slot::ALL {
        let mut t = connected(slot);
        let reports = |out: &[Output]| -> Vec<Option<String>> {
            out.iter()
                .filter_map(|o| match o {
                    Output::Publish(Event {
                        kind: EventKind::CallerRefused(n),
                        ..
                    }) => Some(n.clone()),
                    _ => None,
                })
                .collect()
        };
        let ask = |t: &mut Test, text: &str| {
            let out = t.take(Input::Packet { epoch: 1, text });
            let found = reports(&out);
            for o in &out {
                if let Output::Send { key, .. } = o {
                    complete(t, *key, Outcome::Confirmed);
                }
            }
            found
        };
        let invite = other_call("INVITE");
        assert_eq!(ask(&mut t, &invite), [Some("456".to_owned())]);
        // The same attempt repeated, its ACK and a request of a foreign dialog.
        assert!(ask(&mut t, &invite).is_empty());
        assert!(ask(&mut t, &other_call("ACK")).is_empty());
        let foreign = invite.replace("incoming@", "foreign@").replace(
            "To: <sip:test@ims.invalid>",
            "To: <sip:test@ims.invalid>;tag=x",
        );
        assert!(ask(&mut t, &foreign).is_empty());
        // A later attempt is another caller, here with a withheld number.
        let hidden = invite
            .replace("incoming@", "later@")
            .replace("CSeq:", "Privacy: id\r\nCSeq:");
        assert_eq!(ask(&mut t, &hidden), [None]);
    }
}
