//! D18 OfMessage.observe only acts on 4, 5 and a zero after 4. Keep R1's
//! additional proof of SENT and the original per-submission deadline.
use super::create::fixture;
use super::*;

fn changed(message: Message, path: &ObjectPath, state: &str) {
    assert_eq!(message.path().as_deref(), Some(&**path));
    assert_eq!(message.member().as_deref(), Some("PropertyChanged"));
    let (name, Variant(value)) = message.read2::<String, Variant<String>>().unwrap();
    assert_eq!((name.as_str(), value.as_str()), ("State", state));
}

fn listing(queue: &Messages, key: Binding, expected: &[(&ObjectPath, &str)]) {
    let mut request = Message::new_method_call(OFONO, "/line", OF_MSG, "GetMessages").unwrap();
    request.set_serial(18);
    request.set_sender(Some(":1.31".into()));
    let reply = request.method_return().append1(queue.listing(key));
    assert_eq!(reply.get_reply_serial(), Some(18));
    assert_eq!(reply.destination().as_deref(), Some(":1.31"));
    let values = reply.read1::<Vec<(ObjectPath, Props)>>().unwrap();
    assert_eq!(values.len(), expected.len());
    for ((path, fields), &(wanted, state)) in values.iter().zip(expected) {
        assert_eq!(path, wanted);
        assert_eq!(fields.len(), 1);
        assert_eq!(fields["State"].0.as_str(), Some(state));
        let props = queue.properties_at(key, path).unwrap();
        assert_eq!(props["State"].0.as_str(), Some(state));
    }
}

#[test]
fn missing_readback_after_four_keeps_order_until_the_bound_zero_or_five() {
    for slot in Slot::ALL {
        for (result, state) in [(0, "failed"), (5, "sent")] {
            let now = Instant::now();
            let mut queue = fixture::submitted(slot, now);
            let first = queue.pending.as_mut().unwrap();
            let (key, path) = (first.key, first.path.clone());
            let outcome = first.observe(Some(5), Some(5), now);
            changed(queue.finish(outcome).unwrap(), &path, "sent");
            let next: ObjectPath = "/line/message_2".into();
            let added = fixture::next(
                &mut queue,
                key,
                now,
                "/org/freedesktop/ModemManager1/SMS/8".into(),
                next.clone(),
                32,
            );
            assert_eq!(added.read1::<ObjectPath>().unwrap(), next);
            // A State=4 signal precedes a Get that lost State. The following
            // invalidation and extension value cannot turn this into a zero.
            for (hint, read) in [
                (Some(4), None),
                (None, None),
                (Some(6), Some(6)),
                (Some(4), Some(u32::MAX)),
            ] {
                let pending = queue.pending.as_mut().unwrap();
                assert_eq!(pending.observe(hint, read, now), Completion::Pending);
                assert!(pending.sending);
                assert_eq!(pending.deadline, now + action_limit());
                assert!(!queue.can_create());
                assert!(queue.idle(false).is_none());
                listing(&queue, key, &[(&path, "sent"), (&next, "pending")]);
                listing(
                    &queue,
                    Binding {
                        generation: key.generation + 1,
                        ..key
                    },
                    &[],
                );
            }
            let later = now + action_limit() - Duration::from_millis(1);
            let pending = queue.pending.as_mut().unwrap();
            // A delayed completion for the previous child cannot consume
            // the new serial. Even NoReply for this Send must not start a
            // second inspection once the provider has signalled SENDING.
            let delayed = |serial| {
                let mut sent = Message::new_method_call(":1.43", ROOT, EXT, "Invoke").unwrap();
                sent.set_serial(serial);
                let mut reply = MethodErr::from(("org.freedesktop.DBus.Error.NoReply", "late"))
                    .to_message(&sent);
                reply.set_sender(Some(":1.43".into()));
                reply
            };
            assert_eq!(pending.take_ack(":1.43", &delayed(31)), None);
            assert_eq!(pending.serial, Some(32));
            let ack = delayed(32);
            assert_eq!(pending.take_ack(":1.43", &ack), None);
            assert_eq!(pending.serial, None);
            assert_eq!(pending.take_ack(":1.43", &ack), None);
            assert_eq!(pending.deadline, now + action_limit());
            let outcome = pending.observe(Some(result), Some(result), later);
            changed(queue.finish(outcome).unwrap(), &next, state);
            listing(&queue, key, &[(&path, "sent"), (&next, state)]);
            assert!(queue.finish(Completion::Sent).is_none());
            assert_eq!(
                queue.idle(true).unwrap().read1::<ObjectPath>().unwrap(),
                path
            );
            listing(&queue, key, &[(&next, state)]);
            assert_eq!(
                queue.idle(true).unwrap().read1::<ObjectPath>().unwrap(),
                next
            );
            listing(&queue, key, &[]);
            assert!(queue.idle(true).is_none());
        }
    }
}

#[test]
fn unknown_code_is_not_a_zero_and_cannot_extend_or_confirm_send() {
    for slot in Slot::ALL {
        let now = Instant::now();
        let mut queue = fixture::submitted(slot, now);
        let item = queue.pending.as_mut().unwrap();
        let (key, path, deadline) = (item.key, item.path.clone(), item.deadline);
        for (hint, read) in [
            (None, Some(u32::MAX)),
            (Some(0), None),
            (Some(9), Some(9)),
            (None, Some(0)),
            (Some(5), Some(6)),
        ] {
            assert_eq!(item.observe(hint, read, now), Completion::Pending);
            assert!(!item.sending);
        }
        assert_eq!(item.deadline, deadline);
        listing(&queue, key, &[(&path, "pending")]);
        changed(queue.expire_at(deadline).unwrap(), &path, "failed");
        assert!(queue.finish(Completion::Sent).is_none());
        listing(&queue, key, &[(&path, "failed")]);
    }
}
