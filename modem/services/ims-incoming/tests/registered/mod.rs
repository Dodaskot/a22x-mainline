//! Synthetic two-line composition using the actual registration owner.
use super::*;
use a22x_ims_dispatch::client::{Network, SECOND};
use a22x_ims_ports::{Availability, Ports as Composition, ProfileView};

type Registry = Composition<Seeds, (), (), State, support::Fake>;

#[derive(Default)]
struct Seeds {
    fail_dialog: bool,
}
impl Entropy for Seeds {
    fn fill(&mut self, owner: Binding, dest: &mut [u8]) -> Result<(), Error> {
        if dest.len() == 4 {
            dest.copy_from_slice(&u32::from(owner.slot.number()).to_be_bytes());
            return Ok(());
        }
        if self.fail_dialog {
            return Err(Error::Aborted);
        }
        Sample::new(owner).fill(owner, dest)
    }
}

fn registered(fail_dialog: bool, group: bool) -> Registry {
    let mut ports = Composition::with_calls(
        Seeds { fail_dialog },
        (),
        [(), ()],
        [State::new(), State::new()],
    )
    .with_groups();
    for slot in Slot::ALL {
        let binding = binding(slot);
        let fake = support::Fake::new(binding);
        let view = ProfileView {
            binding,
            epoch: 1,
            registration: fake.registration(binding, 1).unwrap(),
            ps: 5082,
            policy: sip::VoicePolicy::default(),
            home: "00101",
            until_ns: 600 * SECOND,
        };
        let availability = Availability {
            registered: true,
            network: Network {
                lte: true,
                session: Some(support::session()),
            },
            cs_return_until_ns: None,
        };
        ports.grant(view, 0, availability, &[]).unwrap();
        let codec = "00".repeat(32);
        let channel = format!("{}<mno>", "11".repeat(45));
        let templates = cp::Templates {
            call_info: "<local>",
            codec: &codec,
            codec_nb: &codec,
            dtmf: "000102030405",
            rtcp: "91050000db010000",
            rtcp_mt: "0000000000000000",
            media_reset: &channel,
            media_tail: "00<mno>",
            media_end: &channel,
        };
        ports.set_voice(binding, 1, templates, &[]).unwrap();
        if group {
            ports.set_group(binding, 1, fake).unwrap();
        }
    }
    ports
}

fn request(method: &str) -> String {
    let offer = concat!(
        "v=0\r\no=- 8 1 IN IP6 2001:db8::8\r\ns=-\r\nc=IN IP6 2001:db8::8\r\n",
        "t=0 0\r\nm=audio 2304 RTP/AVP 116\r\na=rtpmap:116 AMR-WB/16000/1\r\na=sendrecv\r\n"
    );
    let (seq, tag, extra, body) = match method {
        "INVITE" => (
            1,
            "",
            "Supported: 100rel\r\nContent-Type: application/sdp\r\n",
            offer,
        ),
        "CANCEL" => (1, "", "", ""),
        "ACK" => (1, ";tag=a22x1", "", ""),
        "PRACK" => (2, ";tag=a22x1", "RAck: 1 1 INVITE\r\n", ""),
        _ => unreachable!(),
    };
    format!("{method} sip:test@ims.invalid SIP/2.0\r\nVia: SIP/2.0/UDP peer.invalid;branch=z9hG4bK{seq}\r\nFrom: <sip:0008@example.invalid>;tag=peer\r\nTo: <sip:test@ims.invalid>{tag}\r\nContact: <sip:contact@example.invalid>\r\nCall-ID: synthetic\r\nCSeq: {seq} {method}\r\n{extra}Content-Length: {}\r\n\r\n{body}",body.len())
}

fn send(t: &mut Test, ports: &mut Registry, input: Input<'_>) -> Vec<Output> {
    ports.advance(t.now).unwrap();
    t.d.step(t.binding, t.now, 5000, input, ports).unwrap()
}

fn command(owner: Binding, action: Voice) -> Input<'static> {
    support::event(
        owner,
        EventKind::Voice {
            dialog: DIALOG,
            action,
        },
    )
}

#[test]
fn entropy_failure_retires_the_dialog_without_publication_or_retry() {
    let mut ports = registered(true, false);
    for slot in Slot::ALL {
        let b = binding(slot);
        let mut t = offered(b, &request("INVITE"));
        let start = || command(b, Voice::Incoming { multi: false });
        let effects = send(&mut t, &mut ports, start());
        assert!(matches!(effects.as_slice(),
            [Output::Declined(f), Output::Observe { value: Feedback::Unannounced { dialog: DIALOG }, .. }]
            if f.error == Error::Aborted && !f.uncertain));
        assert!(matches!(
            t.d.step(b, t.now, 5000, start(), &mut ports),
            Err(Error::Stale)
        ));
        assert!(matches!(
            ports.incoming(b, 1, DIALOG, request("INVITE"), false),
            Err(Error::Stale)
        ));
    }
}

#[test]
fn rejected_early_submission_releases_one_private_dialog_and_no_call() {
    for slot in Slot::ALL {
        for stage in [100, 180] {
            let b = binding(slot);
            let mut ports = registered(false, false);
            let mut t = offered(b, &request("INVITE"));
            let mut queue: VecDeque<_> = send(
                &mut t,
                &mut ports,
                command(b, Voice::Incoming { multi: false }),
            )
            .into();
            let (mut failed, mut released, mut finished) = (false, false, false);
            let mut codes = vec![];
            for _ in 0..32 {
                let Some(effect) = queue.pop_front() else {
                    if finished {
                        break;
                    }
                    queue.extend(send(&mut t, &mut ports, Input::Tick));
                    continue;
                };
                ports.observe(&effect).unwrap();
                match effect {
                    Output::Send {
                        key,
                        transmission: Transmission::Packet { text, .. },
                        ..
                    } => {
                        assert!(!failed);
                        let code = sip::status(&text);
                        codes.push(code);
                        let outcome = if stage == code {
                            Outcome::Rejected
                        } else {
                            Outcome::Confirmed
                        };
                        queue.extend(send(&mut t, &mut ports, Input::Delivery { key, outcome }));
                    }
                    Output::Cp(i) => {
                        assert!(!failed);
                        queue.extend(t.accept(i));
                    }
                    Output::ControlReceipt { .. } => {}
                    Output::Declined(f) => {
                        assert!(!f.uncertain);
                        failed = true;
                    }
                    Output::Observe {
                        value: Feedback::Unannounced { dialog: DIALOG },
                        ..
                    } => {
                        assert!(failed && !released);
                        released = true;
                    }
                    Output::SdpVersion { dialog: DIALOG, .. } => {
                        assert!(released && !finished);
                        finished = true;
                    }
                    _ => panic!("a refused setup must remain private"),
                }
            }
            assert!(failed && released && finished && queue.is_empty());
            assert_eq!(
                codes,
                if stage == 100 {
                    vec![100]
                } else {
                    vec![100, 180]
                }
            );
            let next = request("INVITE").replace("Call-ID: synthetic", "Call-ID: next");
            assert!(matches!(
                send(&mut t, &mut ports, packet(&next)).as_slice(),
                [Output::Observe {
                    value: Feedback::Incoming { epoch: 1 },
                    ..
                }]
            ));
        }
    }
}

/// The call list only describes the call. Its owner refuses it before each
/// write: the caller is shown all the same, and the gap is on record.
#[test]
fn an_unsent_call_list_is_tried_five_times_and_the_call_is_still_offered() {
    for slot in Slot::ALL {
        let b = binding(slot);
        let mut ports = registered(false, false);
        let mut t = offered(b, &request("INVITE"));
        let mut queue: VecDeque<_> = send(
            &mut t,
            &mut ports,
            command(b, Voice::Incoming { multi: false }),
        )
        .into();
        let mut codes = vec![];
        let mut refused = vec![];
        let (mut declined, mut offers) = (0, 0);
        for _ in 0..64 {
            let Some(effect) = queue.pop_front() else {
                match t.d.deadline_ns() {
                    Some(at) if at <= t.now + SECOND => t.now = t.now.max(at),
                    _ => break,
                }
                queue.extend(send(&mut t, &mut ports, Input::Tick));
                continue;
            };
            ports.observe(&effect).unwrap();
            match effect {
                Output::Send {
                    key,
                    transmission: Transmission::Packet { text, .. },
                    ..
                } => {
                    // Each provisional once; its later repeats are the SIP
                    // timer of a peer without PRACK.
                    let code = sip::status(&text);
                    if codes.last() != Some(&code) {
                        codes.push(code);
                    }
                    let outcome = Outcome::Confirmed;
                    queue.extend(send(&mut t, &mut ports, Input::Delivery { key, outcome }));
                }
                Output::Cp(i) if i.command == cp::Command::CallList => {
                    assert_eq!((declined, i.token.step), (0, 0));
                    refused.push(t.now);
                    queue.extend(send(
                        &mut t,
                        &mut ports,
                        Input::Cp(cp::Event::SendFailed(i.token)),
                    ));
                }
                Output::Cp(i) => queue.extend(t.accept(i)),
                Output::ControlReceipt { .. } => {}
                Output::Declined(f) => {
                    assert!(!f.uncertain);
                    assert_eq!(refused.len(), 5);
                    declined += 1;
                }
                Output::Observe {
                    value:
                        Feedback::Voice {
                            dialog: DIALOG,
                            report: VoiceReport::Incoming(_),
                        },
                    ..
                } => offers += 1,
                Output::Observe {
                    value: Feedback::Unannounced { .. },
                    ..
                } => panic!("a waiting caller is not given up for a state report"),
                _ => panic!("unexpected output"),
            }
        }
        assert!(queue.is_empty() && t.d.uncertain().is_none() && t.d.online());
        let pauses: Vec<_> = refused
            .windows(2)
            .map(|w| (w[1] - w[0]) / 1_000_000)
            .collect();
        assert_eq!(pauses, [100, 200, 400, 800]);
        assert_eq!((declined, offers), (1, 1));
        assert_eq!(codes, [100, 180]);
    }
}

#[test]
fn pending_queue_is_bounded_and_unknown_receipts_do_not_repeat() {
    for slot in Slot::ALL {
        for unknown_cp in [false, true] {
            let b = binding(slot);
            let mut ports = registered(false, false);
            let mut t = offered(b, &request("INVITE"));
            for _ in 0..32 {
                assert!(send(&mut t, &mut ports, packet(&request("ACK"))).is_empty());
            }
            assert!(matches!(
                t.d.step(b, t.now, 5000, packet(&request("ACK")), &mut ports),
                Err(Error::TooMany)
            ));
            let effects = send(
                &mut t,
                &mut ports,
                command(b, Voice::Incoming { multi: false }),
            );
            let [Output::Send { key, .. }] = effects.as_slice() else {
                panic!("trying")
            };
            let effects = if unknown_cp {
                let sent = send(
                    &mut t,
                    &mut ports,
                    Input::Delivery {
                        key: *key,
                        outcome: Outcome::Confirmed,
                    },
                );
                assert!(sent.is_empty());
                let effects = send(&mut t, &mut ports, Input::Tick);
                let [Output::Cp(intent)] = effects.as_slice() else {
                    panic!("prepare")
                };
                send(
                    &mut t,
                    &mut ports,
                    Input::Cp(cp::Event::SendUnknown(intent.token)),
                )
            } else {
                send(
                    &mut t,
                    &mut ports,
                    Input::Delivery {
                        key: *key,
                        outcome: Outcome::Unknown,
                    },
                )
            };
            assert!(effects
                .iter()
                .any(|o| matches!(o, Output::Declined(f) if f.uncertain)));
            assert!(!effects
                .iter()
                .any(|o| matches!(o, Output::Cp(_) | Output::Send { .. })));
            assert!(t.d.uncertain().is_some());
            assert_eq!(t.d.deadline_ns(), None);
            assert!(t.d.step(b, t.now, 5000, Input::Tick, &mut ports).is_err());
        }
    }
}

#[test]
fn loss_during_cancel_reply_keeps_only_the_original_local_release() {
    for slot in Slot::ALL {
        for outcome in [Outcome::Confirmed, Outcome::Rejected, Outcome::Unknown] {
            let b = binding(slot);
            let mut ports = registered(false, false);
            let mut t = offered(b, &request("INVITE"));
            assert!(send(&mut t, &mut ports, packet(&request("CANCEL"))).is_empty());
            let trying = send(
                &mut t,
                &mut ports,
                command(b, Voice::Incoming { multi: false }),
            );
            let [Output::Send { key, .. }] = trying.as_slice() else {
                panic!("expected 100 INVITE")
            };
            let cancel = send(
                &mut t,
                &mut ports,
                Input::Delivery {
                    key: *key,
                    outcome: Outcome::Confirmed,
                },
            );
            let [Output::Send {
                key,
                transmission: Transmission::Packet { text, .. },
                ..
            }] = cancel.as_slice()
            else {
                panic!("expected 200 CANCEL")
            };
            assert_eq!(sip::status(text), 200);
            assert_eq!(sip::header(text, "CSeq"), "1 CANCEL");

            // Loss and the outstanding packet receipt arrive on the same turn.
            ports
                .availability(
                    b,
                    1,
                    t.now,
                    Availability {
                        registered: false,
                        network: Network {
                            lte: false,
                            session: None,
                        },
                        cs_return_until_ns: None,
                    },
                )
                .unwrap();
            assert!(!ports.usable(b, 1));
            assert!(send(&mut t, &mut ports, command(b, Voice::SessionLost)).is_empty());
            let mut queue: VecDeque<_> =
                send(&mut t, &mut ports, Input::Delivery { key: *key, outcome }).into();
            let mut cleanup = Vec::new();
            let (mut declined, mut closed) = (false, false);
            for _ in 0..16 {
                let Some(effect) = queue.pop_front() else {
                    if closed || t.d.uncertain().is_some() {
                        break;
                    }
                    queue.extend(send(&mut t, &mut ports, Input::Tick));
                    continue;
                };
                match effect {
                    Output::Declined(f) => {
                        assert!(!declined && f.key == *key);
                        assert_eq!(f.uncertain, outcome == Outcome::Unknown);
                        declined = true;
                    }
                    Output::Cp(i) => {
                        assert_eq!(i.binding, b);
                        assert_eq!(i.data, [0]);
                        cleanup.push(i.command);
                        queue.extend(t.accept(i));
                    }
                    Output::ControlReceipt { .. } => {}
                    Output::SdpVersion {
                        binding,
                        dialog: DIALOG,
                        version: 3,
                    } => {
                        assert!(!closed && binding == b);
                        closed = true;
                    }
                    _ => panic!("a lost session cannot send 487 or publish another report"),
                }
            }
            assert!(queue.is_empty());
            assert_eq!(declined, outcome != Outcome::Confirmed);
            if outcome == Outcome::Unknown {
                assert_eq!(t.d.uncertain(), Some((b, key.serial)));
                assert!(!closed && cleanup.is_empty());
                assert!(t.d.step(b, t.now, 5000, Input::Tick, &mut ports).is_err());
            } else {
                assert!(closed && t.d.uncertain().is_none());
                assert_eq!(cleanup, [cp::Command::Activity, cp::Command::CallList]);
            }
        }
    }
}

#[test]
fn cancel_before_worker_admission_clears_one_line_and_keeps_origins_separate() {
    let mut ports = registered(false, false);
    let b = binding(Slot::Two);
    let mut t = offered(b, &request("INVITE"));
    assert!(send(&mut t, &mut ports, packet(&request("CANCEL"))).is_empty());
    let mut queue: VecDeque<_> = send(
        &mut t,
        &mut ports,
        command(b, Voice::Incoming { multi: false }),
    )
    .into();
    let (mut codes, mut cleared, mut closed) = (Vec::new(), false, false);
    for _ in 0..48 {
        let Some(o) = queue.pop_front() else {
            if closed {
                break;
            }
            queue.extend(send(&mut t, &mut ports, Input::Tick));
            continue;
        };
        ports.observe(&o).unwrap();
        match o {
            Output::ControlReceipt { .. } => {}
            Output::Cp(i) => queue.extend(t.accept(i)),
            Output::Send {
                key,
                transmission: Transmission::Packet { text, .. },
                ..
            } => {
                codes.push(sip::status(&text));
                queue.extend(send(
                    &mut t,
                    &mut ports,
                    Input::Delivery {
                        key,
                        outcome: Outcome::Confirmed,
                    },
                ));
            }
            Output::Observe {
                value: Feedback::Unannounced { dialog: DIALOG },
                ..
            } => {
                assert!(!cleared);
                cleared = true;
            }
            Output::SdpVersion { version: 3, .. } => {
                assert!(cleared);
                assert_eq!(ports.observe(&o), Err(Error::Stale));
                closed = true;
            }
            _ => panic!("unexpected announcement"),
        }
    }
    assert!(cleared && closed);
    assert_eq!(codes, [100, 200, 487]);
    for (slot, version) in [(Slot::One, 2), (Slot::Two, 3)] {
        let cfg = ports
            .incoming(binding(slot), 1, DIALOG + 1, request("INVITE"), false)
            .unwrap();
        assert_eq!(cfg.incoming.session.sdp_id, u64::from(slot.number()));
        assert_eq!(cfg.incoming.session.sdp_ver, version);
    }
}

#[test]
fn ack_waits_for_the_reliable_reply_and_group_acceptance_is_one_shot() {
    for slot in Slot::ALL {
        for has_group in [true, false] {
            let b = binding(slot);
            let mut ports = registered(false, has_group);
            let mut t = offered(b, &request("INVITE"));
            let mut queue: VecDeque<_> = send(
                &mut t,
                &mut ports,
                command(b, Voice::Incoming { multi: true }),
            )
            .into();
            let (mut active, mut closed, mut delegated, mut declined) =
                (false, false, false, false);
            let (mut bye, mut starts) = (0, 0);
            let mut codes = Vec::new();
            for _ in 0..96 {
                let Some(o) = queue.pop_front() else {
                    if delegated || closed {
                        break;
                    }
                    queue.extend(send(&mut t, &mut ports, Input::Tick));
                    continue;
                };
                ports.observe(&o).unwrap();
                match o {
                    Output::Cp(i) => {
                        if i.command == cp::Command::Media && i.data.first() == Some(&1) {
                            starts += 1;
                        }
                        queue.extend(t.accept(i));
                    }
                    Output::ControlReceipt { report, .. } => assert!(report.all_ok()),
                    Output::Send {
                        key,
                        transmission: Transmission::Packet { text, answer, .. },
                        ..
                    } => {
                        if answer {
                            codes.push(sip::status(&text));
                            if text.contains("\r\nv=0\r\n") {
                                let sid = slot.number();
                                assert!(text.contains(&format!(
                                    "o=- {sid} 2 IN IP6 {}\r\n",
                                    support::LOCAL
                                )));
                            }
                        } else {
                            assert!(declined && text.starts_with("BYE "));
                            bye += 1;
                        }
                        queue.extend(send(
                            &mut t,
                            &mut ports,
                            Input::Delivery {
                                key,
                                outcome: Outcome::Confirmed,
                            },
                        ));
                    }
                    Output::Observe {
                        value:
                            Feedback::Voice {
                                dialog: DIALOG,
                                report,
                            },
                        ..
                    } => match report {
                        VoiceReport::Incoming(_) => queue.extend(send(
                            &mut t,
                            &mut ports,
                            command(b, Voice::Control(Control::Answer)),
                        )),
                        VoiceReport::Active => {
                            assert!(!active);
                            active = true;
                            // An ACK on its own cannot detach the call before PRACK.
                            assert!(send(&mut t, &mut ports, packet(&request("ACK"))).is_empty());
                            queue.extend(send(&mut t, &mut ports, packet(&request("PRACK"))));
                        }
                        VoiceReport::Leg {
                            key,
                            state: LegState::Active,
                            ..
                        } => {
                            assert!(has_group && active && closed && !delegated);
                            delegated = true;
                            assert_eq!((key.position, key.serial), (1, 1));
                        }
                        VoiceReport::Ended(end) => assert!(declined && end == "local"),
                        _ => panic!("unexpected voice report"),
                    },
                    Output::Declined(f) => {
                        assert!(!has_group && active && !declined && !f.uncertain, "{f:?}");
                        assert_eq!(f.error, Error::Unsupported);
                        declined = true;
                        queue.extend(send(
                            &mut t,
                            &mut ports,
                            command(b, Voice::Control(Control::Hangup)),
                        ));
                    }
                    Output::SdpVersion {
                        version: 3,
                        dialog: DIALOG,
                        ..
                    } => {
                        assert!(active && !closed);
                        closed = true;
                    }
                    Output::Publish(Event {
                        kind: EventKind::Media(_),
                        binding,
                        ..
                    }) => assert_eq!(binding, b),
                    _ => panic!("unexpected output"),
                }
            }
            assert!(active && closed);
            assert_eq!(delegated, has_group);
            assert_eq!(declined, !has_group);
            assert_eq!(starts, 1);
            assert_eq!(bye, usize::from(!has_group));
            assert_eq!(codes, [100, 180, 200, 200]);
            assert!(ports.group_config(b, 1, DIALOG, 1).is_err());
            if has_group {
                // A retransmitted PRACK belongs to the transferred dialog.
                assert!(send(&mut t, &mut ports, packet(&request("PRACK"))).is_empty());
                let effects = send(
                    &mut t,
                    &mut ports,
                    command(b, Voice::Multi("drop-all".into())),
                );
                assert_eq!(
                    effects
                        .iter()
                        .filter(|o| matches!(
                            o,
                            Output::Observe {
                                value: Feedback::Voice {
                                    report: VoiceReport::MultiDone,
                                    ..
                                },
                                ..
                            }
                        ))
                        .count(),
                    1
                );
                assert!(!effects
                    .iter()
                    .any(|o| matches!(o, Output::Cp(_) | Output::SdpVersion { .. })));
            }
        }
    }
}

#[test]
fn a_new_dialog_cannot_consume_an_unconfirmed_or_stale_origin() {
    let mut ports = registered(false, false);
    let b = binding(Slot::One);
    let offer =
        |ports: &mut Registry, dialog| ports.incoming(b, 1, dialog, request("INVITE"), false);
    let cfg = offer(&mut ports, 1).unwrap();
    assert_eq!(cfg.incoming.session.sdp_ver, 2);
    let (driver, _) = mt::Driver::new(b, 1, 0, cfg).unwrap();
    let version = driver.next_sdp_version();
    let completion = |binding, dialog, version| Output::SdpVersion {
        binding,
        dialog,
        version,
    };
    for bad in [
        completion(binding(Slot::Two), 1, version),
        completion(Binding { generation: 8, ..b }, 1, version),
        completion(b, 2, version),
        completion(b, 1, 1),
    ] {
        assert_eq!(ports.observe(&bad), Err(Error::Stale));
    }
    assert!(matches!(offer(&mut ports, 2), Err(Error::InProgress)));
    ports.observe(&completion(b, 1, version)).unwrap();
    let next = offer(&mut ports, 3).unwrap();
    assert_eq!(next.incoming.session.sdp_ver, 3);
    assert_eq!(ports.observe(&completion(b, 1, version)), Err(Error::Stale));
}
