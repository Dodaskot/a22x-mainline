//! Same-card interface outages and modem disappearance do not signal
//! removed children. A hot swap on a continuing modem has a separate contract.
use super::*;
use crate::provider::tests::roster;
use create::Port;

#[test]
fn silent_drop_forgets_pending_reads_and_keeps_history_only_on_the_same_card() {
    let now = Instant::now();
    let radios = roster([Some(3); 2]);
    for slot in Slot::ALL {
        let prior = &radios[&slot];
        let key = prior.key;
        let other = radios.values().find(|r| r.key != key).unwrap().key;
        let mut moved = roster([Some(4); 2]);
        moved.get_mut(&slot).unwrap().view.modem = "/another_modem".into();
        for next in [None, Some(&moved[&slot]), Some(prior)] {
            let keeps_history = next.is_some_and(|r| r.key == key);
            let mut queue = fixture::submitted(slot, now);
            let first = queue.pending(key).unwrap().draft.clone();
            let (event, _) = acknowledge(&mut queue, now, &ack(OWNER, 31, None), Some(5));
            changed(event.unwrap(), "sent");
            let second = ObjectPath::from("/org/freedesktop/ModemManager1/SMS/8");
            let _added = fixture::next(
                &mut queue,
                key,
                now,
                second.clone(),
                "/line/message_2".into(),
                32,
            );
            let mut io = Peer::new(&mut queue, now);
            assert!(receipt::reply(&mut io, &ack(OWNER, 32, None)).is_none());
            let late = io.result(Some(5));

            let delivered = ObjectPath::from("/delivered");
            let retired = ObjectPath::from("/retired");
            let foreign = ObjectPath::from("/other");
            io.messages.reports[slot.number() as usize - 1] = Some(key);
            io.messages.reports[other.slot.number() as usize - 1] = Some(other);
            io.messages.seen.insert(retired.clone(), key);
            io.messages.incoming.insert(
                delivered.clone(),
                Incoming {
                    key,
                    consumed: true,
                },
            );
            io.messages.incoming.insert(
                "/receiving".into(),
                Incoming {
                    key,
                    consumed: false,
                },
            );
            io.messages.incoming.insert(
                foreign.clone(),
                Incoming {
                    key: other,
                    consumed: false,
                },
            );

            assert!(io.messages.withdraw(prior, next).is_empty());
            assert!(io.messages.listing(key).is_empty());
            assert!(io.messages.idle(true).is_none());
            // A new request on the other line owns a different pending Get.
            let _added = fixture::next(
                io.messages,
                other,
                now,
                "/org/freedesktop/ModemManager1/SMS/9".into(),
                "/line/message_3".into(),
                33,
            );
            io.selected = Some(other);
            assert!(receipt::reply(&mut io, &ack(OWNER, 33, None)).is_none());
            assert!(receipt::reply(&mut io, &late).is_none());
            assert!(io.messages.pending(other).unwrap().read.is_some());
            let current = io.result(Some(5));
            changed(receipt::reply(&mut io, &current).unwrap(), "sent");
            assert_eq!(io.gets.get(), 2);
            assert_eq!(io.messages.reports(key), keeps_history);
            assert!(io.messages.reports(other));
            assert_eq!(io.messages.incoming.len(), 1);
            assert_eq!(io.messages.incoming[&foreign].key, other);
            assert!(!io
                .messages
                .seen
                .contains_key(&ObjectPath::from("/receiving")));
            for path in [&first, &second, &retired, &delivered] {
                assert!(io.messages.deleted(other, path).is_none());
                assert_eq!(
                    io.messages.seen.get(path).copied(),
                    keeps_history.then_some(key)
                );
                assert!(io.messages.deleted(key, path).is_none());
                assert!(!io.messages.seen.contains_key(path));
            }
            assert!(io.messages.deleted(key, &foreign).is_none());
            assert!(io.messages.incoming.contains_key(&foreign));
            assert!(io.messages.deleted(other, &foreign).is_none());
            assert!(io.messages.incoming.is_empty());
        }
    }
}

#[test]
fn card_change_on_the_same_modem_keeps_the_ordered_failure_and_removal() {
    let radios = roster([Some(3); 2]);
    let replacement = roster([Some(4); 2]);
    for slot in Slot::ALL {
        let mut queue = fixture::submitted(slot, Instant::now());
        let prior = &radios[&slot];
        let next = &replacement[&slot];
        let path = queue.pending(prior.key).unwrap().path.clone();
        let mut events = queue.withdraw(prior, Some(next)).into_iter();
        let failed = events.next().unwrap();
        assert_eq!(failed.path().as_deref(), Some(&*path));
        changed(failed, "failed");
        let removed = events.next().unwrap();
        assert_eq!(removed.member().as_deref(), Some("MessageRemoved"));
        assert_eq!(removed.read1::<ObjectPath>().unwrap(), path);
        assert!(events.next().is_none());
        assert!(queue.withdraw(prior, Some(next)).is_empty());
        assert!(queue.idle(true).is_none());
    }
}

#[test]
fn restored_interface_preserves_reports_but_cannot_resubmit_a_retired_draft() {
    let now = Instant::now();
    let radios = roster([Some(3); 2]);
    for slot in Slot::ALL {
        let radio = &radios[&slot];
        let key = radio.key;
        let other = radios.values().find(|r| r.key != key).unwrap().key;
        for reports in [false, true] {
            for retired in [false, true] {
                let mut io = fixture::Trace::new(key, now, true);
                let draft = ObjectPath::from("/org/freedesktop/ModemManager1/SMS/7");
                if retired {
                    *io.messages() = fixture::submitted(slot, now);
                }
                io.messages().reports[slot.number() as usize - 1] = reports.then_some(key);
                assert!(io.messages().withdraw(radio, Some(radio)).is_empty());
                let mut req = request();
                req.set_serial(19);
                let (before, serial) = io
                    .messages()
                    .begin_create(
                        &req,
                        key,
                        false,
                        || Ok(true),
                        || Ok(vec![]),
                        |fields| {
                            assert_eq!(
                                fields.get("delivery-report-request").map(|v| *v
                                    .0
                                    .as_any()
                                    .downcast_ref::<bool>()
                                    .unwrap()),
                                reports.then_some(true)
                            );
                            Ok(92)
                        },
                    )
                    .unwrap();
                let mut ticket = deferred::Ticket::new(&req, key, "/modem".into(), serial);
                ticket.start_sent(serial, now);
                let mut call = Message::new_method_call(OWNER, ROOT, EXT, "Invoke").unwrap();
                call.set_serial(serial);
                let mut result = if gate::Policy::TEST {
                    call.method_return().append1(draft)
                } else {
                    call.method_return().append1(vec![value(draft)])
                };
                result.set_sender(Some(OWNER.into()));
                assert!(ticket.matches(OWNER, &result));
                let answer = create::submit_created(&mut io, ticket, &before, &result);
                assert_eq!(answer.get_reply_serial(), Some(19));
                io.verify(&answer, !retired);
                if !retired {
                    let err = io
                        .messages()
                        .begin_create(
                            &request(),
                            other,
                            false,
                            || panic!(),
                            || panic!(),
                            |_| panic!(),
                        )
                        .unwrap_err();
                    assert_eq!(err.errorname(), "org.ofono.Error.InProgress");
                }
            }
        }
    }
}
