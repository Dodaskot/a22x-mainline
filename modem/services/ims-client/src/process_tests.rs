//! Public output is tested through an actual nonblocking pipe. The peer,
//! registration results and clock are deterministic in-memory fixtures.
use super::*;
use std::io::Write;

#[path = "terminal_tests.rs"]
mod terminal_tests;

fn writer(data: &[u8]) -> io::Result<usize> {
    Ok(data.len())
}

#[test]
fn wait_and_last_call_are_ordered_even_when_the_reader_is_interrupted() {
    use std::cell::Cell;

    // The last frame becomes available with the wait result. An empty
    // stream simulates EAGAIN from a writer still held by another object.
    struct Last<'a> {
        ready: &'a Cell<bool>,
        bytes: &'static [u8],
        interrupted: bool,
    }
    impl Read for Last<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if !self.ready.get() || self.bytes.is_empty() {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            if std::mem::take(&mut self.interrupted) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            self.bytes.read(buf)
        }
    }

    for slot in Slot::ALL {
        for interrupted in [false, true] {
            let mut s = queued_dial(slot);
            let b = s.owner();
            let ready = Cell::new(false);
            let mut private = Channel::new(Last {
                ready: &ready,
                bytes: b"",
                interrupted: false,
            });
            let mut public = Channel::new(Last {
                ready: &ready,
                bytes: b"out 4 ended declined\nout 4 ended remote\nincoming\n",
                interrupted,
            });
            let mut exit = None;
            let mut idle =
                Batch::poll(&mut s, 0, &mut private, &mut public, &mut exit, || Ok(None)).unwrap();
            idle.finish(true, false, None);
            assert!(idle.events.is_empty() && idle.fault.is_none() && !idle.closed);

            let status = ExitStatus::from_raw(if interrupted { libc::SIGKILL } else { 23 << 8 });
            let mut last = Batch::poll(&mut s, 1, &mut private, &mut public, &mut exit, || {
                ready.set(true);
                Ok(Some(status))
            })
            .unwrap();
            last.finish(true, true, None);
            assert_eq!(exit, Some(status));
            assert_eq!(last.fault, Some(Fault::ChannelClosed));
            assert!(private.fd.is_none());
            if interrupted {
                assert!(last.more && public.at_limit && last.events.is_empty());
                s.interrupt(b).unwrap();
                s.retiring = last.finals;
                let pending = last.fault;
                last = Batch::poll(&mut s, 2, &mut private, &mut public, &mut exit, || {
                    panic!("child already reaped")
                })
                .unwrap();
                last.finish(false, true, pending);
            }
            assert_eq!(exit, Some(status));
            assert_eq!(last.fault, Some(Fault::ChannelClosed));
            assert!(public.fd.is_none() && !last.more);
            assert!(matches!(last.events.as_slice(), [Event {
                binding, serial: Some(4), kind: EventKind::Outgoing {
                    dial: 4, event: CallEvent::Ended(reason),
                }
            }] if *binding == b && reason == "declined"));
        }
    }
}

#[test]
fn a_failed_wait_does_not_consume_or_duplicate_the_last_batch() {
    for slot in Slot::ALL {
        let mut s = queued_dial(slot);
        let mut private = Channel::new(&b""[..]);
        let frame = &b"out 4 ended remote\n"[..];
        let mut public = Channel::new(frame);
        let mut exit = None;
        let result = Batch::poll(&mut s, 1, &mut private, &mut public, &mut exit, || {
            Err(io::ErrorKind::Other.into())
        });
        assert!(matches!(result, Err(Error::Aborted)));
        assert_eq!(exit, None);
        assert_eq!(public.fd, Some(frame));
        assert!(private.fd.is_some() && s.owns_voice());
    }
}

#[test]
fn each_hung_owner_consumes_term_then_kill_once_from_the_actual_signal_time() {
    let mut phase = [Phase::Stopping; 2];
    let mut next = [Some(STOP), Some(STOP + SECOND)];
    for slot in Slot::ALL {
        let i = slot as usize;
        let due = next[i].unwrap();
        assert_eq!(due, (65 + i as u64) * SECOND);
        assert_eq!(expire(&mut phase[i], &mut next[i], due - 1), None);
        let now = due + SECOND / 2;
        assert_eq!(
            expire(&mut phase[i], &mut next[i], now),
            Some(Phase::Stopping)
        );
        assert_eq!(phase[i], Phase::Terminating);
        assert_eq!(next[i], Some(now + 12 * SECOND));
        assert_eq!(expire(&mut phase[i], &mut next[i], now), None);
    }
    for slot in Slot::ALL {
        let i = slot as usize;
        let due = next[i].unwrap();
        assert_eq!(expire(&mut phase[i], &mut next[i], due - 1), None);
        assert_eq!(
            expire(&mut phase[i], &mut next[i], due),
            Some(Phase::Terminating)
        );
        assert_eq!((phase[i], next[i]), (Phase::Killing, None));
        assert_eq!(expire(&mut phase[i], &mut next[i], u64::MAX), None);
    }
    let mut reaped = Phase::Exited;
    let mut stale = Some(STOP);
    assert_eq!(expire(&mut reaped, &mut stale, u64::MAX), None);
}

fn awaiting_publication(slot: Slot) -> State {
    let owner = Binding {
        slot,
        generation: 7,
    };
    let mut s = State::new(owner, 0).unwrap();
    let prefix = format!("{} 7", slot.number());
    let action = |s: &mut State, line: &str| {
        s.action(owner, 0, &format!("{prefix} {line}"))
            .unwrap()
            .unwrap();
    };
    action(&mut s, "ready 1");
    action(
        &mut s,
        "exchange 1 initial 7200 9000000000 2001:db8::1 2001:db8::2 -",
    );
    let complete = |s: &mut State, serial, kind, result| {
        let ticket = Ticket {
            owner,
            serial,
            kind,
        };
        assert_eq!(
            s.observe(
                owner,
                serial,
                0,
                Observation::Complete { ticket, result },
                writer
            ),
            Ok(Delivery::Written)
        );
    };
    complete(
        &mut s,
        1,
        Kind::Initial,
        ResultOf::Granted(Grant {
            lifetime: 60,
            peer: "2001:db8::2".parse().unwrap(),
            sole_aor: true,
            subscribe: true,
        }),
    );
    action(&mut s, "subscribe 1");
    action(&mut s, "confirm 2 8000000000");
    complete(&mut s, 2, Kind::Confirm, ResultOf::Confirmed);
    action(&mut s, "registered 1");
    assert_eq!(
        s.send(owner, 3, 0, Command::EnableMulti, writer),
        Ok(Delivery::Written)
    );
    s
}

fn public_pipe() -> (Channel, PipeWriter) {
    let (reader, writer) = io::pipe().unwrap();
    nonblocking(&reader).unwrap();
    nonblocking(&writer).unwrap();
    (Channel::new(reader), writer)
}

#[test]
fn legacy_lines_split_anywhere_then_eof() {
    let message = b"registered\nmulti ready\nunregistered stopped\n";
    for slot in Slot::ALL {
        for cut in 1..message.len() {
            let mut s = awaiting_publication(slot);
            let (mut channel, mut tx) = public_pipe();
            let mut out = Vec::new();
            assert_eq!(channel.drain(&mut s, 0, false, &mut out), Ok(false));
            tx.write_all(&message[..cut]).unwrap();
            assert_eq!(channel.drain(&mut s, 1, false, &mut out), Ok(false));
            let complete = message[..cut].iter().filter(|b| **b == b'\n').count();
            assert_eq!(out.len(), complete);
            assert_eq!(channel.lines.is_partial(), message[cut - 1] != b'\n');
            tx.write_all(&message[cut..]).unwrap();
            assert_eq!(channel.drain(&mut s, 2, false, &mut out), Ok(false));
            assert_eq!(out.len(), 3);
            assert!(!channel.lines.is_partial() && !s.registered());
            drop(tx);
            assert_eq!(channel.drain(&mut s, 3, false, &mut out), Ok(true));
            assert_eq!(channel.raw(), -1);
            assert_eq!(channel.drain(&mut s, 4, false, &mut out), Ok(false));
            let mut tokens = Vec::new();
            for e in out {
                assert_eq!(e.binding, s.owner());
                tokens.push(match (e.kind, e.serial) {
                    (EventKind::Registered, Some(2)) => "registered",
                    (EventKind::MultiReady, Some(3)) => "multi ready",
                    (EventKind::Unregistered(Reason::Stopped), None) => "unregistered stopped",
                    _ => panic!("misrouted event"),
                });
            }
            assert_eq!(
                tokens,
                ["registered", "multi ready", "unregistered stopped"]
            );
            println!(
                "LINES|{}|{cut}|{complete}|{},eof",
                slot.number(),
                tokens.join(",")
            );
        }
    }
}

fn first_leg(slot: Slot) -> State {
    let mut s = awaiting_publication(slot);
    let b = s.owner();
    s.legacy(b, 0, "registered").unwrap().unwrap();
    s.legacy(b, 0, "multi ready").unwrap().unwrap();
    s.send(b, 4, 0, Command::Dial("5555"), writer).unwrap();
    s.legacy(b, 0, "out 4 active").unwrap().unwrap();
    s.legacy(b, 0, "multi 1-50 active").unwrap().unwrap();
    s
}

fn queued_dial(slot: Slot) -> State {
    let mut s = awaiting_publication(slot);
    let owner = s.owner();
    s.legacy(owner, 0, "registered").unwrap().unwrap();
    s.legacy(owner, 0, "multi ready").unwrap().unwrap();
    assert_eq!(
        s.send(owner, 4, 0, Command::Dial("5555"), writer),
        Ok(Delivery::Written)
    );
    s
}

#[test]
fn hangup_crossing_a_direct_decline_closes_only_the_matched_dial() {
    for slot in Slot::ALL {
        for reason in ["not-registered", "incoming-collision"] {
            for next_mt in [false, true] {
                let mut s = queued_dial(slot);
                let b = s.owner();
                let mut writes = 0;
                let (mut channel, mut tx) = public_pipe();
                tx.write_all(format!("out 4 fallback {reason}\n").as_bytes())
                    .unwrap();
                assert_eq!(
                    s.send(b, 5, 1, Command::Hangup, |bytes| {
                        writes += 1;
                        writer(bytes)
                    }),
                    Ok(Delivery::Written)
                );
                if next_mt {
                    // Private actions drain first. The next incoming dialog
                    // can already be live while the old stdout is pending.
                    s.observe(b, 6, 1, Observation::Incoming { epoch: 1 }, writer)
                        .unwrap();
                    let line = format!("{} 7 voice 1 incoming 1", slot.number());
                    assert_eq!(s.action(b, 1, &line).unwrap().unwrap().serial, Some(6));
                }
                let other = Binding { generation: 8, ..b };
                assert!(matches!(
                    s.legacy(other, 1, "out 4 fallback not-registered"),
                    Err(Error::Stale)
                ));
                assert!(s
                    .legacy(b, 1, "out 3 fallback not-registered")
                    .unwrap()
                    .is_none());
                assert!(s.owns_voice());
                let mut out = vec![];
                assert_eq!(channel.drain(&mut s, 2, false, &mut out), Ok(false));
                assert!(matches!(out.as_slice(), [Event {
                    binding, serial: Some(5),
                    kind: EventKind::Outgoing { dial: 4, event: CallEvent::Ended(cause) }
                }] if *binding == b && cause == "local"));
                assert_eq!(
                    mm::transition(&out[0].kind, mm::CallState::Dialing, true),
                    Some(mm::Transition::Terminated(mm::Finish::Ended))
                );
                assert_eq!(
                    mm::transition(&out[0].kind, mm::CallState::Ended, true),
                    None
                );
                assert!(s
                    .legacy(b, 2, &format!("out 4 fallback {reason}"))
                    .unwrap()
                    .is_none());
                assert_eq!(
                    s.send(b, 7, 2, Command::Hangup, |_| panic!()),
                    Err(Error::WrongState)
                );
                assert_eq!(s.owns_voice(), next_mt);
                if next_mt {
                    s.observe(
                        b,
                        7,
                        2,
                        Observation::Voice {
                            dialog: 1,
                            report: Report::Incoming(None),
                        },
                        writer,
                    )
                    .unwrap();
                    assert!(matches!(
                        s.legacy(b, 2, "incoming").unwrap().unwrap().kind,
                        EventKind::Incoming(None)
                    ));
                    s.observe(
                        b,
                        8,
                        2,
                        Observation::Voice {
                            dialog: 1,
                            report: Report::Ended("remote"),
                        },
                        writer,
                    )
                    .unwrap();
                    assert!(matches!(
                        s.legacy(b, 2, "ended remote").unwrap().unwrap().kind,
                        EventKind::Ended(_)
                    ));
                }
                assert!(s.registered() && !s.owns_voice() && s.uncertain().is_none());
                assert_eq!(writes, 1);
            }
        }
    }
}

#[test]
fn a_private_dial_or_permit_cannot_turn_into_a_local_decline() {
    for slot in Slot::ALL {
        for phase in ["private", "pending", "permitted", "progress", "number"] {
            let mut s = queued_dial(slot);
            let b = s.owner();
            if matches!(phase, "private" | "pending" | "permitted") {
                let line = format!("{} 7 voice 1 dial 1 5555", slot.number());
                s.action(b, 0, &line).unwrap().unwrap();
            }
            if matches!(phase, "pending" | "permitted") {
                s.observe(b, 5, 0, Observation::Inviting { dialog: 1 }, writer)
                    .unwrap();
            }
            if phase == "permitted" {
                let line = format!("{} 7 permit 1", slot.number());
                s.action(b, 0, &line).unwrap().unwrap();
            }
            if phase == "progress" {
                s.legacy(b, 0, "out 4 progress").unwrap().unwrap();
            }
            s.send(b, 6, 0, Command::Hangup, writer).unwrap();
            let fallback = if phase == "number" {
                "out 4 fallback not-a-full-number"
            } else {
                "out 4 fallback not-registered"
            };
            assert!(matches!(s.legacy(b, 0, fallback), Err(Error::Protocol)));
            assert!(s.owns_voice());
            assert_eq!(
                s.send(b, 7, 0, Command::Hangup, |_| panic!()),
                Err(Error::WrongState)
            );
        }
    }
}

#[test]
fn unknown_hangup_never_consumes_the_direct_decline_or_retries() {
    for slot in Slot::ALL {
        let mut s = queued_dial(slot);
        let b = s.owner();
        let mut writes = 0;
        assert_eq!(
            s.send(b, 5, 1, Command::Hangup, |bytes| {
                writes += 1;
                Ok(bytes.len() - 1)
            }),
            Ok(Delivery::Unknown)
        );
        let uncertain = s.uncertain_all().collect::<Vec<_>>();
        assert!(uncertain.contains(&(b, 5)) && uncertain.contains(&(b, 4)));
        assert!(s
            .legacy(b, 2, "out 4 fallback not-registered")
            .unwrap()
            .is_none());
        assert_eq!(
            s.send(b, 6, 2, Command::Hangup, |_| panic!()),
            Err(Error::WrongState)
        );
        assert_eq!(s.uncertain_all().collect::<Vec<_>>(), uncertain);
        assert_eq!(writes, 1);
    }
}

#[test]
fn damaged_caller_fields_stay_anonymous_without_losing_the_terminal_frame() {
    for slot in Slot::ALL {
        let mut s = awaiting_publication(slot);
        let (mut channel, mut tx) = public_pipe();
        let mut out = vec![];
        tx.write_all(b" \t\n\tregistered  \r\n incoming +5\xff")
            .unwrap();
        assert_eq!(channel.drain(&mut s, 1, false, &mut out), Ok(false));
        assert!(channel.lines.is_partial());
        assert!(matches!(
            out.as_slice(),
            [Event {
                kind: EventKind::Registered,
                ..
            }]
        ));
        tx.write_all(b"55\t\nended remote\r\n").unwrap();
        drop(tx);
        assert_eq!(channel.drain(&mut s, 2, false, &mut out), Ok(true));
        assert!(matches!(&out[1..], [
            Event {kind: EventKind::Incoming(None), ..},
            Event {kind: EventKind::Ended(reason), ..}
        ] if reason == "remote"));
        assert!(out.iter().all(|e| e.binding == s.owner()));
        assert!(!s.owns_voice());

        let mut group = first_leg(slot);
        let (mut channel, mut tx) = public_pipe();
        out.clear();
        tx.write_all(b"multi 2-51 waiting 7\xc2\xa0\nmulti 1-50 held\nmulti done\n")
            .unwrap();
        assert_eq!(channel.drain(&mut group, 1, false, &mut out), Ok(false));
        assert!(matches!(
            out.as_slice(),
            [
                Event {
                    kind: EventKind::Leg {
                        key: LegKey {
                            position: 2,
                            serial: 51
                        },
                        state: LegState::Waiting,
                        detail: None
                    },
                    ..
                },
                Event {
                    kind: EventKind::Leg {
                        state: LegState::Held,
                        ..
                    },
                    ..
                },
                Event {
                    kind: EventKind::MultiDone,
                    ..
                }
            ]
        ));
        assert!(!group.owns_voice());
    }
}

#[test]
fn complete_legacy_frame_limit_is_measured_before_trimming_or_replacement() {
    for slot in Slot::ALL {
        for extra in [0, 1] {
            let mut s = awaiting_publication(slot);
            s.legacy(s.owner(), 0, "registered").unwrap().unwrap();
            let mut bytes = b"  incoming ".to_vec();
            bytes.resize(MAX_LINE + extra, 0xff);
            bytes.extend_from_slice(b"\nended busy\n");
            let mut channel = Channel::new(io::Cursor::new(bytes));
            let mut out = vec![];
            let result = channel.drain(&mut s, 1, false, &mut out);
            if extra == 0 {
                assert_eq!(result, Ok(true));
                assert!(matches!(out.as_slice(), [
                    Event {kind: EventKind::Incoming(None), ..},
                    Event {kind: EventKind::Ended(reason), ..}
                ] if reason == "busy"));
            } else {
                assert_eq!(result, Err(Fault::InvalidMessage));
                assert!(out.is_empty());
            }
            assert!(channel.fd.is_none() && !channel.lines.is_partial());
            assert!(!s.owns_voice());
        }
    }
}

#[test]
fn damaged_key_or_private_frame_is_never_repaired_into_a_valid_action() {
    for slot in Slot::ALL {
        for (private, bytes) in [
            (false, &b"multi 2-5\xff1 waiting 555\n"[..]),
            (true, &b"1 7 ready \xff1\n"[..]),
        ] {
            let mut s = first_leg(slot);
            let (mut channel, mut tx) = public_pipe();
            let mut out = vec![];
            tx.write_all(bytes).unwrap();
            assert_eq!(
                channel.drain(&mut s, 1, private, &mut out),
                Err(Fault::InvalidMessage)
            );
            assert!(out.is_empty() && channel.raw() == -1 && !channel.lines.is_partial());
            assert_eq!(channel.drain(&mut s, 2, private, &mut out), Ok(false));
        }
    }
}

#[test]
fn read_error_retires_the_source_and_its_partial_frame_once() {
    struct Broken(bool);
    impl Read for Broken {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.0 {
                return Err(io::Error::other("synthetic read failure"));
            }
            self.0 = true;
            let frame = b"registered\nincoming +5";
            buf[..frame.len()].copy_from_slice(frame);
            Ok(frame.len())
        }
    }
    for slot in Slot::ALL {
        let mut s = awaiting_publication(slot);
        let mut channel = Channel::new(Broken(false));
        let mut out = vec![];
        assert_eq!(
            channel.drain(&mut s, 1, false, &mut out),
            Err(Fault::ReadFailure)
        );
        assert!(channel.fd.is_none() && !channel.lines.is_partial());
        assert_eq!(channel.drain(&mut s, 2, false, &mut out), Ok(false));
        assert!(matches!(
            out.as_slice(),
            [Event {
                kind: EventKind::Registered,
                ..
            }]
        ));
        assert_eq!(out[0].binding, s.owner());
        assert!(!s.owns_voice());
    }
}

#[test]
fn waiting_number_is_optional_and_cannot_break_the_next_leg_event() {
    let mut failed = 0;
    for slot in Slot::ALL {
        for (case, value, expected) in [
            ("absent", "", None),
            ("valid", " +555", Some("+555")),
            ("invalid", " invalid", None),
            ("hidden", " withheld@example", None),
            ("long", " 555555555555555555555555555555555", None),
            (
                "max",
                " +55555555555555555555555555555555",
                Some("+55555555555555555555555555555555"),
            ),
        ] {
            let mut s = first_leg(slot);
            let (mut channel, mut tx) = public_pipe();
            let mut out = Vec::new();
            tx.write_all(format!("multi 2-51 waiting{value}\nmulti 1-50 held\n").as_bytes())
                .unwrap();
            let status = channel.drain(&mut s, 1, false, &mut out);
            if status != Ok(false) {
                println!("WAIT|{}|{case}|{status:?}|{}", slot.number(), out.len());
                failed += 1;
                continue;
            }
            assert_eq!(out.len(), 2);
            let EventKind::Leg {
                key,
                state: LegState::Waiting,
                detail,
            } = &out[0].kind
            else {
                panic!()
            };
            assert_eq!((key.position, key.serial), (2, 51));
            assert_eq!(detail.as_deref(), expected);
            assert!(matches!(
                out[1].kind,
                EventKind::Leg {
                    key: LegKey {
                        position: 1,
                        serial: 50
                    },
                    state: LegState::Held,
                    ..
                }
            ));
            assert!(out.iter().all(|e| e.binding == s.owner()));
            println!(
                "WAIT|{}|{case}|{}|{}",
                slot.number(),
                detail.as_deref().unwrap_or("anonymous"),
                out.len()
            );
        }
    }
    assert_eq!(failed, 0);
}

#[test]
fn require_an_intact_frame_and_a_current_call_key() {
    for slot in Slot::ALL {
        let mut s = first_leg(slot);
        let b = s.owner();
        // A well-formed but outdated position must remain unowned.
        assert!(s
            .legacy(b, 0, "multi 2-49 waiting invalid")
            .unwrap()
            .is_none());
        for bad in [
            "multi 0-51 waiting anonymous",
            "multi 2-0 waiting abc",
            "multi 2-51 waiting extra words",
            "multi 2-51 waiting 1234567890123456789012345678901234567890123456789",
            "multi 2-51 held invalid!",
        ] {
            assert!(matches!(s.legacy(b, 0, bad), Err(Error::Protocol)));
        }
        let newer = Binding { generation: 8, ..b };
        assert!(matches!(
            s.legacy(newer, 0, "multi 2-51 waiting invalid"),
            Err(Error::Stale)
        ));
        let (mut channel, mut tx) = public_pipe();
        let mut out = Vec::new();
        tx.write_all(b"multi 2-51 waiting").unwrap();
        drop(tx);
        assert_eq!(
            channel.drain(&mut s, 1, false, &mut out),
            Err(Fault::Truncated)
        );
        assert!(channel.fd.is_none() && !channel.lines.is_partial());
        assert!(out.is_empty());
        let (mut channel, mut tx) = public_pipe();
        tx.write_all(&[b'x'; MAX_LINE]).unwrap();
        assert_eq!(channel.drain(&mut s, 2, false, &mut out), Ok(false));
        tx.write_all(b"x").unwrap();
        assert_eq!(
            channel.drain(&mut s, 3, false, &mut out),
            Err(Fault::InvalidMessage)
        );
        assert!(channel.fd.is_none() && !channel.lines.is_partial());
        assert!(out.is_empty());
        println!(
            "BOUNDS|{}|Protocol|Stale|Truncated|InvalidMessage",
            slot.number()
        );
    }
}
