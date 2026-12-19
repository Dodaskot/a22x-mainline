#![allow(dead_code)]
pub use a22x_telephony::{
    backend::{CallState as Phase, Reason, State},
    subscription::{Line, LineState},
};
pub use a22x_voice_service::*;
pub use cs::Request as R;
pub use ims::{
    client::{CallEvent, LegKey, LegState},
    EventKind as E, NoticeKind as N,
};
use std::num::NonZeroU32;

pub const ONE: Binding = Binding {
    slot: Slot::One,
    generation: 2,
};
pub const TWO: Binding = Binding {
    slot: Slot::Two,
    generation: 3,
};
pub const A: LegKey = LegKey {
    position: 1,
    serial: 50,
};
pub const B: LegKey = LegKey {
    position: 2,
    serial: 51,
};
pub const SECOND: u64 = 1_000_000_000;
pub fn gate() -> Gate {
    Gate {
        owns_bus_name: true,
        present: true,
        local_audio_ready: true,
        sec_floor: Some(1),
        ..Gate::default()
    }
}

pub fn token(u: Update<'_>) -> Token {
    assert!(u.reply.is_none());
    match u.intent.unwrap() {
        Intent::Ims(t) | Intent::CsFallback(t) => t,
        _ => panic!("expected worker operation"),
    }
}
pub fn ticket(u: Update<'_>) -> Ticket {
    match u.intent.unwrap() {
        Intent::Cs(cs::Intent::Submit { ticket, .. }) => ticket,
        _ => panic!("expected CS ticket"),
    }
}
pub struct Rig {
    pub b: Backend,
    pub s: Service,
    pub owner: Binding,
    pub now: u64,
    pub serial: u64,
    pub epoch: Option<u64>,
}
impl Rig {
    pub fn new(owner: Binding, multi: bool) -> Self {
        Self::with_groups(owner, true, multi)
    }
    pub fn with_groups(owner: Binding, cs_multi: bool, multi: bool) -> Self {
        let mut b = Backend::new(NonZeroU32::new(1).unwrap());
        let mut s = Service::new(cs_multi, multi);
        s.set_gate(gate());
        for line in [ONE, TWO] {
            b.update_line(Line {
                owner: line,
                state: LineState::Home,
            })
            .unwrap();
            s.seed(line, 0).unwrap();
            s.registration(line, true, false, false).unwrap();
        }
        b.drain().for_each(drop);
        Self {
            b,
            s,
            owner,
            now: 1,
            serial: 0,
            epoch: None,
        }
    }
    pub fn req<'a>(&mut self, req: impl Into<Request<'a>>) -> Result<Update<'a>, Error> {
        self.serial += 1;
        self.s
            .prepare(&mut self.b, self.owner, self.serial, self.now, req)
    }
    pub fn event(&mut self, e: Event<'_>) -> Result<Update<'static>, Error> {
        self.s.observe(&mut self.b, self.owner, self.now, e)
    }
    pub fn notice(&mut self, kind: N, serial: Option<u64>) -> Result<Update<'static>, Error> {
        self.worker(None, kind, serial)
    }
    pub fn worker(
        &mut self,
        target: Option<Id>,
        kind: N,
        serial: Option<u64>,
    ) -> Result<Update<'static>, Error> {
        if let Some(epoch) = self.epoch {
            let n = ims::Notice {
                binding: self.owner,
                serial,
                operation: None,
                kind,
            };
            return self
                .s
                .observe_worker(&mut self.b, self.owner, self.now, epoch, target, &n);
        }
        self.event(Event::Ims(&ims::Notice {
            binding: self.owner,
            serial,
            operation: None,
            kind,
        }))
    }
    pub fn send(&mut self, e: E) -> Update<'static> {
        self.notice(N::Voice(e), None).unwrap()
    }
    pub fn out(&mut self, dial: u64, event: CallEvent) -> Update<'static> {
        self.notice(N::Voice(E::Outgoing { dial, event }), Some(dial))
            .unwrap()
    }
    pub fn start(&mut self, t: Token) -> ims::Command<'_> {
        self.s.take_ims(&self.b, t, self.now).unwrap()
    }
    pub fn finish(&mut self, t: Token, outcome: Outcome) -> Update<'static> {
        self.event(Event::Handoff { token: t, outcome }).unwrap()
    }
    pub fn write(&mut self, t: Token) -> Update<'static> {
        let _ = self.start(t);
        let receipt = ims::Receipt {
            key: ims::Key {
                binding: t.binding,
                serial: 100 + t.serial,
            },
            serial: Some(t.serial),
            delivery: ims::Delivery::Written,
        };
        let u = self.s.delivered(&mut self.b, t, self.now, receipt).unwrap();
        assert_eq!(
            u.reply,
            Some(cs::Reply {
                binding: t.binding,
                serial: t.serial,
                result: Ok(())
            })
        );
        u
    }
    pub fn online(&mut self) {
        let ready = self.notice(N::Publish(E::Ready), None).unwrap();
        if let Some(op) = ready.automatic {
            assert_eq!(op, Automatic::EnableMulti);
            let t = token(self.req(Request::Automatic(op)).unwrap());
            let _ = self.write(t);
            let _ = self
                .notice(N::Publish(E::MultiReady), Some(t.serial))
                .unwrap();
        }
        let _ = self.notice(N::Publish(E::Registered), None).unwrap();
        self.s.registration(self.owner, true, true, true).unwrap();
    }
    pub fn draft(&mut self) -> Id {
        self.req(R::Create("+55 55")).unwrap().created.unwrap()
    }
    pub fn dial(&mut self) -> (Id, u64) {
        let id = self.draft();
        let t = token(self.req(R::Start(id)).unwrap());
        let _ = self.write(t);
        assert_eq!(self.state(id), Phase::Dialing);
        (id, t.serial)
    }
    pub fn active(&mut self) -> Id {
        let (id, serial) = self.dial();
        let _ = self.out(serial, CallEvent::Active);
        assert_eq!(self.s.active(&self.b), Some((self.owner, id)));
        id
    }
    pub fn incoming(&mut self) -> Id {
        self.send(E::Incoming(Some("+555".into()))).announce[0].unwrap()
    }
    pub fn leg(&mut self, key: LegKey, state: LegState, detail: Option<&str>) -> Update<'static> {
        self.send(E::Leg {
            key,
            state,
            detail: detail.map(str::to_owned),
        })
    }
    pub fn group(&mut self) -> Id {
        self.online();
        let id = self.active();
        let _ = self.leg(A, LegState::Active, None);
        assert!(self.s.can_hold(&self.b, id));
        id
    }
    pub fn waiting(&mut self) -> Id {
        self.leg(B, LegState::Waiting, Some("+555")).announce[0].unwrap()
    }
    pub fn state(&self, id: Id) -> Phase {
        let State::Call(phase, _) = self.b.object(id).unwrap().state else {
            panic!()
        };
        phase
    }
    pub fn why(&self, id: Id) -> Reason {
        let State::Call(_, why) = self.b.object(id).unwrap().state else {
            panic!()
        };
        why
    }
    pub fn frame(&mut self, seq: u64, data: &[u8]) -> Result<Update<'static>, Error> {
        let f = cs::wire::Frame::new(seq, data)?;
        self.event(Event::Cs(cs::Event::Frame(f)))
    }
    pub fn cs_write(&mut self, ticket: Ticket) -> Update<'static> {
        self.event(Event::Cs(cs::Event::Receipt {
            ticket,
            outcome: Outcome::Confirmed,
        }))
        .unwrap()
    }
}
