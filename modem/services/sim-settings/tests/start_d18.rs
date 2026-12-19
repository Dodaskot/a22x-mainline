// SPDX-License-Identifier: GPL-2.0-or-later
//! Verify the owner of the actual display against the wire-level startup state.
//! All time, transport and publication events are synthetic.
#[path = "start/vectors.rs"]
mod vectors;
use a22x_sim_observation::*;
use a22x_sim_settings::{
    start::{Start, Step, Witness},
    Kind, Query, Receipt,
};
use std::num::NonZeroU32;
use vectors::*;

const HEALTH: Health = Health {
    first_ms: 8,
    blocked: Some(0),
    error: 0,
    stop: 0,
    finished: 0,
};
struct Input(&'static str);
impl Source for Input {
    fn read(&mut self, node: Node, out: &mut [u8]) -> Result<Option<usize>, Fault> {
        let s=match node{
Node::V2=>self.0,
Node::Guard=>"t_first=8 error=0 stop=0 finished=0 blocked=0",
Node::Cards=>"SIM1 NO_REPORT events=0 latest=NO_REPORT query=NOT_SENT\nSIM2 READY events=2 latest=READY query=NOT_SENT\n",
_=>panic!()
};
        out[..s.len()].copy_from_slice(s.as_bytes());
        Ok(Some(s.len()))
    }
}
struct Output(u32);
impl Publisher for Output {
    fn register(
        &mut self,
        bus: u64,
        _: &Interface,
        xml: &str,
        _: Layers,
    ) -> Result<NonZeroU32, Error> {
        assert_eq!(bus, 1);
        assert!(!xml.contains("<method"));
        self.0 += 1;
        Ok(NonZeroU32::new(self.0).unwrap())
    }
    fn unregister(&mut self, _: u64, _: NonZeroU32) {}
    fn emit(&mut self, _: u64, _: Signal<'_>) -> Result<(), Error> {
        Ok(())
    }
}
impl ReceiverPort for Output {
    fn signal(&mut self, _: Binding, _: Snapshot) -> Result<Option<SignalRecord<'_>>, Error> {
        panic!()
    }
    fn lane(&mut self, _: Binding, _: Snapshot) -> Option<SignalRecord<'_>> {
        panic!()
    }
    fn incoming(&self) -> IncomingObservation {
        IncomingObservation::default()
    }
    fn poll_incoming(&mut self) -> Result<(), Error> {
        panic!()
    }
    fn close_incoming(&mut self) {
        panic!()
    }
}
fn context(now: u64) -> Context {
    Context {
        binding: Binding {
            slot: Slot::Two,
            generation: 7,
        },
        radio_on: true,
        clocks: Clocks {
            boottime_ns: now,
            monotonic_ns: now - 1_000_000_000,
        },
    }
}
fn witness(now: u64, input: &Input) -> Witness {
    let ctx = context(now);
    Witness::new(
        ctx.binding,
        3,
        Observation::parse(input.0.as_bytes()).unwrap(),
        ctx.clocks,
        ctx.radio_on,
    )
}
fn decoded(q: Query, raw: &[u8], w: Witness) -> DomainReply {
    let op = q.op().unwrap();
    let kind = match op {
        3 => Kind::Packet,
        2 => Kind::Circuit,
        1 => Kind::Facility,
        _ => panic!(),
    };
    let read = Receipt::parse(raw, w.event.key(), q.issued_ns, kind, w.boot_ns).unwrap();
    let event = w.event.sample();
    match read {
        Receipt::Domain {
            observed_ns,
            reg,
            act,
        } => DomainReply::validated(event, op, q.issued_ns, observed_ns, reg, act),
        Receipt::Facility {
            observed_ns,
            enabled,
        } => {
            let mut r = DomainReply::validated(event, op, q.issued_ns, observed_ns, 0, 0);
            r.reg = -1;
            r.act = -1;
            r.enabled = i16::from(enabled);
            r
        }
        _ => panic!(),
    }
}

fn run(c: Case) {
    let mut now = BEGIN;
    let mut input = Input(c.row());
    let mut out = Output(0);
    let mut card = AutomaticCard::new(KEY, None, None, || panic!());
    card.observe(context(now), 1, HEALTH, &mut input, &mut out);
    assert_eq!(card.state(), InitialState::AwaitingPacket);
    let mut s = Start::new(witness(now, &input), 17).unwrap();
    let mut sent = Vec::new();
    let mut notices = Vec::new();
    'sequence: for op in [3, 2, 1] {
        let w = witness(now, &input);
        let req = s.take(w).unwrap();
        let q = req.query;
        assert_eq!(packet(&req.bytes), (op, now));
        sent.push(format!("{op}@{now}"));
        let accepted = !matches!(c.event(op), "busy" | "short");
        let dispatch = s.sent(w, q, accepted);
        if !accepted {
            assert!(dispatch.is_err());
            assert_eq!(
                card.initial(context(now), 1, None, &mut input, &mut out),
                Some(InitialState::Closed)
            );
            notices.push("unavailable");
            break;
        }
        assert_eq!(dispatch.unwrap(), now + PERIOD);
        let mut attempt = 0;
        loop {
            now += c.interval(op);
            if let Some(row) = c.update(op) {
                input.0 = row;
            }
            let w = witness(now, &input);
            let raw = c.reply(op, q.issued_ns, attempt);
            let raw = raw.as_bytes();
            let step = s.receive(w, q, raw);
            if let Ok(Step::Wait(next)) = step {
                assert_eq!(attempt, 0);
                assert_eq!(next, now + PERIOD);
                attempt += 1;
                continue;
            }
            let reply = step.is_ok().then(|| decoded(q, raw, w));
            let changed = card
                .initial(context(now), 1, reply, &mut input, &mut out)
                .unwrap();
            match step {
                Ok(Step::Next) => {
                    assert_eq!(
                        changed,
                        match op {
                            3 => InitialState::AwaitingCircuit,
                            2 => InitialState::AwaitingSetting,
                            _ => panic!(),
                        }
                    );
                    continue 'sequence;
                }
                Ok(Step::Complete(proof)) => {
                    assert_eq!(op, 1);
                    assert_eq!(changed, InitialState::Available(s.enabled().unwrap()));
                    assert!(proof == s.proof(w));
                    assert_eq!(
                        card.dormant_since(),
                        proof.map(|p| (p.event.sample(), p.boot_ns))
                    );
                    notices.push("available");
                }
                Err(_) => {
                    assert_eq!(changed, InitialState::Closed);
                    assert_eq!(s.enabled(), None);
                    notices.push("unavailable");
                }
                Ok(Step::Wait(_)) => unreachable!(),
            }
            if matches!(c.event(op), "after-closed" | "after-success") {
                assert!(s.receive(w, q, raw).is_err());
                assert_eq!(
                    card.initial(context(now), 1, reply, &mut input, &mut out),
                    None
                );
                assert_eq!(card.state(), changed);
            }
            break 'sequence;
        }
    }
    let ok = matches!(
        c.name,
        "idle-off"
            | "idle-on"
            | "registered"
            | "not-idle"
            | "existing-cs"
            | "existing-ps"
            | "pending"
            | "after-success"
    );
    let dormant = matches!(c.name, "idle-off" | "idle-on" | "pending" | "after-success");
    assert_eq!(sent.len(), if ok { 3 } else { 4 - c.stage as usize });
    assert_eq!(notices, [if ok { "available" } else { "unavailable" }]);
    assert_eq!(s.enabled(), ok.then_some(c.name == "idle-on"));
    assert_eq!(s.proof(witness(now, &input)).is_some(), dormant);
    assert_eq!(card.dormant_since().is_some(), dormant);
    assert_eq!(s.wake_ns(), None);
    assert!(s.take(witness(now, &input)).is_err());
    let enabled = s
        .enabled()
        .map(|b| u8::from(b).to_string())
        .unwrap_or_else(|| "-".into());
    let at = card
        .dormant_since()
        .map(|(_, t)| t.to_string())
        .unwrap_or_else(|| "-".into());
    println!(
        "sequence\t{}-{}\t{}\t{}\t{}\t{}\t{}",
        c.name,
        c.stage,
        sent.join(","),
        notices.join(","),
        u8::from(card.state() == InitialState::Closed),
        enabled,
        at
    );
}
#[test]
fn start_and_initial_use_one_sequence() {
    let cases = cases();
    assert_eq!(cases.len(), 41);
    for c in cases {
        run(c);
    }
}
