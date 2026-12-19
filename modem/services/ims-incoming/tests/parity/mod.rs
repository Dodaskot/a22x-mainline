//! Execute the incoming port, asynchronous MT owner, group, worker collision
//! and CP plans against the original Service.incoming for each slot.
use super::*;
use a22x_ims_dispatch::{adapters::voice, group, multi};
use std::net::Ipv6Addr;
mod contract;
mod sinks;
use sinks::{Effects, Media, Traced};

fn encode(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut result = String::new();
    for b in bytes {
        write!(result, "{b:02x}").unwrap();
    }
    result
}

fn effect(value: &cp::Intent) -> (Binding, cp::Token, cp::Command, cp::Wait, &[u8]) {
    (
        value.binding,
        value.token,
        value.command,
        value.wait,
        value.data.as_slice(),
    )
}

fn actions(value: &str) -> VecDeque<&str> {
    value.split(',').filter(|v| *v != "-").collect()
}

fn run(slot: Slot, case: &str) {
    use mt::{Input as In, Output as Out};
    let mut fields = case.split_ascii_whitespace();
    let name = fields.next().unwrap();
    let multi = fields.next().unwrap() == "1";
    let invite = decode(fields.next().unwrap());
    let mut script = actions(fields.next().unwrap());
    let expected: Vec<_> = fields.next().unwrap().split(',').map(decode).collect();
    let mut cp_calls = expected.iter().filter(|s| {
        matches!(
            s.split(' ').next(),
            Some("prepare" | "list" | "start" | "reset" | "stop" | "clear")
        )
    });

    let owner = binding(slot);
    let line = profile(&mut Test::new(owner));
    let ctx = context(owner, &line);
    if script
        .iter()
        .any(|op| matches!(*op, "quit" | "stopping" | "lost"))
    {
        contract::before_filter(ctx, &invite, &script, &expected);
    }
    let config = State::new()
        .incoming(ctx, invite, multi, &mut Sample::new(owner))
        .unwrap();
    let me = config.incoming.session.me;
    let mut group = multi::State::new(
        owner,
        multi::Config {
            me,
            pc: config.pc,
            contact: config.incoming.contact.clone(),
            server: config.security_verify.clone(),
            ringing_ns: 120_000_000_000,
        },
        0,
    )
    .unwrap();
    let (mut driver, initial) = mt::Driver::new(owner, DIALOG, 0, config).unwrap();
    let mut work: VecDeque<_> = initial.into();
    let mut io = Effects::default();
    let identity = driver.local_identity().unwrap_or_default();
    io.trace.push(format!("identity {identity}"));
    // Both fixtures name exactly this host and user. Registration owns the
    // comparison of arbitrary addresses outside this method.
    let rejected = identity.eq_ignore_ascii_case("sip:local@example.invalid");
    let mut media = Media::new(owner, &line);
    let (mut now, mut seq) = (0, 0);
    let mut exit = "ok".to_owned();
    for _ in 0..192 {
        let Some(output) = work.pop_front() else {
            if driver.done() && !group.active() {
                break;
            }
            let action = script
                .pop_front()
                .unwrap_or_else(|| panic!("exhausted {name}"));
            let control;
            let text;
            let event = match action {
                "call" => {
                    io.trace.push(sinks::collision(owner, me));
                    continue;
                }
                op if op.starts_with("tick:") => {
                    now = op[5..].parse::<u64>().unwrap() * 1_000_000;
                    In::Tick
                }
                op if op.starts_with("packet:") || op.starts_with("queue:") => {
                    text = decode(op.split_once(':').unwrap().1);
                    In::Packet(&text)
                }
                _ => {
                    control = match action {
                        "answer" => Voice::Control(Control::Answer),
                        "busy" => Voice::Control(Control::Busy),
                        "hangup" => Voice::Control(Control::Hangup),
                        "rejected" => Voice::BindingRemoved(Loss::Rejected),
                        "quit" | "stopping" => {
                            exit = "Quit".into();
                            Voice::Quit
                        }
                        "lost" => {
                            exit = "SessionLost".into();
                            Voice::SessionLost
                        }
                        _ => panic!("unexpected action in {name}"),
                    };
                    In::Control {
                        action: &control,
                        rejected,
                    }
                }
            };
            work.extend(driver.step(owner, DIALOG, now, event).unwrap());
            if action.starts_with("queue:") {
                // A just-arrived CANCEL and answer command cross while the
                // cancellation reply is pending. No new media may start.
                assert_eq!(script.pop_front(), Some("answer"));
                let event = In::Control {
                    action: &Voice::Control(Control::Answer),
                    rejected,
                };
                assert!(driver.step(owner, DIALOG, now, event).unwrap().is_empty());
            }
            continue;
        };
        let (serial, outcome) = match output {
            Out::Unannounced => {
                assert!(driver.done());
                continue;
            }
            Out::Report(r) => {
                io.trace.push(format!("say {r}"));
                continue;
            }
            Out::Idle(text) => {
                if driver.done() {
                    io.trace.push(format!("idle {text}"));
                } else if let voice::Dispatch::Reply(response) =
                    voice::idle(&text, false, true).unwrap()
                {
                    io.trace.push(format!("sip {response}"));
                }
                continue;
            }
            Out::Failed {
                serial,
                error,
                uncertain,
            } => {
                assert_eq!(serial, seq);
                assert!(driver.done() && driver.pending().is_none());
                assert!(matches!(
                    driver.step(owner, DIALOG, now, In::Tick),
                    Err(Error::Stale)
                ));
                exit = format!("Failed/{error:?}/{uncertain}");
                continue;
            }
            Out::Packet {
                serial,
                answer,
                text,
            } => {
                let key = format!("unknown:{}", sip::status(&text));
                let outcome = if script.front() == Some(&key.as_str()) {
                    script.pop_front();
                    Outcome::Unknown
                } else {
                    Outcome::Confirmed
                };
                let direction = if answer { "sip" } else { "bye" };
                io.trace.push(format!("{direction} {text}"));
                (serial, outcome)
            }
            Out::Handoff { serial, value } => {
                io.transfer(&value);
                let before = io.trace.len();

                media.now = now;
                media.serial = serial;
                let control =
                    group::PlanControl::new(owner, DIALOG, me, &line, &mut media).unwrap();
                let mut bridge = Traced {
                    io: &mut io,
                    control,
                };
                if group.start(owner, now, *value, &mut bridge).is_ok() {
                    assert!(group.active());
                    seq += 1;
                    assert_eq!(serial, seq);
                    let transfer = In::Complete {
                        serial,
                        outcome: Outcome::Confirmed,
                    };
                    assert!(driver
                        .step(owner, DIALOG, now, transfer)
                        .unwrap()
                        .is_empty());
                    assert!(driver.done());
                    while group.active() {
                        let action = script.pop_front().unwrap();
                        if action == "hangup" {
                            group.legacy_hangup(owner, now, &mut bridge).unwrap();
                        } else {
                            let msg = decode(action.strip_prefix("packet:").unwrap());
                            group.inbound(owner, now, &msg, &mut bridge).unwrap();
                        }
                    }
                    assert!(!bridge.control.blocked());
                    assert_eq!(bridge.control.fault(), None);
                    assert_eq!(media.group_plans, 2);
                    continue;
                }
                assert_eq!(io.trace.len(), before);
                assert!(!group.active());
                assert_eq!(media.group_plans, 0);
                (serial, Outcome::Rejected)
            }
            Out::Plan { serial, plan } => {
                let call = cp_calls
                    .next()
                    .unwrap_or_else(|| panic!("extra plan in {name}"));
                let mut outcome = Outcome::Confirmed;
                if call == "prepare" || call.starts_with("start ") {
                    while let Some(packet) = script.front().and_then(|v| v.strip_prefix("queue:")) {
                        let text = decode(packet);
                        script.pop_front();
                        assert!(driver
                            .step(owner, DIALOG, now, In::Packet(&text))
                            .unwrap()
                            .is_empty());
                    }
                    outcome = match script.pop_front() {
                        Some("cp:ok") => Outcome::Confirmed,
                        Some("cp:refused") => Outcome::Rejected,
                        Some("cp:error") => Outcome::Unknown,
                        _ => panic!("missing receipt in {name}"),
                    };
                }
                // The privacy guard must also remove the number in the CP plan.
                let call: &str = if name == "private-display" && call == "list 5 123" {
                    "list 5 "
                } else {
                    call
                };
                let reference = sinks::plan(call, &line, me);
                let result = media.check(serial, plan, reference, outcome);
                assert_eq!(result.is_none(), outcome == Outcome::Unknown);
                if call.starts_with("start ") && outcome == Outcome::Confirmed {
                    io.leases = 1;
                }
                if call == "stop" {
                    io.leases = 0;
                }
                io.trace.push(call.to_string());
                (serial, outcome)
            }
        };
        seq += 1;
        assert_eq!(serial, seq);
        assert_eq!(driver.pending(), Some(serial));
        work.extend(
            driver
                .step(owner, DIALOG, now, In::Complete { serial, outcome })
                .unwrap(),
        );
    }
    assert!(
        driver.done() && !group.active() && work.is_empty() && script.is_empty(),
        "{name}"
    );
    if !exit.starts_with("Failed") {
        assert_eq!(io.leases, 0);
        // Group cleanup is synchronous through the shared port.
        if group.serial() == 1 {
            assert_eq!(
                cp_calls.map(String::as_str).collect::<Vec<_>>(),
                ["stop", "clear"]
            );
        } else {
            assert!(cp_calls.next().is_none());
        }
    }
    io.trace
        .push(format!("version {}", driver.next_sdp_version()));
    io.trace.push(format!("exit {exit}"));

    let equal = io.trace == expected;
    let rows = io
        .trace
        .iter()
        .map(|s| encode(s.as_bytes()))
        .collect::<Vec<_>>()
        .join(",");
    println!(
        "MT4 {} {name} {equal} {rows} {} {}",
        slot.number(),
        io.leases,
        encode(media.steps.join("\n").as_bytes())
    );
    contract::compare(name, &expected, &io);
}

#[test]
#[ignore = "requires sealed synthetic Service.incoming oracle rows for both slots"]
fn recorded_service_incoming_both_slots() {
    let root = std::path::PathBuf::from(std::env::var_os("A22X_INCOMING_TEST_ROWS").unwrap());
    for slot in Slot::ALL {
        let rows = root.join(format!("sim{}/python.log", slot.number()));
        let cases = std::fs::read_to_string(rows).unwrap();
        assert_eq!(cases.lines().count(), 65);
        for case in cases.lines() {
            run(slot, case);
        }
    }
}

#[test]
fn service_incoming_both_slots() {
    for slot in Slot::ALL {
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
                "tests/parity/oracle.py",
                &base,
                &slot.number().to_string(),
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let cases = String::from_utf8(out.stdout).unwrap();
        assert_eq!(cases.lines().count(), 65);
        for case in cases.lines() {
            run(slot, case);
        }
    }
}
