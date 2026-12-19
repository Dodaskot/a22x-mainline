//! Both FIFOs are anonymous, already-owned test readers. These turns use
//! the production parser, correlation and EOF gate without starting a child.
use super::*;

fn drained(state: &mut State, actions: &[u8], public: &[u8]) -> Batch {
    let mut batch = Batch::read(
        state,
        1,
        &mut Channel::new(actions),
        &mut Channel::new(public),
    );
    batch.finish(true, false, None);
    batch
}

fn incoming(slot: Slot) -> State {
    let mut state = awaiting_publication(slot);
    let b = state.owner();
    for line in ["registered", "multi ready", "incoming"] {
        state.legacy(b, 0, line).unwrap().unwrap();
    }
    state
}

#[test]
fn complete_terminal_precedes_eof_or_a_truncated_private_record() {
    for slot in Slot::ALL {
        for (actions, fault) in [
            (&b""[..], Fault::ChannelClosed),
            (&b"incomplete"[..], Fault::Truncated),
            (&b"invalid\n"[..], Fault::InvalidMessage),
        ] {
            let mut s = queued_dial(slot);
            let owner = s.owner();
            let batch = drained(&mut s, actions,
                b"out 3 ended busy\nout 4 ended declined\nout 4 ended remote\nincoming\nended busy\n");
            assert_eq!(batch.fault, Some(fault));
            assert!(matches!(batch.events.as_slice(), [Event {
                binding, serial: Some(4),
                kind: EventKind::Outgoing { dial: 4, event: CallEvent::Ended(reason) },
            }] if *binding == owner && reason == "declined"));
            assert_eq!(
                mm::transition(&batch.events[0].kind, mm::CallState::Dialing, false),
                Some(mm::Transition::Terminated(mm::Finish::Declined))
            );
            let mut mt = incoming(slot);
            let batch = drained(
                &mut mt,
                actions,
                b"ended remote\nincoming\nended declined\n",
            );
            assert!(matches!(batch.events.as_slice(), [Event {
                binding, serial: None, kind: EventKind::Ended(reason),
            }] if *binding == owner && reason == "remote"));
        }
    }
}

#[test]
fn revoked_batch_cannot_create_a_call_a_permit_or_a_fallback() {
    for slot in Slot::ALL {
        let mut s = awaiting_publication(slot);
        assert!(
            drained(&mut s, b"", b"registered\nincoming\nended remote\n")
                .events
                .is_empty()
        );
        let mut s = queued_dial(slot);
        assert!(drained(&mut s, b"", b"out 4 fallback not-registered\n")
            .events
            .is_empty());
        let mut s = queued_dial(slot);
        let b = s.owner();
        s.action(b, 0, &format!("{} 7 voice 1 dial 1 5555", slot.number()))
            .unwrap()
            .unwrap();
        s.observe(b, 5, 0, Observation::Inviting { dialog: 1 }, writer)
            .unwrap();
        let actions = format!("{} 7 permit 1\n", slot.number());
        let batch = drained(
            &mut s,
            actions.as_bytes(),
            b"out 4 active\nout 4 ended failed\n",
        );
        assert_eq!(batch.fault, Some(Fault::ChannelClosed));
        assert!(matches!(
            batch.events.as_slice(),
            [Event {
                kind: EventKind::Outgoing {
                    dial: 4,
                    event: CallEvent::Ended(_)
                },
                ..
            }]
        ));
    }
}

#[test]
fn established_group_receives_its_own_final_once_and_no_new_waiting_leg() {
    for slot in Slot::ALL {
        let mut s = first_leg(slot);
        s.send(s.owner(), 5, 0, Command::DropAll, writer).unwrap();
        let batch = drained(&mut s, b"", b"multi 2-51 waiting\nmulti 2-51 ended busy\nmulti 1-50 ended remote\nmulti done\nmulti done\n");
        assert!(matches!(
            batch.events.as_slice(),
            [
                Event {
                    serial: None,
                    kind: EventKind::Leg {
                        key: LegKey {
                            position: 1,
                            serial: 50
                        },
                        state: LegState::Ended,
                        ..
                    },
                    ..
                },
                Event {
                    serial: Some(5),
                    kind: EventKind::MultiDone,
                    ..
                }
            ]
        ));
    }
}

#[test]
fn stop_snapshot_neither_opens_a_new_owner_nor_resolves_an_unknown_write() {
    for slot in Slot::ALL {
        let mut s = incoming(slot);
        let b = s.owner();
        let snapshot = s.finals();
        s.interrupt(b).unwrap();
        s.retiring = snapshot;
        assert!(!s.ready() && !s.owns_voice());
        let other = Binding {
            generation: b.generation + 1,
            ..b
        };
        assert!(matches!(
            s.legacy(other, 1, "ended busy"),
            Err(Error::Stale)
        ));
        assert!(s.legacy(b, 1, "incoming").unwrap().is_none());
        assert!(s.legacy(b, 1, "ended remote").unwrap().is_some());
        assert!(s.legacy(b, 1, "ended busy").unwrap().is_none());
        assert!(s.send(b, 4, 1, Command::Answer, |_| panic!()).is_err());
        let mut s = queued_dial(slot);
        assert_eq!(
            s.send(b, 5, 0, Command::Hangup, |_| Ok(1)),
            Ok(Delivery::Unknown)
        );
        let held = s.uncertain_all().collect::<Vec<_>>();
        assert!(held.contains(&(b, 5)));
        assert!(drained(&mut s, b"", b"out 4 ended remote\n")
            .events
            .is_empty());
        assert_eq!(s.uncertain_all().collect::<Vec<_>>(), held);
    }
}

#[test]
fn terminal_ussi_stays_bound_to_the_original_token_and_serial() {
    for slot in Slot::ALL {
        let mut s = awaiting_publication(slot);
        let b = s.owner();
        s.legacy(b, 0, "registered").unwrap().unwrap();
        s.legacy(b, 0, "ussi ready 0000000000000001 online")
            .unwrap()
            .unwrap();
        s.send(
            b,
            4,
            0,
            Command::Ussi(UssiCommand::Start {
                cookie: 1,
                token: 2,
                deadline_ms: 100,
                text: "*0000000#",
            }),
            writer,
        )
        .unwrap();
        let batch = drained(&mut s, b"", b"ussi 0000000000000003 result -\nussi 0000000000000002 result -\nussi 0000000000000002 result -\n");
        assert!(matches!(batch.events.as_slice(), [Event {
            binding, serial: Some(4), kind: EventKind::Ussi(UssiEvent::Result { token: 2, .. })
        }] if *binding == b));
    }
}

#[test]
fn private_eof_during_a_partial_status_waits_for_public_readiness_or_truncation() {
    for slot in Slot::ALL {
        for complete in [true, false] {
            let mut s = incoming(slot);
            let mut private = Channel::new(&b""[..]);
            let (mut public, mut tx) = public_pipe();
            tx.write_all(b"ended decl").unwrap();
            let mut first = Batch::read(&mut s, 0, &mut private, &mut public);
            first.finish(true, false, None);
            assert!(first.more && first.events.is_empty());
            assert!(public.lines.is_partial() && !public.at_limit);
            assert_eq!(first.fault, Some(Fault::ChannelClosed));
            s.interrupt(s.owner()).unwrap();
            s.retiring = first.finals;
            let mut idle = Batch::read(&mut s, 1, &mut private, &mut public);
            idle.finish(false, false, first.fault);
            assert!(idle.more && idle.events.is_empty() && !public.at_limit);
            if complete {
                tx.write_all(b"ined\n").unwrap();
            }
            drop(tx);
            let mut last = Batch::read(&mut s, 2, &mut private, &mut public);
            last.finish(false, true, idle.fault);
            assert!(!last.more && !public.lines.is_partial());
            if complete {
                assert!(matches!(last.events.as_slice(), [Event {
                    kind: EventKind::Ended(detail), serial: None, binding
                }] if detail == "declined" && *binding == s.owner()));
                assert_eq!(last.fault, Some(Fault::ChannelClosed));
            } else {
                assert!(last.events.is_empty());
                assert_eq!(last.fault, Some(Fault::Truncated));
            }
        }
    }
}

#[test]
fn final_split_after_four_reads_uses_the_next_turn_without_reopening_commands() {
    struct Fragments(&'static [u8]);
    impl Read for Fragments {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let len = buf.len().min(4);
            self.0.read(&mut buf[..len])
        }
    }
    for slot in Slot::ALL {
        let mut s = queued_dial(slot);
        let b = s.owner();
        let mut public = Channel::new(Fragments(b"out 4 ended declined\n"));
        let mut private = Channel::new(&b""[..]);
        let mut first = Batch::read(&mut s, 0, &mut private, &mut public);
        first.finish(true, false, None);
        assert!(first.more && first.events.is_empty());
        assert!(public.lines.is_partial());
        s.interrupt(b).unwrap();
        s.retiring = first.finals;
        assert!(s.send(b, 5, 1, Command::Hangup, |_| panic!()).is_err());
        let mut last = Batch::read(&mut s, 1, &mut private, &mut public);
        last.finish(false, true, first.fault);
        assert!(!last.more);
        assert_eq!(last.fault, Some(Fault::ChannelClosed));
        assert!(matches!(last.events.as_slice(), [Event {
            binding, serial: Some(4), kind: EventKind::Outgoing {
                dial: 4, event: CallEvent::Ended(reason)
            }
        }] if *binding == b && reason == "declined"));
    }
}
