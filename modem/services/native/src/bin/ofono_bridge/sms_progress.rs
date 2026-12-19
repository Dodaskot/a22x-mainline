//! Synthetic headers and MM states only, no bus or SMS payload.
use super::*;
owner_deadlines! {
    #[path = "../../../tests/deadline_pair/send.rs"]
    mod d18_pair;
}
#[path = "sms_d18.rs"]
mod d18;
#[path = "sms_overlap.rs"]
mod overlap;
#[path = "sms_receipt_tests.rs"]
mod receipts;
const OWNER: &str = ":1.43";

// Earlier single-child scenarios must still exercise the path-specific reader.
impl Messages {
    fn visible(&self, key: Binding) -> Option<(&ObjectPath, &'static str)> {
        let mut views = self.views(key);
        let first = views.next();
        assert!(views.next().is_none());
        first
    }

    fn properties(&self, key: Binding) -> Option<Props> {
        self.properties_at(key, self.visible(key)?.0)
    }
}

fn pending(slot: Slot, now: Instant) -> Pending {
    let key = Binding {
        slot,
        generation: 3,
    };
    let radio = ObjectPath::from(format!("{}_m43_g3", model::path(slot)));
    Pending {
        key,
        path: format!("{radio}/message_1").into(),
        radio,
        draft: "/org/freedesktop/ModemManager1/SMS/7".into(),
        serial: Some(31),
        read: None,
        sending: false,
        deadline: now + action_limit(),
    }
}

fn visible_state(queue: &Messages, key: Binding, expected_path: &ObjectPath, state: &str) {
    let properties = queue.properties(key).unwrap();
    assert_eq!(properties["State"].0.as_str(), Some(state));
    let listing = queue.listing(key);
    assert_eq!(listing.len(), 1);
    assert_eq!(&listing[0].0, expected_path);
    assert_eq!(listing[0].1["State"].0.as_str(), Some(state));
}

#[test]
fn deleted_pending_or_terminal_drops_only_the_exact_child_without_a_new_verdict() {
    for slot in Slot::ALL {
        for state in [Completion::Pending, Completion::Sent, Completion::Failed] {
            let item = pending(slot, Instant::now());
            let key = item.key;
            let (path, radio, draft) = (item.path.clone(), item.radio.clone(), item.draft.clone());
            let mut queue = Messages {
                pending: Some(item),
                ..Default::default()
            };
            if state != Completion::Pending {
                queue.finish(state).unwrap();
            }
            let next = Binding {
                generation: key.generation + 1,
                ..key
            };
            let other: ObjectPath = "/org/freedesktop/ModemManager1/SMS/8".into();
            assert!(queue.deleted(next, &draft).is_none());
            assert!(queue.deleted(key, &other).is_none());
            assert!(queue.visible(key).is_some());
            let deleted = queue.deleted(key, &draft).unwrap();
            assert_eq!(deleted.path().as_deref(), Some(&*radio));
            assert_eq!(deleted.interface().as_deref(), Some(OF_MSG));
            assert_eq!(deleted.member().as_deref(), Some("MessageRemoved"));
            assert_eq!(deleted.read1::<ObjectPath>().unwrap(), path);
            assert!(queue.visible(key).is_none());
            assert!(queue.listing(key).is_empty());
            assert!(queue.deleted(key, &draft).is_none());
            assert!(queue.finish(Completion::Sent).is_none());
            assert!(queue.idle(true).is_none());
        }
    }
}

#[test]
fn terminal_state_is_readable_between_property_changed_and_idle_removal() {
    for slot in Slot::ALL {
        for (verdict, expected) in [(Completion::Sent, "sent"), (Completion::Failed, "failed")] {
            let item = pending(slot, Instant::now());
            let (key, path, radio) = (item.key, item.path.clone(), item.radio.clone());
            let mut queue = Messages {
                pending: Some(item),
                ..Default::default()
            };
            visible_state(&queue, key, &path, "pending");
            let event = queue.finish(verdict).unwrap();
            assert_eq!(event.path().as_deref(), Some(&*path));
            assert_eq!(event.interface().as_deref(), Some(OF_SMS));
            assert_eq!(event.member().as_deref(), Some("PropertyChanged"));
            let (field, Variant(state)) = event.read2::<String, Variant<String>>().unwrap();
            assert_eq!((field.as_str(), state.as_str()), ("State", expected));
            assert!(queue.pending(key).is_none());
            assert!(queue.finish(Completion::Failed).is_none());
            assert!(queue.finish(Completion::Sent).is_none());
            assert!(queue.wait().is_zero());
            assert!(queue.idle(false).is_none());
            visible_state(&queue, key, &path, expected);
            let removed = queue.idle(true).unwrap();
            assert_eq!(removed.path().as_deref(), Some(&*radio));
            assert_eq!(removed.interface().as_deref(), Some(OF_MSG));
            assert_eq!(removed.member().as_deref(), Some("MessageRemoved"));
            assert_eq!(removed.read1::<ObjectPath>().unwrap(), path);
            assert!(queue.idle(true).is_none());
            assert!(queue.properties(key).is_none());
            assert!(queue.listing(key).is_empty());
        }
    }
}

#[test]
fn withdrawn_parent_takes_its_own_final_child_before_idle_not_a_replacement() {
    for slot in Slot::ALL {
        let item = pending(slot, Instant::now());
        let key = item.key;
        let generation = Binding {
            generation: key.generation + 1,
            ..key
        };
        let other = Binding {
            slot: Slot::ALL.into_iter().find(|&s| s != slot).unwrap(),
            ..key
        };
        let mut queue = Messages {
            pending: Some(item),
            ..Default::default()
        };
        assert!(queue.finish(Completion::Failed).is_some());
        for foreign in [generation, other] {
            assert!(queue.visible(foreign).is_none());
            assert!(queue.remove(foreign).is_none());
        }
        assert!(queue.remove(key).is_some());
        assert!(queue.remove(key).is_none());
        assert!(queue.idle(true).is_none());
    }
}

#[test]
fn a_continuously_busy_bus_cannot_keep_terminal_objects_alive_forever() {
    for slot in Slot::ALL {
        let mut queue = Messages {
            pending: Some(pending(slot, Instant::now())),
            ..Default::default()
        };
        assert!(queue.finish(Completion::Sent).is_some());
        for _ in 0..IDLE_TURNS {
            assert!(queue.idle(false).is_none());
        }
        assert!(queue.idle(false).is_some());
        assert!(queue.idle(false).is_none());
        assert!(!queue.wait().is_zero());
    }
}

fn ack(sender: &str, serial: u32, error: Option<&'static str>) -> Message {
    let mut req = Message::new_method_call(OWNER, ROOT, EXT, "Invoke").unwrap();
    req.set_serial(serial);
    let mut result = match error {
        Some(code) => MethodErr::from((code, "synthetic")).to_message(&req),
        None if gate::Policy::TEST => req.method_return(),
        None => req.method_return().append1(Vec::<Value>::new()),
    };
    result.set_sender(Some(sender.into()));
    result
}

#[test]
fn returned_or_unanswered_send_only_inspects_the_original_draft_once() {
    let now = Instant::now();
    for slot in Slot::ALL {
        for error in [None, Some("org.freedesktop.DBus.Error.NoReply")] {
            let mut item = pending(slot, now);
            assert_eq!(item.take_ack(OWNER, &ack(":1.44", 31, error)), None);
            assert_eq!(item.take_ack(OWNER, &ack(OWNER, 30, error)), None);
            let message = ack(OWNER, 31, error);
            assert_eq!(
                item.take_ack(OWNER, &message),
                Some(Acknowledgement::Inspect)
            );
            assert_eq!(item.take_ack(OWNER, &message), None);
            assert_eq!(item.observe(None, Some(0), now), Completion::Pending);
            assert_eq!(item.observe(Some(4), Some(4), now), Completion::Pending);
            let late = now + Duration::from_secs(if gate::Policy::TEST { 30 } else { 119 });
            assert_eq!(item.observe(Some(5), Some(5), late), Completion::Sent);
        }
    }
}

#[test]
fn only_bound_sent_counts_and_no_terminal_state_is_replayed() {
    let now = Instant::now();
    for slot in Slot::ALL {
        for (signal, state, sent) in [
            (Some(5), Some(5), true),
            (None, Some(5), true),
            (Some(5), None, false),
            (Some(0), Some(5), false),
            (Some(0), Some(0), false),
            (None, Some(3), false),
        ] {
            let mut queue = Messages {
                pending: Some(pending(slot, now)),
                ..Default::default()
            };
            let item = queue.pending.as_mut().unwrap();
            let key = item.key;
            assert_eq!(item.observe(None, Some(4), now), Completion::Pending);
            let result = item.observe(signal, state, now);
            let result = if state == Some(3) {
                // RECEIVED is unrelated. Only the following explicit
                // transition back to zero can fail this prior SENDING.
                assert_eq!(result, Completion::Pending);
                assert!(item.sending);
                item.observe(Some(0), Some(0), now)
            } else {
                result
            };
            assert!(queue
                .pending(Binding {
                    generation: 4,
                    ..key
                })
                .is_none());
            assert!(queue.take_completed(Completion::Pending).is_none());
            let (done, actual) = queue.take_completed(result).unwrap();
            assert_eq!((done.key, actual), (key, sent));
            assert!(queue.take_completed(Completion::Sent).is_none());
            assert!(queue.take_completed(Completion::Failed).is_none());
        }
    }
}

#[test]
fn unknown_after_sending_refusal_and_late_success_stay_failed() {
    let now = Instant::now();
    for slot in Slot::ALL {
        let mut item = pending(slot, now);
        assert_eq!(item.observe(Some(4), Some(0), now), Completion::Failed);
        let mut item = pending(slot, now);
        let limit = Duration::from_secs(if gate::Policy::TEST { 31 } else { 120 });
        assert_eq!(
            item.observe(Some(5), Some(5), now + limit),
            Completion::Failed
        );
        for name in [
            "org.freedesktop.ModemManager1.Error.Core.Failed",
            "org.freedesktop.ModemManager1.Error.Core.Timeout",
            "org.freedesktop.ModemManager1.Error.Core.WrongState",
        ] {
            let mut item = pending(slot, now);
            assert_eq!(
                item.take_ack(OWNER, &ack(OWNER, 31, Some(name))),
                Some(Acknowledgement::Rejected)
            );
            assert_eq!(item.take_ack(OWNER, &ack(OWNER, 31, None)), None);
        }
    }
}

#[test]
fn receiving_is_not_complete_and_status_reports_are_never_delivered() {
    for slot in Slot::ALL {
        let key = Binding {
            slot,
            generation: 9,
        };
        for (state, pdu, expected) in [(3, 1, true), (3, 3, false), (0, 1, false), (5, 1, false)] {
            let mut row = Incoming {
                key,
                consumed: false,
            };
            assert!(!row.take_text(Some(2), Some(1)));
            assert!(!row.consumed);
            assert_eq!(row.take_text(Some(state), Some(pdu)), expected);
            assert!(row.consumed);
            assert!(!row.take_text(Some(3), Some(1)));
        }
    }
}

#[test]
fn d18_accepts_only_spaces_as_visual_separators() {
    assert!(valid_destination(" +0 0 0 "));
    assert!(valid_destination(&"0".repeat(20)));
    for invalid in [
        "",
        "+",
        " ",
        "++0",
        "0.",
        "0-",
        "0\t",
        &"0".repeat(21),
        &format!("{}0", " ".repeat(64)),
    ] {
        assert!(!valid_destination(invalid));
    }
}
