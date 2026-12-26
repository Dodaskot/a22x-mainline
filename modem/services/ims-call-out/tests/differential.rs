//! Host development test only. The target library never launches Python.
#![cfg(target_arch = "x86_64")]
mod common;
use common::*;
use ims_call_out::*;
use std::fmt::Write as _;

fn parse_text(hex: &str) -> String {
    let bytes = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect();
    String::from_utf8(bytes).unwrap()
}

fn hex(data: &[u8]) -> String {
    let mut text = String::new();
    for b in data {
        write!(text, "{b:02x}").unwrap();
    }
    text
}

#[test]
fn both_python_call_paths_match_synthetic_control_and_media() {
    let result = std::process::Command::new("python3")
        .args(["-I", "-B", "tests/reference.py"])
        .output()
        .expect("Python 3 host fixture");
    assert!(
        result.status.success(),
        "oracle error: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    let reply = String::from_utf8(result.stdout).unwrap();
    let mut counts = [0; 2];
    let mut resumed = 0;
    for (row, line) in reply.lines().enumerate() {
        let fields: Vec<_> = line.split('\t').collect();
        let [lane, op, text, incoming, strict, fault, step, expected_result, expected_frames] =
            fields[..]
        else {
            panic!("oracle schema")
        };
        let slot = if lane == "ipc0" { Slot::One } else { Slot::Two };
        counts[slot as usize] += 1;
        let body = parse_text(text);
        let incoming = incoming == "1";
        let strict = strict == "1";
        let step = step.parse::<i32>().unwrap();
        let mut frames = Vec::new();
        let mut driver = Driver::new(slot);
        let profile = profile(slot, 0x4321);
        let mut run = |plan: Plan, strict_cleanup: bool| {
            let report = driver.drive(plan, |i| {
                let current = frames.len() as i32;
                frames.push(format!(
                    "{:04x}{:02x}{}",
                    i.command as u16,
                    i.message_type(),
                    hex(&i.data)
                ));
                match fault {
                    "refused" if current == step => Verdict::Refused,
                    "timeout" if current == step => Verdict::Timeout,
                    "failed" if current == step => Verdict::SendFailed,
                    _ => Verdict::Accepted,
                }
            });
            match report.failure {
                None => "ok",
                Some(r) if r.verdict == Verdict::SendFailed && !strict_cleanup => "failed",
                Some(_) => "refused",
            }
        };
        let outcome = match op {
            "remote" => sdp_remote(&body).map_or_else(
                || "none".to_owned(),
                |(addr, port)| format!("{}/{port}", hex(&addr.octets())),
            ),
            "codec" => audio_codec(&body).map_or_else(
                |_| "invalid".to_owned(),
                |a| format!("{}/{}", a.pt, a.mapping),
            ),
            "cycle" => {
                let start = match media_start(&profile, LOCAL, PEER, Some(&body), incoming, strict)
                {
                    Ok(plan) => run(plan, false),
                    Err(_) => "invalid",
                };
                let stop = run(media_stop(&profile, strict), strict);
                if stop == "ok" { start } else { stop }.to_owned()
            }
            "stop" => run(media_stop(&profile, strict), strict).to_owned(),
            "prepare" => run(incoming_prepare(&profile, LOCAL, strict), false).to_owned(),
            "registered" | "reset" => {
                let plan = ims_state(
                    Registration::SetRegistered(op == "registered"),
                    0x0102_0304_0506,
                )
                .unwrap();
                run(plan, false).to_owned()
            }
            _ => {
                let state = op.strip_prefix("list").unwrap().parse::<u8>().ok();
                run(call_list("+000", state, incoming).unwrap(), false).to_owned()
            }
        };
        assert_eq!(
            outcome, expected_result,
            "row {row}: {lane} {op} {fault} {step}"
        );
        // Python goes on behind a step of a strict stop that never left, and so
        // deletes the channel of a running session. This side stands still
        // there. The rest is one plan which sends all that is missing.
        if frames.len() as i32 == step + 1 && fault == "failed" && strict && op != "prepare" {
            if let Some(rest) = driver.state.take_unsent().filter(Plan::closes) {
                frames.pop();
                let report = driver.drive(rest, |i| {
                    let data = hex(&i.data);
                    frames.push(format!(
                        "{:04x}{:02x}{data}",
                        i.command as u16,
                        i.message_type()
                    ));
                    Verdict::Accepted
                });
                assert!(report.all_ok(), "row {row}");
                resumed += 1;
            }
        }
        assert!(
            frames.join(",") == expected_frames,
            "data mismatch at row {row}: {lane} {op} {fault} {step}"
        );
    }
    assert_eq!(counts, [315, 315]);
    assert!(resumed > 0);
    println!(
        "Python differential PASS: {} SIM1 and {} SIM2 scenarios",
        counts[0], counts[1]
    );
}
