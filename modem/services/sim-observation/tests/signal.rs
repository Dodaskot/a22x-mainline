// SPDX-License-Identifier: MIT
//! Publication with synthetic owner, passive reads and notification sink.
#[path = "signal/cases.rs"]
mod cases;
use a22x_sim_observation::*;
use cases::*;
use std::num::NonZeroU32;

const OWNER: Binding = Binding {
    slot: Slot::Two,
    generation: 7,
};
fn context(ns: u64) -> Context {
    Context {
        binding: OWNER,
        radio_on: true,
        clocks: Clocks {
            boottime_ns: ns,
            monotonic_ns: ns - 1_000_000_000,
        },
    }
}
struct Readings<'a>(&'a str);
impl Source for Readings<'_> {
    fn read(&mut self, node: Node, dst: &mut [u8]) -> Result<Option<usize>, Fault> {
        let row=match node{
            Node::V2=>self.0,
            Node::Guard=>"t_first=8 error=0 stop=0 finished=0 blocked=0",
            Node::Cards=>"SIM1 NO_REPORT events=0 latest=NO_REPORT query=NOT_SENT\nSIM2 READY events=2 latest=READY query=NOT_SENT\n",
            _=>panic!(),
        };
        dst[..row.len()].copy_from_slice(row.as_bytes());
        Ok(Some(row.len()))
    }
}
#[derive(Default)]
struct Port {
    direct: Option<String>,
    fallback: Option<String>,
    incoming: IncomingObservation,
    fault: &'static str,
    log: Vec<String>,
    handle: u32,
    collect: bool,
}
impl Publisher for Port {
    fn register(&mut self, _: u64, _: &Interface, _: &str, _: Layers) -> Result<NonZeroU32, Error> {
        self.handle += 1;
        Ok(NonZeroU32::new(self.handle).unwrap())
    }
    fn unregister(&mut self, _: u64, id: NonZeroU32) {
        self.log.push(format!("drop{}", id.get()));
    }
    fn emit(&mut self, bus: u64, signal: Signal<'_>) -> Result<(), Error> {
        if !self.collect {
            return Ok(());
        }
        assert_eq!(bus, 1);
        match signal {
            Signal::Changed {
                path,
                name,
                properties,
            } => {
                assert_eq!((path, name), (MODEM2, MM_MODEM));
                let [("SignalQuality", Value::Quality(p, r))] = properties else {
                    panic!()
                };
                self.log.push(format!("quality/{p}/{}", u8::from(*r)));
                if self.fault == "notification-failed" {
                    return Err(Error::Aborted);
                }
            }
            Signal::Removed(names) => {
                assert_eq!(names, [MM_MODEM, MM_3GPP]);
                self.log.push("removed".into())
            }
            _ => panic!(),
        }
        Ok(())
    }
}
impl ReceiverPort for Port {
    fn signal(
        &mut self,
        owner: Binding,
        sample: Snapshot,
    ) -> Result<Option<SignalRecord<'_>>, Error> {
        assert_eq!(owner, OWNER);
        self.log.push("direct".into());
        if self.fault == "no-primary" {
            return Err(Error::Aborted);
        }
        let Some(row) = &self.direct else {
            return Ok(None);
        };
        let other = Snapshot::parse(EMPTY.as_bytes()).unwrap();
        Ok(Some(SignalRecord {
            raw: row.as_bytes(),
            context: context(NOW),
            after: if self.fault == "post-read-loss" {
                other
            } else {
                sample
            },
            current: if self.fault == "reported-lost" {
                other
            } else {
                sample
            },
        }))
    }
    fn lane(&mut self, owner: Binding, sample: Snapshot) -> Option<SignalRecord<'_>> {
        assert_eq!(owner, OWNER);
        self.log.push("lane".into());
        Some(SignalRecord {
            raw: self.fallback.as_ref()?.as_bytes(),
            after: sample,
            current: sample,
            context: context(NOW),
        })
    }
    fn incoming(&self) -> IncomingObservation {
        self.incoming
    }
    fn poll_incoming(&mut self) -> Result<(), Error> {
        self.log.push("poll".into());
        if self.fault == "poll-failed" {
            Err(Error::Stale)
        } else {
            Ok(())
        }
    }
    fn close_incoming(&mut self) {
        self.incoming = IncomingObservation::default();
        self.log.push("close".into())
    }
}
fn view(sc: &Sidecar) -> String {
    let Some(Value::Quality(p, r)) = sc.get(MODEM2, MM_MODEM, "SignalQuality") else {
        assert!(sc.get(SIM2, MM_SIM, "Active").is_none());
        return "absent".into();
    };
    let Some(Value::UInt(access)) = sc.get(MODEM2, MM_MODEM, "AccessTechnologies") else {
        panic!()
    };
    let Some(Value::UInt(reg)) = sc.get(MODEM2, MM_3GPP, "RegistrationState") else {
        panic!()
    };
    let Some(Value::Flag(active)) = sc.get(SIM2, MM_SIM, "Active") else {
        panic!()
    };
    let Some(Value::Int(state)) = sc.get(MODEM2, MM_MODEM, "State") else {
        panic!()
    };
    format!(
        "{p}/{}/{state}/{reg}/{access}/{}",
        u8::from(r),
        u8::from(active)
    )
}
fn run(c: Case) -> String {
    let health = Health {
        first_ms: 8,
        blocked: Some(0),
        error: 0,
        stop: 0,
        finished: 0,
    };
    let mut sc = Sidecar::new(
        Mode::Local,
        if c.row == PRE { "8000000,1,4" } else { ANCHOR },
    );
    let mut port = Port::default();
    let event = Snapshot::parse(c.row.as_bytes()).unwrap();
    if c.published {
        if !c.initial {
            sc.poll(1, health, &mut Readings(EMPTY), &mut port);
        }
        sc.poll(1, health, &mut Readings(&c.row), &mut port);
        assert!(sc.output().published());
    }
    let mut domains = Slot2Domains::default();
    if matches!(
        c.name,
        "confirmed-domains" | "domains-before-start" | "domains-hidden"
    ) {
        let start = NOW - 100;
        assert!(domains.begin(event, context(start)));
        for (op, t) in [(3, start + 1), (2, start + 5)] {
            assert!(domains.receive(
                event,
                context(t + 1),
                DomainReply::validated(event, op, t, t + 1, 2, 33)
            ));
        }
        if c.name != "domains-hidden" {
            assert!(domains.confirm(event, context(NOW)))
        }
    }
    let key = event.key();
    let mut turn = ReceiverTurn {
        context: context(NOW),
        active: Some(OWNER),
        owner_bus: Some(1),
        contact: Some(1),
        candidate: Some(key),
        fence: Some((key.run_ns, key.epoch)),
        ready: Some(key),
        last: Some(event),
        closed: false,
        query_pending: false,
        dormant: false,
        signal_on: true,
        started_boot_ns: if c.name == "domains-before-start" {
            NOW - 50
        } else {
            NOW - 1000
        },
        domains: &domains,
    };
    if c.prime {
        port.direct = Some(report(&c.row, 50, 50));
        sc.receivers(&turn, &mut port);
        assert_eq!(
            sc.get(MODEM2, MM_MODEM, "SignalQuality"),
            Some(Value::Quality(50, true))
        );
    }
    let admitted = sc.state().signal_admitted(&turn, event);
    let before = view(&sc);
    port.log.clear();
    port.collect = true;
    port.fault = c.name;
    port.incoming = IncomingObservation {
        listening: c.listening,
        published: c.voice,
        tracking: c.tracking,
    };
    port.direct = c.raw;
    port.fallback = c.lane;
    turn.signal_on = c.enabled;
    match c.name {
        "wrong-line" => turn.active = None,
        "wrong-bus" => turn.owner_bus = Some(2),
        "owner-lost" => turn.owner_bus = None,
        "radio-off" => turn.context.radio_on = false,
        "interrupted" => {
            turn.active = Some(Binding {
                generation: 8,
                ..OWNER
            })
        }
        "closed" | "close-published" => turn.closed = true,
        "changed-selection" => turn.candidate = Some(CardKey { epoch: 2, ..key }),
        "changed-fence" => turn.fence = Some((key.run_ns, 2)),
        "contact-lost" => turn.contact = None,
        "ready-lost" => turn.ready = None,
        "binding-lost" => turn.last = None,
        "query" | "close-tracked" => turn.query_pending = true,
        "dormant" => turn.dormant = true,
        _ => (),
    }
    match c.name {
        "stop" | "stop-disabled" => sc.stop_receivers(c.enabled, &mut port),
        "withdraw" | "withdraw-unpublished" => sc
            .withdraw_receivers(c.enabled, &mut domains, &mut port)
            .unwrap(),
        _ => sc.receivers(&turn, &mut port),
    }
    let after = view(&sc);
    match c.name {
        "latest"
        | "stronger"
        | "ttl-before"
        | "missing-fallback"
        | "stale-fallback"
        | "notification-failed"
        | "confirmed-domains"
        | "domains-fallback"
        | "one-domain"
        | "roaming"
        | "poll-failed" => assert!(after.starts_with("75/1/"), "{} {after}", c.name),
        "recent-zero" => assert!(after.starts_with("0/1/")),
        "same" | "disabled" | "track-only" | "stop-disabled" => assert_eq!(after, before),
        "gsm" => assert!(after.starts_with("61/1/")),
        "no-objects" | "withdraw" | "withdraw-unpublished" => assert_eq!(after, "absent"),
        _ => assert!(after.starts_with("0/0/"), "{} {after}", c.name),
    }
    assert!(
        port.log
            .iter()
            .filter(|n| n.starts_with("quality/"))
            .count()
            <= 1
    );
    format!(
        "turn\t{}\t{}\t{}\t{}\t{}\t{}",
        c.name,
        u8::from(admitted),
        before,
        after,
        port.log.join(","),
        u8::from(port.incoming.listening)
    )
}
#[test]
fn automatic_secondary_publishes_changes_once_and_retires_the_correct_surface() {
    for name in CASES {
        println!("{}", run(Case::new(name)));
    }
}
#[test]
fn typed_lane_values_and_visibility_at_the_age_limit() {
    use a22x_signal_core::{from_lane, Evidence};
    for (name, row, data) in rows() {
        let before = Snapshot::parse(row.as_bytes()).unwrap();
        let after = Snapshot::parse(row.as_bytes()).unwrap();
        let state = if row.contains("cs=6 ps=6") {
            LineState::Roaming
        } else {
            LineState::Home
        };
        let e = Evidence {
            slot: Slot::Two,
            state,
            confirmed: before.key(),
            before,
            after,
        };
        let q = from_lane(&e, data.as_bytes(), 100, 100);
        assert!(q.percent <= 100);
        if matches!(
            name.as_str(),
            "prior-card" | "two-states" | "duplicate" | "expired"
        ) {
            assert_eq!(q, Quality::UNKNOWN)
        }
        println!("lane\t{name}\t{}/{}", q.percent, u8::from(q.recent));
    }
}
