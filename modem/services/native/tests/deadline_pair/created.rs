//! In-memory transport for Create completion. Only identifiers, MM property
//! codes, headers and a synthetic clock are needed.
use super::*;

const DRAFT: &str = "/org/freedesktop/ModemManager1/SMS/7";

#[derive(Clone, Copy, PartialEq, Debug)]
enum Step {
    List,
    State,
    Pdu,
    Allocate,
    Send,
    Added,
}
use Step::*;
const FLOW: [Step; 6] = [List, State, Pdu, Allocate, Send, Added];

#[derive(Clone, Copy)]
enum Change {
    Timeout,
    Lost,
    Replaced,
    Refuse,
}

pub(crate) struct Trace {
    key: Binding,
    now: Instant,
    current: bool,
    state: u32,
    kind: u32,
    draft: ObjectPath,
    path: ObjectPath,
    serial: u32,
    event: Option<Message>,
    list: Vec<ObjectPath>,
    messages: Messages,
    steps: Vec<Step>,
    change: Option<(Step, Change)>,
}

impl Trace {
    pub(crate) fn new(key: Binding, now: Instant, current: bool) -> Self {
        Self {
            key,
            now,
            current,
            state: 0,
            kind: 2,
            draft: DRAFT.into(),
            path: format!("/line/message_{}_1", key.slot.number()).into(),
            serial: 31,
            event: None,
            list: vec![DRAFT.into()],
            messages: Messages::default(),
            steps: vec![],
            change: None,
        }
    }

    fn step(&mut self, step: Step) -> Action<()> {
        self.steps.push(step);
        if let Some((_, change)) = self.change.filter(|(target, _)| *target == step) {
            match change {
                Change::Timeout => self.now += Duration::from_millis(1),
                Change::Lost => self.current = false,
                Change::Replaced => self.key.generation += 1,
                Change::Refuse => return Err(unavailable()),
            }
        }
        Ok(())
    }

    pub(crate) fn verify(&self, answer: &Message, accepted: bool) {
        if accepted {
            assert_eq!(self.steps, FLOW);
            assert_eq!(answer.msg_type(), MessageType::MethodReturn);
            let pending = self.messages.pending(self.key).unwrap();
            assert_eq!(pending.path, answer.read1::<ObjectPath>().unwrap());
            assert_eq!(pending.path, self.path);
            assert_eq!(pending.draft, self.draft);
            assert_eq!(pending.serial, Some(self.serial));
            assert!(self.event.is_some());
            assert_eq!(pending.deadline, self.now + action_limit());
        } else {
            assert_eq!(answer.msg_type(), MessageType::Error);
            assert!(self.steps.is_empty() && self.messages.pending.is_none());
        }
    }

    fn radio(&self) -> &str {
        self.path.rsplit_once('/').unwrap().0
    }

    fn create(&mut self, sent: Instant, before: &[ObjectPath]) -> Message {
        let mut req = Message::new_method_call(OFONO, self.radio(), OF_MSG, "SendMessage").unwrap();
        req.set_sender(Some(":1.31".into()));
        req.set_serial(18);
        let mut t = Ticket::new(&req, self.key, "/modem".into(), 91);
        t.start_sent(91, sent);
        let mut call = Message::new_method_call(":1.43", ROOT, EXT, "Invoke").unwrap();
        call.set_serial(91);
        let draft = self.draft.clone();
        let mut reply = if gate::Policy::TEST {
            call.method_return().append1(draft)
        } else {
            call.method_return().append1(vec![value(draft)])
        };
        reply.set_sender(Some(":1.43".into()));
        assert!(t.matches(":1.43", &reply));
        let answer = submit_created(self, t, before, &reply);
        assert_eq!(answer.destination().as_deref(), Some(":1.31"));
        assert_eq!(answer.get_reply_serial(), Some(18));
        answer
    }
}

impl Port for Trace {
    fn now(&self) -> Instant {
        self.now
    }
    fn messages(&mut self) -> &mut Messages {
        &mut self.messages
    }
    fn current(&self, ticket: &Ticket, draft: Option<&ObjectPath>) -> Action<bool> {
        assert_eq!(ticket.key.slot, self.key.slot);
        assert_eq!(&*ticket.modem, "/modem");
        assert_eq!(&*ticket.radio, self.radio());
        if let Some(path) = draft {
            assert_eq!(path, &self.draft);
        }
        Ok(self.current && ticket.key == self.key)
    }
    fn list(&mut self, modem: &ObjectPath) -> Action<Vec<ObjectPath>> {
        assert_eq!(&**modem, "/modem");
        self.step(List)?;
        Ok(self.list.clone())
    }
    fn property(&mut self, draft: &ObjectPath, name: &str) -> Action<u32> {
        assert_eq!(draft, &self.draft);
        match name {
            "State" => self.step(State).map(|()| self.state),
            "PduType" => self.step(Pdu).map(|()| self.kind),
            _ => panic!("unexpected property read"),
        }
    }
    fn allocate(&mut self, radio: &ObjectPath) -> Action<ObjectPath> {
        assert_eq!(&**radio, self.radio());
        self.step(Allocate)?;
        Ok(self.path.clone())
    }
    fn submit(&mut self, ticket: &Ticket, draft: &ObjectPath) -> Action<u32> {
        assert_eq!(ticket.key, self.key);
        assert_eq!(draft, &self.draft);
        assert!(self.current && self.now < ticket.deadline);
        assert!(!self.steps.contains(&Send));
        self.step(Send)?;
        Ok(self.serial)
    }
    fn added(&mut self, event: Message) -> Action<()> {
        let pending = self.messages.pending(self.key).unwrap();
        assert_eq!(event.path().as_deref(), Some(&*pending.radio));
        assert_eq!(event.interface().as_deref(), Some(OF_MSG));
        assert_eq!(event.member().as_deref(), Some("MessageAdded"));
        let (path, fields) = event.read2::<ObjectPath, Props>().unwrap();
        assert_eq!(path, pending.path);
        assert_eq!(fields.len(), 1);
        assert_eq!(fields["State"].0.as_str(), Some("pending"));
        self.step(Added)?;
        assert!(self.event.replace(event).is_none());
        Ok(())
    }
}

fn key(slot: Slot) -> Binding {
    Binding {
        slot,
        generation: 3,
    }
}

pub(crate) fn submitted(slot: Slot, sent: Instant) -> Messages {
    let mut trace = Trace::new(key(slot), sent, true);
    let answer = trace.create(sent, &[]);
    trace.verify(&answer, true);
    trace.messages
}

/// Run the same transition against an existing queue, retaining earlier
/// terminal children. Return the actual MessageAdded emitted by the owner.
pub(crate) fn next(
    messages: &mut Messages,
    key: Binding,
    sent: Instant,
    draft: ObjectPath,
    path: ObjectPath,
    serial: u32,
) -> Message {
    let before: Vec<_> = messages
        .terminal
        .iter()
        .filter(|t| t.key == key)
        .map(|t| t.draft.clone())
        .collect();
    let mut trace = Trace::new(key, sent, true);
    trace.list = before.clone();
    trace.list.push(draft.clone());
    trace.draft = draft;
    trace.path = path;
    trace.serial = serial;
    trace.messages = std::mem::take(messages);
    let answer = trace.create(sent, &before);
    trace.verify(&answer, true);
    *messages = trace.messages;
    trace.event.unwrap()
}

#[test]
fn create_deadline_and_owner_are_live_between_draft_replies() {
    let sent = Instant::now();
    for slot in Slot::ALL {
        let last = sent + action_limit() - Duration::from_millis(1);
        for (index, step) in [List, State, Pdu].into_iter().enumerate() {
            for change in [
                Change::Lost,
                Change::Replaced,
                Change::Timeout,
                Change::Refuse,
            ] {
                let mut trace = Trace::new(key(slot), last, true);
                trace.change = Some((step, change));
                let mut answer = trace.create(sent, &[]);
                let code = if matches!(change, Change::Timeout) {
                    "org.ofono.Error.Timedout"
                } else {
                    "org.ofono.Error.NotAvailable"
                };
                assert_eq!(answer.as_result().unwrap_err().name(), Some(code));
                assert_eq!(trace.steps, FLOW[..=index]);
                assert!(trace.messages.pending.is_none());
            }
        }
        let mut trace = Trace::new(key(slot), last, true);
        trace.change = Some((Allocate, Change::Timeout));
        let mut answer = trace.create(sent, &[]);
        assert_eq!(
            answer.as_result().unwrap_err().name(),
            Some("org.ofono.Error.Timedout")
        );
        assert_eq!(trace.steps, FLOW[..4]);
    }
}

#[test]
fn only_a_new_unclaimed_submit_draft_reaches_send() {
    let sent = Instant::now();
    for slot in Slot::ALL {
        for case in [
            "existing",
            "absent",
            "duplicate",
            "state",
            "pdu",
            "incoming",
            "busy",
            "terminal",
        ] {
            let mut trace = Trace::new(key(slot), sent, true);
            let mut before = vec![];
            match case {
                "existing" => before.push(DRAFT.into()),
                "absent" => trace.list.clear(),
                "duplicate" => trace.list.push(DRAFT.into()),
                "state" => trace.state = 4,
                "pdu" => trace.kind = 1,
                "incoming" => {
                    trace.messages.incoming.insert(
                        DRAFT.into(),
                        Incoming {
                            key: key(slot),
                            consumed: false,
                        },
                    );
                }
                "busy" => trace.messages = submitted(slot, sent),
                "terminal" => {
                    trace.messages = submitted(slot, sent);
                    trace.messages.finish(Completion::Sent).unwrap();
                }
                _ => unreachable!(),
            }
            assert_eq!(
                trace.create(sent, &before).msg_type(),
                MessageType::Error,
                "{case}"
            );
            assert!(!trace.steps.contains(&Send), "{case}");
        }
    }
}

#[test]
fn create_preserves_a_different_terminal_draft_until_idle() {
    let sent = Instant::now();
    for slot in Slot::ALL {
        let mut queue = submitted(slot, sent);
        let prior = queue.pending(key(slot)).unwrap().path.clone();
        queue.finish(Completion::Sent).unwrap();
        let event = next(
            &mut queue,
            key(slot),
            sent + Duration::from_millis(1),
            "/org/freedesktop/ModemManager1/SMS/8".into(),
            "/line/message_2".into(),
            32,
        );
        assert_eq!(event.read1::<ObjectPath>().unwrap(), "/line/message_2");
        let removed = queue.idle(true).unwrap();
        assert_eq!(removed.read1::<ObjectPath>().unwrap(), prior);
        let current = queue.pending(key(slot)).unwrap();
        assert_eq!(current.serial, Some(32));
        assert_eq!(&*current.path, "/line/message_2");
    }
}

#[test]
fn one_send_attempt_even_if_transport_or_publication_fails() {
    let sent = Instant::now();
    for slot in Slot::ALL {
        for step in [Send, Added] {
            let mut trace = Trace::new(key(slot), sent, true);
            trace.change = Some((step, Change::Refuse));
            assert_eq!(trace.create(sent, &[]).msg_type(), MessageType::Error);
            assert_eq!(trace.steps, FLOW[..if step == Send { 5 } else { 6 }]);
            assert_eq!(trace.messages.pending(key(slot)).is_some(), step == Added);
        }
    }
}
