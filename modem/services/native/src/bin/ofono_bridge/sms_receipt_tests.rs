//! Exercise the real deferred Get and property signal handlers against
//! an in-memory peer. Nothing opens a connection or submits an SMS.
use super::super::create::fixture;
use super::*;
use std::cell::{Cell, RefCell};

#[path = "sms_receipt_races.rs"]
mod races;
#[path = "sms_withdrawal.rs"]
mod withdrawal;

struct Peer<'a> {
    messages: &'a mut Messages,
    now: Cell<Instant>,
    selected: Option<Binding>,
    confirm: bool,
    checks: Cell<usize>,
    last_check: Cell<bool>,
    check_delay: Duration,
    request: RefCell<Option<Message>>,
    gets: Cell<usize>,
}

impl<'a> Peer<'a> {
    fn new(messages: &'a mut Messages, now: Instant) -> Self {
        Self {
            selected: messages.pending.as_ref().map(|p| p.key),
            now: Cell::new(now),
            messages,
            confirm: true,
            checks: Cell::new(0),
            last_check: Cell::new(false),
            check_delay: Duration::ZERO,
            request: RefCell::new(None),
            gets: Cell::new(0),
        }
    }

    fn result(&self, code: Option<u32>) -> Message {
        let request = self.request.take().unwrap();
        let mut reply = match code {
            Some(code) => request.method_return().append1(Variant(code)),
            None => MethodErr::from(("org.freedesktop.DBus.Error.UnknownProperty", "missing"))
                .to_message(&request),
        };
        reply.set_sender(Some(OWNER.into()));
        reply
    }

    fn update(&mut self, hint: Option<u32>) -> Option<Message> {
        let draft = &self.messages.pending.as_ref()?.draft;
        let (fields, invalidated) = match hint {
            Some(code) => (Props::from([("State".into(), value(code))]), vec![]),
            None => (Props::new(), vec!["State".to_string()]),
        };
        let mut event = signal(draft, PROPS, "PropertiesChanged").append3(SMS, fields, invalidated);
        event.set_sender(Some(OWNER.into()));
        receipt::backend_state(self, &event)
    }

    fn resolve(&mut self, event: Option<Message>, code: Option<u32>) -> Option<Message> {
        if self.request.borrow().is_none() {
            return event;
        }
        assert!(event.is_none());
        let reply = self.result(code);
        let event = receipt::reply(self, &reply);
        assert!(receipt::reply(self, &reply).is_none());
        assert!(self.request.borrow().is_none());
        event
    }
}

impl receipt::Port for Peer<'_> {
    fn owner(&self) -> &str {
        OWNER
    }
    fn now(&self) -> Instant {
        self.now.get()
    }
    fn queue(&self) -> &Messages {
        self.messages
    }
    fn queue_mut(&mut self) -> &mut Messages {
        self.messages
    }
    fn current(&self, item: &Pending, op: &str) -> bool {
        assert!(matches!(op, "sms" | "sms-confirm"));
        self.checks.set(self.checks.get() + 1);
        self.last_check.set(op == "sms-confirm");
        self.now.set(self.now.get() + self.check_delay);
        self.selected == Some(item.key) && (op != "sms-confirm" || self.confirm)
    }
    fn get(&self, mut request: Message) -> Option<u32> {
        let item = self.messages.pending.as_ref().unwrap();
        assert_eq!(self.selected, Some(item.key));
        assert_eq!(request.destination().as_deref(), Some(OWNER));
        assert!(!request.get_auto_start());
        assert_eq!(request.path().as_deref(), Some(&*item.draft));
        assert_eq!(request.interface().as_deref(), Some(PROPS));
        assert_eq!(request.member().as_deref(), Some("Get"));
        assert_eq!(request.read2::<&str, &str>().unwrap(), (SMS, "State"));
        assert!(!request.get_no_reply());
        assert!(!self.last_check.get());
        assert!(self.now.get() < item.deadline);
        self.gets.set(self.gets.get() + 1);
        let serial = 700 + self.gets.get() as u32;
        request.set_serial(serial);
        assert!(self.request.replace(Some(request)).is_none());
        Some(serial)
    }
}

pub(super) fn acknowledge(
    messages: &mut Messages,
    now: Instant,
    reply: &Message,
    code: Option<u32>,
) -> (Option<Message>, usize) {
    let mut peer = Peer::new(messages, now);
    let event = receipt::reply(&mut peer, reply);
    assert!(receipt::reply(&mut peer, reply).is_none());
    if let Some(item) = &peer.messages.pending {
        assert!(item.serial.is_none());
    }
    let event = peer.resolve(event, code);
    (event, peer.gets.get())
}

pub(super) fn change(
    messages: &mut Messages,
    now: Instant,
    hint: Option<u32>,
    code: Option<u32>,
) -> Option<Message> {
    let mut peer = Peer::new(messages, now);
    let event = peer.update(hint);
    peer.resolve(event, code)
}

fn changed(event: Message, expected: &str) {
    assert_eq!(event.interface().as_deref(), Some(OF_SMS));
    assert_eq!(event.member().as_deref(), Some("PropertyChanged"));
    let (field, Variant(state)) = event.read2::<String, Variant<String>>().unwrap();
    assert_eq!((field.as_str(), state.as_str()), ("State", expected));
}

#[test]
fn sender_serial_and_current_authority_must_survive_the_get() {
    for slot in Slot::ALL {
        let sent = Instant::now();
        for case in ["success", "lost", "new_card", "unsettled", "extra", "type"] {
            let mut queue = fixture::submitted(slot, sent);
            let mut io = Peer::new(&mut queue, sent);
            let ack = ack(OWNER, 31, None);
            assert!(receipt::reply(&mut io, &ack).is_none());
            let mut reply = io.result(Some(5));
            let mut stranger = reply.duplicate().unwrap();
            stranger.set_sender(Some(":1.70".into()));
            assert!(receipt::reply(&mut io, &stranger).is_none());
            assert!(receipt::reply(&mut io, &ack).is_none());
            match case {
                "lost" => io.selected = None,
                "new_card" => io.selected.as_mut().unwrap().generation += 1,
                "unsettled" => io.confirm = false,
                "extra" => reply = reply.append1(5u32),
                "type" => {
                    let mut request = Message::new_method_call(OWNER, ROOT, PROPS, "Get").unwrap();
                    request.set_serial(reply.get_reply_serial().unwrap());
                    reply = request.method_return().append1(Variant("5"));
                    reply.set_sender(Some(OWNER.into()));
                }
                _ => (),
            }
            let accepted = case == "success" || (case == "unsettled" && gate::Policy::TEST);
            changed(
                receipt::reply(&mut io, &reply).unwrap(),
                if accepted { "sent" } else { "failed" },
            );
            assert!(receipt::reply(&mut io, &reply).is_none());
            assert_eq!(io.gets.get(), 1);
            if !matches!(case, "extra" | "type") {
                assert_eq!(io.checks.get(), 2);
                assert_eq!(io.last_check.get(), !gate::Policy::TEST);
            }
        }
    }
}

#[test]
fn bounds_apply_before_and_after_authority_verification() {
    let sent = Instant::now();
    for slot in Slot::ALL {
        for later in [false, true] {
            let start = if later {
                sent + action_limit() - Duration::from_millis(1)
            } else {
                sent
            };
            let limit = (start + Duration::from_secs(2)).min(sent + action_limit());
            for phase in ["before", "at", "checking", "expire"] {
                let mut queue = fixture::submitted(slot, sent);
                let mut io = Peer::new(&mut queue, start);
                let ack = ack(OWNER, 31, Some("org.freedesktop.DBus.Error.NoReply"));
                assert!(receipt::reply(&mut io, &ack).is_none());
                assert_eq!(io.messages.pending.as_ref().unwrap().due(), limit);
                let reply = io.result(Some(5));
                io.now.set(limit - Duration::from_nanos(1));
                match phase {
                    "at" => io.now.set(limit),
                    "checking" => io.check_delay = Duration::from_nanos(1),
                    "expire" => {
                        assert!(io.messages.expire_at(io.now.get()).is_none());
                        changed(io.messages.expire_at(limit).unwrap(), "failed");
                        assert!(receipt::reply(&mut io, &reply).is_none());
                        continue;
                    }
                    _ => (),
                }
                changed(
                    receipt::reply(&mut io, &reply).unwrap(),
                    if phase == "before" { "sent" } else { "failed" },
                );
                assert!(io.messages.expire_at(sent + action_limit()).is_none());
                assert_eq!(io.gets.get(), 1);
            }
        }
        let mut queue = fixture::submitted(slot, sent);
        let mut io = Peer::new(&mut queue, sent + action_limit() - Duration::from_nanos(1));
        io.check_delay = Duration::from_nanos(1);
        changed(
            receipt::reply(&mut io, &ack(OWNER, 31, None)).unwrap(),
            "failed",
        );
        assert_eq!(io.gets.get(), 0);
    }
}

#[test]
fn newer_state_supersedes_a_delayed_read_and_zero_ends_sending() {
    let sent = Instant::now();
    for slot in Slot::ALL {
        let mut queue = fixture::submitted(slot, sent);
        let mut io = Peer::new(&mut queue, sent);
        assert!(receipt::reply(&mut io, &ack(OWNER, 31, None)).is_none());
        let old = io.result(Some(5));
        assert!(io.update(Some(4)).is_none());
        assert!(io.update(None).is_none());
        assert_eq!(io.gets.get(), 1);
        assert!(receipt::reply(&mut io, &old).is_none());
        assert_eq!(io.gets.get(), 2);
        let next = io.result(Some(5));
        assert!(receipt::reply(&mut io, &old).is_none());
        changed(io.update(Some(0)).unwrap(), "failed");
        assert!(receipt::reply(&mut io, &next).is_none());
        assert_eq!(io.gets.get(), 2);
    }
}

fn request() -> Message {
    let mut call = Message::new_method_call(OFONO, "/line", OF_MSG, "SendMessage")
        .unwrap()
        .append2("00001", "synthetic");
    call.set_sender(Some(":1.31".into()));
    call.set_serial(18);
    call
}

#[test]
fn create_uses_the_selected_lines_reports_and_checks_both_sides_of_list() {
    for slot in Slot::ALL {
        let key = Binding {
            slot,
            generation: 3,
        };
        for reports in [
            None,
            Some(key),
            Some(Binding {
                generation: 4,
                ..key
            }),
        ] {
            let mut queue = Messages::default();
            queue.reports[slot.number() as usize - 1] = reports;
            for fail in [0, 1, 2] {
                let checks = Cell::new(0);
                let mut creates = 0;
                let result = queue.begin_create(
                    &request(),
                    key,
                    false,
                    || {
                        checks.set(checks.get() + 1);
                        Ok(checks.get() != fail)
                    },
                    || {
                        assert_eq!(checks.get(), 1);
                        Ok(vec![])
                    },
                    |fields| {
                        assert_eq!(checks.get(), 2);
                        creates += 1;
                        let enabled = reports == Some(key);
                        assert_eq!(fields.len(), 2 + usize::from(enabled));
                        assert_eq!(fields["number"].0.as_str(), Some("00001"));
                        assert_eq!(fields["text"].0.as_str(), Some("synthetic"));
                        assert_eq!(
                            fields.get("delivery-report-request").map(|v| *v
                                .0
                                .as_any()
                                .downcast_ref::<bool>()
                                .unwrap()),
                            enabled.then_some(true)
                        );
                        Ok(91)
                    },
                );
                if fail == 0 {
                    assert_eq!(result.unwrap(), (vec![], 91));
                    assert_eq!(creates, 1);
                } else {
                    assert_eq!(
                        result.unwrap_err().errorname(),
                        "org.ofono.Error.NotAvailable"
                    );
                    assert_eq!(checks.get(), fail);
                    assert_eq!(creates, 0);
                }
            }
        }
        let busy = fixture::submitted(slot, Instant::now());
        let other = Binding {
            slot: Slot::ALL.into_iter().find(|&s| s != slot).unwrap(),
            ..key
        };
        for (queue, outstanding) in [(&busy, false), (&Messages::default(), true)] {
            let error = queue
                .begin_create(
                    &request(),
                    other,
                    outstanding,
                    || panic!(),
                    || panic!(),
                    |_| panic!(),
                )
                .unwrap_err();
            assert_eq!(error.errorname(), "org.ofono.Error.InProgress");
        }
    }
}

#[test]
fn deleted_child_cannot_hand_its_delayed_read_to_the_next_send() {
    let sent = Instant::now();
    for slot in Slot::ALL {
        let mut queue = fixture::submitted(slot, sent);
        let mut io = Peer::new(&mut queue, sent);
        let key = io.selected.unwrap();
        let draft = io.messages.pending(key).unwrap().draft.clone();
        assert!(receipt::reply(&mut io, &ack(OWNER, 31, None)).is_none());
        let delayed = io.result(Some(5));
        let event = io.messages.deleted(key, &draft).unwrap();
        assert_eq!(event.member().as_deref(), Some("MessageRemoved"));
        assert!(io.messages.deleted(key, &draft).is_none());
        assert!(io.messages.idle(true).is_none());
        let _added = fixture::next(io.messages, key, sent, draft, "/line/message_2".into(), 32);
        assert!(receipt::reply(&mut io, &ack(OWNER, 32, None)).is_none());
        assert!(receipt::reply(&mut io, &delayed).is_none());
        assert!(io.messages.pending(key).unwrap().read.is_some());
        let current = io.result(Some(4));
        assert_ne!(delayed.get_reply_serial(), current.get_reply_serial());
        assert!(receipt::reply(&mut io, &current).is_none());
        changed(io.update(Some(0)).unwrap(), "failed");
        assert!(receipt::reply(&mut io, &delayed).is_none());
        assert_eq!(io.gets.get(), 2);
    }
}

#[test]
fn withdrawal_clears_one_binding_before_removal_without_repeating_completion() {
    let sent = Instant::now();
    for slot in Slot::ALL {
        let mut queue = fixture::submitted(slot, sent);
        let key = queue.pending.as_ref().unwrap().key;
        let first = queue.pending(key).unwrap().path.clone();
        let (event, _) = acknowledge(&mut queue, sent, &ack(OWNER, 31, None), Some(5));
        changed(event.unwrap(), "sent");
        let second = ObjectPath::from("/line/message_2");
        let _added = fixture::next(
            &mut queue,
            key,
            sent,
            "/org/freedesktop/ModemManager1/SMS/8".into(),
            second.clone(),
            32,
        );
        let mut io = Peer::new(&mut queue, sent);
        assert!(receipt::reply(&mut io, &ack(OWNER, 32, None)).is_none());
        let late = io.result(Some(5));
        let successor = Binding {
            generation: key.generation + 1,
            ..key
        };
        let idx = slot.number() as usize - 1;
        io.messages.reports[idx] = Some(key);
        io.messages.incoming.insert(
            "/old".into(),
            Incoming {
                key,
                consumed: false,
            },
        );
        io.messages.seen.insert("/old".into(), key);
        io.messages.seen.insert("/next".into(), successor);
        let events = io.messages.withdraw_line(key);
        assert_eq!(events.len(), 3);
        let mut events = events.into_iter();
        let event = events.next().unwrap();
        assert_eq!(event.path().as_deref(), Some(&*second));
        changed(event, "failed");
        for (event, path) in events.zip([first, second]) {
            assert_eq!(event.member().as_deref(), Some("MessageRemoved"));
            assert_eq!(event.read1::<ObjectPath>().unwrap(), path);
        }
        assert!(!io.messages.reports(key));
        assert!(io.messages.listing(key).is_empty() && io.messages.incoming.is_empty());
        assert_eq!(io.messages.seen.len(), 1);
        assert_eq!(
            io.messages.seen.get(&ObjectPath::from("/next")),
            Some(&successor)
        );
        io.messages.reports[idx] = Some(successor);
        assert!(io.messages.withdraw_line(key).is_empty());
        assert!(io.messages.reports(successor));
        assert!(receipt::reply(&mut io, &late).is_none());
        assert!(io.messages.idle(true).is_none());
    }
}

#[test]
fn an_idle_draft_stays_retired_until_its_own_deleted_notification() {
    use create::Port;
    let sent = Instant::now();
    for slot in Slot::ALL {
        let mut queue = fixture::submitted(slot, sent);
        let item = queue.pending.as_ref().unwrap();
        let (key, draft) = (item.key, item.draft.clone());
        let (event, _) = acknowledge(&mut queue, sent, &ack(OWNER, 31, None), Some(5));
        changed(event.unwrap(), "sent");
        assert!(queue.idle(true).is_some());
        let other = Binding {
            generation: key.generation + 1,
            ..key
        };
        assert!(queue.deleted(other, &draft).is_none());
        let mut io = fixture::Trace::new(key, sent, true);
        *io.messages() = queue;
        let ticket = deferred::Ticket::new(&request(), key, "/modem".into(), 91);
        let mut call = Message::new_method_call(OWNER, ROOT, EXT, "Invoke").unwrap();
        call.set_serial(91);
        let mut result = if gate::Policy::TEST {
            call.method_return().append1(draft.clone())
        } else {
            call.method_return().append1(vec![value(draft.clone())])
        };
        result.set_sender(Some(OWNER.into()));
        assert!(ticket.matches(OWNER, &result));
        let answer = create::submit_created(&mut io, ticket, &[], &result);
        io.verify(&answer, false);
        assert!(io.messages().deleted(key, &draft).is_none());
        let _added = fixture::next(
            io.messages(),
            key,
            sent,
            draft,
            "/line/message_2".into(),
            32,
        );
        assert_eq!(io.messages().pending(key).unwrap().serial, Some(32));
    }
}

#[test]
fn stored_and_incoming_signals_discard_an_older_get_without_finishing() {
    let sent = Instant::now();
    for slot in Slot::ALL {
        for code in 1..=3 {
            for sending in [false, true] {
                for outcome in [0, 5] {
                    let mut queue = fixture::submitted(slot, sent);
                    let mut io = Peer::new(&mut queue, sent);
                    if sending {
                        let event = io.update(Some(4));
                        assert!(io.resolve(event, Some(4)).is_none());
                    }
                    assert!(io.update(Some(5)).is_none());
                    let stale = io.result(Some(5));
                    let reads = io.gets.get();
                    assert!(io.update(Some(code)).is_none());
                    assert!(receipt::reply(&mut io, &stale).is_none());
                    assert_eq!(io.gets.get(), reads);
                    let item = io.messages.pending.as_ref().unwrap();
                    assert_eq!(item.sending, sending);
                    assert_eq!(item.due(), sent + action_limit());
                    assert!(item.read.is_none());
                    // The retired read's timeout cannot expire this child.
                    io.now.set(sent + Duration::from_secs(3));
                    assert!(io.messages.expire_at(io.now.get()).is_none());
                    let event = io.update(Some(outcome));
                    assert!(receipt::reply(&mut io, &stale).is_none());
                    let final_event = io.resolve(event, Some(outcome));
                    if outcome == 5 {
                        changed(final_event.unwrap(), "sent");
                    } else if sending {
                        changed(final_event.unwrap(), "failed");
                    } else {
                        assert!(final_event.is_none());
                        changed(
                            io.messages.expire_at(sent + action_limit()).unwrap(),
                            "failed",
                        );
                    }
                    assert!(receipt::reply(&mut io, &stale).is_none());
                    assert!(io.messages.idle(true).is_some());
                    assert!(io.messages.idle(true).is_none());
                }
            }
        }
    }
}

#[test]
fn invalid_destination_or_empty_text_is_refused_before_list_and_create() {
    for slot in Slot::ALL {
        let queue = Messages::default();
        let key = Binding {
            slot,
            generation: 3,
        };
        let rejected = |to: &str, body: &str| {
            let req = Message::new_method_call(OFONO, "/line", OF_MSG, "SendMessage")
                .unwrap()
                .append2(to, body);
            queue
                .begin_create(&req, key, false, || panic!(), || panic!(), |_| panic!())
                .unwrap_err()
        };
        let code = if gate::Policy::TEST {
            "org.ofono.Error.InvalidArguments"
        } else {
            "org.ofono.Error.InvalidFormat"
        };
        for (to, text) in [("++", "a"), ("0", ""), ("000000000000000000000", "a")] {
            assert_eq!(rejected(to, text).errorname(), code);
        }
        assert_eq!(
            rejected("0", &"x".repeat(255 * 153 + 1)).errorname(),
            "org.ofono.Error.InvalidArguments"
        );
    }
}
