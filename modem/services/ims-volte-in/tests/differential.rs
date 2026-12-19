//! Host-only comparisons with the production Python functions from both SIMs.
//! Do not depend on host Python when running tests under the ARM64 emulator.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use a22x_ims_volte_in::{answer_sdp, Session};
use std::process::Command;

fn decode(hex: &str) -> String {
    let bytes = (0..hex.len())
        .step_by(2)
        .map(|n| u8::from_str_radix(&hex[n..n + 2], 16).unwrap())
        .collect();
    String::from_utf8(bytes).unwrap()
}

fn oracle(lane: u8, test: &str) -> String {
    let dir = if lane == 1 {
        "a22x-volte"
    } else {
        "a22x-volte2"
    };
    let base = format!("../modem-userspace/root-usr/lib/a22x/lib/{dir}");
    let out = Command::new("python3")
        .args([
            "-I",
            "-B",
            "tests/oracle.py",
            &base,
            &lane.to_string(),
            test,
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

#[test]
fn python_offer_answer_interop_for_both_sims() {
    for lane in [1, 2] {
        let mut session = Session {
            me: format!("2001:db8::{lane}").parse().unwrap(),
            sdp_id: 42 + u64::from(lane),
            sdp_ver: 1,
        };
        let cases = oracle(lane, "sdp");
        assert_eq!(cases.lines().count(), 240);
        for case in cases.lines() {
            let mut fields = case.split_ascii_whitespace();
            let ready = fields.next().unwrap() == "1";
            let offer = decode(fields.next().unwrap());
            let expected = fields.next().unwrap();
            let version = fields.next().unwrap().parse::<u64>().unwrap();
            let answer = answer_sdp(&mut session, &offer, ready);
            if expected == "-" {
                assert!(answer.is_err());
            } else {
                assert_eq!(answer.unwrap(), decode(expected));
            }
            assert_eq!(session.sdp_ver, version);
        }
    }
}

use a22x_ims_volte_in::incoming::{Config, Event, Incoming, Intent, DEFAULT_RINGING_SECS};
use a22x_telephony::subscription::{Binding, Slot};

fn record(trace: &mut Vec<String>, intents: Vec<Intent>) {
    trace.extend(intents.into_iter().map(|intent| match intent {
        Intent::Reply(body) => format!("sip {body}"),
        Intent::Prepare => "prepare".into(),
        Intent::MediaStart(plan) => {
            format!(
                "start {} {} {}",
                plan.remote.0, plan.remote.1, plan.local_sdp
            )
        }
        Intent::CallList { number, state } => format!("list {state} {number}"),
        Intent::MediaStop => "stop".into(),
        Intent::Reset => "reset".into(),
        Intent::Clear => "clear".into(),
        Intent::Report(report) => format!("say {report}"),
        Intent::Bye(bye) => format!("bye {}", bye.render(5060, 1, 101, "example").unwrap()),
        _ => panic!("unexpected intent"),
    }));
}

#[test]
fn python_incoming_transcripts_for_both_sims() {
    for slot in Slot::ALL {
        let lane = slot.number();
        let cases = oracle(lane, "dialog");
        assert_eq!(cases.lines().count(), 24);
        for case in cases.lines() {
            let owner = Binding {
                slot,
                generation: 1,
            };
            let config = Config {
                owner,
                tag: "a22x1".into(),
                contact: "<sip:local@example.invalid>".into(),
                ringing_secs: DEFAULT_RINGING_SECS,
                multi: false,
                session: Session {
                    me: format!("2001:db8::{lane}").parse().unwrap(),
                    sdp_id: 42 + u64::from(lane),
                    sdp_ver: 1,
                },
            };
            let mut fields = case.split_ascii_whitespace();
            let name = fields.next().unwrap();
            let invite = decode(fields.next().unwrap());
            let actions = fields.next().unwrap();
            let expected: Vec<_> = fields.next().unwrap().split(',').map(decode).collect();
            let version = fields.next().unwrap().parse::<u64>().unwrap();
            let (mut call, first) = Incoming::new(config, 0, &invite).unwrap();
            let mut actual = Vec::new();
            record(&mut actual, first);
            let mut now = 0;
            for step in actions.split(',') {
                let wire;
                let event = match step {
                    "-" => continue,
                    "prepared" => Event::Prepared(true),
                    "refused" => Event::Prepared(false),
                    "started" => Event::MediaStarted(true),
                    "failed" => Event::MediaStarted(false),
                    "busy" => Event::Busy,
                    "answer" => Event::Answer,
                    "hangup" => Event::Hangup,
                    "rejected" => Event::Rejected,
                    step if step.starts_with("tick:") => {
                        now = step[5..].parse::<u64>().unwrap() * 1_000_000;
                        Event::Tick
                    }
                    step if step.starts_with("sip:") => {
                        wire = decode(&step[4..]);
                        Event::Request(&wire)
                    }
                    _ => panic!("bad test event"),
                };
                record(&mut actual, call.observe(owner, now, event).unwrap());
            }
            assert!(call.is_done(), "SIM {lane} {name}");
            assert_eq!(call.session().sdp_ver, version, "SIM {lane} {name}");
            assert_eq!(actual, expected, "SIM {lane} {name}");
        }
    }
}
