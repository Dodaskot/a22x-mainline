//! Synthetic headers and readback only. No bus or transport is opened.
use super::*;

const OWNER: &str = ":1.31";
const CLIENT: &str = ":1.32";
const MODEM: &str = "/modem";
const LINE: &str = "/line";
const SOURCE: &str = "/org/freedesktop/ModemManager1/Call/21";
const PUBLIC: &str = "/line/voicecall1_1";

#[test]
fn empty_hangup_all_requires_a_stable_line_without_unpublished_calls() {
    let other = ObjectPath::from("/other");
    let path = ObjectPath::from(SOURCE);
    for slot in Slot::ALL {
        let key = Binding {
            slot,
            generation: 3,
        };
        let queue = Queue::default();
        let calls = Calls::default();
        assert!(queue.hangup_all_target(&calls, key).unwrap().is_none());
        for state in [None, Some(0), Some(3), Some(4), Some(6), Some(7), Some(8)] {
            for change in ["none", "withdrawn", "new-modem"] {
                let mut checks = 0;
                let mut reads = 0;
                let result = confirm_empty_hangup(
                    key,
                    |k| {
                        assert_eq!(k, key);
                        checks += 1;
                        match (checks, change) {
                            (2, "withdrawn") => Err(unavailable()),
                            (2, "new-modem") => Ok(other.clone()),
                            _ => Ok(MODEM.into()),
                        }
                    },
                    |modem| {
                        assert_eq!(modem, MODEM, "only list the requested SIM");
                        Ok(state.map(|_| path.clone()).into_iter().collect())
                    },
                    |p| {
                        assert_eq!(p, &path, "must not read the other SIM's call");
                        reads += 1;
                        Ok(state.unwrap())
                    },
                );
                assert_eq!(
                    reads,
                    i32::from(state.is_some()) + i32::from(state == Some(7))
                );
                assert_eq!(checks, if state == Some(8) { 1 } else { 2 });
                match (change, state) {
                    ("none", None | Some(7)) => result.unwrap(),
                    ("none", Some(0..=6)) => {
                        assert!(result.unwrap_err().errorname().ends_with(".InProgress"))
                    }
                    _ => assert!(result.unwrap_err().errorname().ends_with(".NotAvailable")),
                }
            }
        }
        let mut lists = 0;
        let late = confirm_empty_hangup(
            key,
            |_| Ok(MODEM.into()),
            |_| {
                lists += 1;
                Ok(if lists == 1 {
                    vec![]
                } else {
                    vec![path.clone()]
                })
            },
            |_| Ok(3),
        );
        assert_eq!(lists, 2);
        assert!(late.unwrap_err().errorname().ends_with(".InProgress"));
        let mut failed = 0;
        let error = confirm_empty_hangup(
            key,
            |_| Ok(MODEM.into()),
            |_| {
                failed += 1;
                Err(unavailable())
            },
            |_| panic!("failed inventory has no child"),
        );
        assert_eq!(failed, 1);
        assert!(error.unwrap_err().errorname().ends_with(".NotAvailable"));
        for unknown in [None, Some(path.clone())] {
            let queue = Queue {
                uncertain: Some((key, unknown)),
                ..Queue::default()
            };
            assert!(queue.hangup_all_target(&calls, key).is_err());
            assert!(queue.uncertain.is_some());
        }
    }
}

fn visible(key: Binding) -> Call {
    Call {
        key,
        path: PUBLIC.into(),
        radio: LINE.into(),
        fields: Fields {
            state: "active",
            caller: String::new(),
            multiparty: false,
            emergency: false,
            start_time: None,
        },
        submitted: false,
        operation_pending: false,
        release_sent: false,
        release_accepted: false,
    }
}

fn release(key: Binding, all: bool) -> (Calls, Queue, Message) {
    pending_control(key, if all { "HangupAll" } else { "Hangup" })
}

fn pending_control(key: Binding, method: &'static str) -> (Calls, Queue, Message) {
    let mut calls = Calls::default();
    let mut queue = Queue::default();
    let mut call = visible(key);
    if method == "Answer" {
        call.fields.state = "incoming";
    }
    calls.items.insert(SOURCE.into(), call);
    let (path, interface, target) = if method == "HangupAll" {
        (
            LINE,
            OF_VOICE,
            queue.hangup_all_target(&calls, key).unwrap().unwrap(),
        )
    } else {
        (
            PUBLIC,
            OF_CALL,
            queue.control_target(&calls, key, PUBLIC, method).unwrap(),
        )
    };
    let mut request = Message::new_method_call(OFONO, path, interface, method).unwrap();
    request.set_serial(18);
    request.set_sender(Some(CLIENT.into()));
    let step = calls.arm_control(&target.0, key, target.1, false).unwrap();
    let mut ticket = Ticket::new(&request, key, MODEM.into(), 91);
    ticket.radio = LINE.into();
    queue.job = Some(Job {
        ticket,
        step,
        ended: false,
    });
    let mut invoke = Message::new_method_call(OWNER, ROOT, EXT, "Invoke").unwrap();
    invoke.set_serial(91);
    let mut reply = if gate::Policy::TEST {
        invoke.method_return()
    } else {
        invoke.method_return().append1(Vec::<Value>::new())
    };
    reply.set_sender(Some(OWNER.into()));
    (calls, queue, reply)
}

#[test]
fn pending_control_never_transfers_to_a_later_mt_or_replacement_sim() {
    let source = ObjectPath::from(SOURCE);
    let mt = ObjectPath::from("/org/freedesktop/ModemManager1/Call/22");
    for slot in Slot::ALL {
        let key = Binding {
            slot,
            generation: 3,
        };
        let replacement = Binding {
            slot,
            generation: 4,
        };
        for method in ["Answer", "Hangup", "HangupAll"] {
            for replaced in [false, true] {
                let (mut calls, mut queue, reply) = pending_control(key, method);
                let mut incoming = visible(if replaced { replacement } else { key });
                incoming.path = "/line/voicecall1_2".into();
                incoming.fields.state = "incoming";
                calls.items.insert(mt.clone(), incoming);
                assert!(queue.withdraw(replacement).is_none());
                assert!(queue.hangup_all_target(&calls, key).is_err());
                let response = if replaced {
                    let error = queue.withdraw(key).unwrap();
                    assert!(queue.withdraw(key).is_none());
                    error
                } else {
                    let job = queue.take(OWNER, &reply).unwrap();
                    let at = job.ticket.deadline - Duration::from_millis(1);
                    job.ticket.validate(true, &reply, at).unwrap();
                    let releasing = method != "Answer";
                    assert!(calls
                        .control_present(&job.ticket, &source, &PUBLIC.into(), releasing)
                        .unwrap());
                    let mut result = Ok(Outcome::Answer(None));
                    calls
                        .finish_release(&job, &mut result, at, false, |_| panic!())
                        .unwrap();
                    assert_eq!(calls.items[&source].release_accepted, releasing);
                    queue.finish(job, &reply, result, at).unwrap()
                };
                assert_eq!(response.get_reply_serial(), Some(18));
                assert_eq!(response.destination().as_deref(), Some(CLIENT));
                assert_eq!(response.msg_type() == MessageType::Error, replaced);
                if replaced {
                    let mut response = response;
                    assert_eq!(
                        response.as_result().unwrap_err().name(),
                        Some("org.ofono.Error.NotAvailable")
                    );
                }
                assert!(queue.take(OWNER, &reply).is_none());
                let later = &calls.items[&mt];
                assert_eq!(later.fields.state, "incoming");
                assert!(!later.submitted && !later.release_sent && !later.release_accepted);
            }
        }
    }
}

fn terminal() -> Props {
    Props::from([
        ("State".into(), value(7i32)),
        ("StateReason".into(), value(4i32)),
    ])
}

#[test]
fn release_ack_before_readback_is_not_a_final_local_reason() {
    let source = ObjectPath::from(SOURCE);
    for slot in Slot::ALL {
        let key = Binding {
            slot,
            generation: 3,
        };
        for all in [false, true] {
            for during in [false, true] {
                for case in ["accepted", "owner-lost", "deadline"] {
                    let (mut calls, mut queue, reply) = release(key, all);
                    let job = queue.take(OWNER, &reply).unwrap();
                    let limit = job.ticket.deadline;
                    let early = limit - Duration::from_millis(1);
                    job.ticket.validate(true, &reply, early).unwrap();
                    assert!(gate::empty_reply(&reply));
                    assert!(calls
                        .control_present(&job.ticket, &source, &PUBLIC.into(), true)
                        .unwrap());
                    let held = during
                        && calls.hold_release(
                            &mut queue,
                            &source,
                            key,
                            Some((key, false)),
                            &terminal(),
                        );
                    assert_eq!(held, during);
                    assert!(!calls.items[&source].release_accepted);
                    let at = if case == "deadline" { limit } else { early };
                    let mut result = if case == "owner-lost" {
                        Err(unavailable())
                    } else {
                        Ok(Outcome::Answer(None))
                    };
                    let mut signals = vec![];
                    let mut emit = |m| {
                        signals.push(m);
                        Ok(())
                    };
                    let removed = calls
                        .finish_release(&job, &mut result, at, held, &mut emit)
                        .unwrap();
                    assert_eq!(removed, during.then_some(key));
                    let response = queue.finish(job, &reply, result, at).unwrap();
                    let accepted = case == "accepted";
                    assert_eq!(response.get_reply_serial(), Some(18));
                    assert_eq!(response.destination().as_deref(), Some(CLIENT));
                    assert_eq!(response.msg_type() == MessageType::MethodReturn, accepted);
                    assert!(queue.take(OWNER, &reply).is_none());
                    if !during {
                        assert_eq!(calls.items[&source].release_accepted, accepted);
                        assert!(calls.arm_control(&source, key, "Hangup", true).is_err());
                        assert_eq!(
                            calls
                                .terminated(
                                    &mut queue,
                                    &source,
                                    key,
                                    Some((key, false)),
                                    &terminal(),
                                    &mut emit
                                )
                                .unwrap(),
                            Some(key)
                        );
                    }
                    assert!(calls.items.is_empty());
                    assert_eq!(signals.len(), 2 + usize::from(accepted));
                    let mut iter = signals.iter();
                    if accepted {
                        let event = iter.next().unwrap();
                        assert_eq!(event.path().as_deref(), Some(PUBLIC));
                        assert_eq!(event.member().as_deref(), Some("DisconnectReason"));
                        assert_eq!(event.read1::<String>().unwrap(), "local");
                    }
                    assert_eq!(
                        iter.next().unwrap().member().as_deref(),
                        Some("PropertyChanged")
                    );
                    assert_eq!(
                        iter.next().unwrap().member().as_deref(),
                        Some("CallRemoved")
                    );
                }
            }
        }
    }
}

#[test]
fn release_readback_cannot_retire_a_reused_public_or_mm_path() {
    let source = ObjectPath::from(SOURCE);
    for slot in Slot::ALL {
        let key = Binding {
            slot,
            generation: 3,
        };
        for all in [false, true] {
            let (mut calls, mut queue, reply) = release(key, all);
            let job = queue.take(OWNER, &reply).unwrap();
            let stale = Binding {
                generation: 2,
                ..key
            };
            queue.uncertain = Some((key, Some(source.clone())));
            assert!(!calls.hold_release(
                &mut queue,
                &source,
                key,
                Some((stale, false)),
                &terminal()
            ));
            assert!(queue.uncertain.is_some());
            assert!(calls.hold_release(&mut queue, &source, key, Some((key, false)), &terminal()));
            assert!(queue.uncertain.is_none());
            let replacement = calls.items.get_mut(&source).unwrap();
            replacement.path = "/line/voicecall1_2".into();
            let mut result = Ok(Outcome::Answer(None));
            let at = job.ticket.deadline - Duration::from_millis(1);
            assert_eq!(
                calls
                    .finish_release(&job, &mut result, at, true, |_| panic!())
                    .unwrap(),
                None
            );
            assert!(result.is_err());
            assert!(!calls.items[&source].release_accepted);
            assert_eq!(
                queue.finish(job, &reply, result, at).unwrap().msg_type(),
                MessageType::Error
            );
        }
    }
}
