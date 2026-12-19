//! Offline messages only. Replies target the issuer's unique name and
//! request serial, independently of the MM serial in the queue.
use super::*;
owner_deadlines! {
    #[path = "../../../tests/deadline_pair/deferred.rs"]
    mod d18_pair;
}
const CLIENT: &str = ":1.31";
const OWNER: &str = ":1.42";
const REPLACEMENT: &str = ":1.71";

fn request(cancel: bool) -> Message {
    let (iface, member) = if cancel {
        (OF_USSD, "Cancel")
    } else {
        (OF_MSG, "SendMessage")
    };
    let mut req = Message::new_method_call(OFONO, "/line", iface, member).unwrap();
    req.set_sender(Some(CLIENT.into()));
    req.set_serial(if cancel { 19 } else { 18 });
    assert!(handles(&req));
    req
}

fn key(slot: Slot) -> Binding {
    Binding {
        slot,
        generation: 10 + u64::from(slot.number()),
    }
}
fn ticket(slot: Slot, cancel: bool) -> Ticket {
    Ticket::new(
        &request(cancel),
        key(slot),
        "/modem".into(),
        if cancel { 92 } else { 91 },
    )
}
fn queued(slot: Slot) -> Queue {
    Queue {
        create: Some((ticket(slot, false), vec![])),
        cancel: Some(ticket(slot, true)),
        held: None,
        sim: None,
    }
}
fn reply(sender: &str, serial: u32) -> Message {
    let mut call = Message::new_method_call(OWNER, ROOT, EXT, "Invoke").unwrap();
    call.set_serial(serial);
    let mut message = call.method_return();
    message.set_sender(Some(sender.into()));
    message
}
fn cancelled() -> Message {
    let ack = reply(OWNER, 92);
    if gate::Policy::TEST {
        ack
    } else {
        ack.append1(Vec::<Value>::new())
    }
}
fn check(mut msg: Message, serial: u32, name: &str) {
    assert_eq!(msg.destination().as_deref(), Some(CLIENT));
    assert_eq!(msg.get_reply_serial(), Some(serial));
    assert_eq!(msg.as_result().unwrap_err().name(), Some(name));
}

#[test]
fn create_requires_one_owned_path_one_serial_and_current_publication() {
    for slot in Slot::ALL {
        let mut q = queued(slot);
        assert!(q.take_create(OWNER, &reply(REPLACEMENT, 91)).is_none());
        assert!(q.take_create(OWNER, &reply(OWNER, 92)).is_none());
        let path: ObjectPath = "/org/freedesktop/ModemManager1/SMS/7".into();
        let msg = reply(OWNER, 91);
        let msg = if gate::Policy::TEST {
            msg.append1(path.clone())
        } else {
            msg.append1(vec![value(path.clone())])
        };
        let (t, before) = q.take_create(OWNER, &msg).unwrap();
        assert!(t
            .validate(true, &msg, t.deadline - Duration::from_millis(1))
            .is_ok());
        assert!(t.validate(false, &msg, Instant::now()).is_err());
        assert!(t.validate(true, &msg, t.deadline).is_err());
        assert_eq!(gate::draft_reply(&msg), Some(path));
        assert!(gate::draft_reply(&reply(OWNER, 91).append1("/wrong/type")).is_none());
        assert!(gate::draft_reply(&msg.duplicate().unwrap().append1(0u32)).is_none());
        let mut io =
            sms::create::fixture::Trace::new(t.key, t.deadline - Duration::from_millis(1), true);
        let result = sms::create::submit_created(&mut io, t, &before, &msg);
        io.verify(&result, true);
        assert_eq!(result.destination().as_deref(), Some(CLIENT));
        assert_eq!(result.get_reply_serial(), Some(18));
        assert!(q.take_create(OWNER, &reply(OWNER, 91)).is_none());
        assert!(q.busy_cancel());
    }
}

#[test]
fn cancellation_requires_current_owner_exact_ack_and_observed_idle() {
    for slot in Slot::ALL {
        let mut q = queued(slot);
        assert!(q.take_cancel(OWNER, &reply(REPLACEMENT, 92)).is_none());
        assert!(q.take_cancel(OWNER, &reply(OWNER, 91)).is_none());
        let ack = cancelled();
        let t = q.take_cancel(OWNER, &ack).unwrap();
        assert!(t.cancellation(false, &ack, || panic!()).is_err());
        assert!(t
            .cancellation(true, &cancelled().append1(1u32), || panic!())
            .is_err());
        assert!(t.cancellation(true, &ack, || false).is_err());
        let result = t.cancellation(true, &ack, || true);
        let reply = t.answer(result);
        assert_eq!(reply.destination().as_deref(), Some(CLIENT));
        assert_eq!(reply.get_reply_serial(), Some(19));
        assert_eq!(reply.msg_type(), MessageType::MethodReturn);
        assert_eq!(reply.iter_init().arg_type(), dbus::arg::ArgType::Invalid);
        assert!(q.take_cancel(OWNER, &ack).is_none());
        assert!(q.busy_create());
    }
}

#[test]
fn replacement_rejection_timeout_and_late_results_consume_only_their_own_request() {
    for slot in Slot::ALL {
        let mut q = queued(slot);
        let changed = Binding {
            slot,
            generation: key(slot).generation + 1,
        };
        assert!(q.stale_create(changed).is_none());
        assert!(!q.cancel_for(changed));
        check(
            q.stale_create(key(slot)).unwrap(),
            18,
            "org.ofono.Error.NotAvailable",
        );
        assert!(q.take_create(OWNER, &reply(OWNER, 91)).is_none());
        let expiry = q.cancel.as_ref().unwrap().deadline;
        assert!(q.take_expired(expiry - Duration::from_nanos(1)).is_empty());
        check(
            q.take_expired(expiry).pop().unwrap(),
            19,
            "org.ofono.Error.Timedout",
        );
        assert!(q.take_cancel(OWNER, &cancelled()).is_none());
        assert!(q.take_expired(expiry).is_empty());
        for code in [
            "org.freedesktop.DBus.Error.NoReply",
            "org.freedesktop.ModemManager1.Error.Core.Failed",
        ] {
            let mut q = queued(slot);
            let mut req = Message::new_method_call(OWNER, ROOT, EXT, "Invoke").unwrap();
            req.set_serial(91);
            let mut message = MethodErr::from((code, "synthetic")).to_message(&req);
            message.set_sender(Some(OWNER.into()));
            let (ticket, _) = q.take_create(OWNER, &message).unwrap();
            let error = ticket.validate(true, &message, Instant::now()).unwrap_err();
            check(
                ticket.answer(Err(error)),
                18,
                if code.ends_with("NoReply") {
                    "org.ofono.Error.Timedout"
                } else {
                    "org.ofono.Error.Failed"
                },
            );
            assert!(q.take_create(OWNER, &message).is_none());
        }
    }
}

#[test]
fn d18_can_end_original_before_cancel_ack_without_reassigning_the_result() {
    for slot in Slot::ALL {
        for confirmed in [false, true] {
            let mut q = queued(slot);
            let mut original = request(true);
            original.set_serial(22);
            q.hold_cancel_failure(
                of_error(Error::Rejected).to_message(&original),
                MethodErr::from(("org.ofono.Error.Terminated", "cancelled")).to_message(&original),
                Instant::now() + action_limit(),
            )
            .unwrap();
            let ticket = q.take_cancel(OWNER, &cancelled()).unwrap();
            let result = ticket.cancellation(true, &cancelled(), || confirmed);
            let (held, terminate) = q.resolve_cancel(true, &result);
            assert_eq!(terminate, confirmed);
            check(
                held.unwrap(),
                22,
                if confirmed {
                    "org.ofono.Error.Terminated"
                } else {
                    "org.ofono.Error.Failed"
                },
            );
            assert!(q.original(true).is_none());
            assert_eq!(ticket.answer(result).get_reply_serial(), Some(19));
        }
    }
}
