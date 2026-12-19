//! D18 OfMessage.send (1085–1097) and backend_state/observe (1103–1113).
//! Drive the asynchronous handlers with real message bodies and a local clock.
use super::*;

#[test]
fn unrelated_get_preserves_the_latest_progress_until_zero_or_confirmed_five() {
    let sent = Instant::now();
    let deadline = sent + action_limit();
    for slot in Slot::ALL {
        for code in 1..=3 {
            for hint in [None, Some(4), Some(5)] {
                for outcome in [0, 5] {
                    let mut queue = fixture::submitted(slot, sent);
                    let mut io = Peer::new(&mut queue, sent);
                    let key = io.selected.unwrap();
                    let path = io.messages.pending(key).unwrap().path.clone();
                    let ack = ack(OWNER, 31, None);
                    assert!(receipt::reply(&mut io, &ack).is_none());
                    if let Some(newer) = hint {
                        // Only the signal can start a fresh read. A delayed
                        // 5 cannot finish a newer 4 or vice versa.
                        let old = io.result(Some(if newer == 4 { 5 } else { 4 }));
                        io.now
                            .set(sent + Duration::from_secs(2) - Duration::from_nanos(1));
                        assert!(io.update(hint).is_none());
                        assert_eq!(io.gets.get(), 1);
                        assert!(receipt::reply(&mut io, &old).is_none());
                        assert!(receipt::reply(&mut io, &old).is_none());
                        io.now.set(sent + Duration::from_secs(3));
                    }
                    assert_eq!(io.gets.get(), 1 + usize::from(hint.is_some()));
                    let unrelated = io.result(Some(code));
                    assert!(receipt::reply(&mut io, &unrelated).is_none());
                    let item = io.messages.pending(key).unwrap();
                    assert_eq!(item.sending, hint == Some(4));
                    assert_eq!(item.due(), deadline);
                    assert!(item.serial.is_none() && item.read.is_none());
                    visible_state(io.messages, key, &path, "pending");
                    io.now.set(deadline - Duration::from_nanos(1));
                    let event = io.update(Some(outcome));
                    let event = io.resolve(event, Some(outcome));
                    let event = if outcome == 0 && hint != Some(4) {
                        assert!(event.is_none());
                        visible_state(io.messages, key, &path, "pending");
                        io.messages.expire_at(deadline)
                    } else {
                        event
                    };
                    let expected = if outcome == 5 { "sent" } else { "failed" };
                    changed(event.unwrap(), expected);
                    visible_state(io.messages, key, &path, expected);
                    assert!(receipt::reply(&mut io, &ack).is_none());
                    assert!(receipt::reply(&mut io, &unrelated).is_none());
                    assert!(io.messages.expire_at(deadline).is_none());
                    assert_eq!(
                        io.messages
                            .idle(true)
                            .unwrap()
                            .read1::<ObjectPath>()
                            .unwrap(),
                        path
                    );
                    assert!(io.messages.idle(true).is_none());
                }
            }
        }
    }
}

#[test]
fn retired_replies_cannot_expire_the_successor_on_the_same_draft_path() {
    let sent = Instant::now();
    for slot in Slot::ALL {
        for reading in [false, true] {
            let mut queue = fixture::submitted(slot, sent);
            let mut io = Peer::new(&mut queue, sent);
            let key = io.selected.unwrap();
            let draft = io.messages.pending(key).unwrap().draft.clone();
            let retired_send = ack(OWNER, 31, None);
            assert!(receipt::reply(&mut io, &retired_send).is_none());
            let retired_get = io.result(Some(5));
            assert!(io.messages.deleted(key, &draft).is_some());
            let path: ObjectPath = "/line/message_2".into();
            let _added = fixture::next(io.messages, key, sent, draft, path.clone(), 32);
            let current = if reading {
                assert!(io.update(Some(4)).is_none());
                io.result(Some(5))
            } else {
                ack(OWNER, 32, None)
            };
            let due = sent
                + if reading {
                    Duration::from_secs(2)
                } else {
                    action_limit()
                };
            assert!(io
                .messages
                .expire_at(due - Duration::from_nanos(1))
                .is_none());
            io.now.set(due);
            for old in [&retired_get, &retired_send] {
                assert!(receipt::reply(&mut io, old).is_none());
                visible_state(io.messages, key, &path, "pending");
            }
            // Only the active child's timer (or its own reply) can expire it.
            let failed = io.messages.expire_at(due).unwrap();
            assert_eq!(failed.path().as_deref(), Some(&*path));
            changed(failed, "failed");
            assert!(receipt::reply(&mut io, &current).is_none());
            assert!(io.messages.expire_at(due).is_none());
            assert_eq!(
                io.messages
                    .idle(true)
                    .unwrap()
                    .read1::<ObjectPath>()
                    .unwrap(),
                path
            );
            assert!(io.messages.idle(true).is_none());
        }
    }
}

#[test]
fn racing_four_and_five_require_fresh_proof_and_consume_send_once() {
    let sent = Instant::now();
    for slot in Slot::ALL {
        for (first, last) in [(4, 5), (5, 4)] {
            for case in ["current", "replaced", "refused"] {
                let mut queue = fixture::submitted(slot, sent);
                let mut io = Peer::new(&mut queue, sent);
                assert!(io.update(Some(first)).is_none());
                let old = io.result(Some(first));
                assert!(io.update(Some(last)).is_none());
                let error = (case == "refused")
                    .then_some("org.freedesktop.ModemManager1.Error.Core.Failed");
                let ack = ack(OWNER, 31, error);
                let event = receipt::reply(&mut io, &ack);
                assert!(receipt::reply(&mut io, &ack).is_none());
                assert!(receipt::reply(&mut io, &old).is_none());
                if case == "refused" {
                    changed(event.unwrap(), "failed");
                    assert_eq!(io.gets.get(), 1);
                } else {
                    assert!(event.is_none());
                    assert!(io.messages.pending.as_ref().unwrap().serial.is_none());
                    let fresh = io.result(Some(5));
                    if case == "replaced" {
                        io.selected.as_mut().unwrap().generation += 1;
                    }
                    changed(
                        receipt::reply(&mut io, &fresh).unwrap(),
                        if case == "current" { "sent" } else { "failed" },
                    );
                    assert!(receipt::reply(&mut io, &fresh).is_none());
                    assert_eq!(io.gets.get(), 2);
                }
                assert!(io.messages.idle(true).is_some());
                assert!(io.messages.idle(true).is_none());
            }
        }
    }
}
