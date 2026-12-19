//! Synthetic D-Bus headers and a monotonic timeline only. No connection,
//! request contents, user profiles, calls, transport or real clock sleeps.
use super::*;
owner_deadlines! {
    #[path = "../../../tests/voice_pair/compare.rs"]
    mod d18_pair;
}
const CLIENT: &str = ":1.31";
const OWNER: &str = ":1.42";
const REPLACEMENT: &str = ":1.72";
const SOURCE: &str = "/org/freedesktop/ModemManager1/Call/55";
const PUBLIC: &str = "/line/voicecall4_2";

fn key(slot: Slot) -> Binding {
    Binding {
        slot,
        generation: 40 + u64::from(slot.number()),
    }
}

fn queued(slot: Slot, step: Step, now: Instant) -> Queue {
    let mut request = Message::new_method_call(OFONO, "/line", OF_VOICE, "Dial").unwrap();
    request.set_sender(Some(CLIENT.into()));
    request.set_serial(18);
    let mut ticket = Ticket::new(&request, key(slot), "/modem".into(), 91);
    ticket.deadline = now + action_limit();
    Queue {
        job: Some(Job {
            ticket,
            step,
            ended: false,
        }),
        ..Default::default()
    }
}

fn response(from: &str, serial: u32, error: Option<&'static str>) -> Message {
    let mut call = Message::new_method_call(OWNER, ROOT, EXT, "Invoke").unwrap();
    call.set_serial(serial);
    let mut message = match error {
        Some(code) => MethodErr::from((code, "synthetic")).to_message(&call),
        None if gate::Policy::TEST => call.method_return(),
        None => call.method_return().append1(Vec::<Value>::new()),
    };
    message.set_sender(Some(from.into()));
    message
}

fn failure(mut reply: Message, expected: &str) {
    assert_eq!(reply.destination().as_deref(), Some(CLIENT));
    assert_eq!(reply.get_reply_serial(), Some(18));
    assert_eq!(reply.as_result().unwrap_err().name(), Some(expected));
}

fn created_reply(draft: ObjectPath) -> Message {
    let mut create = Message::new_method_call(OWNER, ROOT, EXT, "Invoke").unwrap();
    create.set_serial(91);
    let mut created = if gate::Policy::TEST {
        create.method_return().append1(draft)
    } else {
        create.method_return().append1(vec![value(draft)])
    };
    created.set_sender(Some(OWNER.into()));
    created
}

#[test]
fn create_and_start_have_independent_long_deadlines_and_one_addressed_result() {
    let now = Instant::now();
    let long = Duration::from_secs(if gate::Policy::TEST { 31 } else { 120 });
    for slot in Slot::ALL {
        let mut queue = queued(slot, Step::Create(BTreeSet::new()), now);
        assert_eq!(queue.wait(now), long);
        assert!(queue.check_dial().is_err());
        let started = now + long - Duration::from_secs(1);
        assert!(queue.expire(started).is_none());
        assert!(queue
            .take(OWNER, &response(REPLACEMENT, 91, None))
            .is_none());
        assert!(queue.take(OWNER, &response(OWNER, 90, None)).is_none());
        let draft: ObjectPath = SOURCE.into();
        let created = created_reply(draft.clone());
        let job = queue.take(OWNER, &created).unwrap();
        assert_eq!(job.ticket.caller().as_deref(), Some(CLIENT));
        job.ticket.validate(true, &created, started).unwrap();
        assert_eq!(gate::draft_reply(&created), Some(draft.clone()));
        assert!(queue
            .finish(job, &created, Ok(Outcome::AwaitStart(draft, 95)), started)
            .is_none());
        assert_eq!(queue.wait(started), long);
        assert!(queue.take(OWNER, &created).is_none());
        assert!(queue
            .take(OWNER, &response(REPLACEMENT, 95, None))
            .is_none());
        let returned = started + long - Duration::from_millis(1);
        assert!(queue.expire(returned).is_none());
        let ack = response(OWNER, 95, None);
        let job = queue.take(OWNER, &ack).unwrap();
        assert_eq!(job.step.target().unwrap(), SOURCE);
        job.ticket.validate(true, &ack, returned).unwrap();
        assert!(gate::empty_reply(&ack));
        let result = queue
            .finish(
                job,
                &ack,
                Ok(Outcome::Answer(Some(PUBLIC.into()))),
                returned,
            )
            .unwrap();
        assert_eq!(result.destination().as_deref(), Some(CLIENT));
        assert_eq!(result.get_reply_serial(), Some(18));
        assert_eq!(result.read1::<ObjectPath>().unwrap(), PUBLIC);
        assert!(queue.check_dial().is_ok());
        assert!(queue.take(OWNER, &ack).is_none());
        assert!(queue.expire(returned + long).is_none());
    }
}

#[test]
fn disappearance_before_and_after_start_only_fences_the_issued_start() {
    let now = Instant::now();
    for slot in Slot::ALL {
        for issued in [false, true] {
            let (step, receipt) = if issued {
                (Step::Start(SOURCE.into()), response(OWNER, 91, None))
            } else {
                (Step::Create(BTreeSet::new()), created_reply(SOURCE.into()))
            };
            let mut queue = queued(slot, step, now);
            let job = queue.take(OWNER, &receipt).unwrap();
            job.ticket.validate(true, &receipt, now).unwrap();
            let mut gone = response(OWNER, 92, Some("org.freedesktop.DBus.Error.UnknownObject"));
            let error = call_read_error(gone.as_result().unwrap_err());
            failure(
                queue.finish(job, &receipt, Err(error), now).unwrap(),
                "org.ofono.Error.NotAvailable",
            );
            assert_eq!(queue.check_dial().is_err(), issued);
            assert!(queue.take(OWNER, &receipt).is_none());
            assert!(queue.expire(now + action_limit()).is_none());
        }
    }
}

#[test]
fn hidden_start_end_before_during_and_after_readback_needs_exact_settled_child() {
    let source = ObjectPath::from(SOURCE);
    let now = Instant::now();
    let terminal = Props::from([("State".into(), value(7i32))]);
    let draft = Props::from([("State".into(), value(0i32))]);
    for slot in Slot::ALL {
        let k = key(slot);
        let stale = Binding {
            generation: k.generation + 1,
            ..k
        };
        for phase in ["queued", "readback", "late"] {
            let mut q = queued(slot, Step::Start(source.clone()), now);
            let ack = response(OWNER, 91, None);
            let observe = |q: &mut Queue, bound, props| {
                let mut calls = Calls::default();
                let result = calls.terminated(q, &source, k, bound, props, |_| panic!());
                assert_eq!(result.unwrap(), None);
            };
            let confirm = |q: &mut Queue| {
                assert_eq!(q.terminal_probe(&source, 0), None);
                assert_eq!(q.terminal_probe(&"/different".into(), 7), None);
                assert_eq!(q.terminal_probe(&source, 7), Some(k));
                for (binding, fields) in [
                    (None, &terminal),
                    (Some((stale, false)), &terminal),
                    (Some((k, true)), &terminal),
                    (Some((k, false)), &draft),
                ] {
                    observe(q, binding, fields);
                    assert_eq!(q.terminal_probe(&source, 7), Some(k));
                }
                observe(q, Some((k, false)), &terminal);
                assert_eq!(q.terminal_probe(&source, 7), None);
            };
            if phase == "queued" {
                confirm(&mut q);
                assert!(q.check_dial().is_err());
            }
            let job = q.take(OWNER, &ack).unwrap();
            if phase == "readback" {
                confirm(&mut q);
            }
            let reply = q.finish(job, &ack, Err(unavailable()), now).unwrap();
            failure(reply, "org.ofono.Error.NotAvailable");
            if phase == "late" {
                assert!(q.check_dial().is_err());
                confirm(&mut q);
            }
            assert!(q.check_dial().is_ok());
            assert!(q.take(OWNER, &ack).is_none());
            assert!(q.lost().is_none());
        }
    }
}

#[test]
fn never_start_an_existing_foreign_or_already_advancing_draft() {
    let source: ObjectPath = SOURCE.into();
    let old = BTreeSet::from([source.clone()]);
    let before = BTreeSet::new();
    assert!(draft(&source, &old, 2, 0).is_err());
    assert!(draft(&source, &before, 1, 0).is_err());
    assert!(draft(&source, &before, 2, 0).unwrap());
    for state in [1, 2, 4, 5] {
        assert!(!draft(&source, &before, 2, state).unwrap());
    }
    for state in [-1, 3, 6, 7, 8] {
        assert!(draft(&source, &before, 2, state).is_err());
    }
    for path in [
        "/",
        "/org/freedesktop/ModemManager1/SMS/7",
        "/org/freedesktop/ModemManager1/Call/7/sub",
    ] {
        assert!(draft(&path.into(), &before, 2, 0).is_err());
    }
}

#[test]
fn unknown_create_cannot_adopt_a_late_reply_or_clear_on_an_arbitrary_end() {
    let now = Instant::now();
    for slot in Slot::ALL {
        let mut q = queued(slot, Step::Create(BTreeSet::new()), now);
        let deadline = now + action_limit();
        failure(q.expire(deadline).unwrap(), "org.ofono.Error.Timedout");
        assert!(q.expire(deadline).is_none());
        assert!(q.take(OWNER, &response(OWNER, 91, None)).is_none());
        q.settled(key(slot), &SOURCE.into());
        assert!(q.check_dial().is_err());
        assert!(q.available().is_ok());
        let mut q = queued(slot, Step::Create(BTreeSet::new()), now);
        let malformed = response(OWNER, 91, None).append1(42u32);
        let job = q.take(OWNER, &malformed).unwrap();
        assert!(gate::draft_reply(&malformed).is_none());
        failure(
            q.finish(job, &malformed, Err(unavailable()), now).unwrap(),
            "org.ofono.Error.NotAvailable",
        );
        assert!(q.check_dial().is_err());
    }
}

#[test]
fn unknown_start_requires_confirmed_end_on_the_same_path_slot_and_generation() {
    let now = Instant::now();
    for (slot, other) in [(Slot::One, Slot::Two), (Slot::Two, Slot::One)] {
        for error in [
            None,
            Some("org.freedesktop.DBus.Error.NoReply"),
            Some("org.freedesktop.ModemManager1.Error.Core.Timeout"),
        ] {
            let mut q = queued(slot, Step::Start(SOURCE.into()), now);
            let response_for_error = response(OWNER, 91, error);
            let failure_reply = if error.is_some() {
                let job = q.take(OWNER, &response_for_error).unwrap();
                let reason = job
                    .ticket
                    .validate(true, &response_for_error, now)
                    .unwrap_err();
                q.finish(job, &response_for_error, Err(reason), now)
                    .unwrap()
            } else {
                q.expire(now + action_limit()).unwrap()
            };
            failure(failure_reply, "org.ofono.Error.Timedout");
            let later = response(OWNER, 91, None);
            assert!(q.take(OWNER, &later).is_none());
            assert!(q.check_dial().is_err());
            q.settled(
                Binding {
                    slot: other,
                    ..key(slot)
                },
                &SOURCE.into(),
            );
            q.settled(
                Binding {
                    generation: key(slot).generation + 1,
                    ..key(slot)
                },
                &SOURCE.into(),
            );
            q.settled(key(slot), &"/org/freedesktop/ModemManager1/Call/56".into());
            assert!(q.check_dial().is_err());
            q.settled(key(slot), &SOURCE.into());
            assert!(q.check_dial().is_ok());
            assert!(q.take(OWNER, &later).is_none());
        }
    }
}

#[test]
fn generation_withdrawal_owner_loss_and_boundary_timeout_answer_only_once() {
    let now = Instant::now();
    for slot in Slot::ALL {
        for lose_owner in [false, true] {
            let mut q = queued(slot, Step::Start(SOURCE.into()), now);
            assert!(q
                .withdraw(Binding {
                    generation: 1,
                    ..key(slot)
                })
                .is_none());
            let reply = if lose_owner {
                q.lost()
            } else {
                q.withdraw(key(slot))
            };
            failure(reply.unwrap(), "org.ofono.Error.NotAvailable");
            assert!(q.lost().is_none());
            assert!(q.take(OWNER, &response(OWNER, 91, None)).is_none());
            assert!(q.check_dial().is_err());
        }
        let mut q = queued(slot, Step::Start(SOURCE.into()), now);
        let ack = response(OWNER, 91, None);
        let job = q.take(OWNER, &ack).unwrap();
        let deadline = job.ticket.deadline;
        // The reply itself may be early while the final observation is late.
        job.ticket.validate(true, &ack, now).unwrap();
        let reply = q.finish(
            job,
            &ack,
            Ok(Outcome::Answer(Some(PUBLIC.into()))),
            deadline,
        );
        failure(reply.unwrap(), "org.ofono.Error.Timedout");
        assert!(q.check_dial().is_err());
    }
}

#[test]
fn only_the_exact_pending_release_can_defer_local_disconnect() {
    let now = Instant::now();
    for slot in Slot::ALL {
        for member in [
            "Accept",
            "Hangup",
            "HoldAndAccept",
            "HangupAndAccept",
            "SendDtmf",
        ] {
            let mut q = queued(
                slot,
                Step::Control {
                    member,
                    source: SOURCE.into(),
                    public: PUBLIC.into(),
                    waiting: None,
                },
                now,
            );
            assert!(!q.awaiting_release(key(slot), &SOURCE.into(), &"/other".into()));
            assert!(!q.awaiting_release(
                Binding {
                    generation: 3,
                    ..key(slot)
                },
                &SOURCE.into(),
                &PUBLIC.into()
            ));
            let release = matches!(member, "Hangup" | "HangupAndAccept");
            assert_eq!(
                q.awaiting_release(key(slot), &SOURCE.into(), &PUBLIC.into()),
                release
            );
            assert_eq!(q.wait(now).is_zero(), release);
            q.settled(key(slot), &SOURCE.into());
            failure(
                q.expire(now + action_limit()).unwrap(),
                "org.ofono.Error.Timedout",
            );
            assert!(q.take(OWNER, &response(OWNER, 91, None)).is_none());
        }
    }
}

#[test]
fn a_surviving_line_does_not_confirm_a_missing_or_replaced_control_target() {
    let public: ObjectPath = PUBLIC.into();
    let changed: ObjectPath = "/line/voicecall4_3".into();
    for release in [true, false] {
        assert!(same_target(
            &public,
            Some(&public),
            release,
            || true,
            || panic!()
        ));
        assert!(!same_target(
            &public,
            Some(&public),
            release,
            || false,
            || panic!()
        ));
        assert!(!same_target(
            &public,
            Some(&changed),
            release,
            || panic!(),
            || panic!()
        ));
        assert!(!same_target(&public, None, release, || panic!(), || false));
        assert_eq!(
            same_target(&public, None, release, || panic!(), || true),
            release
        );
    }
}

#[test]
fn repeated_end_events_do_not_postpone_disconnect_or_supply_an_ack() {
    let now = Instant::now();
    for slot in Slot::ALL {
        let mut q = queued(
            slot,
            Step::Control {
                member: "Hangup",
                source: SOURCE.into(),
                public: PUBLIC.into(),
                waiting: None,
            },
            now,
        );
        for _ in 0..RELEASE_TURNS {
            assert!(q.awaiting_release(key(slot), &SOURCE.into(), &PUBLIC.into()));
            assert!(q.retired(false).is_none());
        }
        let end = q.retired(false).unwrap();
        assert_eq!(end.key, key(slot));
        assert_eq!(end.source, SOURCE);
        assert_eq!(end.public, PUBLIC);
        assert!(q.retired(true).is_none());
        assert!(q.available().is_err());
        failure(
            q.expire(now + action_limit()).unwrap(),
            "org.ofono.Error.Timedout",
        );
        assert!(q.take(OWNER, &response(OWNER, 91, None)).is_none());
    }
}
