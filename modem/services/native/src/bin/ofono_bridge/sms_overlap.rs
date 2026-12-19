//! Paired with tests/ofono_sms/overlap_oracle.rs. All paths and serials are
//! synthetic. No bus, SMS contents, wall-clock delays or interpreter.
use super::super::create::fixture;
use super::*;
#[path = "../../../tests/ofono_sms/overlap_cases.rs"]
mod scenarios;
use scenarios::{Action, Event, State, View, CASES, INITIAL};

struct Queue {
    messages: Messages,
    start: Instant,
    key: Binding,
    radio: ObjectPath,
    paths: [ObjectPath; 2],
    drafts: [ObjectPath; 2],
    current: usize,
    gets: usize,
}

impl Queue {
    fn new(slot: Slot) -> Self {
        let start = Instant::now();
        let messages = fixture::submitted(slot, start);
        let item = messages.pending.as_ref().unwrap();
        Self {
            key: item.key,
            paths: [
                item.path.clone(),
                format!("{}/message_2", item.radio).into(),
            ],
            drafts: [
                item.draft.clone(),
                "/org/freedesktop/ModemManager1/SMS/8".into(),
            ],
            radio: item.radio.clone(),
            start,
            messages,
            current: 0,
            gets: 0,
        }
    }

    fn inspect(&self) -> View {
        let listing = self.messages.listing(self.key);
        let mut rows = listing.iter();
        let mut visible = self.messages.views(self.key);
        let mut states = [State::Absent; 2];
        let other = Binding {
            generation: self.key.generation + 1,
            ..self.key
        };
        assert!(self.messages.listing(other).is_empty());
        for (i, path) in self.paths.iter().enumerate() {
            assert!(self.messages.properties_at(other, path).is_none());
            let Some(fields) = self.messages.properties_at(self.key, path) else {
                continue;
            };
            assert_eq!(fields.len(), 1);
            let value = fields["State"].0.as_str().unwrap();
            let (listed, props) = rows.next().unwrap();
            assert_eq!(listed, path);
            assert_eq!(props["State"].0.as_str(), Some(value));
            assert_eq!(visible.next(), Some((path, value)));
            let sending = self
                .messages
                .pending(self.key)
                .is_some_and(|p| &p.path == path && p.sending);
            states[i] = State::from_public(value, sending);
        }
        assert!(rows.next().is_none() && visible.next().is_none());
        View(states, self.gets)
    }

    fn event(&self, m: Message) -> Event {
        assert_eq!(m.msg_type(), MessageType::Signal);
        let index = |s: &str| self.paths.iter().position(|p| **p == *s).unwrap();
        match (m.interface().as_deref(), m.member().as_deref()) {
            (Some(OF_SMS), Some("PropertyChanged")) => {
                let (name, Variant(value)) = m.read2::<String, Variant<String>>().unwrap();
                assert_eq!(name, "State");
                Event::Changed(index(&m.path().unwrap()), State::from_public(&value, false))
            }
            (Some(OF_MSG), Some("MessageRemoved")) => {
                assert_eq!(m.path().as_deref(), Some(&*self.radio));
                Event::Removed(index(&m.read1::<ObjectPath>().unwrap()))
            }
            (Some(OF_MSG), Some("MessageAdded")) => {
                assert_eq!(m.path().as_deref(), Some(&*self.radio));
                let (path, fields) = m.read2::<ObjectPath, Props>().unwrap();
                assert_eq!(fields["State"].0.as_str(), Some("pending"));
                Event::Added(index(&path))
            }
            _ => panic!("unexpected signal"),
        }
    }

    fn step(&mut self, action: Action) -> Vec<Event> {
        if matches!(action, Action::Idle) {
            let mut events = Vec::new();
            while let Some(removed) = self.messages.idle(true) {
                events.push(self.event(removed));
            }
            return events;
        }
        assert!(self.messages.idle(false).is_none());
        let now = match action {
            Action::NoReply(ms, _) => {
                // Production uses D18 LONG. The separate replay fixture
                // uses 31s, so preserve the same distance to its boundary.
                if !gate::Policy::TEST {
                    assert_eq!(action_limit(), Duration::from_millis(120_000));
                }
                self.start + action_limit() - Duration::from_millis(120_000 - ms)
            }
            _ => self.start,
        };
        let expired = self.messages.expire_at(now);
        let event = match action {
            Action::Next => {
                assert_eq!(self.current, 0);
                assert!(self.messages.can_create());
                assert!(self
                    .messages
                    .terminal
                    .iter()
                    .all(|m| m.draft != self.drafts[1]));
                self.current = 1;
                let added = fixture::next(
                    &mut self.messages,
                    self.key,
                    now,
                    self.drafts[1].clone(),
                    self.paths[1].clone(),
                    32,
                );
                assert!(!self.messages.can_create());
                let current = self.messages.pending.as_mut().unwrap();
                assert!(current.take_ack(OWNER, &ack(OWNER, 31, None)).is_none());
                assert_eq!(current.serial, Some(32));
                Some(added)
            }
            Action::Reply(_) | Action::NoReply(..) => {
                let (error, state) = match action {
                    Action::Reply(code) => (None, code),
                    Action::NoReply(_, code) => {
                        (Some("org.freedesktop.DBus.Error.NoReply"), Some(code))
                    }
                    _ => unreachable!(),
                };
                let message = ack(OWNER, 31 + self.current as u32, error);
                if let Some(item) = self.messages.pending.as_ref() {
                    assert!(expired.is_none());
                    let expected = usize::from(!item.sending);
                    let (event, gets) =
                        receipts::acknowledge(&mut self.messages, now, &message, state);
                    assert_eq!(gets, expected);
                    self.gets += gets;
                    event
                } else {
                    assert!(expired.is_some());
                    expired
                }
            }
            Action::Invalidate | Action::Signal(..) => {
                let (signal, state) = match action {
                    Action::Signal(code, read) => (Some(code), Some(read)),
                    _ => (None, None),
                };
                if let Some(item) = self.messages.pending.as_ref() {
                    assert_eq!(item.draft, self.drafts[self.current]);
                    receipts::change(&mut self.messages, now, signal, state)
                } else {
                    None
                }
            }
            Action::Delete(i) => self.messages.deleted(self.key, &self.drafts[i]),
            Action::Idle => unreachable!(),
        };
        event.into_iter().map(|m| self.event(m)).collect()
    }
}

#[test]
fn d18_overlapping_sms_order_reads_and_deadline() {
    for slot in Slot::ALL {
        for &(name, steps) in CASES {
            let mut queue = Queue::new(slot);
            let mut before = queue.inspect();
            assert_eq!(before, INITIAL);
            for (i, &step) in steps.iter().enumerate() {
                let events = queue.step(step.action);
                let after = queue.inspect();
                assert_eq!(after, step.rust, "{name} {i}");
                let row = step.row(before, after, events);
                println!("R51_OFONO_SMS\t{}\t{name}\t{i}\t{row}", slot.number());
                before = after;
            }
            assert!(queue.messages.pending.is_none());
            assert!(queue.messages.terminal.is_empty());
        }
    }
}

#[test]
fn busy_turns_bound_the_queue_before_create_and_retire_in_order() {
    let limit = usize::from(IDLE_TURNS);
    let path = |id: usize| ObjectPath::from(format!("/line/message_{id}"));
    let check = |event: Message, id| {
        assert_eq!(event.member().as_deref(), Some("MessageRemoved"));
        assert_eq!(event.read1::<ObjectPath>().unwrap(), path(id));
    };
    for slot in Slot::ALL {
        let key = Binding {
            slot,
            generation: 3,
        };
        let mut messages = Messages::default();
        let mut accepted = 0;
        let mut removed = 0;
        let mut blocked = 0;
        // Stress the maximum possible arrival rate, one completion per turn.
        for turn in 0..3 * limit {
            if let Some(event) = messages.idle(false) {
                assert!(turn > limit);
                check(event, removed);
                removed += 1;
            }
            if !messages.can_create() {
                assert_eq!(messages.terminal.len(), limit);
                assert!(messages.pending.is_none());
                assert!(messages.terminal.iter().all(|t| t.state == "sent"));
                blocked += 1;
                continue;
            }
            let draft = format!("/org/freedesktop/ModemManager1/SMS/{accepted}");
            let now = Instant::now();
            let added = fixture::next(
                &mut messages,
                key,
                now,
                draft.into(),
                path(accepted),
                accepted as u32 + 100,
            );
            assert_eq!(added.read1::<ObjectPath>().unwrap(), path(accepted));
            assert!(!messages.can_create());
            let result = messages
                .pending
                .as_mut()
                .unwrap()
                .observe(Some(5), Some(5), now);
            let changed = messages.finish(result).unwrap();
            assert_eq!(changed.path().as_deref(), Some(&*path(accepted)));
            assert_eq!(
                changed.read2::<String, Variant<String>>().unwrap().1 .0,
                "sent"
            );
            accepted += 1;
            assert_eq!(messages.terminal.len(), accepted - removed);
            assert!(messages.terminal.len() <= limit);
        }
        assert!(blocked >= 2 && removed > limit);
        while let Some(event) = messages.idle(true) {
            check(event, removed);
            removed += 1;
        }
        assert_eq!(removed, accepted);
        assert!(messages.can_create());
        assert!(messages.views(key).next().is_none());
        assert!(!messages.wait().is_zero());
    }
}

#[test]
fn withdrawal_and_deleted_leave_other_bindings_intact() {
    let [a, b] = Slot::ALL;
    let old = Binding {
        slot: a,
        generation: 3,
    };
    let other = Binding {
        slot: b,
        generation: 3,
    };
    let next = Binding {
        generation: 4,
        ..old
    };
    let mut messages = Messages::default();
    for (i, key) in [old, other, old, next].into_iter().enumerate() {
        let draft = format!("/org/freedesktop/ModemManager1/SMS/{i}");
        let path = format!("/line{}_{}/message_{i}", key.slot.number(), key.generation);
        let _added = fixture::next(
            &mut messages,
            key,
            Instant::now(),
            draft.into(),
            path.into(),
            100 + i as u32,
        );
        messages.finish(Completion::Sent).unwrap();
    }
    let draft: ObjectPath = "/org/freedesktop/ModemManager1/SMS/3".into();
    assert!(messages.deleted(old, &draft).is_none());
    assert_eq!(messages.views(old).count(), 2);
    assert!(messages.remove(old).is_some());
    assert!(messages.remove(old).is_some());
    assert!(messages.remove(old).is_none());
    assert_eq!(messages.views(other).count(), 1);
    assert_eq!(messages.views(next).count(), 1);
    assert!(messages.deleted(next, &draft).is_some());
    assert!(messages.deleted(next, &draft).is_none());
    assert!(messages.remove(other).is_some());
    assert!(messages.idle(true).is_none());
}
