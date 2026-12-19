//! D18 queue projection from the existing MM synthetic queue. Every USSD
//! method is compiled directly from the product with the live IMS consumer.
#![allow(dead_code, unused_imports)]
use a22x_telephony::backend::Id;
use a22x_voice_service as calls;
#[path = "../../src/ims_adapter.rs"]
mod ims_adapter;
#[path = "../../src/ims_journal.rs"]
mod ims_journal;
#[path = "../../src/ims_pump.rs"]
mod ims_pump;
#[path = "../../src/ims_ussd.rs"]
mod ims_ussd;
#[path = "../../src/worker_gate.rs"]
mod worker_gate;
use a22x_telephony::{
    backend::{Backend, Outcome},
    subscription::{Binding, Line, LineState, Slot},
    Error,
};
use a22x_ussd_service as ussd;
use api::{Action as Op, Response};
use dbus::Message;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write as _;
use std::io::{self, Read};
use std::num::NonZeroU32;
use transport::{Attempt, Event, Output, Transport};
use ussd::n084::Delivery;

#[allow(dead_code)]
#[path = "../../src/api.rs"]
pub(crate) mod api;
#[allow(dead_code, unused_imports)]
#[path = "../../src/bus.rs"]
mod bus;
#[allow(dead_code)]
#[path = "../../../src/bin/shared/contract.rs"]
mod contract;
#[path = "../../src/dialogue.rs"]
mod dialogue;
#[allow(dead_code)]
#[path = "../../../src/bin/private_bus/mm_signatures.rs"]
mod mm_signatures;
#[cfg(test)]
#[path = "../../src/sha.rs"]
pub(crate) mod sha;
#[path = "memory.rs"]
pub(crate) mod transport;

// Only used by the uncalled bus::device projection.
#[allow(dead_code)]
mod source {
    pub struct Radio {
        pub unlock: u32,
        pub access: u32,
        pub quality: (u32, bool),
        pub registration: u32,
        pub packet: u32,
    }
    impl Radio {
        pub fn state(&self) -> i32 {
            unreachable!()
        }
    }
}

type Result<T> = std::result::Result<T, Error>;
thread_local! {
    static TIME: Cell<ussd::Clock> = Cell::new(ussd::Clock::default());
    static EFFECTS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static AUDIT: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}
fn clocks() -> Result<ussd::Clock> {
    Ok(TIME.get())
}
fn mark(text: String) {
    EFFECTS.with_borrow_mut(|v| v.push(text));
}
fn note(text: String) {
    AUDIT.with_borrow_mut(|v| v.push(text));
}
fn hex(bytes: &[u8]) -> String {
    let mut value = String::new();
    for b in bytes {
        write!(value, "{b:02x}").unwrap();
    }
    value
}
fn from_hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|p| u8::from_str_radix(&text[p..p + 2], 16).unwrap())
        .collect()
}
fn num(n: Option<u64>) -> String {
    n.map_or_else(|| "-".into(), |n| n.to_string())
}
fn prop(s: &ussd::State, slot: Slot) -> String {
    let p = s.properties(slot);
    format!(
        "{}:{}:{}",
        p.state.mm(),
        hex(p.network_request.as_bytes()),
        hex(p.network_notification.as_bytes())
    )
}
struct Completion {
    owner: Binding,
    serial: u64,
    result: Result<Response>,
}
enum Admission {
    Done(Response),
    Await(u64),
}
struct Work {
    ims: ims_adapter::Controller,
    ims_ussd: ims_ussd::Gate,
    ims_journal: ims_journal::Journal,
    serial: u64,
    voice: calls::Service,
    call: Option<()>,
    active: Option<()>,
    io: Option<Transport>,
    ussd: ussd::State,
    session: Option<Attempt>,
    dialogue: Option<(Attempt, ussd::Attempt)>,
    sec_floor: u32,
    ussd_changed: [ussd::Changed; 2],
    authority_changed: bool,
    completed: Vec<Completion>,
}
impl Work {
    fn io(&mut self) -> Result<&mut Transport> {
        self.io.as_mut().ok_or(Error::Unsupported)
    }
    fn new(io: Option<Transport>) -> Self {
        Self {
            io,
            ussd: ussd::State::new(),
            session: None,
            dialogue: None,
            sec_floor: 0,
            ussd_changed: Default::default(),
            authority_changed: false,
            completed: vec![],
            serial: 0,
            ims: ims_adapter::Controller::new(0),
            ims_ussd: Default::default(),
            ims_journal: Default::default(),
            voice: calls::Service::new(false, false),
            call: None,
            active: None,
        }
    }
    fn next_serial(&mut self) -> Result<u64> {
        self.serial = self
            .serial
            .checked_add(1)
            .filter(|n| *n <= i64::MAX as u64)
            .ok_or(Error::TooMany)?;
        Ok(self.serial)
    }
    fn ims_voice_target(&self, _: &ims_adapter::Event) -> Result<Option<Id>> {
        unreachable!()
    }
    fn ims_voice_event(
        &mut self,
        _: &mut Backend,
        _: &ims_adapter::Event,
        _: Option<Id>,
        _: bool,
    ) -> Result<()> {
        unreachable!()
    }
}
pub(crate) fn replay(input: &str, mut output: impl io::Write) -> io::Result<()> {
    let mut queue: VecDeque<_> = input.lines().collect();
    let mut run = None;
    while let Some(row) = queue.pop_front() {
        let fields: Vec<_> = row.split('\t').collect();
        let [name, index, op, slot, ms, arg] = fields[..] else {
            panic!("bad fixture")
        };
        let now = ms.parse::<u64>().unwrap() * 1_000_000;
        TIME.set(now.into());
        if op == "init" {
            run = Some(session::Session::new());
        }
        let state = run.as_mut().unwrap();
        let argument = String::from_utf8(from_hex(arg)).unwrap();
        let ret = state.step(op, Slot::ALL[slot.parse::<usize>().unwrap()], &argument);
        writeln!(
            output,
            "{name}\t{index}\t{op}\t{ret}\t{}\t{}\t{}",
            state.snapshot(),
            EFFECTS.take().join(","),
            AUDIT.take().join(",")
        )?;
    }
    Ok(())
}
#[path = "session.rs"]
mod session;
#[path = "../../../../ussd-service/tests/support/mod.rs"]
pub(crate) mod support;
#[path = "worker.rs"]
pub(crate) mod worker;
