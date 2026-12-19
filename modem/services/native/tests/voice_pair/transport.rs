//! Only the MM inventory, property reads and outbound serials are synthetic.
//! DialPort makes the same decisions here and in the active owner.
use super::*;
use std::cell::Cell;

const MODEM: &str = "/modem";

pub(super) struct Port<'a> {
    calls: &'a mut Calls,
    queue: &'a Queue,
    key: Binding,
    expected_number: Option<&'a str>,
    objects: Vec<(&'static str, &'static str, i32)>,
    reads: Cell<u8>,
    last: i32,
    lost_client: bool,
    replaced: bool,
    direction: Option<i32>,
    release_after: bool,
    pub(super) issued: Option<&'static str>,
    pub(super) sent: [u8; 2],
}

impl<'a> Port<'a> {
    pub(super) fn new(key: Binding, calls: &'a mut Calls, queue: &'a Queue) -> Self {
        Self {
            calls,
            queue,
            key,
            expected_number: Some("00001"),
            objects: vec![],
            reads: Cell::new(0),
            last: 0,
            lost_client: false,
            replaced: false,
            direction: None,
            release_after: false,
            issued: None,
            sent: [0; 2],
        }
    }

    pub(super) fn created(&mut self, state: i32) {
        self.objects = vec![(MODEM, SOURCE, state)];
        self.last = state;
        self.reads.set(0);
    }

    pub(super) fn inventory_for(&mut self, case: Case) {
        if case.event != "empty" {
            self.created(case.initial());
        }
        if case.event == "many" {
            self.objects.push((MODEM, OTHER, 5));
        }
    }
}

impl DialPort for Port<'_> {
    fn published(&self) -> (&Queue, &Calls) {
        assert!(
            self.expected_number.is_some(),
            "invalid Dial read the call inventory"
        );
        (self.queue, self.calls)
    }
    fn line(&self, key: Binding, target: Option<&ObjectPath>) -> ActionResult<ObjectPath> {
        assert_eq!(key, self.key);
        assert!(target.is_none() || target.is_some_and(|s| s == SOURCE));
        if self.replaced && self.reads.get() >= 2 {
            return Err(unavailable());
        }
        Ok(MODEM.into())
    }
    fn visit(
        &self,
        mut f: impl FnMut(&ObjectPath, ObjectPath) -> ActionResult<()>,
    ) -> ActionResult<()> {
        for &(line, path, _) in &self.objects {
            f(&line.into(), path.into())?;
        }
        Ok(())
    }
    fn read_i32(&self, path: &ObjectPath, prop: &str) -> ActionResult<i32> {
        let (_, _, code) = *self.objects.iter().find(|(_, p, _)| path == *p).unwrap();
        match prop {
            "Direction" => Ok(self
                .direction
                .unwrap_or(if matches!(code, 3 | 6) { 1 } else { 2 })),
            "State" if path == SOURCE => {
                self.reads.set(self.reads.get() + 1);
                Ok(if self.reads.get() == 1 {
                    code
                } else {
                    self.last
                })
            }
            "State" => Ok(code),
            _ => panic!("unexpected property"),
        }
    }
    fn create(&mut self, key: Binding, modem: &ObjectPath, fields: Props) -> ActionResult<u32> {
        assert_eq!(key, self.key);
        assert_eq!(modem, MODEM);
        assert_eq!(fields.len(), 1);
        assert_eq!(fields["number"].0.as_str(), self.expected_number);
        self.sent[0] += 1;
        Ok(91)
    }
    fn client(&self, ticket: &Ticket) -> bool {
        assert_eq!(ticket.caller().as_deref(), Some(CLIENT));
        !(self.lost_client && self.reads.get() >= 2)
    }
    fn start(&mut self, ticket: &Ticket, source: &ObjectPath) -> ActionResult<u32> {
        assert_eq!(ticket.key, self.key);
        assert_eq!(source, SOURCE);
        assert_eq!(self.reads.get(), 2);
        self.sent[1] += 1;
        Ok(92)
    }
    fn live(&mut self, ticket: &Ticket, source: &ObjectPath) -> ActionResult<Outcome> {
        project(self.calls, ticket.key, source, self.last);
        Ok(Outcome::Answer(Some(
            self.calls.outgoing(ticket, source)?.clone(),
        )))
    }
}

impl ControlPort for Port<'_> {
    fn control_line(
        &self,
        key: Binding,
        source: &ObjectPath,
        member: &str,
    ) -> ActionResult<(ObjectPath, bool)> {
        assert_eq!(source, SOURCE);
        assert_eq!(key, self.key);
        if self.replaced && self.reads.get() != 0 {
            return Err(unavailable());
        }
        Ok((MODEM.into(), member == "Hangup" && self.release_after))
    }

    fn controls(&mut self) -> &mut Calls {
        self.calls
    }

    fn issue(
        &mut self,
        key: Binding,
        source: &ObjectPath,
        member: &'static str,
    ) -> ActionResult<u32> {
        assert_eq!(source, SOURCE);
        assert_eq!(key, self.key);
        assert_eq!(self.reads.get(), 1);
        assert!(self.issued.replace(member).is_none());
        Ok(91)
    }
}

#[test]
fn current_single_target_controls_cannot_act_on_cached_state_or_cross_cards() {
    for slot in Slot::ALL {
        let k = key(slot);
        let queue = Queue::default();
        for (method, live, direction, expected) in [
            ("Answer", 3, 1, Some("Accept")),
            ("Answer", 3, 2, None),
            ("Answer", 6, 1, None),
            ("Answer", 4, 1, None),
            ("Hangup", 7, 2, None),
            ("Hangup", 0, 2, None),
            ("HangupAll", 6, 1, None),
            ("HangupAll", 4, 2, Some("Hangup")),
        ] {
            for change in ["none", "replacement", "another-leg"] {
                let mut calls = Calls::default();
                project(
                    &mut calls,
                    k,
                    SOURCE,
                    if method == "Answer" { 3 } else { 4 },
                );
                let mut io = Port::new(k, &mut calls, &queue);
                io.created(live);
                io.direction = Some(direction);
                io.replaced = change == "replacement";
                if change == "another-leg" {
                    io.objects.push(("/other", OTHER, 0));
                }
                let (path, iface) = if method == "HangupAll" {
                    (RADIO, OF_VOICE)
                } else {
                    (PUBLIC, OF_CALL)
                };
                let req = Message::new_method_call(OFONO, path, iface, method).unwrap();
                let result = io.begin_control(&req, k);
                let wanted = expected.filter(|_| change == "none");
                assert_eq!(io.issued, wanted, "{method} {change}");
                assert_eq!(result.is_ok(), wanted.is_some());
                assert_eq!(
                    io.calls.items[&ObjectPath::from(SOURCE)].submitted,
                    wanted.is_some()
                );
            }
        }
    }
}

#[test]
fn terminal_release_after_an_unanswered_accept_needs_its_own_grant() {
    let request = Message::new_method_call(OFONO, PUBLIC, OF_CALL, "Hangup").unwrap();
    for slot in Slot::ALL {
        let k = key(slot);
        let queue = Queue::default();
        for granted in [false, true] {
            let mut calls = Calls::default();
            project(&mut calls, k, SOURCE, 3);
            let _ = calls
                .arm_control(&SOURCE.into(), k, "Accept", false)
                .unwrap();
            let mut io = Port::new(k, &mut calls, &queue);
            io.created(3);
            io.release_after = granted;
            assert_eq!(io.begin_control(&request, k).is_ok(), granted);
            assert_eq!(io.issued, granted.then_some("Hangup"));
            assert!(io.begin_control(&request, k).is_err());
        }
    }
}

fn request() -> Message {
    dial_request("00001", "default")
}

fn dial_request(number: &str, clir: &str) -> Message {
    let mut m = Message::new_method_call(OFONO, RADIO, OF_VOICE, "Dial")
        .unwrap()
        .append2(number, clir);
    m.set_serial(18);
    m.set_sender(Some(CLIENT.into()));
    validate_with(&m, OF_VOICE, "Dial", methods).unwrap();
    m
}

#[test]
fn dial_number_boundary_and_clir_precedence_on_both_slots() {
    // D18 Dial checks the 1..=80 ASCII body before CLIR, excluding the leading '+'.
    let max = "0*#0".repeat(20);
    let with_plus = format!("+{max}");
    let too_long = format!("{max}0");
    let too_long_plus = format!("+{too_long}");
    let valid = ["0", "*", "#", "+0", "+#", "*0#", &max, &with_plus];
    let invalid = [
        "",
        "+",
        "++0",
        "0+",
        " 0",
        "0 ",
        "0\n",
        "0-",
        "０",
        "α",
        &too_long,
        &too_long_plus,
    ];
    for slot in Slot::ALL {
        let k = key(slot);
        for (number, ok) in valid
            .into_iter()
            .map(|n| (n, true))
            .chain(invalid.into_iter().map(|n| (n, false)))
        {
            for (clir, clir_error) in [
                ("", None),
                ("default", None),
                ("enabled", Some("NotImplemented")),
                ("disabled", Some("NotImplemented")),
                ("unknown", Some("InvalidArguments")),
                ("Default", Some("InvalidArguments")),
            ] {
                let expected = if ok {
                    clir_error
                } else {
                    Some("InvalidFormat")
                };
                let mut calls = Calls::default();
                let queue = Queue::default();
                let mut io = Port::new(k, &mut calls, &queue);
                io.expected_number = expected.is_none().then_some(number);
                let message = dial_request(number, clir);
                match (io.dial(&message, k), expected) {
                    (Ok((Step::Create(history), 91)), None) => {
                        assert!(history.is_empty());
                        assert_eq!(io.sent, [1, 0]);
                    }
                    (Err(error), Some(name)) => {
                        assert_eq!(status(error.to_message(&message), true), name);
                        assert_eq!(io.sent, [0, 0]);
                    }
                    _ => panic!("unexpected Dial result for CLIR {clir:?}"),
                }
            }
        }
    }
}

#[test]
fn any_preexisting_draft_or_live_call_blocks_create_on_either_line() {
    for slot in Slot::ALL {
        let k = key(slot);
        let mut calls = Calls::default();
        let queue = Queue::default();
        let mut io = Port::new(k, &mut calls, &queue);
        for line in [MODEM, "/other"] {
            for code in 0..=6 {
                io.objects = vec![(line, SOURCE, code)];
                assert!(io.dial(&request(), k).is_err());
            }
        }
        io.objects = vec![(MODEM, SOURCE, 7), ("/other", SOURCE, 7)];
        io.last = 7;
        assert!(io.dial(&request(), k).is_err());
        assert_eq!(io.sent, [0, 0]);
    }
}

#[test]
fn only_the_new_current_bound_draft_can_start_once() {
    for slot in Slot::ALL {
        let k = key(slot);
        for event in [
            "ok", "reused", "moved", "alias", "second", "client", "card", "live",
        ] {
            let mut calls = Calls::default();
            let queue = Queue::default();
            let mut io = Port::new(k, &mut calls, &queue);
            let previous = if event == "reused" { SOURCE } else { OTHER };
            io.objects = vec![("/other", previous, 7)];
            let request = request();
            let (Step::Create(before), serial) = io.dial(&request, k).unwrap() else {
                panic!()
            };
            assert!(before.contains(&ObjectPath::from(previous)));
            let ticket = Ticket::new(&request, k, MODEM.into(), serial);
            io.created(0);
            match event {
                "moved" => io.objects[0].0 = "/other",
                "alias" => io.objects.push(("/other", SOURCE, 0)),
                "second" => io.objects.push(("/other", OTHER, 0)),
                "client" => io.lost_client = true,
                "card" => io.replaced = true,
                "live" => io.last = 1,
                _ => (),
            }
            let result = io.created_call(&ticket, &before, &frame(serial, true, false));
            match event {
                "ok" => assert!(matches!(result, Ok(Outcome::AwaitStart(_, 92)))),
                "live" => {
                    assert!(matches!(result, Ok(Outcome::Answer(Some(path))) if path == PUBLIC))
                }
                _ => assert!(result.is_err(), "{event}"),
            }
            assert_eq!(io.sent, [1, u8::from(event == "ok")], "{event}");
        }
    }
}
