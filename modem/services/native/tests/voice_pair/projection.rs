//! The pinned TSV covers State. The other fields follow OfCall.props
//! (D18 lines 988-1001) with the same synthetic clock and child as d18.rs.
//! DisconnectReason deliberately requires more than the legacy local flag.
use super::*;
const STAMP: &str = "2000-01-01T00:00:00+0000";

fn properties(number: &str, direction: i32, multi: bool) -> Props {
    Props::from([
        ("Number".into(), value(number.to_owned())),
        ("Direction".into(), value(direction)),
        ("Multiparty".into(), value(multi)),
    ])
}

pub(super) fn initial(state: &'static str, code: i32) -> Fields {
    let direction = if matches!(code, 3 | 6) { 1 } else { 2 };
    Fields::observed(
        &properties("00001", direction, false),
        state,
        &[],
        None,
        || Some(STAMP.into()),
    )
    .unwrap()
}

pub(super) fn check_fields(
    props: &Props,
    state: &str,
    caller: &str,
    multi: bool,
    emergency: bool,
    started: bool,
) {
    assert_eq!(props.len(), 5 + usize::from(started));
    for (field, text) in [
        ("State", state),
        ("Name", ""),
        ("LineIdentification", caller),
    ] {
        assert_eq!(
            props[field]
                .0
                .as_any()
                .downcast_ref::<String>()
                .map(String::as_str),
            Some(text)
        );
    }
    for (field, flag) in [("Emergency", emergency), ("Multiparty", multi)] {
        assert_eq!(props[field].0.as_any().downcast_ref::<bool>(), Some(&flag));
    }
    assert_eq!(
        props.get("StartTime").map(|v| v.0.as_str().unwrap()),
        started.then_some(STAMP)
    );
}

#[test]
fn direction_late_number_and_first_active_timestamp_are_bound_to_this_call() {
    for slot in Slot::ALL {
        let k = key(slot);
        let mut calls = Calls::default();
        project(&mut calls, k, SOURCE, 3);
        let mut starts = 0;
        for (number, direction, state, multi, emergency, started) in [
            ("", 1, "incoming", false, false, false),
            ("00001", 1, "incoming", false, false, false),
            ("00001", 2, "active", true, true, true),
            ("00001", 1, "active", true, false, true),
            ("", 2, "held", false, false, true),
            ("00002", 2, "active", false, false, true),
        ] {
            let call = calls.items.get_mut(&ObjectPath::from(SOURCE)).unwrap();
            call.fields = Fields::observed(
                &properties(number, direction, multi),
                state,
                &["00001".into()],
                Some(&call.fields),
                || {
                    starts += 1;
                    Some(STAMP.into())
                },
            )
            .unwrap();
            check_fields(
                &calls.properties(k, PUBLIC).unwrap(),
                state,
                number,
                multi,
                emergency,
                started,
            );
            assert_eq!(starts, usize::from(started));
            assert!(calls
                .properties(
                    Binding {
                        generation: k.generation + 1,
                        ..k
                    },
                    PUBLIC
                )
                .is_err());
        }
        for bad in ["bad\n", &"0".repeat(257)] {
            assert!(
                Fields::observed(&properties(bad, 2, false), "active", &[], None, || panic!())
                    .is_err()
            );
        }
    }
}

#[test]
fn hangup_all_only_marks_the_exact_accepted_and_terminated_target_local() {
    let ended = Props::from([
        ("State".into(), value(7i32)),
        ("StateReason".into(), value(4i32)),
    ]);
    for slot in Slot::ALL {
        let k = key(slot);
        let other = Binding {
            generation: k.generation + 1,
            ..k
        };
        let mut calls = Calls::default();
        let mut q = Queue::default();
        let mut request = Message::new_method_call(OFONO, RADIO, OF_VOICE, "HangupAll").unwrap();
        request.set_serial(18);
        request.set_sender(Some(CLIENT.into()));
        project(&mut calls, k, SOURCE, 4);
        project(&mut calls, k, OTHER, 5);
        assert!(q.hangup_all_target(&calls, k).is_err());
        assert!(calls.items.values().all(|c| !c.release_sent));
        calls.items.remove(&ObjectPath::from(OTHER));
        let (source, method) = q.hangup_all_target(&calls, k).unwrap().unwrap();
        assert_eq!(method, "Hangup");
        let public: ObjectPath = PUBLIC.into();
        let now = Instant::now();
        let ticket = Ticket::new(&request, k, "/modem".into(), 91);
        assert!(calls.acknowledge(&ticket, &source, &public, true).is_err());
        let step = calls.arm_control(&source, k, method, false).unwrap();
        assert!(calls.arm_control(&source, k, method, false).is_err());
        q.job = Some(Job {
            ticket,
            step,
            ended: false,
        });
        let waiting = calls.items[&source].disconnect(Some((k, false)), &ended, || {
            q.awaiting_release(k, &source, &public)
        });
        assert!(matches!(waiting, Disconnect::AwaitAck));
        let receipt = frame(91, false, false);
        let job = q.take(OWNER, &receipt).unwrap();
        assert!(calls
            .acknowledge(&job.ticket, &source, &"/other".into(), true)
            .is_err());
        assert!(!calls.items[&source].release_accepted);
        let case = Case {
            slot: slot.number(),
            method: "HangupAll",
            event: "return",
            ms: 0,
        };
        let outcome = evaluate(&job, &receipt, now, &mut calls, &q, case);
        assert_eq!(
            status(q.finish(job, &receipt, outcome, now).unwrap(), false),
            "ok"
        );
        let call = &calls.items[&source];
        let Disconnect::Local(signal) = call.disconnect(Some((k, false)), &ended, || panic!())
        else {
            panic!()
        };
        assert_eq!(signal.member().as_deref(), Some("DisconnectReason"));
        assert_eq!(signal.path().as_deref(), Some(PUBLIC));
        assert_eq!(signal.read1::<String>().unwrap(), "local");
        for binding in [None, Some((other, false))] {
            assert!(matches!(
                call.disconnect(binding, &ended, || panic!()),
                Disconnect::Unknown
            ));
        }
        for (state, reason) in [(4i32, 4i32), (7, 5), (7, 6)] {
            let p = Props::from([
                ("State".into(), value(state)),
                ("StateReason".into(), value(reason)),
            ]);
            assert!(matches!(
                call.disconnect(Some((k, false)), &p, || panic!()),
                Disconnect::Unknown
            ));
        }
    }
}

#[test]
fn terminal_event_before_or_after_receipt_emits_the_bound_sequence_once() {
    let ended = Props::from([
        ("State".into(), value(7i32)),
        ("StateReason".into(), value(4i32)),
    ]);
    let source = ObjectPath::from(SOURCE);
    for slot in Slot::ALL {
        let k = key(slot);
        for method in ["Hangup", "HangupAll"] {
            for first in [false, true] {
                for event in ["return", "reject", "timeout", "lost"] {
                    let mut q = Queue::default();
                    let mut calls = Calls::default();
                    let (path, iface) = if method == "Hangup" {
                        (PUBLIC, OF_CALL)
                    } else {
                        (RADIO, OF_VOICE)
                    };
                    let mut req = Message::new_method_call(OFONO, path, iface, method).unwrap();
                    req.set_serial(18);
                    req.set_sender(Some(CLIENT.into()));
                    let case = Case {
                        slot: slot.number(),
                        method,
                        event,
                        ms: 0,
                    };
                    let (step, action) = prepare(case, &req, k, &mut calls, &q).unwrap().unwrap();
                    assert_eq!(action, "Hangup");
                    let mut ticket = Ticket::new(&req, k, "/modem".into(), 91);
                    ticket.radio = RADIO.into();
                    let limit = ticket.deadline;
                    q.job = Some(Job {
                        ticket,
                        step,
                        ended: false,
                    });
                    let old = Binding {
                        generation: k.generation - 1,
                        ..k
                    };
                    assert_eq!(
                        calls
                            .terminated(
                                &mut q,
                                &source,
                                old,
                                Some((old, false)),
                                &ended,
                                |_| panic!("retired another generation")
                            )
                            .unwrap(),
                        None
                    );
                    assert!(!q.job.as_ref().unwrap().ended);
                    let observe = |calls: &mut Calls, q: &mut Queue, signals: &mut Vec<Message>| {
                        calls
                            .terminated(q, &source, k, Some((k, false)), &ended, |m| {
                                signals.push(m);
                                Ok(())
                            })
                            .unwrap()
                    };
                    let mut signals = vec![];
                    if first {
                        assert_eq!(observe(&mut calls, &mut q, &mut signals), None);
                        assert!(signals.is_empty());
                        assert!(calls.contains(k, PUBLIC));
                    }
                    let reply = match event {
                        "timeout" => q.expire(limit).unwrap(),
                        "lost" => q.lost().unwrap(),
                        _ => {
                            let receipt = frame(91, false, event == "reject");
                            let job = q.take(OWNER, &receipt).unwrap();
                            let now = limit - Duration::from_millis(1);
                            let result = evaluate(&job, &receipt, now, &mut calls, &q, case);
                            q.finish(job, &receipt, result, now).unwrap()
                        }
                    };
                    let local = event == "return";
                    assert_eq!(status(reply, false) == "ok", local);
                    assert!(q.take(OWNER, &frame(91, false, false)).is_none());
                    assert_eq!(observe(&mut calls, &mut q, &mut signals), Some(k));
                    assert_eq!(observe(&mut calls, &mut q, &mut signals), None);
                    assert!(calls.properties(k, PUBLIC).is_err());
                    assert_eq!(signals.len(), 2 + usize::from(local));
                    let mut events = signals.iter();
                    if local {
                        let reason = events.next().unwrap();
                        assert_eq!(reason.path().as_deref(), Some(PUBLIC));
                        assert_eq!(reason.member().as_deref(), Some("DisconnectReason"));
                        assert_eq!(reason.read1::<String>().unwrap(), "local");
                    }
                    let property = events.next().unwrap();
                    assert_eq!(property.path().as_deref(), Some(PUBLIC));
                    assert_eq!(property.member().as_deref(), Some("PropertyChanged"));
                    let (name, value) = property
                        .read2::<String, dbus::arg::Variant<String>>()
                        .unwrap();
                    assert_eq!((name.as_str(), value.0.as_str()), ("State", "disconnected"));
                    let removed = events.next().unwrap();
                    assert_eq!(removed.path().as_deref(), Some(RADIO));
                    assert_eq!(removed.member().as_deref(), Some("CallRemoved"));
                    assert_eq!(removed.read1::<ObjectPath>().unwrap(), PUBLIC);
                }
            }
        }
    }
}
