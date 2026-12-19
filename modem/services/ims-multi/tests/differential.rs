//! The test harness starts a local Python interpreter to produce synthetic
//! reference traces. The Rust library has no Python dependency.

mod support;
use std::process::Command;

use a22x_ims_multi::{Binding, Handoff, State};
use a22x_telephony::subscription::Slot;
use support::{config, Fake, OWNER};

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

fn run(slot: Slot) {
    let owner = Binding { slot, ..OWNER };
    let oracle = Command::new("python3")
        .args(["-I", "-B", "tests/oracle.py", &slot.number().to_string()])
        .output()
        .expect("offline Python reference");
    assert!(
        oracle.status.success(),
        "{}",
        String::from_utf8_lossy(&oracle.stderr)
    );
    let mut trace = String::new();
    let mut io = Fake::new();
    let mut state = State::new(owner, config(), 0).unwrap();
    // The legacy Python reference has no in-dialog probe (RFC 5057, 19.12.2026).
    state.probe_interval(0);
    let mut cases = 0;
    let mut steps = 0;
    let mut events = 0;
    let mut expected = Vec::new();
    for row in String::from_utf8(oracle.stdout).unwrap().lines() {
        let mut fields = row.split_ascii_whitespace();
        match fields.next().unwrap() {
            "CASE" => {
                trace = fields.next().unwrap().to_string();
                let serial = fields.next().unwrap().parse().unwrap();
                io = Fake::new();
                state = State::new(owner, config(), serial).unwrap();
                state.probe_interval(0);
                cases += 1;
            }
            "DO" => {
                let now = fields.next().unwrap().parse().unwrap();
                let op = fields.next().unwrap();
                let args: Vec<_> = fields.map(decode).collect();
                let arg = |n: usize| args[n].clone();
                steps += 1;
                let result = match op {
                    "mo" => state.start(
                        owner,
                        now,
                        Handoff::Outgoing {
                            invite: arg(0),
                            answer: arg(1),
                            number: arg(2),
                            local_identity: arg(3),
                            local_sdp: arg(4),
                            peer_body: arg(5),
                            cseq: arg(6).parse().unwrap(),
                            ack: arg(7),
                            local_routes: args[8..].to_vec(),
                        },
                        &mut io,
                    ),
                    "mt" => state.start(
                        owner,
                        now,
                        Handoff::Incoming {
                            invite: arg(0),
                            primary_final: arg(1),
                            number: arg(2),
                            local_identity: arg(3),
                            local_sdp: arg(4),
                            peer_body: arg(5),
                            tag: arg(6),
                            early_replies: args[7..]
                                .as_chunks::<2>()
                                .0
                                .iter()
                                .map(|p| (p[0].clone(), p[1].clone()))
                                .collect(),
                        },
                        &mut io,
                    ),
                    "recv" => state.inbound(owner, now, &args[0], &mut io),
                    "cmd" => state.command(owner, now, &args[0], &mut io),
                    "tick" => state.tick(owner, now, &mut io),
                    "hangup" => state.legacy_hangup(owner, now, &mut io),
                    "stop" => state.stop(owner, now, &mut io),
                    "lost" => state.session_lost(owner, now, &mut io),
                    "fail" => {
                        io.fail = arg(0);
                        Ok(())
                    }
                    "queue" => {
                        io.queued = Some((arg(0).parse().unwrap(), arg(1)));
                        Ok(())
                    }
                    "loss" => {
                        io.loss = arg(0) == "1";
                        io.rejected = arg(1);
                        Ok(())
                    }
                    _ => panic!("unknown oracle step {op}"),
                };
                assert_eq!(result, Ok(()), "{trace} step {steps} {op}");
            }
            "OUT" => expected.push(fields.map(decode).collect::<Vec<_>>()),
            "END" => {
                let active = fields.next() == Some("1");
                let serial = fields.next().unwrap().parse::<u64>().unwrap();
                assert_eq!(io.events, expected, "{trace} step {steps}");
                assert_eq!(
                    (state.active(), state.serial()),
                    (active, serial),
                    "{trace} step {steps}"
                );
                events += expected.len();
                expected.clear();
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
