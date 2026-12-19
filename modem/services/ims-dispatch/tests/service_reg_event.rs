//! D18 Service.start_reg_events, reg_event and tick_reg_events.
//! All packets are synthetic and all writes end in the in-memory port.
#[allow(dead_code)]
mod support;
use a22x_ims_dispatch::{
    adapters::sip,
    client::{self, Action, Loss},
    reg_event::{self, Subscription},
    Binding, Error, Feedback, Input, Outcome, Output, Source,
};
use support::{Test, AOR, CONTACT, LOCAL};

fn binding(slot: u8) -> Binding {
    Binding {
        slot: client::Slot::try_from(slot).unwrap(),
        generation: 77,
    }
}
fn notify(seq: u32, event: &str) -> String {
    let uri = CONTACT.trim_matches(['<', '>']);
    let state = if event == "registered" {
        "active"
    } else {
        "terminated"
    };
    let xml = format!(
        r#"<reginfo xmlns="urn:ietf:params:xml:ns:reginfo" version="{seq}" state="full"><registration id="row" aor="{AOR}" state="{state}"><contact id="unit" state="{state}" event="{event}"><uri>{uri}</uri></contact></registration></reginfo>"#
    );
    format!("NOTIFY {uri} SIP/2.0\r\nVia: SIP/2.0/UDP peer.invalid;branch=b{seq}\r\nFrom: <sip:registrar.invalid>;tag=peer\r\nTo: <{AOR}>;tag={}\r\nCall-ID: {}@a22x\r\nCSeq: {seq} NOTIFY\r\nEvent: reg\r\nSubscription-State: active;expires=120\r\nContact: <sip:registrar.invalid>\r\nContent-Type: application/reginfo+xml\r\nContent-Length: {}\r\n\r\n{xml}","08".repeat(8),"08".repeat(16),xml.len())
}
#[test]
fn drain_answers_each_transaction_but_removes_the_binding_once() {
    for slot in 1..=2 {
        let mut t = Test::new(binding(slot));
        t.ready();
        t.grant();
        t.action(Action::Subscribe { epoch: 1 });
        t.confirm();
        for (seq, event) in [
            (1, "registered"),
            (2, "deactivated"),
            (2, "deactivated"),
            (3, "registered"),
            (4, "rejected"),
        ] {
            t.now += 1_000_000;
            let was_online = t.d.online();
            let out = t.take(Input::Packet {
                epoch: 1,
                text: &notify(seq, event),
            });
            let [Output::InlineReceipt {
                source: Source::Subscription,
                outcome: Outcome::Confirmed,
                ..
            }, tail @ ..] = out.as_slice()
            else {
                panic!("missing NOTIFY answer")
            };
            assert!(t
                .port
                .inline
                .last()
                .is_some_and(|(_, _, answer, text)| *answer && text.starts_with("SIP/2.0 200 ")));
            if seq == 2 && was_online {
                assert!(matches!(
                    tail,
                    [Output::Observe {
                        value: Feedback::Removed {
                            epoch: 1,
                            event: Loss::Deactivated,
                            matches: true
                        },
                        ..
                    }]
                ));
            } else {
                assert!(
                    tail.is_empty(),
                    "duplicate removal at sequence {seq}, slot {slot}"
                );
            }
            assert_eq!(t.d.online(), seq == 1);
        }
        let count = t.port.inline.len();
        t.now += client::SECOND;
        assert!(t.take(Input::Tick).is_empty());
        assert_eq!(t.port.inline.len(), count);
        assert!(t.d.deadline_ns().is_none());
    }
}

#[test]
fn withdrawing_binding_only_answers_the_final_notify() {
    for slot in 1..=2 {
        let mut t = Test::new(binding(slot));
        t.ready();
        t.grant();
        t.action(Action::Subscribe { epoch: 1 });
        t.confirm();
        t.action(Action::Unregistered {
            epoch: 1,
            reason: client::Reason::Stopped,
        });
        let text =
            notify(1, "deactivated").replace("active;expires=120", "terminated;reason=rejected");
        for _ in 0..2 {
            t.now += 1_000_000;
            let out = t.take(Input::Packet {
                epoch: 1,
                text: &text,
            });
            assert!(matches!(
                out.as_slice(),
                [Output::InlineReceipt {
                    source: Source::Subscription,
                    outcome: Outcome::Confirmed,
                    ..
                }]
            ));
            assert!(t
                .port
                .inline
                .last()
                .is_some_and(|(_, _, answer, text)| *answer && text.starts_with("SIP/2.0 200 ")));
            assert!(!t.d.online());
        }
    }
}

// The dispatcher intentionally does not publish per-dialog diagnostics. Run
// the same Subscription beside it to compare handle() and direction changes.
// Actual deadlines, submissions, answers and removal signals below must come
// from the dispatcher, never from this probe.
struct Probe(Binding);
impl reg_event::Transport for Probe {
    fn binding(&self) -> Binding {
        self.0
    }
    fn endpoint(&self) -> reg_event::Endpoint<'_> {
        reg_event::Endpoint {
            me: LOCAL,
            ps: 5080,
            routes: &[],
            server: "",
        }
    }
    fn entropy(&mut self, bytes: &mut [u8]) -> Result<(), Error> {
        bytes.fill(8);
        Ok(())
    }
    fn send(&mut self, _: &str) -> Result<(), Error> {
        Ok(())
    }
    fn answer(&mut self, _: &str) -> Result<(), Error> {
        Ok(())
    }
}
fn decode(s: &str) -> String {
    let (pairs, tail) = s.as_bytes().as_chunks::<2>();
    assert!(tail.is_empty());
    String::from_utf8(
        pairs
            .iter()
            .map(|p| u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16).unwrap())
            .collect(),
    )
    .unwrap()
}
struct Trace {
    t: Test,
    probe: Option<Subscription>,
    attached: bool,
    loss: Option<Loss>,
}
impl Trace {
    fn new(slot: u8) -> Self {
        Self {
            t: Test::new(binding(slot)),
            probe: None,
            attached: false,
            loss: None,
        }
    }
    fn step(&mut self, case: &str, now: u64, op: &str, packet: &str) -> [String; 7] {
        let t = &mut self.t;
        t.now = now;
        let mut io = Probe(t.binding);
        let mut handled = "-";
        let mut changed = "-";
        let before = t.port.inline.len();
        let out = match op {
            "start" => {
                t.ready();
                let grant = t.grant_with(packet);
                assert_eq!(grant.lifetime, 600);
                self.attached = grant.subscribe;
                self.probe = sip::registration_aor(packet)
                    .map(|uri| Subscription::new(t.binding, uri, CONTACT, Some(3600)).unwrap());
                assert_eq!(self.attached, self.probe.is_some());
                if let Some(sub) = &mut self.probe {
                    sub.tick(t.binding, now, &mut io).unwrap();
                    t.action(Action::Subscribe { epoch: 1 })
                } else {
                    vec![]
                }
            }
            "tick" => {
                if let Some(sub) = self.probe.as_mut().filter(|_| self.loss.is_none()) {
                    sub.tick(t.binding, now, &mut io).unwrap();
                }
                t.take(Input::Tick)
            }
            "packet" => {
                handled = "no";
                if let Some(sub) = &mut self.probe {
                    let previous = sub.direction();
                    if sub.handle(t.binding, now, packet, &mut io).unwrap() {
                        handled = "yes";
                        if sub.direction() != previous {
                            changed = sub.direction().as_str();
                        }
                        sub.take_loss_event();
                    }
                }
                t.take(Input::Packet {
                    epoch: 1,
                    text: packet,
                })
            }
            _ => panic!("unknown operation"),
        };
        let mut signal = "-";
        let mut action = String::new();
        for item in out {
            match item {
                Output::InlineReceipt {
                    key,
                    source: Source::Subscription,
                    outcome: Outcome::Confirmed,
                } => {
                    assert!(action.is_empty());
                    let (actual, source, answer, wire) = &t.port.inline[before];
                    assert_eq!((*actual, *source), (key, Source::Subscription));
                    action = format!("{} {wire}", if *answer { "answer" } else { "send" });
                }
                Output::Observe {
                    binding,
                    value:
                        Feedback::Removed {
                            epoch: 1,
                            event,
                            matches,
                        },
                } => {
                    assert_eq!(binding, t.binding);
                    assert!(action.starts_with("answer SIP/2.0 200 "));
                    assert_eq!(signal, "-");
                    if matches {
                        self.loss = Some(event);
                        signal = event.as_str();
                    } else {
                        signal = "deferred";
                    }
                }
                Output::Send {
                    key,
                    source: Source::Idle,
                    ..
                } => {
                    assert_eq!(handled, "no");
                    assert!(t
                        .take(Input::Delivery {
                            key,
                            outcome: Outcome::Confirmed
                        })
                        .is_empty());
                }
                _ => panic!("unexpected dispatcher output in {case} at {now}"),
            }
        }
        assert_eq!(
            t.port.inline.len() - before,
            usize::from(!action.is_empty())
        );
        if matches!(case, "cycle" | "withdrawal") && op == "start" {
            t.confirm();
        }
        let due =
            t.d.deadline_ns()
                .map_or_else(|| "-".into(), |ns| ns.to_string());
        [
            u8::from(self.attached).to_string(),
            handled.into(),
            due,
            changed.into(),
            signal.into(),
            self.loss.map_or("-", Loss::as_str).into(),
            action,
        ]
    }
}

#[test]
#[ignore = "set A22X_D18_REG_EVENTS to the two synthetic Service traces"]
fn paired_service_events() {
    let rows = std::fs::read_to_string(std::env::var_os("A22X_D18_REG_EVENTS").unwrap()).unwrap();
    let mut trace = None;
    let mut counts = [0; 2];
    let mut differences = 0;
    for line in rows.lines() {
        let row: Vec<_> = line.split('\t').collect();
        assert_eq!(row.len(), 12);
        let slot = row[0].parse::<u8>().unwrap();
        let (case, op) = (row[1], row[3]);
        let now = row[2].parse().unwrap();
        if op == "start" {
            trace = Some((slot, case, Trace::new(slot)))
        }
        let (line_slot, name, engine) = trace.as_mut().unwrap();
        assert_eq!((*line_slot, *name), (slot, case));
        if case == "withdrawal" && op == "packet" && engine.t.d.online() {
            engine.t.action(Action::Unregistered {
                epoch: 1,
                reason: client::Reason::Stopped,
            });
        }
        let got = engine.step(case, now, op, &decode(row[4]));
        let expected_wire = decode(row[11]);
        let mut expected = row[5..11].to_vec();
        expected.push(&expected_wire);
        let cols = [
            "attached",
            "handled",
            "deadline",
            "direction",
            "signal",
            "loss",
            "packet",
        ];
        let mismatches: Vec<_> = cols
            .into_iter()
            .zip(got.iter().zip(&expected))
            .filter_map(|(column, (a, b))| (a != b).then_some(column))
            .collect();
        differences += mismatches.len();
        counts[slot as usize - 1] += 1;
        let verdict = if mismatches.is_empty() {
            "MATCH".to_owned()
        } else {
            mismatches.join(",")
        };
        println!(
            "PAIR\t{slot}\t{case}\t{now}\t{op}\t{}\t{}\t{}\t{verdict}",
            expected[..6].join(","),
            got[..6].join(","),
            got[6] == expected_wire
        );
    }
    assert_eq!(counts, [43, 43]);
    assert_eq!(differences, 0);
}
