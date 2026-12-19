//! Standalone REGISTER against a synthetic source. No transport is opened.
use a22x_ims_registration::{
    dispatch::{
        adapters::sip,
        client::{Slot, SECOND},
        Binding, Error, Key, Outcome,
    },
    timing::{Arrival, Arrived, Pending},
    Attempt, ReadSource, ReadStep, Request, RequestEvent, RequestKind, RequestPort, RequestState,
    Turn,
};

const REGISTER: &str = "REGISTER sip:example.invalid SIP/2.0\r\nVia: SIP/2.0/UDP local;branch=reg\r\nCall-ID: r\r\nCSeq: 1 REGISTER\r\n\r\n";
const WINDOW: u64 = 4 * SECOND;

fn key(slot: Slot) -> Key {
    Key {
        binding: Binding {
            slot,
            generation: 7,
        },
        serial: 3,
    }
}

fn request(method: &str) -> String {
    format!("{method} sip:b@example.invalid SIP/2.0\r\nVia: SIP/2.0/UDP local;branch=mt\r\nCall-ID: incoming\r\nCSeq: 8 {method}\r\n\r\n")
}

fn response(code: u16) -> String {
    REGISTER.replace(
        "REGISTER sip:example.invalid SIP/2.0",
        &format!("SIP/2.0 {code} Test"),
    )
}

fn notify() -> String {
    request("NOTIFY").replace("\r\n\r\n", "\r\nEvent: reg\r\n\r\n")
}

fn packet(message: String) -> Arrived {
    Arrived::new(
        message,
        Some(Arrival {
            received_ns: 31,
            age_ns: 7,
        }),
    )
}

fn initial(key: Key) -> Request<'static> {
    Request::start(key, 0, RequestKind::Initial, REGISTER).unwrap()
}

fn waiting(key: Key) -> (Request<'static>, Attempt) {
    let mut req = initial(key);
    let RequestState::Sending(attempt) = req.state() else {
        unreachable!()
    };
    req.delivery(attempt, 0, Outcome::Confirmed).unwrap();
    (req, attempt)
}

#[test]
fn no_silent_loss_before_the_first_register_final() {
    for slot in Slot::ALL {
        let key = key(slot);
        let (mut req, first) = waiting(key);
        let mut queue = Pending::default();
        for message in [
            request("INVITE"),
            request("CANCEL"),
            request("INVITE")
                .replace("Call-ID:", "i:")
                .replace("Via:", "v:"),
            request("CANCEL")
                .replace("Call-ID:", "i:")
                .replace("Via:", "v:"),
            request("MESSAGE"),
            request("OPTIONS"),
            request("INVITE").replace("Call-ID: incoming", "Call-ID: r"),
            notify(),
            response(200).replace("1 REGISTER", "1 SUBSCRIBE"),
            response(200).replace("Call-ID: r", "Call-ID: unrelated"),
        ] {
            let item = packet(message);
            let original = item.message.as_ptr();
            let timing = item.timing;
            let event = req.receive(key, 1, item, &mut queue).unwrap();
            let RequestEvent::BeforeRegistration { attempt, packet } = event else {
                panic!("unexpected initial disposition")
            };
            assert_eq!(attempt, first);
            assert_eq!(packet.message.as_ptr(), original);
            assert!(packet.timing == timing);
            assert_eq!(
                req.state(),
                RequestState::Waiting {
                    deadline_ns: WINDOW
                }
            );
            assert!(!queue.has_pending());
        }
        // Provisional and mismatched responses for our own transaction do
        // not end it. They cannot be treated as incoming calls either.
        for message in [
            response(100),
            response(183),
            response(200).replace("branch=reg", "branch=old"),
            response(200).replace("1 REGISTER", "2 REGISTER"),
        ] {
            assert!(matches!(
                req.receive(key, 2, packet(message), &mut queue),
                Ok(RequestEvent::Ignored)
            ));
        }
        assert_eq!(req.tick(key, WINDOW - 1), Ok(None));
        assert!(matches!(
            req.receive(key, WINDOW - 1, packet(response(401)), &mut queue),
            Ok(RequestEvent::Final(_))
        ));
        assert_eq!(req.state(), RequestState::Complete);
        assert!(matches!(
            req.receive(key, WINDOW, packet(response(200)), &mut queue),
            Err(Error::WrongState)
        ));
        assert_eq!(req.tick(key, u64::MAX), Ok(None));
        assert!(!queue.has_pending());
    }
}

#[test]
fn early_cancel_cannot_cancel_or_displace_any_existing_dialog() {
    let key = key(Slot::Two);
    let (mut req, _) = waiting(key);
    let mut queue = Pending::default();
    queue.push(packet(request("INVITE"))).unwrap();
    for n in 1..sip::MAX_RECORDS {
        queue.push(packet(format!("old-{n}"))).unwrap();
    }
    for method in ["INVITE", "CANCEL", "CANCEL", "MESSAGE"] {
        assert!(matches!(
            req.receive(key, 1, packet(request(method)), &mut queue),
            Ok(RequestEvent::BeforeRegistration { .. })
        ));
    }
    assert!(queue.queued_cancel(&request("INVITE")).is_none());
    assert_eq!(queue.pop().unwrap().message, request("INVITE"));
    for n in 1..sip::MAX_RECORDS {
        assert_eq!(queue.pop().unwrap().message, format!("old-{n}"));
    }
    assert!(!queue.has_pending());
}

struct Port {
    now: u64,
    outcome: Result<Outcome, Error>,
    sent: Vec<Attempt>,
    reads: Vec<ReadStep>,
    next: Option<Arrived>,
    subscriptions: usize,
}

impl Port {
    fn new(outcome: Result<Outcome, Error>) -> Self {
        Self {
            now: 0,
            outcome,
            sent: vec![],
            reads: vec![],
            next: None,
            subscriptions: 0,
        }
    }
}

impl RequestPort for Port {
    fn now_ns(&self) -> u64 {
        self.now
    }
    fn dialog(&self) -> bool {
        true
    }
    fn refreshing(&self) -> bool {
        true
    }
    fn submit(&mut self, attempt: Attempt, projection: &str) -> Result<Outcome, Error> {
        assert_eq!(projection, REGISTER);
        self.sent.push(attempt);
        self.outcome
    }
    fn tick_refresh(&mut self) -> Result<(), Error> {
        panic!("REGISTER must use its selected reader")
    }
    fn read(&mut self, plan: ReadStep) -> Result<Option<Arrived>, Error> {
        self.reads.push(plan);
        self.now += SECOND;
        Ok(self.next.take())
    }
    fn subscription(&mut self, _: Arrived) -> Result<(), Error> {
        self.subscriptions += 1;
        Ok(())
    }
}

#[test]
fn turn_hands_back_each_packet_without_extending_the_deadline_or_issuing_another_send() {
    for slot in Slot::ALL {
        let key = key(slot);
        let mut req = initial(key);
        let mut port = Port::new(Ok(Outcome::Confirmed));
        let mut queue = Pending::default();
        assert!(matches!(
            req.turn(key, &mut port, &mut queue),
            Ok(Turn::Pending)
        ));
        for msg in [request("INVITE"), notify(), request("CANCEL")] {
            let incoming = packet(msg);
            let timing = incoming.timing;
            let original = incoming.message.as_ptr();
            port.next = Some(incoming);
            let Turn::BeforeRegistration { attempt, packet } =
                req.turn(key, &mut port, &mut queue).unwrap()
            else {
                panic!("lost packet")
            };
            assert_eq!(attempt, Attempt { key, number: 1 });
            assert_eq!(packet.message.as_ptr(), original);
            assert!(packet.timing == timing);
            assert_eq!(
                req.state(),
                RequestState::Waiting {
                    deadline_ns: WINDOW
                }
            );
        }
        // This read starts before the deadline and returns exactly at it.
        port.next = Some(packet(response(200)));
        assert!(matches!(
            req.turn(key, &mut port, &mut queue),
            Ok(Turn::Final(_))
        ));
        assert_eq!(req.state(), RequestState::Complete);
        assert!(matches!(
            req.turn(key, &mut port, &mut queue),
            Err(Error::WrongState)
        ));
        assert_eq!(port.now, WINDOW);
        assert_eq!(port.subscriptions, 0);
        assert_eq!(port.sent, [Attempt { key, number: 1 }]);
        assert_eq!(
            port.reads,
            [4, 3, 2, 1].map(|n| ReadStep {
                source: ReadSource::Initial,
                timeout_ns: n * SECOND
            })
        );
        assert!(!queue.has_pending());
    }
}

#[test]
fn ordinary_registration_still_queues_requests_and_delivers_subscription_events() {
    let key = key(Slot::One);
    let mut req = Request::start(
        key,
        0,
        RequestKind::Ordinary {
            timeout_ns: 8 * SECOND,
        },
        REGISTER,
    )
    .unwrap();
    let mut port = Port::new(Ok(Outcome::Confirmed));
    let mut queue = Pending::default();
    assert!(matches!(
        req.turn(key, &mut port, &mut queue),
        Ok(Turn::Pending)
    ));
    for msg in [
        request("INVITE"),
        request("INVITE"),
        request("MESSAGE"),
        notify(),
        request("CANCEL"),
    ] {
        port.next = Some(packet(msg));
        assert!(matches!(
            req.turn(key, &mut port, &mut queue),
            Ok(Turn::Pending)
        ));
    }
    assert_eq!(port.subscriptions, 1);
    assert!(port
        .reads
        .iter()
        .all(|plan| plan.source == ReadSource::Standalone));
    assert_eq!(
        queue.queued_cancel(&request("INVITE")).unwrap().message,
        request("CANCEL")
    );
    assert_eq!(queue.pop().unwrap().message, request("INVITE"));
    assert_eq!(queue.pop().unwrap().message, request("MESSAGE"));
    assert!(!queue.has_pending());
    port.next = Some(packet(response(200)));
    assert!(matches!(
        req.turn(key, &mut port, &mut queue),
        Ok(Turn::Final(_))
    ));
}

#[test]
fn stale_binding_wrong_operation_and_unconfirmed_delivery_cannot_release_an_event() {
    let owner = key(Slot::One);
    let (mut req, first) = waiting(owner);
    let mut queue = Pending::default();
    let mut stale = owner;
    stale.binding.generation += 1;
    for other in [key(Slot::Two), stale, Key { serial: 4, ..owner }] {
        assert!(matches!(
            req.receive(other, 1, packet(request("INVITE")), &mut queue),
            Err(Error::Stale)
        ));
    }
    assert!(matches!(
        req.receive(owner, WINDOW, packet(request("INVITE")), &mut queue),
        Err(Error::Timeout)
    ));
    let next = req.tick(owner, WINDOW).unwrap().unwrap();
    assert_eq!(next.number, 2);
    assert_eq!(
        req.delivery(first, WINDOW, Outcome::Confirmed),
        Err(Error::Stale)
    );
    assert!(matches!(
        req.receive(owner, WINDOW, packet(request("INVITE")), &mut queue),
        Err(Error::WrongState)
    ));
    req.delivery(next, WINDOW, Outcome::Confirmed).unwrap();
    assert!(
        matches!(req.receive(owner,WINDOW,packet(request("MESSAGE")),&mut queue),
        Ok(RequestEvent::BeforeRegistration {attempt,..}) if attempt==next)
    );
    assert!(!queue.has_pending());
}

#[test]
fn ambiguous_or_refused_submission_stays_terminal_even_with_an_incoming_packet() {
    let key = key(Slot::Two);
    for outcome in [
        Ok(Outcome::Unknown),
        Ok(Outcome::Rejected),
        Err(Error::Protocol),
    ] {
        let mut req = initial(key);
        let mut port = Port::new(outcome);
        let mut queue = Pending::default();
        port.next = Some(packet(request("INVITE")));
        let result = req.turn(key, &mut port, &mut queue);
        match outcome {
            Ok(Outcome::Unknown) => assert!(matches!(result, Ok(Turn::Unknown))),
            Ok(Outcome::Rejected) => assert!(matches!(result, Ok(Turn::Rejected))),
            Err(error) => assert!(matches!(result,Err(e) if e==error)),
            _ => unreachable!(),
        }
        port.now = u64::MAX;
        assert_eq!(req.tick(key, port.now), Ok(None));
        assert!(matches!(
            req.receive(key, port.now, packet(response(200)), &mut queue),
            Err(Error::WrongState)
        ));
        assert!(matches!(
            req.turn(key, &mut port, &mut queue),
            Ok(Turn::Unknown | Turn::Rejected)
        ));
        assert_eq!(port.sent.len(), 1);
        assert!(port.reads.is_empty());
        assert!(!queue.has_pending());
    }
}
