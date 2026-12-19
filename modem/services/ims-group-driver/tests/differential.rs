//! Reuse the two lane-specific Python oracles, including exact SIP packet
//! bytes. Compare each ordered channel separately since private lines move
//! from synchronous callbacks to a returned batch in the driver.
#[path = "../../ims-multi/tests/support/mod.rs"]
mod support;

use a22x_ims_group_driver::{multi, worker, Binding, Config, Driver, Input, Output, Voice};
use a22x_ims_multi::Handoff;
use std::process::Command;
use support::{config, Fake, OWNER};
use worker::{wire::Control, Slot};

fn decode(raw: &str) -> String {
    if raw == "-" {
        return String::new();
    }
    let bytes = (0..raw.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&raw[i..i + 2], 16).unwrap())
        .collect();
    String::from_utf8(bytes).unwrap()
}

fn transfer(op: &str, values: Vec<String>) -> multi::Handoff {
    let mut args = values.into_iter();
    let invite = args.next().unwrap();
    let answer = args.next().unwrap();
    let number = args.next().unwrap();
    let local_identity = args.next().unwrap();
    let local_sdp = args.next().unwrap();
    let peer_body = args.next().unwrap();
    if op == "mo" {
        Handoff::Outgoing {
            invite,
            answer,
            number,
            local_identity,
            local_sdp,
            peer_body,
            cseq: args.next().unwrap().parse().unwrap(),
            ack: args.next().unwrap(),
            local_routes: args.collect(),
        }
    } else {
        let tag = args.next().unwrap();
        let mut early_replies = Vec::new();
        while let Some(request) = args.next() {
            early_replies.push((request, args.next().unwrap()));
        }
        Handoff::Incoming {
            invite,
            primary_final: answer,
            number,
            local_identity,
            local_sdp,
            peer_body,
            tag,
            early_replies,
        }
    }
}

fn run(slot: Slot) {
    let owner = Binding { slot, ..OWNER };
    let oracle = Command::new("python3")
        .args([
            "-I",
            "-B",
            "../ims-multi/tests/oracle.py",
            &slot.number().to_string(),
        ])
        .output()
        .expect("offline Python reference");
    assert!(
        oracle.status.success(),
        "{}",
        String::from_utf8_lossy(&oracle.stderr)
    );
    let mut trace = String::new();
    let mut io = Fake::new();
    let mut driver: Option<Driver> = None;
    let mut last_serial = 0;
    let mut cases = 0;
    let mut steps = 0;
    let mut events = 0;
    let mut expected = Vec::new();
    let mut reports = Vec::new();
    let mut actual = Vec::new();
    for row in String::from_utf8(oracle.stdout).unwrap().lines() {
        let mut fields = row.split_ascii_whitespace();
        match fields.next().unwrap() {
            "CASE" => {
                trace = fields.next().unwrap().to_string();
                last_serial = fields.next().unwrap().parse().unwrap();
                io = Fake::new();
                driver = None;
                cases += 1;
            }
            "DO" => {
                let now = fields.next().unwrap().parse().unwrap();
                let op = fields.next().unwrap();
                let args: Vec<_> = fields.map(decode).collect();
                steps += 1;
                let batch = match op {
                    "mo" | "mt" => {
                        let cfg = Config {
                            path: config(),
                            last_serial,
                        };
                        let (mut group, outputs) =
                            Driver::new(owner, cases, now, cfg, transfer(op, args), &mut io)
                                .unwrap();
                        // The legacy Python reference has no in-dialog probe.
                        group.probe_interval(0);
                        driver = Some(group);
                        outputs
                    }
                    "fail" => {
                        io.fail = args[0].clone();
                        vec![]
                    }
                    "queue" => {
                        io.queued = Some((args[0].parse().unwrap(), args[1].clone()));
                        vec![]
                    }
                    "loss" => {
                        io.loss = args[0] == "1";
                        io.rejected = args[1].clone();
                        vec![]
                    }
                    _ => {
                        let action;
                        let input = match op {
                            "recv" => Input::Packet(&args[0]),
                            "tick" => Input::Tick,
                            other => {
                                action = match other {
                                    "cmd" => Voice::Multi(args[0].clone()),
                                    "hangup" => Voice::Control(Control::Hangup),
                                    "stop" => Voice::Quit,
                                    "lost" => Voice::SessionLost,
                                    _ => panic!("unsupported oracle op"),
                                };
                                Input::Control {
                                    action: &action,
                                    rejected: false,
                                }
                            }
                        };
                        driver
                            .as_mut()
                            .unwrap()
                            .step(owner, cases, now, input, &mut io)
                            .unwrap()
                    }
                };
                for output in batch {
                    match output {
                        Output::Line(line) => actual.push(vec!["line".to_string(), line]),
                        Output::Idle(packet) => actual.push(vec!["idle".to_string(), packet]),
                        Output::Failed { error, .. } => {
                            panic!("{trace} failed at {steps} with {error:?}")
                        }
                    }
                }
            }
            "OUT" => {
                let event: Vec<_> = fields.map(decode).collect();
                if matches!(event[0].as_str(), "line" | "idle") {
                    reports.push(event);
                } else {
                    expected.push(event);
                }
            }
            "END" => {
                let active = fields.next() == Some("1");
                let serial = fields.next().unwrap().parse::<u64>().unwrap();
                let current = driver.as_ref().unwrap();
                assert_eq!(io.events, expected, "{trace} step {steps} callback effects");
                assert_eq!(actual, reports, "{trace} step {steps} private outputs");
                assert_eq!(
                    (!current.done(), current.serial()),
                    (active, serial),
                    "{trace} step {steps}"
                );
                events += expected.len() + reports.len();
                expected.clear();
                reports.clear();
                actual.clear();
                io.events.clear();
            }
            _ => panic!("unrecognized oracle output"),
        }
    }
    assert!(cases >= 48 && steps >= 392 && events >= 911);
    println!(
        "slot {}: {cases} cases, {steps} transitions, {events} effects",
        slot.number()
    );
}

#[test]
fn sim_one_python_parity() {
    run(Slot::One);
}

#[test]
fn sim_two_python_parity() {
    run(Slot::Two);
}
