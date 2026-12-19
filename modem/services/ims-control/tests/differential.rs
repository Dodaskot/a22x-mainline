mod common;
#[allow(dead_code)]
#[rustfmt::skip]
#[path = "../../ims-dispatch/tests/support/mod.rs"]
mod fixture;

use a22x_ims_control::{fallback::*, *};
use client::{Action, Fallback, Kind, Reason, ResultOf, SECOND};
use common::*;
use service::EventKind as Event;
use std::fmt::Write as _;

fn run_plan(
    t: &mut fixture::Test,
    c: &mut Control,
    positive: bool,
    frames: &mut Vec<String>,
) -> Vec<Output> {
    let mut effects = t.take(Input::Tick);
    for _ in 0..8 {
        if !matches!(effects.as_slice(), [Output::Cp(_)]) {
            break;
        }
        let step = reserve(c, t.now, action(t.binding, effects.pop().unwrap()));
        let issue = c.authorize(step, t.now, 5_000, t.seq).unwrap();
        let intent = issue.intent;
        let mut frame = format!("{:04x}{:02x}", intent.command as u16, intent.message_type());
        for v in &intent.data {
            write!(frame, "{v:02x}").unwrap();
        }
        frames.push(frame);
        let sent = c.submitted(step, t.now, Outcome::Confirmed).unwrap();
        effects = t.take(sent);
        match intent.wait {
            cp::Wait::Verdict { .. } => {
                assert!(effects.is_empty());
                assert_eq!(
                    c.timer(t.now),
                    Ok(Some(Timer::Read {
                        step,
                        after_seq: t.seq
                    }))
                );
                let old = ack(&intent, t.seq, true);
                assert!(t.take(c.record(step, t.now, &old).unwrap()).is_empty());
                t.seq += 1;
                let reply = ack(
                    &intent,
                    t.seq,
                    positive || intent.command != cp::Command::Registration,
                );
                effects = t.take(c.record(step, t.now, &reply).unwrap());
            }
            cp::Wait::Delay => {
                assert!(effects.is_empty());
                t.now += 50_000_000;
                assert_eq!(c.timer(t.now), Ok(Some(Timer::Pump(t.binding))));
                effects = t.take(Input::Tick);
            }
            cp::Wait::Immediate => {}
        }
    }
    let mut other = vec![];
    let mut receipts = 0;
    for output in effects {
        if matches!(output, Output::ControlReceipt { .. }) {
            let Effect::Receipt(r) = c.accept(t.now, action(t.binding, output)).unwrap() else {
                panic!()
            };
            assert!(r.report.results().all(|v| v.token.serial == r.key.serial));
            receipts += 1;
        } else {
            other.push(output);
        }
    }
    assert_eq!(receipts, 1);
    assert!(c.drained());
    other
}

fn trace(binding: Binding, first: bool, accept: bool, close: &str) -> String {
    let mut frames = vec![];
    let mut c = Control::new(binding).unwrap();
    let mut t = fixture::Test::new(binding);
    t.ready();
    if first {
        assert!(t.action(Action::ApplicationStart).is_empty());
        assert!(run_plan(&mut t, &mut c, true, &mut frames).is_empty());
    }
    assert!(t.action(Action::ClearRegistered).is_empty());
    assert!(run_plan(&mut t, &mut c, true, &mut frames).is_empty());
    t.grant();
    let subscription = t.action(Action::Subscribe { epoch: 1 });
    assert!(subscription.iter().any(|o| matches!(
        o,
        Output::InlineReceipt {
            outcome: Outcome::Confirmed,
            ..
        }
    )));
    frames.push("subscribe".into());
    let ticket = t.ticket(2, Kind::Confirm);
    assert!(t
        .action(Action::Confirm {
            ticket,
            deadline_ns: t.now + 10 * SECOND
        })
        .is_empty());
    let feedback = run_plan(&mut t, &mut c, accept, &mut frames);
    assert!(feedback.iter().any(|o| matches!(o, Output::Observe {
        value: dispatch::Feedback::Complete { ticket:id, result }, ..
    } if *id ==ticket && matches!((accept,result),(true,ResultOf::Confirmed)|(false,ResultOf::Refused)))));
    assert_eq!(c.confirmed(), accept);
    assert!(!c.registered());
    if accept {
        t.action(Action::Registered { epoch: 1 });
        c.observe(&public(binding, NoticeKind::Publish(Event::Registered)))
            .unwrap();
        assert!(c.registered() && t.d.online());
        frames.push("registered".into());
    }
    let reason = match close {
        "error" => Reason::Error,
        "stopped" => Reason::Stopped,
        "removed" => Reason::Removed(client::Loss::Rejected),
        _ => panic!(),
    };
    t.action(Action::Unregistered { epoch: 1, reason });
    c.observe(&public(
        binding,
        NoticeKind::Withdraw(Event::Unregistered(reason)),
    ))
    .unwrap();
    assert!(!c.registered());
    if close != "removed" {
        frames.push("unregistered".into());
    }
    if close == "stopped" {
        c.stop(binding).unwrap();
    }
    assert!(t
        .action(Action::Close {
            epoch: 1,
            stopped: close == "stopped"
        })
        .is_empty());
    assert!(run_plan(&mut t, &mut c, true, &mut frames).is_empty());
    assert!(!c.confirmed());
    frames.join(",")
}

fn compare(rows: &str) {
    let mut counts = [[0; 3]; 2];
    for (row, line) in rows.lines().enumerate() {
        let fields: Vec<_> = line.split('\t').collect();
        let b = match fields[1] {
            "1" => ONE,
            "2" => TWO,
            _ => panic!(),
        };
        let n = &mut counts[b.slot as usize];
        match fields[..] {
            ["cp", _, first, ok, close, expected] => {
                assert!(
                    trace(b, first == "1", ok == "1", close) == expected,
                    "CP mismatch at row {row}"
                );
                n[0] += 1;
            }
            ["cs", _, reason, state, flags, expected] => {
                let reason = match reason {
                    "not-registered" => Fallback::NotRegistered,
                    "not-a-full-number" => Fallback::NotFullNumber,
                    "incoming-collision" => Fallback::IncomingCollision,
                    _ => panic!(),
                };
                let flags: u8 = flags.parse().unwrap();
                let mut c = Control::new(b).unwrap();
                c.observe(&voice(b, 3, client::CallEvent::Fallback(reason)))
                    .unwrap();
                let candidate = candidate(b, 3, reason);
                let mut route = route(candidate);
                route.before_invite = flags & 1 != 0;
                route.pending_end = flags & 2 != 0;
                route.stopping = flags & 4 != 0;
                route.present = flags & 8 != 0;
                route.ims_enabled = flags & 16 != 0;
                route.state = match state {
                    "1" => CallState::Dialing,
                    "2" => CallState::Alerting,
                    "3" => CallState::Incoming,
                    "4" => CallState::Active,
                    "7" => CallState::Ended,
                    _ => panic!(),
                };
                let allowed = match c.fallback(candidate, route).unwrap() {
                    Decision::Allow(permit) => {
                        assert_eq!(permit.into_candidate(), candidate);
                        true
                    }
                    Decision::Deny(_) => false,
                };
                assert_eq!(allowed, expected == "1", "CS mismatch row {row}");
                n[1] += 1;
            }
            ["state", _, word, stopping, expected] => {
                let mut c = Control::new(b).unwrap();
                if stopping == "1" {
                    c.stop(b).unwrap();
                }
                let event = if word == "registered" {
                    NoticeKind::Publish(Event::Registered)
                } else {
                    NoticeKind::Withdraw(Event::Unregistered(Reason::Error))
                };
                c.observe(&public(b, event)).unwrap();
                assert_eq!(c.published(), expected == "1");
                assert!(!c.registered(), "no CP confirmation was supplied");
                n[2] += 1;
            }
            _ => panic!("invalid fixture row {row}"),
        }
    }
    assert_eq!(counts, [[12, 480, 4]; 2]);
    println!("Python differential PASS: 24 Service lifecycle traces, 960 same-line CS routes, 8 publication cases");
}

#[test]
#[cfg_attr(
    not(target_arch = "x86_64"),
    ignore = "previously generated synthetic oracle file required"
)]
fn both_service_variants_and_modemd() {
    #[cfg(target_arch = "x86_64")]
    {
        let oracle = std::process::Command::new("python3")
            .args(["-I", "-B", "tests/oracle.py"])
            .output()
            .unwrap();
        assert!(oracle.status.success());
        compare(std::str::from_utf8(&oracle.stdout).unwrap());
    }
    #[cfg(not(target_arch = "x86_64"))]
    compare(&std::fs::read_to_string(std::env::var_os("A22X_CONTROL_ORACLE").unwrap()).unwrap());
}
