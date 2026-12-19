//! All ports terminate here. Only synthetic CP records feed back to the plan.
use super::*;
use a22x_ims_dispatch::adapters::worker::{
    marker::{Bound, Store},
    registration::{Grant, ResultOf},
    service::{Intent, Service},
    session::{Network, Session},
    wire::Command,
    Clock,
};
use std::io;

// Use the actual worker's collision decision, including its response token.
pub fn collision(owner: Binding, me: Ipv6Addr) -> String {
    struct Memory;
    impl Store for Memory {
        fn load(&self, _: Slot, _: u64) -> io::Result<Bound> {
            Ok(Bound::Clear)
        }
        fn write(&mut self, _: Slot, _: u64, _: Bound) -> io::Result<()> {
            Ok(())
        }
    }

    let clock = Clock::default();
    let mut service = Service::new(owner, clock, Memory).unwrap();
    let peer = "2001:db8::8".parse().unwrap();
    service
        .sample(
            owner,
            clock,
            Network {
                lte: true,
                session: Session::new(me, peer, None),
            },
        )
        .unwrap();
    let mut out = vec![];
    service.tick(owner, clock, &mut out).unwrap();
    for result in [
        ResultOf::Granted(Grant {
            lifetime: 600,
            peer,
            sole_aor: true,
            subscribe: true,
        }),
        ResultOf::Confirmed,
    ] {
        let ticket = service.registration().pending().unwrap();
        service.complete(ticket, clock, result, &mut out).unwrap();
    }
    service
        .incoming(owner, service.registration().epoch(), &mut out)
        .unwrap();
    out.clear();
    let call = Command::Call {
        id: Some(17),
        number: "+000".into(),
    };
    service
        .commands(owner, clock, vec![call], &mut out)
        .unwrap();
    let [Intent::Line(message)] = out.as_slice() else {
        panic!("missing collision")
    };
    format!("say {message}")
}

// Compare every plan step including data, wait, binding and serial, before
// using the shorter Python call notation in the combined effect sequence.
pub fn plan(trace: &str, profile: &cp::Profile, me: Ipv6Addr) -> cp::Plan {
    match trace {
        "prepare" => cp::incoming_prepare(profile, me, false),
        "reset" => cp::activity(false),
        "stop" => cp::media_stop(profile, false),
        "clear" => cp::call_list("", None, true).unwrap(),
        _ if trace.starts_with("list ") => {
            let (state, number) = trace[5..].split_once(' ').unwrap();
            cp::call_list(number, Some(state.parse().unwrap()), true).unwrap()
        }
        _ => {
            let mut args = trace.strip_prefix("start ").unwrap().splitn(3, ' ');
            let addr = args.next().unwrap().parse().unwrap();
            let port = args.next().unwrap().parse().unwrap();
            cp::media_start(profile, me, (addr, port), args.next(), true, false).unwrap()
        }
    }
}

pub struct Plans {
    state: cp::State,
    owner: Binding,
    now: u64,
    seq: u64,
}

impl Plans {
    pub fn new(owner: Binding) -> Self {
        Self {
            state: cp::State::new(owner),
            owner,
            now: 0,
            seq: 0,
        }
    }

    fn trace(
        &mut self,
        serial: u64,
        plan: cp::Plan,
        outcome: Outcome,
    ) -> (Vec<cp::Intent>, Option<cp::Report>) {
        let mut next = self
            .state
            .prepare(self.owner, serial, self.now, plan)
            .unwrap();
        let mut seen = Vec::new();
        loop {
            let token = next.token;
            assert_eq!(next.binding, self.owner);
            if outcome == Outcome::Unknown {
                let result = self
                    .state
                    .observe(self.owner, self.now, cp::Event::SendUnknown(token))
                    .unwrap();
                let cp::Update::Complete(report) = result else {
                    panic!("uncertain plan continued")
                };
                assert_eq!(report.failure.unwrap().verdict, cp::Verdict::SendUnknown);
                seen.push(next);
                return (seen, None);
            }
            let sent = cp::Event::Sent {
                token,
                before_seq: self.seq,
            };
            let mut result = self.state.observe(self.owner, self.now, sent).unwrap();
            match next.wait {
                cp::Wait::Immediate => {}
                cp::Wait::Delay => {
                    self.now = self.state.deadline_ns().unwrap();
                    result = self
                        .state
                        .observe(self.owner, self.now, cp::Event::Tick(token))
                        .unwrap();
                }
                cp::Wait::Verdict { .. } => {
                    self.seq += 1;
                    let line = support::record(&next, self.seq, outcome == Outcome::Confirmed);
                    result = self
                        .state
                        .observe(
                            self.owner,
                            self.now,
                            cp::Event::Record { token, line: &line },
                        )
                        .unwrap();
                }
            }
            seen.push(next);
            match result {
                cp::Update::Next(n) => next = n,
                cp::Update::Complete(report) => {
                    assert_eq!(report.all_ok(), outcome == Outcome::Confirmed);
                    return (seen, Some(report));
                }
                cp::Update::Pending => panic!("missing synthetic receipt"),
            }
        }
    }
}

#[derive(Default)]
pub struct Effects {
    pub trace: Vec<String>,
    pub leases: usize,
}

impl Effects {
    pub fn transfer(&mut self, handoff: &multi::Handoff) {
        let multi::Handoff::Incoming {
            invite,
            primary_final,
            number,
            local_identity,
            local_sdp,
            peer_body,
            tag,
            early_replies,
        } = handoff
        else {
            panic!("outgoing transfer")
        };
        assert_eq!(self.leases, 1);
        for value in [
            invite,
            primary_final,
            number,
            local_identity,
            local_sdp,
            peer_body,
            tag,
        ] {
            self.trace.push(format!("handoff {value}"));
        }
        for (request, response) in early_replies {
            self.trace.push(format!("cache {request}"));
            self.trace.push(format!("cache {response}"));
        }
    }
}

pub struct Traced<'a> {
    pub io: &'a mut Effects,
    pub control: group::PlanControl<'a>,
}

impl multi::Control for Traced<'_> {
    fn random(&mut self) -> u64 {
        self.control.random()
    }
    fn answer_sdp(&mut self, me: Ipv6Addr, id: u64, offer: &str) -> Result<String, Error> {
        self.control.answer_sdp(me, id, offer)
    }
    fn send(&mut self, text: &str) -> multi::Delivery {
        self.io.trace.push(format!("bye {text}"));
        self.control.send(text)
    }
    fn answer(&mut self, text: &str) -> multi::Delivery {
        self.io.trace.push(format!("sip {text}"));
        self.control.answer(text)
    }
    fn replay(&mut self, text: &str) -> multi::Delivery {
        self.io.trace.push(format!("sip {text}"));
        self.control.replay(text)
    }
    fn acquire(&mut self, _: multi::Media<'_>) -> bool {
        panic!("primary media was already acquired")
    }
    fn release(&mut self) -> bool {
        assert_eq!(self.io.leases, 1);
        self.io.leases = 0;
        self.io.trace.push("stop".into());
        self.control.release()
    }
    fn clear_call_list(&mut self) {
        assert_eq!(self.io.leases, 0);
        self.io.trace.push("clear".into());
        self.control.clear_call_list();
    }
    fn line(&mut self, line: &str) {
        self.io.trace.push(format!("say {line}"));
    }
    fn idle_request(&mut self, packet: &str) {
        self.io.trace.push(format!("idle {packet}"));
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

// One pair of CP states survives the transfer. The production PlanControl
// has to submit exactly one strict stop and one call-list clear against it.
pub struct Media<'a> {
    owner: Binding,
    profile: &'a cp::Profile,
    actual: Plans,
    reference: Plans,
    pub steps: Vec<String>,
    pub serial: u64,
    pub now: u64,
    pub group_plans: usize,
}

impl<'a> Media<'a> {
    pub fn new(owner: Binding, profile: &'a cp::Profile) -> Self {
        Self {
            owner,
            profile,
            actual: Plans::new(owner),
            reference: Plans::new(owner),
            steps: vec![],
            serial: 0,
            now: 0,
            group_plans: 0,
        }
    }

    pub fn check(
        &mut self,
        serial: u64,
        actual: cp::Plan,
        expected: cp::Plan,
        outcome: Outcome,
    ) -> Option<cp::Report> {
        let (steps, result) = self.actual.trace(serial, actual, outcome);
        let (reference, _) = self.reference.trace(serial, expected, outcome);
        assert!(steps.iter().map(effect).eq(reference.iter().map(effect)));
        for step in steps {
            self.steps.push(format!(
                "{}:{}:{:?}:{:?}:{}",
                serial,
                step.token.step,
                step.command,
                step.wait,
                encode(&step.data)
            ));
        }
        result
    }
}

impl group::Port for Media<'_> {
    fn owner(&self) -> (Binding, u64) {
        (self.owner, DIALOG)
    }
    fn now_ns(&self) -> u64 {
        self.now
    }
    fn random(&mut self) -> u64 {
        1
    }
    fn packet(&mut self, _: group::Route, _: &str) -> multi::Delivery {
        multi::Delivery::Sent
    }
    fn reserve(&mut self) -> Result<u64, Error> {
        self.serial += 1;
        Ok(self.serial)
    }
    fn submit(&mut self, ticket: group::Ticket, actual: cp::Plan) -> group::Completion {
        assert_eq!(
            (ticket.binding, ticket.dialog, ticket.serial),
            (self.owner, DIALOG, self.serial)
        );
        let expected = match self.group_plans {
            0 => cp::media_stop(self.profile, true),
            1 => cp::call_list("", None, false).unwrap(),
            _ => panic!("duplicate media cleanup"),
        };
        self.group_plans += 1;
        let report = self
            .check(ticket.serial, actual, expected, Outcome::Confirmed)
            .unwrap();
        group::Completion::Complete { ticket, report }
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
