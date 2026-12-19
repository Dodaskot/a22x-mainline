//! No bus, sleep, fixture process or live clock advance. Use real D-Bus
//! messages with independent client and MM serials and a synthetic timeline.
use super::*;
owner_deadlines! {
    #[path = "../../../tests/deadline_pair/initiate.rs"]
    mod d18_pair;
}
const CLIENT: &str = ":1.31";
const OWNER: &str = ":1.42";
const OTHER: &str = ":1.17";

fn key(slot: Slot) -> Binding {
    Binding {
        slot,
        generation: 7 + u64::from(slot.number()),
    }
}

fn client_request(initiate: bool) -> Message {
    let method = if initiate { "Initiate" } else { "Respond" };
    let mut request = Message::new_method_call(OFONO, "/line", OF_USSD, method).unwrap();
    request.set_serial(18);
    request.set_sender(Some(CLIENT.into()));
    request
}

fn session(slot: Slot, initiate: bool, sent: Instant) -> Session {
    Session {
        pending: Some(Pending::new(
            &client_request(initiate),
            key(slot),
            53,
            initiate,
            sent,
        )),
    }
}

fn response(from: &str, serial: u32) -> Message {
    let mut request = Message::new_method_call(OWNER, ROOT, EXT, "Invoke").unwrap();
    request.set_serial(serial);
    let reply = request.method_return();
    let mut result = if gate::Policy::TEST {
        reply.append1("ok")
    } else {
        reply.append1(vec![value("ok".to_owned())])
    };
    result.set_sender(Some(from.into()));
    result
}

fn addressed(msg: &Message) {
    assert_eq!(msg.destination().as_deref(), Some(CLIENT));
    assert_eq!(msg.get_reply_serial(), Some(18));
}

fn failed(mut msg: Message, name: &str) {
    addressed(&msg);
    assert_eq!(msg.as_result().unwrap_err().name(), Some(name));
}

#[test]
fn respond_window_is_not_the_network_or_menu_timer() {
    let start = Instant::now();
    let limit = Duration::from_secs(if gate::Policy::TEST { 31 } else { 120 });
    for slot in Slot::ALL {
        for elapsed in [
            Duration::ZERO,
            Duration::from_secs(30),
            Duration::from_secs(31),
            Duration::from_secs(60),
            Duration::from_millis(119_999),
            limit - Duration::from_nanos(1),
        ] {
            let mut s = session(slot, false, start);
            let at = start + elapsed;
            let reply = response(OWNER, 53);
            if elapsed >= limit {
                failed(s.take_expired(at).unwrap(), "org.ofono.Error.Timedout");
                assert!(s.take_reply(OWNER, &reply).is_none());
                continue;
            }
            assert_eq!(
                s.wait_at(at),
                (limit - elapsed).max(Duration::from_millis(1))
            );
            assert!(s.take_expired(at).is_none());
            let pending = s.take_reply(OWNER, &reply).unwrap();
            assert_eq!(pending.key, key(slot));
            let delivered = pending.complete(&reply, true, at);
            addressed(&delivered);
            assert_eq!(delivered.msg_type(), MessageType::MethodReturn);
            assert_eq!(delivered.read1::<&str>().unwrap(), "ok");
            let mut args = delivered.iter_init();
            assert!(!args.next());
            assert!(s.take_reply(OWNER, &reply).is_none());
            assert!(s.take_expired(start + limit).is_none());
        }
    }
}

#[test]
fn expire_and_reply_paths_agree_at_the_boundary_without_a_second_reply() {
    let start = Instant::now();
    for slot in Slot::ALL {
        for initiate in [true, false] {
            let limit = if gate::Policy::TEST { 31 } else { 120 };
            for at in [
                start + Duration::from_secs(limit),
                start + Duration::from_secs(limit + 1),
            ] {
                let mut s = session(slot, initiate, start);
                let reply = response(OWNER, 53);
                assert!(s
                    .take_expired(start + Duration::from_secs(limit) - Duration::from_nanos(1))
                    .is_none());
                failed(s.take_expired(at).unwrap(), "org.ofono.Error.Timedout");
                assert!(s.take_expired(at).is_none());
                assert!(s.take_reply(OWNER, &reply).is_none());
                // The reply may arrive before the deadline and the final
                // ownership check finish at, or after, the deadline.
                let mut s = session(slot, initiate, start);
                let p = s.take_reply(OWNER, &reply).unwrap();
                failed(p.complete(&reply, true, at), "org.ofono.Error.Timedout");
                assert!(s.take_expired(at).is_none());
            }
        }
    }
}

#[test]
fn stale_replies_do_not_consume_or_extend_the_pending_request() {
    let start = Instant::now();
    for slot in Slot::ALL {
        let mut s = session(slot, false, start);
        let deadline = s.pending.as_ref().unwrap().deadline;
        assert!(s.take_reply(OWNER, &response(OTHER, 53)).is_none());
        assert!(s.take_reply(OWNER, &response(OWNER, 18)).is_none());
        assert_eq!(s.pending.as_ref().unwrap().deadline, deadline);
        let reply = response(OWNER, 53);
        let p = s.take_reply(OWNER, &reply).unwrap();
        failed(
            p.complete(&reply, false, deadline - Duration::from_secs(1)),
            "org.ofono.Error.Terminated",
        );
        assert!(s.take_reply(OWNER, &reply).is_none());
        assert!(s.take_expired(deadline).is_none());
    }
}

#[test]
fn confirmed_cancel_or_line_withdrawal_ends_only_its_original_response() {
    let start = Instant::now();
    for (slot, other) in [(Slot::One, Slot::Two), (Slot::Two, Slot::One)] {
        let mut s = session(slot, false, start);
        let original = key(slot);
        let replacement = Binding {
            slot,
            generation: original.generation + 1,
        };
        let at = start + Duration::from_secs(if gate::Policy::TEST { 30 } else { 77 });
        assert!(s.take_expired(at).is_none());
        assert!(s.take_withdrawn(key(other)).is_none());
        assert!(s.take_withdrawn(replacement).is_none());
        failed(
            s.take_withdrawn(original).unwrap(),
            "org.ofono.Error.Terminated",
        );
        assert!(s.take_withdrawn(original).is_none());
        assert!(s.take_reply(OWNER, &response(OWNER, 53)).is_none());
        assert!(s.take_expired(start + Duration::from_secs(120)).is_none());
    }
}

#[test]
fn earlier_mm_failure_is_final() {
    let start = Instant::now();
    for slot in Slot::ALL {
        let mut s = session(slot, false, start);
        let mut request = Message::new_method_call(OWNER, ROOT, EXT, "Invoke").unwrap();
        request.set_serial(53);
        let mut reply = MethodErr::from((
            "org.freedesktop.ModemManager1.Error.Core.Failed",
            "synthetic",
        ))
        .to_message(&request);
        reply.set_sender(Some(OWNER.into()));
        let p = s.take_reply(OWNER, &reply).unwrap();
        failed(
            p.complete(&reply, true, start + Duration::from_secs(30)),
            "org.ofono.Error.Failed",
        );
        assert!(s.take_expired(start + Duration::from_secs(120)).is_none());
        assert!(s.take_reply(OWNER, &response(OWNER, 53)).is_none());
    }
}

#[test]
fn initiate_receives_only_one_addressed_result_until_the_owner_deadline() {
    let start = Instant::now();
    for slot in Slot::ALL {
        for ms in [30_000, 31_000, 60_000, 119_999] {
            let mut s = session(slot, true, start);
            let reply = response(OWNER, 53);
            let now = start + Duration::from_millis(ms);
            if gate::Policy::TEST && ms >= 31_000 {
                failed(s.take_expired(now).unwrap(), "org.ofono.Error.Timedout");
            } else {
                assert!(s.take_expired(now).is_none());
                let p = s.take_reply(OWNER, &reply).unwrap();
                let result = p.complete(&reply, true, now);
                addressed(&result);
                let (kind, Variant(text)) = result.read2::<&str, Variant<&str>>().unwrap();
                assert_eq!((kind, text), ("USSD", "ok"));
            }
            assert!(s.take_reply(OWNER, &reply).is_none());
            assert!(s.take_expired(start + Duration::from_secs(120)).is_none());
        }
    }
}

#[test]
fn both_ussd_operations_return_a_typed_error_once_without_echoing_details() {
    let start = Instant::now();
    for slot in Slot::ALL {
        for initiate in [true, false] {
            for (name, expected) in [
                (
                    "org.freedesktop.DBus.Error.NoReply",
                    "org.ofono.Error.Timedout",
                ),
                (
                    "org.freedesktop.DBus.Error.UnknownMethod",
                    "org.ofono.Error.NotImplemented",
                ),
                (
                    "org.freedesktop.ModemManager1.Error.Core.Unsupported",
                    "org.ofono.Error.NotImplemented",
                ),
                (
                    "org.freedesktop.ModemManager1.Error.Core.InProgress",
                    "org.ofono.Error.InProgress",
                ),
                (
                    "org.freedesktop.ModemManager1.Error.Core.InvalidArgs",
                    "org.ofono.Error.InvalidArguments",
                ),
                (
                    "org.freedesktop.ModemManager1.Error.Core.Failed",
                    "org.ofono.Error.Failed",
                ),
            ] {
                let mut s = session(slot, initiate, start);
                let mut req = Message::new_method_call(OWNER, ROOT, EXT, "Invoke").unwrap();
                req.set_serial(53);
                let mut reply = MethodErr::from((name, "fixture-only")).to_message(&req);
                reply.set_sender(Some(OWNER.into()));
                let p = s.take_reply(OWNER, &reply).unwrap();
                let result = p.complete(&reply, true, start + Duration::from_secs(1));
                assert_ne!(result.read1::<&str>().unwrap(), "fixture-only");
                failed(result, expected);
                assert!(s.take_reply(OWNER, &response(OWNER, 53)).is_none());
                assert!(s.take_withdrawn(key(slot)).is_none());
                assert!(s.take_expired(start + Duration::from_secs(120)).is_none());
            }
        }
    }
}

#[test]
fn idle_notification_does_not_open_a_second_response() {
    let start = Instant::now();
    for (slot, other) in [(Slot::One, Slot::Two), (Slot::Two, Slot::One)] {
        let s = session(slot, false, start);
        for state in ["idle", "active", "user-response"] {
            let err = s.allow_response(key(slot), Some(state)).unwrap_err();
            failed(
                err.to_message(&client_request(false)),
                "org.ofono.Error.InProgress",
            );
        }
        let err = s.allow_response(key(other), Some("idle")).unwrap_err();
        failed(
            err.to_message(&client_request(false)),
            "org.ofono.Error.NotActive",
        );
        let empty = Session::default();
        assert!(empty
            .allow_response(key(slot), Some("user-response"))
            .is_ok());
        let err = empty.allow_response(key(slot), Some("idle")).unwrap_err();
        failed(
            err.to_message(&client_request(false)),
            "org.ofono.Error.NotActive",
        );
    }
}
