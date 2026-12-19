#![allow(dead_code)]
pub use a22x_telephony::{
    backend::{Backend, CallState as Phase, Id, Outcome, State as ObjectState, Ticket},
    subscription::{Binding, Line, LineState, Slot},
    Error,
};
pub use a22x_voice_core::{wire::Frame, Event, Gate, Intent, Request, State, Update};
use std::num::NonZeroU32;

pub const MS: u64 = 1_000_000;
pub fn owner(slot: Slot) -> Binding {
    Binding {
        slot,
        generation: 1,
    }
}
pub fn gate() -> Gate {
    Gate {
        owns_bus_name: true,
        present: true,
        local_audio_ready: true,
        sec_floor: Some(5),
        ..Gate::default()
    }
}
pub fn ready() -> Backend {
    let mut b = Backend::new(NonZeroU32::new(1).unwrap());
    for slot in Slot::ALL {
        b.update_line(Line {
            owner: owner(slot),
            state: LineState::Home,
        })
        .unwrap();
    }
    b.drain().for_each(drop);
    b
}
pub fn row(ident: u8, direction: u8, state: u8, number: &[u8]) -> Vec<u8> {
    let mut r = vec![0, 0, ident, direction, state, 0, number.len() as u8, 0];
    r.extend(number);
    r
}
pub fn table(rows: &[Vec<u8>]) -> Vec<u8> {
    let mut r = vec![rows.len() as u8];
    r.extend(rows.iter().flatten());
    r
}
pub fn ticket(intent: Intent) -> Ticket {
    let Intent::Submit { ticket, .. } = intent else {
        panic!("no dispatch")
    };
    ticket
}
pub struct Rig {
    pub b: Backend,
    pub s: State,
    pub line: Binding,
    pub serial: u64,
    pub seq: u64,
    pub now: u64,
}

impl Rig {
    pub fn new(slot: Slot, multi: bool) -> Self {
        let mut s = State::new(multi);
        s.set_gate(gate());
        s.registration(owner(Slot::Two), true, false).unwrap();
        Self {
            b: ready(),
            s,
            line: owner(slot),
            serial: 0,
            seq: 0,
            now: 0,
        }
    }
    pub fn request(&mut self, r: Request<'_>) -> Result<Intent, Error> {
        self.serial += 1;
        self.s
            .prepare(&mut self.b, self.line, self.serial, self.now, r)
    }
    pub fn event(&mut self, e: Event<'_>) -> Result<Update, Error> {
        self.s.observe(&mut self.b, self.line, self.now, e)
    }
    pub fn receipt(&mut self, t: Ticket, outcome: Outcome) -> Update {
        self.event(Event::Receipt { ticket: t, outcome }).unwrap()
    }
    pub fn create(&mut self) -> Id {
        let Intent::Created(id) = self.request(Request::Create("+1 (555) 010-1")).unwrap() else {
            panic!("draft")
        };
        id
    }
    pub fn dial(&mut self) -> Id {
        let id = self.create();
        let t = ticket(self.request(Request::Start(id)).unwrap());
        assert_eq!(
            self.receipt(t, Outcome::Confirmed).reply.unwrap().result,
            Ok(())
        );
        id
    }
    pub fn ring(&mut self) -> (Id, u64) {
        let u = self.frame(0x0202, 3, &[]).unwrap();
        let Some(Intent::Read(read)) = u.intent else {
            panic!("read")
        };
        (u.transitions[0].unwrap().id, read.token)
    }
    pub fn frame(&mut self, command: u16, kind: u8, data: &[u8]) -> Result<Update, Error> {
        self.seq += 1;
        self.event(Event::Frame(Frame {
            sequence: self.seq,
            command,
            kind,
            data,
        }))
    }
    pub fn list(&mut self, rows: &[Vec<u8>]) -> Result<Update, Error> {
        self.frame(0x0206, 2, &table(rows))
    }
    pub fn status(&mut self, ident: u8, code: u8) -> Update {
        self.frame(0x0205, 3, &[0, 0, ident, code]).unwrap()
    }
    pub fn phase(&self, id: Id) -> Phase {
        let ObjectState::Call(state, _) = self.b.object(id).unwrap().state else {
            panic!("wrong object")
        };
        state
    }
    pub fn active(&mut self) -> Id {
        let id = self.dial();
        let _ = self.list(&[row(1, 1, 1, b"")]).unwrap();
        assert_eq!(self.s.active(), Some((self.line, id)));
        id
    }
    pub fn pair(&mut self) -> (Id, Id) {
        let a = self.active();
        assert!(matches!(
            self.frame(0x0202, 3, &[]).unwrap().intent,
            Some(Intent::Read(_))
        ));
        let u = self
            .list(&[row(1, 1, 1, b""), row(2, 0, 6, b"55502")])
            .unwrap();
        (a, u.announce[0].unwrap())
    }
}
