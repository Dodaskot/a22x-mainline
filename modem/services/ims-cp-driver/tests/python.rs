//! Reuse the two original Python sources through the in-memory call_out oracle.
//! For timeouts, match the exact prefix up to the unresolved operation, then
//! require the driver to stop even where a legacy plan would have continued.
#![cfg(target_arch = "x86_64")]
mod common;
use a22x_ims_cp_driver::{cp, Error, Output};
use common::*;
use std::fmt::Write as _;

fn decode(s: &str) -> String {
    let bytes = (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect();
    String::from_utf8(bytes).unwrap()
}

fn encode(intent: &cp::Intent) -> String {
    let mut frame = format!("{:04x}{:02x}", intent.command as u16, intent.message_type());
    for byte in &intent.data {
        write!(frame, "{byte:02x}").unwrap();
    }
    frame
}

#[test]
fn compare_control_actions_and_timeout_prefixes_with_both_python_variants() {
    let oracle = std::process::Command::new("python3")
        .args(["-I", "-B", "../ims-call-out/tests/reference.py"])
        .output()
        .expect("host Python fixture");
    assert!(oracle.status.success(), "fixture did not finish");
    let rows = String::from_utf8(oracle.stdout).unwrap();
    let mut complete = [0; 2];
    let mut stopped = [0; 2];
    let mut resumed = 0;
    for (n, line) in rows.lines().enumerate() {
        let fields: Vec<_> = line.split('\t').collect();
        let [lane, op, text, incoming, strict, fault, step, expected_result, expected_frames] =
            fields[..]
        else {
            panic!("unexpected oracle fields")
        };
        if op == "codec" || op == "remote" {
            continue;
        }
        let owner = match lane {
            "ipc0" => ONE,
            "ipc1" => TWO,
            _ => panic!("unexpected lane"),
        };
        let idx = owner.slot as usize;
        let mut link = Link::new(owner);
        let p = profile(owner);
        let body = decode(text);
        let incoming = incoming == "1";
        let strict = strict == "1";
        let step = step.parse::<i32>().unwrap();
        let mut frames = vec![];
        let mut run = |plan, cleanup: bool| {
            let response = link.run(plan, |intent| {
                let current = frames.len() as i32;
                frames.push(encode(intent));
                match fault {
                    "refused" if current == step => cp::Verdict::Refused,
                    "timeout" if current == step => cp::Verdict::Timeout,
                    "failed" if current == step => cp::Verdict::SendFailed,
                    _ => cp::Verdict::Accepted,
                }
            });
            match response {
                Output::Complete { report, .. } => match report.failure {
                    None => "ok",
                    Some(r) if r.verdict == cp::Verdict::SendFailed && !cleanup => "failed",
                    Some(_) => "refused",
                },
                Output::Failed {
                    error: Error::Timeout,
                    uncertain: true,
                    ..
                } => "uncertain",
                _ => panic!("unexpected driver response at row {n}"),
            }
        };
        let result = match op {
            "cycle" => {
                let start = match cp::media_start(&p, LOCAL, PEER, Some(&body), incoming, strict) {
                    Ok(plan) => run(plan, false),
                    Err(_) => "invalid",
                };
                if start == "uncertain" {
                    start
                } else {
                    let end = run(cp::media_stop(&p, strict), strict);
                    if end == "ok" {
                        start
                    } else {
                        end
                    }
                }
            }
            "prepare" => run(cp::incoming_prepare(&p, LOCAL, strict), false),
            "stop" => run(cp::media_stop(&p, strict), strict),
            "reset" | "registered" => {
                let action = cp::Registration::SetRegistered(op == "registered");
                run(cp::ims_state(action, 0).unwrap(), false)
            }
            _ => {
                let state = op.strip_prefix("list").unwrap().parse().ok();
                run(cp::call_list("+000", state, incoming).unwrap(), false)
            }
        };
        if result == "uncertain" {
            assert_eq!(fault, "timeout");
            assert_eq!(frames.len() as i32, step + 1);
            let prefix = expected_frames.split(',').take(frames.len());
            assert!(
                frames.iter().map(String::as_str).eq(prefix),
                "prefix mismatch row {n}"
            );
            assert!(link.driver.uncertain().is_some());
            assert!(link.pump(None).is_empty());
            stopped[idx] += 1;
        } else {
            assert_eq!(
                result, expected_result,
                "row {n}, {lane} {op} {fault} {step}"
            );
            // The rest of a stop, see the differential test of ims-call-out.
            if frames.len() as i32 == step + 1 && fault == "failed" && strict {
                if let Some(rest) = link.driver.take_unsent().filter(cp::Plan::closes) {
                    frames.pop();
                    let done = link.run(rest, |intent| {
                        frames.push(encode(intent));
                        cp::Verdict::Accepted
                    });
                    assert!(matches!(done, Output::Complete { report, .. } if report.all_ok()));
                    resumed += 1;
                }
            }
            assert!(frames.join(",") == expected_frames, "data mismatch row {n}");
            assert!(link.driver.uncertain().is_none());
            complete[idx] += 1;
        }
    }
    assert!(resumed > 0);
    assert_eq!(complete[0] + stopped[0], 264);
    assert_eq!(complete[1] + stopped[1], 264);
    println!("Python control differential PASS, full traces {complete:?}, stopped timeout prefixes {stopped:?}");
}
