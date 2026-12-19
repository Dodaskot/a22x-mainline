//! Paired with the unchanged D18 oFono owner on the host. This half uses
//! only the production SMS state machine and in-memory D-Bus messages.
use super::*;
#[path = "../../../tests/ofono_sms/cases.rs"]
mod cases;
use cases::{Action, Event, Observation, CASES};

struct Subject {
    messages: Messages,
    key: Binding,
    path: ObjectPath,
    radio: ObjectPath,
    draft: ObjectPath,
    inspections: usize,
}

impl Subject {
    fn new(slot: Slot, now: Instant) -> Self {
        let item = pending(slot, now);
        assert_eq!(item.serial, Some(31));
        Self {
            key: item.key,
            path: item.path.clone(),
            radio: item.radio.clone(),
            draft: item.draft.clone(),
            messages: Messages {
                pending: Some(item),
                ..Default::default()
            },
            inspections: 0,
        }
    }

    fn action(&mut self, action: Action, now: Instant) -> Option<Message> {
        // The real dispatch loop retires old terminal objects at the
        // beginning of a turn, before handling a new state or a removal.
        let removed = self.messages.idle(matches!(action, Action::Idle));
        if matches!(action, Action::Idle) {
            return removed;
        }
        assert!(removed.is_none());
        match action {
            Action::Return4 => {
                let reply = ack(OWNER, 31, None);
                assert_eq!(reply.msg_type(), MessageType::MethodReturn);
                let expected = self
                    .messages
                    .pending(self.key)
                    .is_some_and(|p| p.serial == Some(31) && !p.sending);
                let (event, gets) = receipts::acknowledge(&mut self.messages, now, &reply, Some(4));
                assert_eq!(gets, usize::from(expected));
                self.inspections += gets;
                if expected {
                    assert_eq!(self.inspections, 1);
                }
                event
            }
            Action::State(code) => {
                receipts::change(&mut self.messages, now, Some(code), Some(code))
            }
            Action::Deleted => self.messages.deleted(self.key, &self.draft),
            Action::Inspect => None,
            Action::Idle => unreachable!(),
        }
    }

    fn event(&self, message: Option<Message>) -> Event {
        let Some(m) = message else {
            return Event::Quiet;
        };
        assert_eq!(m.msg_type(), MessageType::Signal);
        match (m.interface().as_deref(), m.member().as_deref()) {
            (Some(OF_SMS), Some("PropertyChanged")) => {
                assert_eq!(m.path().as_deref(), Some(&*self.path));
                let (field, Variant(state)) = m.read2::<String, Variant<String>>().unwrap();
                assert_eq!(field, "State");
                Event::PropertyChanged(state)
            }
            (Some(OF_MSG), Some("MessageRemoved")) => {
                assert_eq!(m.path().as_deref(), Some(&*self.radio));
                assert_eq!(m.read1::<ObjectPath>().unwrap(), self.path);
                Event::MessageRemoved
            }
            _ => panic!("unexpected oFono signal"),
        }
    }

    fn inspect(&mut self, event: Event) -> Observation {
        let state = |fields: &Props| {
            assert_eq!(fields.len(), 1);
            fields["State"].0.as_str().unwrap().to_owned()
        };
        // Two separate method turns with queued requests. A final message
        // is readable until the idle turn. An absent child is undiscoverable.
        assert!(self.messages.idle(false).is_none());
        let properties = self.messages.properties(self.key).as_ref().map(state);
        assert_eq!(
            self.messages.visible(self.key).map(|(path, _)| path),
            properties.as_ref().map(|_| &self.path)
        );
        assert!(self.messages.idle(false).is_none());
        let listing = match self.messages.listing(self.key).as_slice() {
            [] => None,
            [(path, fields)] => {
                assert_eq!(path, &self.path);
                Some(state(fields))
            }
            _ => panic!("duplicate child"),
        };
        let pending = self.messages.pending(self.key);
        if let Some(p) = pending {
            assert_eq!(p.draft, self.draft);
            assert_eq!(p.serial.is_none(), self.inspections == 1);
        }
        Observation {
            event,
            properties,
            listing,
            sending: pending.is_some_and(|p| p.sending),
            inspections: self.inspections,
        }
    }
}

#[test]
fn d18_pending_reply_progress_reads_idle_and_deleted() {
    let mut reference = include_str!("../../../tests/ofono_sms/d18.tsv").lines();
    assert_eq!(reference.clone().count(), 100);
    for slot in Slot::ALL {
        let number = slot.number();
        for &(name, actions) in CASES {
            let start = Instant::now();
            let mut subject = Subject::new(slot, start);
            for (step, &action) in actions.iter().enumerate() {
                let now = start + Duration::from_secs(step as u64);
                let signal = subject.action(action, now);
                let event = subject.event(signal);
                let row = subject.inspect(event).tsv(number, name, step, action);
                assert_eq!(reference.next(), Some(row.as_str()), "{name} step {step}");
                println!("R49_OFONO_SMS\t{row}");
            }
            assert!(subject.messages.visible(subject.key).is_none());
            assert!(subject.messages.idle(true).is_none());
        }
    }
    assert_eq!(reference.next(), None, "unconsumed D18 rows");
}
