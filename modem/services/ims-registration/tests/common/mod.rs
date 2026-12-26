//! Synthetic public fixtures. The real dispatcher owns REGISTER and reg-event.
use a22x_ims_registration::{
    dispatch::{
        adapters::sip,
        client::{Action, Event, EventKind, Kind, ResultOf, Session, Slot, SECOND},
        cp, Binding, Dispatcher, Feedback, Input, Outcome, Output, Ticket,
    },
    EndpointFields, Initial, Leg, Path, Profile, Registration, Submission,
};

pub const A: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};
pub const B: Binding = Binding {
    slot: Slot::Two,
    generation: 1,
};
pub const HOME: &str = "00101";
pub const AOR: &str = "sip:public@example.invalid";
pub const CONTACT: &str = "sip:local@[2001:db8::1]:5062";
pub fn session() -> Session {
    Session::new(
        "2001:db8::1".parse().unwrap(),
        "2001:db8::2".parse().unwrap(),
        Some("2001:db8::3".parse().unwrap()),
    )
    .unwrap()
}
pub fn path(id: u64) -> Path {
    Path {
        id,
        peer: session().primary(),
    }
}
pub fn backup(id: u64) -> Path {
    Path {
        id,
        peer: session().backup().unwrap(),
    }
}
pub fn leg(n: u32) -> Leg {
    Leg {
        sequence: n,
        branch: u64::from(n),
    }
}
pub fn endpoint(port: u16) -> EndpointFields<'static> {
    EndpointFields {
        client_port: port,
        proxy_port: 5100,
        server: "synthetic",
        naming: Default::default(),
    }
}
pub fn initial(owner: Binding, paths: &[Path]) -> Initial<'_> {
    Initial {
        home: HOME,
        profile: Profile {
            owner,
            domain: "ims.mnc001.mcc001.3gppnetwork.org",
            user: "local",
            call_id: "reg@example.invalid",
            policy: sip::VoicePolicy::default(),
        },
        paths,
    }
}
pub fn response(code: u16, n: u32, duration: u32) -> String {
    format!("SIP/2.0 {code} Test\r\nVia: SIP/2.0/UDP [2001:db8::1]:5062;branch=z9hG4bK{n:x};rport=5062\r\nCall-ID: reg@example.invalid\r\nCSeq: {n} REGISTER\r\nContact: <{CONTACT}>;expires={duration}\r\nP-Associated-URI: <{AOR}>\r\nService-Route: <sip:a.invalid;lr>,<sip:b.invalid;lr>\r\nContent-Length: 0\r\n\r\n")
}
pub fn worker(binding: Binding, kind: EventKind) -> Input<'static> {
    Input::Worker(Event {
        binding,
        serial: None,
        kind,
    })
}
pub fn one(mut out: Vec<Output>) -> Output {
    assert_eq!(out.len(), 1);
    out.pop().unwrap()
}

pub struct Sim {
    pub reg: Registration,
    pub d: Dispatcher,
    pub now: u64,
    pub owner: Binding,
}
impl Sim {
    pub fn new(owner: Binding) -> Self {
        let mut d = Dispatcher::new(owner).unwrap();
        let _ = one(d
            .step(owner, 0, 0, worker(owner, EventKind::Ready), &mut ())
            .unwrap());
        Self {
            reg: Registration::new(owner).unwrap(),
            d,
            now: 0,
            owner,
        }
    }
    pub fn step(&mut self, input: Input<'_>) -> Vec<Output> {
        self.d
            .step(self.owner, self.now, 0, input, &mut ())
            .unwrap()
    }
    pub fn action(&mut self, a: Action) -> Vec<Output> {
        self.step(worker(self.owner, EventKind::Registration(a)))
    }
    pub fn start(&mut self, n: u32, kind: Kind) -> Output {
        let ticket = Ticket {
            owner: self.owner,
            kind,
            serial: u64::from(n),
        };
        let open = one(self.action(Action::Exchange {
            ticket,
            session: session(),
            requested: if kind == Kind::Withdraw { 0 } else { 7200 },
            deadline_ns: self.now + 60 * SECOND,
        }));
        let paths = [path(1), backup(20)];
        let profile = (kind == Kind::Initial).then(|| initial(self.owner, &paths));
        let input = self.reg.prepare(&open, self.now, leg(n), profile).unwrap();
        one(self
            .d
            .step(self.owner, self.now, 0, input, &mut ())
            .unwrap())
    }
    pub fn confirm_send(&mut self, send: &Output) -> Submission {
        let sub = self.reg.submit(send, self.now).unwrap();
        let input = self
            .reg
            .delivery(sub.key, self.now, Outcome::Confirmed)
            .unwrap();
        assert!(self.step(input).is_empty());
        sub
    }
    pub fn receive(&mut self, p: Path, message: &str) -> Vec<Output> {
        let t = self.reg.ticket().unwrap();
        self.reg
            .respond(t, self.now, p, message, |i| {
                self.d.step(self.owner, self.now, 0, i, &mut ())
            })
            .unwrap()
    }
    pub fn handoff(&mut self, old: Path, seq: u32, new_id: u64, port: u16) -> Submission {
        let next = one(self.receive(old, &response(401, seq, 0)));
        assert_eq!(
            self.reg.read_timeout_ns(self.now, SECOND, None),
            Ok(50_000_000)
        );
        let input = self
            .reg
            .protected(&next, self.now, new_id, leg(seq + 1), endpoint(port))
            .unwrap();
        let send = one(self
            .d
            .step(self.owner, self.now, 0, input, &mut ())
            .unwrap());
        self.confirm_send(&send)
    }
    pub fn begin(&mut self) -> Submission {
        let send = self.start(1, Kind::Initial);
        let first = self.confirm_send(&send);
        self.handoff(first.path, 1, 2, 5061)
    }
    pub fn grant(&mut self, duration: u32) {
        let new = self.begin();
        assert!(matches!(
            one(self.receive(new.path, &response(200, 2, duration))),
            Output::Observe {
                value: Feedback::Complete {
                    result: ResultOf::Granted(_),
                    ..
                },
                ..
            }
        ));
        assert_eq!(self.reg.epoch(), Some(1));
    }

    /// The CP owner is a deterministic in-memory test double. No commands run.
    pub fn confirm(&mut self) {
        let ticket = Ticket {
            owner: self.owner,
            serial: 2,
            kind: Kind::Confirm,
        };
        let _ = self.action(Action::Confirm {
            ticket,
            deadline_ns: self.now + 10 * SECOND,
        });
        let mut events = self.step(Input::Tick);
        for n in 1..=10 {
            if !matches!(events.as_slice(), [Output::Cp(_)]) {
                break;
            }
            let Output::Cp(intent) = events.pop().unwrap() else {
                unreachable!()
            };
            let token = intent.token;
            events = self.step(Input::Cp(cp::Event::Sent {
                token,
                before_seq: n - 1,
            }));
            match intent.wait {
                cp::Wait::Immediate => {}
                cp::Wait::Delay => {
                    self.now += 50_000_000;
                    events = self.step(Input::Tick);
                }
                cp::Wait::Verdict { .. } => {
                    let line = format!(
                        "{n} test ipc{} 8001/2 {:04x}030080",
                        self.owner.slot.number() - 1,
                        intent.command as u16
                    );
                    events = self.step(Input::Cp(cp::Event::Record { token, line: &line }));
                }
            }
        }
        assert!(events.iter().any(|e| matches!(
            e,
            Output::Observe {
                value: Feedback::Complete {
                    result: ResultOf::Confirmed,
                    ..
                },
                ..
            }
        )));
        let _ = self.action(Action::Registered { epoch: 1 });
        assert!(self.d.online());
    }
}
