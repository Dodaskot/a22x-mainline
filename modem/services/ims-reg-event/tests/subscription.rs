use a22x_ims_core::{header, status};
use a22x_ims_reg_event::{
    Binding, BindingEvent, Direction, Endpoint, Error, Observation, Subscription, Transport,
};
use a22x_telephony::subscription::Slot;
#[path = "support/service.rs"]
pub mod service;

const AOR: &str = "sip:subscriber@example.invalid";
const CONTACT: &str = "sip:unit@[2001:db8::1]:5062";
const SEC: u64 = 1_000_000_000;
const ONE: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};
const TWO: Binding = Binding {
    slot: Slot::Two,
    generation: 1,
};

struct Flow {
    owner: Binding,
    sent: Vec<String>,
    answers: Vec<u16>,
    log: Vec<String>,
    routes: Vec<String>,
    server: String,
    error: Option<Error>,
    entropy_error: bool,
    serial: u8,
}

impl Flow {
    fn new(owner: Binding) -> Self {
        Self {
            owner,
            sent: vec![],
            answers: vec![],
            log: vec![],
            routes: vec![],
            server: String::new(),
            error: None,
            entropy_error: false,
            serial: 0,
        }
    }

    fn notify(&self, sequence: u32, event: &str, state: &str) -> String {
        let request = self.sent.last().unwrap();
        let kind = if event == "registered" {
            "active"
        } else {
            "terminated"
        };
        let xml = format!("<reginfo xmlns=\"urn:ietf:params:xml:ns:reginfo\" version=\"{sequence}\" state=\"full\"><registration id=\"r\" aor=\"{AOR}\" state=\"{kind}\"><contact id=\"c\" state=\"{kind}\" event=\"{event}\"><uri>{CONTACT}</uri></contact></registration></reginfo>");
        format!("NOTIFY {CONTACT} SIP/2.0\r\nv: SIP/2.0/UDP peer.example.invalid;branch=b{sequence}\r\nf: <{AOR}>;tag=peer\r\nt: {}\r\ni: {}\r\nCSeq: {sequence} NOTIFY\r\no: reg\r\nSubscription-State: {state}\r\nm: <sip:remote.example.invalid>\r\nc: application/reginfo+xml\r\nl: {}\r\n\r\n{xml}",
            header(request,"From"), header(request,"Call-ID"), xml.len())
    }
}

impl Transport for Flow {
    fn binding(&self) -> Binding {
        self.owner
    }
    fn endpoint(&self) -> Endpoint<'_> {
        Endpoint {
            me: "2001:db8::1",
            ps: 5062,
            routes: &self.routes,
            server: &self.server,
        }
    }
    fn entropy(&mut self, data: &mut [u8]) -> Result<(), Error> {
        if self.entropy_error {
            return Err(Error::Aborted);
        }
        self.serial += 1;
        data.fill(self.serial);
        Ok(())
    }
    fn send(&mut self, packet: &str) -> Result<(), Error> {
        if self.error == Some(Error::WrongState) {
            return Err(Error::WrongState);
        }
        self.sent.push(packet.to_string());
        self.error.map_or(Ok(()), Err)
    }
    fn answer(&mut self, packet: &str) -> Result<(), Error> {
        if self.error == Some(Error::WrongState) {
            return Err(Error::WrongState);
        }
        self.answers.push(status(packet));
        self.log.push("answer".into());
        self.error.map_or(Ok(()), Err)
    }
    fn observe(&mut self, event: Observation<'_>) {
        self.log.push(format!("{event:?}"));
    }
}

fn started(owner: Binding) -> (Subscription, Flow) {
    let mut transport = Flow::new(owner);
    let mut sub = Subscription::new(owner, AOR, CONTACT, Some(3600)).unwrap();
    sub.tick(owner, 0, &mut transport).unwrap();
    (sub, transport)
}

#[test]
fn identical_transactions_on_two_slots_have_independent_state_and_cache() {
    let (mut first, mut a) = started(ONE);
    let (mut second, mut b) = started(TWO);
    assert!(a.sent == b.sent);
    let loss = a.notify(1, "deactivated", "terminated;reason=rejected");
    first.handle(ONE, 1, &loss, &mut a).unwrap();
    assert_eq!(first.direction(), Direction::Lost);
    assert_eq!(first.deadline_ns(), None);
    assert_eq!(second.direction(), Direction::Unknown);
    assert_eq!(second.deadline_ns(), Some(SEC / 2));
    assert_eq!(second.take_loss_event(), None);
    let active = b.notify(1, "registered", "active;expires=60");
    second.handle(TWO, 1, &active, &mut b).unwrap();
    assert_eq!(second.direction(), Direction::Active);
    assert_eq!(first.take_loss_event(), Some(BindingEvent::Deactivated));
    assert_eq!(first.take_loss_event(), None);
    first.handle(ONE, 2, &loss, &mut a).unwrap();
    assert_eq!(a.answers, [200, 200]);
    assert_eq!(first.take_loss_event(), None);
    assert_eq!(b.answers, [200]);
}

#[test]
fn binding_clock_and_transport_checked_before_effects() {
    let (mut sub, mut flow) = started(ONE);
    let mut other = Flow::new(TWO);
    let replaced = Binding {
        generation: 2,
        ..ONE
    };
    let msg = flow.notify(1, "deactivated", "active");
    assert_eq!(sub.tick(TWO, SEC, &mut flow), Err(Error::Stale));
    assert_eq!(sub.tick(ONE, SEC, &mut other), Err(Error::Stale));
    assert_eq!(
        sub.handle(replaced, SEC, &msg, &mut flow),
        Err(Error::Stale)
    );
    assert_eq!(sub.handle(ONE, SEC, &msg, &mut other), Err(Error::Stale));
    assert_eq!(sub.close(replaced, &mut flow), Err(Error::Stale));
    assert_eq!(sub.close(ONE, &mut other), Err(Error::Stale));
    assert_eq!(sub.tick(ONE, u64::MAX, &mut flow), Err(Error::InvalidArgs));
    assert_eq!(sub.deadline_ns(), Some(SEC / 2));
    sub.tick(ONE, SEC / 2, &mut flow).unwrap();
    assert_eq!(sub.handle(ONE, 0, &msg, &mut flow), Err(Error::Stale));
    assert!(flow.answers.is_empty() && other.answers.is_empty() && other.sent.is_empty());
    assert_eq!(sub.take_loss_event(), None);
    assert_eq!(flow.sent.len(), 2);
    assert!(flow.sent[0] == flow.sent[1]);
    assert_eq!(flow.serial, 3);
}

#[test]
fn ambiguous_dispatch_never_retries() {
    for err in [Error::Timeout, Error::Stale, Error::Aborted] {
        let mut flow = Flow::new(ONE);
        let mut sub = Subscription::new(ONE, AOR, CONTACT, None).unwrap();
        flow.error = Some(err);
        assert_eq!(sub.tick(ONE, 0, &mut flow), Err(err));
        assert_eq!(sub.deadline_ns(), None);
        sub.tick(ONE, 600 * SEC, &mut flow).unwrap();
        assert_eq!(flow.sent.len(), 1);
    }
    let mut flow = Flow::new(ONE);
    flow.entropy_error = true;
    let mut sub = Subscription::new(ONE, AOR, CONTACT, None).unwrap();
    assert_eq!(sub.tick(ONE, 0, &mut flow), Err(Error::Aborted));
    assert!(flow.sent.is_empty());
}

#[test]
fn bad_identity_or_route_never_reaches_transport() {
    for value in [
        "sips:unit@example.invalid",
        "sip:",
        "<sip:unit@example.invalid><sip:extra>",
        "sip:unit@example.invalid\r\nVia: x",
        "sip:unit@invalid:99999",
        "sip:unit@a,b",
    ] {
        assert!(matches!(
            Subscription::new(ONE, value, CONTACT, None),
            Err(Error::InvalidArgs)
        ));
        assert!(matches!(
            Subscription::new(ONE, AOR, value, None),
            Err(Error::InvalidArgs)
        ));
    }
    assert!(matches!(
        Subscription::new(
            Binding {
                generation: 0,
                ..ONE
            },
            AOR,
            CONTACT,
            None
        ),
        Err(Error::Stale)
    ));
    let mut flow = Flow::new(ONE);
    let mut sub = Subscription::new(ONE, AOR, CONTACT, None).unwrap();
    flow.routes = vec!["<sip:strict.invalid>".into(), "sip:bad route".into()];
    sub.tick(ONE, 0, &mut flow).unwrap();
    assert!(flow.sent.is_empty());
    assert_eq!(sub.deadline_ns(), Some(30 * SEC));
    flow.routes.clear();
    flow.server = "test\r\nVia: x".into();
    sub.tick(ONE, 30 * SEC, &mut flow).unwrap();
    assert!(flow.sent.is_empty());
    assert_eq!(sub.deadline_ns(), Some(90 * SEC));
    flow.server.clear();
    sub.tick(ONE, 90 * SEC, &mut flow).unwrap();
    assert_eq!(flow.sent.len(), 1);
    assert_eq!(header(&flow.sent[0], "Expires"), "600000");
}

#[test]
fn pending_and_expired_are_not_authoritative_losses() {
    let (mut sub, mut flow) = started(ONE);
    for (n, event, state) in [
        (1, "rejected", "pending"),
        (2, "expired", "active"),
        (3, "registered", "active"),
    ] {
        let msg = flow.notify(n, event, state);
        sub.handle(ONE, n.into(), &msg, &mut flow).unwrap();
        assert_eq!(sub.take_loss_event(), None);
    }
    assert_eq!(sub.direction(), Direction::Active);
    let msg = flow.notify(4, "unregistered", "active");
    flow.error = Some(Error::Protocol);
    sub.handle(ONE, 4, &msg, &mut flow).unwrap();
    assert_eq!(sub.take_loss_event(), Some(BindingEvent::Unregistered));
    assert!(sub.matches_aor("sip:subscriber@EXAMPLE.INVALID"));
    assert!(!sub.matches_aor("sip:other@example.invalid"));
    assert_eq!(flow.log[1], "answer");
    assert_eq!(flow.log[2], "FirstNotify(Lost)");
    assert!(flow.log.iter().all(|text| !text.contains("sip:")));
    sub.handle(ONE, 5, &msg, &mut flow).unwrap();
    assert_eq!(sub.take_loss_event(), None);
    assert_eq!(flow.answers, [200, 200, 200, 200, 200]);
}

#[test]
fn malformed_or_duplicated_fields_cannot_end_a_registration() {
    let (mut sub, mut flow) = started(ONE);
    let removal = flow.notify(1, "rejected", "terminated;reason=rejected");
    for key in [
        "Call-ID",
        "From",
        "To",
        "CSeq",
        "Event",
        "Subscription-State",
        "Content-Type",
        "Content-Length",
    ] {
        let duplicate = removal.replace("\r\n\r\n", &format!("\r\n{key}: second\r\n\r\n"));
        sub.handle(ONE, 1, &duplicate, &mut flow).unwrap();
        assert_eq!(flow.answers.last(), Some(&400));
    }
    sub.handle(ONE, 1, &removal[..removal.len() - 1], &mut flow)
        .unwrap();
    assert_eq!(flow.answers.last(), Some(&400));
    assert_eq!(sub.direction(), Direction::Unknown);
    assert_eq!(sub.take_loss_event(), None);
    sub.handle(ONE, 1, &removal, &mut flow).unwrap();
    assert_eq!(flow.answers.last(), Some(&200));
    assert_eq!(sub.take_loss_event(), Some(BindingEvent::Rejected));
    assert_eq!(sub.deadline_ns(), None);
    sub.handle(ONE, 32 * SEC + 1, &removal, &mut flow).unwrap();
    assert_eq!(flow.answers.last(), Some(&481));
}

#[test]
fn timer_f_and_backoff_do_not_replay_the_old_dialog() {
    let (mut sub, mut flow) = started(TWO);
    for time in [SEC / 2, 3 * SEC / 2, 7 * SEC / 2, 15 * SEC / 2] {
        assert_eq!(sub.deadline_ns(), Some(time));
        sub.tick(TWO, time, &mut flow).unwrap();
    }
    assert_eq!(sub.deadline_ns(), Some(23 * SEC / 2));
    assert!(flow.sent.iter().all(|p| p == &flow.sent[0]));
    sub.tick(TWO, 32 * SEC, &mut flow).unwrap();
    assert_eq!(sub.deadline_ns(), Some(62 * SEC));
    sub.tick(TWO, 62 * SEC, &mut flow).unwrap();
    assert_ne!(
        header(&flow.sent[0], "Call-ID"),
        header(flow.sent.last().unwrap(), "Call-ID")
    );
}

#[test]
fn invalid_header_controls_are_never_echoed_or_applied() {
    let (mut sub, mut flow) = started(ONE);
    let note = flow.notify(1, "deactivated", "active");
    for control in ['\r', '\0'] {
        let msg = note.replace("UDP peer", &format!("UDP p{control}eer"));
        assert_eq!(sub.handle(ONE, 1, &msg, &mut flow), Err(Error::Protocol));
    }
    assert!(flow.answers.is_empty());
    assert_eq!(sub.direction(), Direction::Unknown);
    assert_eq!(sub.take_loss_event(), None);
    assert_eq!(sub.deadline_ns(), Some(SEC / 2));
}
