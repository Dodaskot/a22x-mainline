//! Synthetic single-reader INVITE and a shared media executor. The executor
//! deliberately allows its advertised owner to change during a callback.
#![allow(dead_code)]
#[path = "../../../ims-call-out/tests/common/mod.rs"]
mod plans;
use super::group::{
    cp, multi, voice, Binding, Completion, Config, Error, Input, Port, Route, Ticket, Voice,
};
use a22x_ims_adapters::{incoming as mt, incoming_sdp::Session};
use std::cell::{Cell, RefCell};
use std::net::Ipv6Addr;
use std::rc::Rc;

pub const DIALOG: u64 = 41;
pub const LOCAL: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1);

pub fn profile(binding: Binding) -> cp::Profile {
    cp::Profile::from_hex(binding, plans::TEMPLATES, Some("home"), &[("home", 0)]).unwrap()
}

pub fn config() -> Config {
    Config {
        path: multi::Config {
            me: LOCAL,
            pc: 5060,
            contact: "<sip:local@example.invalid>".into(),
            server: "synthetic".into(),
            ringing_ns: 120_000_000_000,
        },
        last_serial: 40,
    }
}

pub fn request(cid: u8, method: &str, seq: u8, tag: &str) -> String {
    let (ct, body) = if method == "INVITE" {
        ("Content-Type: application/sdp\r\n",format!("v=0\r\no=- {cid} 1 IN IP6 2001:db8::{cid}\r\ns=-\r\nc=IN IP6 2001:db8::{cid}\r\nt=0 0\r\nm=audio 2304 RTP/AVP 116 111\r\na=rtpmap:116 AMR-WB/16000/1\r\na=rtpmap:111 telephone-event/16000\r\na=sendrecv\r\n"))
    } else {
        ("", String::new())
    };
    format!("{method} sip:local@example.invalid SIP/2.0\r\nVia: SIP/2.0/UDP peer.invalid;branch=z9hG4bK{cid}x{seq}\r\nFrom: <sip:000{cid}@example.invalid>;tag=peer{cid}\r\nTo: <sip:local@example.invalid>{tag}\r\nContact: <sip:peer{cid}@example.invalid>\r\nCall-ID: example{cid}\r\nCSeq: {seq} {method}\r\n{ct}Content-Length: {}\r\n\r\n{body}",body.len())
}

pub fn offer(owner: Binding, now: u64) -> (mt::Incoming, Vec<mt::Intent>) {
    let cfg = mt::Config {
        owner,
        session: Session {
            me: LOCAL,
            sdp_id: 9,
            sdp_ver: 1,
        },
        tag: "local".into(),
        contact: config().path.contact,
        ringing_secs: 120,
        multi: true,
    };
    mt::Incoming::new(cfg, now, &request(8, "INVITE", 1, "")).unwrap()
}

pub fn answer(
    call: &mut mt::Incoming,
    owner: Binding,
    now: u64,
) -> (multi::Handoff, Vec<mt::Intent>) {
    let mut reports = call.observe(owner, now, mt::Event::Answer).unwrap();
    assert!(matches!(reports.as_slice(), [mt::Intent::MediaStart(_)]));
    reports.extend(
        call.observe(owner, now, mt::Event::MediaStarted(true))
            .unwrap(),
    );
    let ack = request(8, "ACK", 1, ";tag=local");
    reports.extend(call.observe(owner, now, mt::Event::Request(&ack)).unwrap());
    let Some(mt::Intent::Handoff(handoff)) = reports.pop() else {
        panic!("no incoming handoff")
    };
    (voice::incoming_handoff(*handoff), reports)
}

pub fn primary(owner: Binding) -> multi::Handoff {
    let (mut call, _) = offer(owner, 1);
    let ringing = call.observe(owner, 1, mt::Event::Prepared(true)).unwrap();
    assert!(ringing
        .iter()
        .any(|e| matches!(e, mt::Intent::Report(mt::Report::Incoming(_)))));
    answer(&mut call, owner, 1).0
}

pub fn control(action: &Voice) -> Input<'_> {
    Input::Control {
        action,
        rejected: false,
    }
}

#[derive(Default)]
pub struct Trace {
    pub packets: usize,
    pub reservations: u64,
    pub steps: Vec<(Ticket, cp::Command)>,
}

pub struct Executor {
    pub current: Rc<Cell<(Binding, u64)>>,
    pub trace: Rc<RefCell<Trace>>,
    pub on_reserve: Option<Binding>,
    pub on_completion: Option<Binding>,
    pub uncertain: bool,
    inner: plans::Driver,
    branch: u64,
}

impl Executor {
    pub fn new(binding: Binding) -> Self {
        Self {
            current: Rc::new(Cell::new((binding, DIALOG))),
            trace: Rc::new(RefCell::new(Trace::default())),
            on_reserve: None,
            on_completion: None,
            uncertain: false,
            inner: plans::Driver {
                owner: binding,
                state: cp::State::new(binding),
                ..plans::Driver::new(binding.slot)
            },
            branch: 8,
        }
    }
}

impl Port for Executor {
    fn owner(&self) -> (Binding, u64) {
        self.current.get()
    }
    fn now_ns(&self) -> u64 {
        1
    }
    fn random(&mut self) -> u64 {
        self.branch += 1;
        self.branch
    }
    fn packet(&mut self, _: Route, _: &str) -> multi::Delivery {
        self.trace.borrow_mut().packets += 1;
        multi::Delivery::Sent
    }
    fn reserve(&mut self) -> Result<u64, Error> {
        if let Some(owner) = self.on_reserve.take() {
            self.current.set((owner, DIALOG))
        }
        let mut log = self.trace.borrow_mut();
        log.reservations += 1;
        Ok(log.reservations)
    }
    fn submit(&mut self, ticket: Ticket, plan: cp::Plan) -> Completion {
        assert_eq!((ticket.binding, ticket.dialog), self.current.get());
        assert_eq!(ticket.binding, self.inner.owner);
        let trace = &self.trace;
        let uncertain = self.uncertain;
        let report = self.inner.drive(plan, |intent| {
            assert_eq!(intent.binding, ticket.binding);
            assert_eq!(intent.token.serial, ticket.serial);
            trace.borrow_mut().steps.push((ticket, intent.command));
            if uncertain {
                cp::Verdict::SendUnknown
            } else {
                cp::Verdict::Accepted
            }
        });
        if let Some(owner) = self.on_completion.take() {
            self.current.set((owner, DIALOG))
        }
        Completion::Complete { ticket, report }
    }
    fn binding_loss(&self) -> bool {
        false
    }
    fn dialog_rejected(&self, _: &str) -> bool {
        false
    }
    fn queued_cancel(&mut self, _: &str) -> Option<String> {
        None
    }
}
