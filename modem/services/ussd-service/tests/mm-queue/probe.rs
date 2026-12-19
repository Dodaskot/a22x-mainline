//! Compile the actual .7 MM decoder, dialogue and reply methods without its
//! executable, transport, bus, radio sampling or directory interfaces.
#![forbid(unsafe_code)]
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
#[path = "../../../native/mm-daemon/src/api.rs"]
mod api;
// Use the very schema included by MM's bus.rs. The queue decodes methods
// without a radio or bearer projection and does not own those fixtures.
#[allow(dead_code, unused_imports)]
#[path = "../../../native/mm-daemon/src/bus_schema.rs"]
mod bus;
#[allow(dead_code)]
#[path = "../../../native/src/bin/shared/contract.rs"]
mod contract;
#[path = "../../../native/mm-daemon/src/dialogue.rs"]
mod dialogue;
#[allow(dead_code)]
#[path = "../../../native/src/bin/private_bus/mm_signatures.rs"]
mod mm_signatures;
#[cfg(test)]
#[path = "../../../native/mm-daemon/src/sha.rs"]
mod sha;
mod transport;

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
}

// The daemon lane in this fixture has no IMS runtime. The queue supplies
// registration and SEC observations directly. Its separate service lane
// exercises the typed client. Neither lane may replay the other's request.
#[allow(dead_code)]
impl Work {
    fn ims_ussd_sec(&mut self, _: Binding, _: ussd::Clock) -> Result<()> {
        Ok(())
    }

    fn ims_ussd_before(&mut self, _: &Backend, _: Binding, _: &ussd::Request<'_>) -> Result<()> {
        Ok(())
    }

    fn ims_ussd_dispatch(&mut self, _: &Backend, intent: ussd::Intent<'_>) -> Result<Admission> {
        let update = self
            .ussd
            .reject_at(intent.owner, intent.serial, clocks()?)?;
        self.ussd_update(intent.owner, update);
        Err(Error::Unsupported)
    }

    fn ims_ussd_schedule(&mut self, cleanup: ussd::Cleanup, _: ussd::Clock) -> Result<()> {
        self.ussd.discard_cleanup(cleanup.owner, cleanup.serial)
    }
}

fn main() -> io::Result<()> {
    let mut input = String::new();
    io::stdin().read_to_string(&mut input)?;
    replay(&input, io::stdout().lock())
}

fn replay(input: &str, mut output: impl io::Write) -> io::Result<()> {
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
mod session;
#[path = "../support/mod.rs"]
mod support;
mod worker;

#[cfg(test)]
mod tests;
