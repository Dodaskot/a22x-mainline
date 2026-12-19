//! Feed synthetic inventory, clock and completion events to the owner's
//! actual dispatch decisions, binding checks, queue and public D-Bus replies.
//! No control request or signal is sent to a bus.
use super::*;
#[path = "transport.rs"]
mod transport;
use transport::Port;
#[path = "projection.rs"]
mod projection;
const RADIO: &str = "/line";
const OTHER: &str = "/org/freedesktop/ModemManager1/Call/77";

fn project(calls: &mut Calls, key: Binding, path: &str, code: i32) {
    let Some(state) = state(i64::from(code)).unwrap() else {
        return;
    };
    calls.items.insert(
        path.to_owned().into(),
        Call {
            path: if path == SOURCE {
                PUBLIC.into()
            } else {
                "/line/voicecall4_3".into()
            },
            radio: RADIO.into(),
            key,
            fields: projection::initial(state, code),
            submitted: false,
            operation_pending: false,
            release_sent: false,
            release_accepted: false,
        },
    );
}

fn status(mut response: Message, dial: bool) -> String {
    assert_eq!(response.get_reply_serial(), Some(18));
    assert_eq!(response.destination().as_deref(), Some(CLIENT));
    match response.msg_type() {
        MessageType::MethodReturn => {
            if dial {
                assert_eq!(response.read1::<ObjectPath>().unwrap(), PUBLIC);
            } else {
                assert_eq!(response.iter_init().arg_type(), ArgType::Invalid);
            }
            "ok".to_owned()
        }
        MessageType::Error => response
            .as_result()
            .unwrap_err()
            .name()
            .unwrap()
            .strip_prefix("org.ofono.Error.")
            .unwrap()
            .to_owned(),
        _ => panic!("expected a directed method result"),
    }
}

fn prepare(
    case: Case,
    request: &Message,
    key: Binding,
    calls: &mut Calls,
    queue: &Queue,
) -> ActionResult<Option<(Step, &'static str)>> {
    if matches!(case.method, "CreateCall" | "Start") {
        let mut io = Port::new(key, calls, queue);
        let (step, serial) = io.dial(request, key)?;
        assert_eq!((serial, io.sent), (91, [1, 0]));
        return Ok(Some((step, "CreateCall")));
    }
    if case.event != "empty" {
        project(calls, key, SOURCE, case.initial());
    }
    if case.event == "many" {
        project(calls, key, OTHER, 5);
    }
    let mut io = Port::new(key, calls, queue);
    io.inventory_for(case);
    let Some((step, serial)) = io.begin_control(request, key)? else {
        assert!(io.issued.is_none());
        return Ok(None);
    };
    assert_eq!(serial, 91);
    Ok(Some((step, io.issued.unwrap())))
}

fn frame(serial: u32, create: bool, rejected: bool) -> Message {
    if !create || rejected {
        return response(
            OWNER,
            serial,
            rejected.then_some("org.freedesktop.ModemManager1.Error.Core.Failed"),
        );
    }
    let mut call = Message::new_method_call(OWNER, ROOT, EXT, "Invoke").unwrap();
    call.set_serial(serial);
    let mut answer = call
        .method_return()
        .append1(vec![value(ObjectPath::from(SOURCE))]);
    answer.set_sender(Some(OWNER.into()));
    answer
}

fn evaluate(
    job: &Job,
    answer: &Message,
    now: Instant,
    calls: &mut Calls,
    queue: &Queue,
    case: Case,
) -> ActionResult<Outcome> {
    let ticket = &job.ticket;
    let k = ticket.key;
    ticket.validate(
        !matches!(case.event, "lost-while-reading" | "replaced-while-reading"),
        answer,
        now,
    )?;
    match &job.step {
        Step::Create(before) => {
            let mut io = Port::new(k, calls, queue);
            io.created(case.initial());
            let result = io.created_call(ticket, before, answer);
            assert_eq!(
                io.sent,
                [
                    0,
                    u8::from(matches!(result, Ok(Outcome::AwaitStart(_, 92))))
                ]
            );
            result
        }
        _ if !gate::empty_reply(answer) => Err(unavailable()),
        Step::Start(source) => {
            if !matches!(case.event, "gone" | "unconfirmed") {
                project(calls, k, SOURCE, 1);
            }
            Ok(Outcome::Answer(Some(
                calls.outgoing(ticket, source)?.clone(),
            )))
        }
        Step::Control {
            source,
            member,
            public,
            ..
        } => {
            calls.acknowledge(ticket, source, public, *member == "Hangup")?;
            let visible = calls.items.get(source).map(|call| &call.path);
            if !same_target(
                public,
                visible,
                *member == "Hangup",
                || calls.items[source].key == k,
                || job.ended,
            ) {
                return Err(unavailable());
            }
            Ok(Outcome::Answer(None))
        }
    }
}

pub(super) fn run(case: Case) -> (u64, String, String) {
    let slot = Slot::try_from(case.slot).unwrap();
    let k = key(slot);
    let dial = matches!(case.method, "CreateCall" | "Start");
    let call = matches!(case.method, "GetProperties" | "Answer" | "Hangup");
    let iface = if call { OF_CALL } else { OF_VOICE };
    let member = if dial { "Dial" } else { case.method };
    let mut request =
        Message::new_method_call(OFONO, if call { PUBLIC } else { RADIO }, iface, member).unwrap();
    if dial {
        request = request.append2("00001", "default");
    }
    request.set_serial(18);
    request.set_sender(Some(CLIENT.into()));
    validate_with(&request, iface, member, methods).unwrap();
    let mut calls = Calls::default();
    if member == "GetProperties" {
        assert!(!handles(&request));
        project(&mut calls, k, SOURCE, case.initial());
        assert!(calls.contains(k, PUBLIC));
        let returned = calls.get_properties(k, &request).unwrap();
        assert_eq!(returned.destination().as_deref(), Some(CLIENT));
        assert_eq!(returned.get_reply_serial(), Some(18));
        let read: Props = returned.read1().unwrap();
        projection::check_fields(
            &read,
            case.event,
            "00001",
            false,
            false,
            case.initial() == 4,
        );
        return (
            0,
            "-".to_owned(),
            read["State"].0.as_str().unwrap().to_owned(),
        );
    }
    assert!(handles(&request));
    let mut q = Queue::default();
    let (step, first) = match prepare(case, &request, k, &mut calls, &q) {
        Ok(Some(pair)) => pair,
        Ok(None) => return (0, "-".to_owned(), status(request.method_return(), false)),
        Err(e) => return (0, "-".to_owned(), status(e.to_message(&request), false)),
    };
    let mut actions = first.to_string();
    let mut start = Instant::now();
    let limit = action_limit();
    let mut ticket = Ticket::new(&request, k, "/modem".into(), 91);
    ticket.radio = RADIO.into();
    ticket.deadline = start + limit;
    q.job = Some(Job {
        ticket,
        step,
        ended: false,
    });
    let mut serial = 91;
    let reply = loop {
        let create = matches!(q.job.as_ref().unwrap().step, Step::Create(_));
        let selected = case.method
            == if create {
                "CreateCall"
            } else if dial {
                "Start"
            } else {
                case.method
            };
        let now = if selected {
            start + Duration::from_millis(case.ms)
        } else {
            start
        };
        let message = frame(
            serial,
            create,
            selected && matches!(case.event, "reject" | "lost_error"),
        );
        assert_eq!(q.wait(start), limit);
        assert!(q.available().is_err());
        assert!(q
            .take(OWNER, &response(REPLACEMENT, serial, None))
            .is_none());
        if let Some(timeout) = q.expire(now) {
            assert!(q.take(OWNER, &message).is_none());
            if dial {
                assert!(q.check_dial().is_err());
            }
            break timeout;
        }
        if selected {
            match case.event {
                "lost" | "lost_error" => break q.lost().unwrap(),
                "replacement" => {
                    assert!(q
                        .withdraw(Binding {
                            slot,
                            generation: k.generation + 1
                        })
                        .is_none());
                    break q.withdraw(k).unwrap();
                }
                "gone" | "ended" if !create => {
                    calls.items.remove(&ObjectPath::from(SOURCE));
                    if case.event == "ended" {
                        q.settled(k, &SOURCE.into());
                    }
                }
                _ => (),
            }
        }
        let job = q.take(OWNER, &message).unwrap();
        let result = evaluate(&job, &message, now, &mut calls, &q, case);
        if let Some(reply) = q.finish(job, &message, result, now) {
            break reply;
        }
        assert!(create && serial == 91);
        assert!(matches!(q.job.as_ref().unwrap().step, Step::Start(_)));
        assert!(q.take(OWNER, &message).is_none());
        actions.push_str("+Start");
        start = now;
        serial = 92;
    };
    assert!(q.job.is_none());
    assert!(q.take(OWNER, &frame(serial, false, false)).is_none());
    assert!(q.take(OWNER, &frame(serial, false, true)).is_none());
    assert!(q.expire(start + limit).is_none());
    assert!(q.lost().is_none());
    if case.event == "unconfirmed" {
        assert!(q.check_dial().is_err());
    }
    if matches!(case.method, "Hangup" | "HangupAll") {
        // D18 set local as soon as the user requested release. Exercise
        // the stricter owner outcome even when a rejected or timed out
        // request is followed by an otherwise plausible termination.
        if matches!(case.event, "gone" | "ended") {
            assert!(calls.items.is_empty());
        } else {
            let call = &calls.items[&ObjectPath::from(SOURCE)];
            let accepted = case.event == "return" && case.ms < 120_000;
            assert!(call.release_sent);
            assert_eq!(call.release_accepted, accepted);
            let ended = Props::from([
                ("State".into(), value(7i32)),
                ("StateReason".into(), value(4i32)),
            ]);
            let reason = call.disconnect(Some((k, false)), &ended, || {
                q.awaiting_release(k, &SOURCE.into(), &PUBLIC.into())
            });
            assert_eq!(matches!(reason, Disconnect::Local(_)), accepted);
        }
    }
    (limit.as_millis() as u64, actions, status(reply, dial))
}
