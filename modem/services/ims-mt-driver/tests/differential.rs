//! Replay both Python implementations through the serialized worker adapter.
#![cfg(target_os = "linux")]

mod common;
use a22x_ims_adapters::{
    cp,
    worker::{registration::Loss, service::Voice, wire::Control, Slot},
};
use a22x_ims_mt_driver::{Binding, Driver, Input, Outcome, Output};
use std::net::Ipv6Addr;
use std::process::Command;

const DIALOG: u64 = 11;

fn decode(hex: &str) -> String {
    String::from_utf8(
        (0..hex.len())
            .step_by(2)
            .map(|n| u8::from_str_radix(&hex[n..n + 2], 16).unwrap())
            .collect(),
    )
    .unwrap()
}

fn oracle(slot: Slot) -> String {
    let dir = if slot == Slot::One {
        "a22x-volte"
    } else {
        "a22x-volte2"
    };
    let base = format!("../modem-userspace/root-usr/lib/a22x/lib/{dir}");
    let out = Command::new("python3")
        .args([
            "-I",
            "-B",
            "../ims-volte-in/tests/oracle.py",
            &base,
            &slot.number().to_string(),
            "dialog",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

// Build the expected plan directly from the Python media call arguments.
// Compare the ordered, in-memory steps for the same synthetic profile.
fn expected_plan(trace: &str, profile: &cp::Profile, me: Ipv6Addr) -> cp::Plan {
    match trace {
        "prepare" => cp::incoming_prepare(profile, me, false),
        "reset" => cp::activity(false),
        "stop" => cp::media_stop(profile, false),
        "clear" => cp::call_list("", None, true).unwrap(),
        _ if trace.starts_with("list ") => {
            let (state, n) = trace[5..].split_once(' ').unwrap();
            cp::call_list(n, Some(state.parse().unwrap()), true).unwrap()
        }
        _ if trace.starts_with("start ") => {
            let mut fields = trace[6..].splitn(3, ' ');
            let addr = fields.next().unwrap().parse().unwrap();
            let port = fields.next().unwrap().parse().unwrap();
            cp::media_start(profile, me, (addr, port), fields.next(), true, false).unwrap()
        }
        _ => panic!("unexpected plan"),
    }
}

struct SimulatedCp {
    owner: Binding,
    state: cp::State,
    time: u64,
    seq: u64,
}

impl SimulatedCp {
    fn new(owner: Binding) -> Self {
        Self {
            owner,
            state: cp::State::new(owner),
            time: 0,
            seq: 0,
        }
    }

    fn run(&mut self, serial: u64, plan: cp::Plan, accepted: bool) -> Vec<cp::Intent> {
        let mut next = self
            .state
            .prepare(self.owner, serial, self.time, plan)
            .unwrap();
        let mut seen = Vec::new();
        loop {
            let token = next.token;
            let sent = cp::Event::Sent {
                token,
                before_seq: self.seq,
            };
            let mut result = self.state.observe(self.owner, self.time, sent).unwrap();
            match next.wait {
                cp::Wait::Immediate => {}
                cp::Wait::Delay => {
                    self.time = self.state.deadline_ns().unwrap();
                    result = self
                        .state
                        .observe(self.owner, self.time, cp::Event::Tick(token))
                        .unwrap();
                }
                cp::Wait::Verdict { .. } => {
                    self.seq += 1;
                    let lane = self.owner.slot.number() - 1;
                    let verdict = if accepted { "0080" } else { "0000" };
                    let line = format!(
                        "{} x ipc{lane} 8001/2 {:04x}03{verdict}",
                        self.seq, next.command as u16
                    );
                    result = self
                        .state
                        .observe(
                            self.owner,
                            self.time,
                            cp::Event::Record { token, line: &line },
                        )
                        .unwrap();
                }
            }
            seen.push(next);
            match result {
                cp::Update::Next(n) => next = n,
                cp::Update::Complete(report) => {
                    assert_eq!(report.all_ok(), accepted);
                    break;
                }
                cp::Update::Pending => panic!("synthetic receipt was not consumed"),
            }
        }
        seen
    }
}

fn control(action: &Voice) -> Input<'_> {
    Input::Control {
        action,
        rejected: true,
    }
}

fn compare(slot: Slot, case: &str) {
    let owner = common::owner(slot);
    let mut fields = case.split_ascii_whitespace();
    let name = fields.next().unwrap();
    let config = common::config(owner, decode(fields.next().unwrap()), false);
    let me = config.incoming.session.me;
    let profile = config.profile.clone();
    let mut actions = fields.next().unwrap().split(',').filter(|v| *v != "-");
    let mut expected = fields.next().unwrap().split(',').map(decode);
    let version = fields.next().unwrap().parse::<u64>().unwrap();
    let (mut driver, mut outputs) = Driver::new(owner, DIALOG, 0, config).unwrap();
    let mut actual_cp = SimulatedCp::new(owner);
    let mut oracle_cp = SimulatedCp::new(owner);
    // The Rust receiver fences the final media command separately. Compare
    // every byte of the reference start, with only this deliberate reorder.
    let mut deferred: Option<cp::Intent> = None;
    let mut after_final = false;
    let (mut now, mut seq, mut released) = (0, 0, false);
    for _ in 0..96 {
        let mut receipt = None;
        for output in outputs.drain(..) {
            let (serial, outcome) = match output {
                Output::Unannounced => {
                    assert!(!released);
                    released = true;
                    continue;
                }
                Output::Report(r) => {
                    assert_eq!(expected.next().unwrap(), format!("say {r}"), "{name}");
                    continue;
                }
                Output::Packet {
                    serial,
                    answer,
                    text,
                } => {
                    let kind = if answer { "sip" } else { "bye" };
                    assert_eq!(expected.next().unwrap(), format!("{kind} {text}"), "{name}");
                    if deferred.is_some() {
                        assert!(answer && !after_final);
                        assert_eq!(a22x_ims_adapters::sip::status(&text), 200);
                        assert!(a22x_ims_adapters::sip::header(&text, "CSeq").ends_with(" INVITE"));
                        after_final = true;
                    }
                    (serial, Outcome::Confirmed)
                }
                Output::Plan { serial, plan } if deferred.is_some() => {
                    assert!(after_final);
                    let reference = deferred.take().unwrap();
                    let actual = actual_cp.run(serial, plan, true);
                    let [start] = &actual[..] else {
                        panic!("expected a single activation")
                    };
                    assert_eq!(start.binding, owner);
                    assert!(start.awaits_first_rtp());
                    assert_eq!(start.token.serial, serial);
                    assert_eq!(start.command, reference.command);
                    assert_eq!(start.wait, reference.wait);
                    assert!(start.data == reference.data);
                    (serial, Outcome::Confirmed)
                }
                Output::Plan { serial, plan } => {
                    let trace = expected.next().unwrap();
                    let accepted = if trace == "prepare" || trace.starts_with("start ") {
                        match actions.next().unwrap() {
                            "prepared" | "started" => true,
                            "refused" | "failed" => false,
                            cancel if cancel.starts_with("sip:") => {
                                // The original queued_cancel callback sees this while
                                // preparation or media still owns the outstanding plan.
                                let msg = decode(&cancel[4..]);
                                assert!(driver
                                    .step(owner, DIALOG, now, Input::Packet(&msg))
                                    .unwrap()
                                    .is_empty());
                                true
                            }
                            _ => panic!("unexpected CP verdict"),
                        }
                    } else {
                        true
                    };
                    let actual = actual_cp.run(serial, plan, accepted);
                    let mut reference =
                        oracle_cp.run(serial, expected_plan(&trace, &profile, me), accepted);
                    if !after_final && accepted && trace.starts_with("start ") {
                        let last = reference.pop().unwrap();
                        assert_eq!(last.command, cp::Command::Media);
                        assert_eq!(last.token.step, 6);
                        if name != "cancel-start" {
                            deferred = Some(last);
                        }
                    }
                    assert_eq!(actual.len(), reference.len(), "{name}");
                    for (a, b) in actual.iter().zip(reference) {
                        assert_eq!(a.binding, owner);
                        assert_eq!(a.token, b.token);
                        assert_eq!(a.command, b.command);
                        assert_eq!(a.wait, b.wait);
                        assert!(a.data == b.data, "plan mismatch in {name}");
                    }
                    (
                        serial,
                        if accepted {
                            Outcome::Confirmed
                        } else {
                            Outcome::Rejected
                        },
                    )
                }
                _ => panic!("unexpected driver output in {name}"),
            };
            seq += 1;
            assert_eq!(serial, seq);
            assert!(receipt
                .replace(Input::Complete { serial, outcome })
                .is_none());
        }
        if driver.done() {
            assert!(deferred.is_none());
            assert!(
                receipt.is_none() && expected.next().is_none() && actions.next().is_none(),
                "{name}"
            );
            assert_eq!(released, matches!(name, "codec" | "endpoint"));
            assert_eq!(driver.next_sdp_version(), version);
            assert_eq!(driver.pending(), None);
            return;
        }
        let text;
        let event = match receipt {
            Some(complete) => complete,
            None => match actions.next().unwrap() {
                "answer" => control(&Voice::Control(Control::Answer)),
                "busy" => control(&Voice::Control(Control::Busy)),
                "hangup" => control(&Voice::Control(Control::Hangup)),
                "rejected" => control(&Voice::BindingRemoved(Loss::Rejected)),
                step if step.starts_with("tick:") => {
                    now = step[5..].parse::<u64>().unwrap() * 1_000_000;
                    Input::Tick
                }
                step if step.starts_with("sip:") => {
                    text = decode(&step[4..]);
                    Input::Packet(&text)
                }
                _ => panic!("unexpected reference action in {name}"),
            },
        };
        outputs = driver.step(owner, DIALOG, now, event).unwrap();
    }
    panic!("driver did not terminate for {name}");
}

#[test]
fn compare_sip_worker_reports_and_cp_plans_with_both_python_services() {
    for slot in Slot::ALL {
        let cases = oracle(slot);
        assert_eq!(cases.lines().count(), 24);
        for case in cases.lines() {
            compare(slot, case);
        }
    }
}

#[test]
fn queued_cancel_order_and_exact_match_follow_both_python_readers() {
    for slot in Slot::ALL {
        let dir = if slot == Slot::One {
            "a22x-volte"
        } else {
            "a22x-volte2"
        };
        let base = format!("../modem-userspace/root-usr/lib/a22x/lib/{dir}");
        let result = Command::new("python3")
            .args(["-I", "-B", "tests/queue.py", &base])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let cases = String::from_utf8(result.stdout).unwrap();
        assert_eq!(cases.lines().count(), 12);
        for case in cases.lines() {
            let mut fields = case.split_ascii_whitespace();
            let owner = common::owner(slot);
            let config = common::config(owner, decode(fields.next().unwrap()), false);
            let messages = fields.next().unwrap().split(',').map(decode);
            let cancelled = fields.next().unwrap() == "1";
            let remaining = fields
                .next()
                .unwrap()
                .split(',')
                .map(decode)
                .collect::<Vec<_>>();
            let (mut driver, _) = Driver::new(owner, DIALOG, 0, config).unwrap();
            let confirmed = |driver: &mut Driver| {
                let serial = driver.pending().unwrap();
                driver
                    .step(
                        owner,
                        DIALOG,
                        0,
                        Input::Complete {
                            serial,
                            outcome: Outcome::Confirmed,
                        },
                    )
                    .unwrap()
            };
            assert!(matches!(
                confirmed(&mut driver).as_slice(),
                [Output::Plan { .. }]
            ));
            for message in messages {
                assert!(driver
                    .step(owner, DIALOG, 0, Input::Packet(&message))
                    .unwrap()
                    .is_empty());
            }
            let result = confirmed(&mut driver);
            if !cancelled {
                assert!(
                    matches!(result.as_slice(), [Output::Packet {text, ..}] if text.starts_with("SIP/2.0 180"))
                );
                continue;
            }
            assert!(
                matches!(result.as_slice(), [Output::Packet {text, ..}] if text.starts_with("SIP/2.0 200"))
            );
            assert!(
                matches!(confirmed(&mut driver).as_slice(), [Output::Packet {text, ..}] if text.starts_with("SIP/2.0 487"))
            );
            assert!(matches!(
                confirmed(&mut driver).as_slice(),
                [Output::Report(_), Output::Plan { .. }]
            ));
            assert!(matches!(
                confirmed(&mut driver).as_slice(),
                [Output::Plan { .. }]
            ));
            let outstanding: Vec<_> = confirmed(&mut driver)
                .into_iter()
                .map(|o| match o {
                    Output::Idle(text) => text,
                    _ => panic!("unexpected output after cleanup"),
                })
                .collect();
            assert!(driver.done());
            assert_eq!(outstanding, remaining);
        }
    }
}
