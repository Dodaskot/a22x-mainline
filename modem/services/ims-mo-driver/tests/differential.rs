//! Host-only comparison against original service functions for both lanes.
#![cfg(not(target_arch = "aarch64"))]
mod common;
use a22x_ims_adapters::worker::{registration::Loss, service::Voice};
use a22x_ims_mo_driver::{Binding, Input, Output};
use common::*;
use std::process::Command;

const ALLOW: &str = "Allow: INVITE,ACK,CANCEL,BYE,UPDATE,PRACK,OPTIONS\r\n";

fn decode(s: &str) -> String {
    let (pairs, leftover) = s.as_bytes().as_chunks::<2>();
    assert!(leftover.is_empty());
    String::from_utf8(
        pairs
            .iter()
            .map(|p| u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16).unwrap())
            .collect(),
    )
    .unwrap()
}

fn run(binding: Binding, case: &str) -> String {
    let detailed = !case.starts_with(|c: char| c.is_ascii_digit());
    let mut owner = Owner::new(binding, false);
    let mut trace = Vec::new();
    let mut reject = case == "reject-reliable";
    let mut step = |seconds, text: Option<String>| {
        owner.now += seconds * SECOND;
        let mut output = owner.step(text.as_deref().map_or(Input::Tick, Input::Packet));
        loop {
            let mut next = None;
            for item in output {
                match item {
                    Output::Inviting => {
                        assert!(owner.driver.awaiting_permit());
                        next = Some(Input::Permit(true));
                    }
                    Output::Plan { serial, plan } => {
                        if let Some(label) = plan_event(binding, serial, plan).filter(|_| detailed)
                        {
                            trace.push(label);
                        }
                        next = Some(Input::Complete {
                            serial,
                            outcome: a22x_ims_mo_driver::Outcome::Confirmed,
                        });
                    }
                    Output::Packet {
                        serial,
                        text,
                        answer,
                    } => {
                        assert_eq!(answer, text.starts_with("SIP/2.0 "));
                        if detailed {
                            trace.push(text);
                        }
                        next = Some(Input::Complete {
                            serial,
                            outcome: a22x_ims_mo_driver::Outcome::Confirmed,
                        });
                    }
                    Output::Report(report) => trace.push(report.to_string()),
                    _ => panic!("unexpected driver output"),
                }
            }
            if let Some(input) = next {
                output = owner.step(input);
            } else if reject {
                reject = false;
                output = owner.step(Input::Control {
                    action: &Voice::BindingRemoved(Loss::Rejected),
                    rejected: true,
                });
            } else {
                break;
            }
        }
    };
    step(0, None);
    if !detailed {
        let (status, ring) = case.split_once('-').unwrap();
        if ring == "1" {
            step(0, Some(response(180, "", "")));
        }
        step(0, Some(response(status.parse().unwrap(), "", "")));
    } else {
        match case {
            "refusal" | "normal" => {
                step(0, Some(response(183, "", "RSeq: 11\r\n")));
                step(0, Some(response(180, "", "")));
                if case == "refusal" {
                    step(0, Some(response(486, "", "")));
                } else {
                    step(0, Some(ok()));
                    step(0, Some(ok()));
                    step(0, Some(request("OPTIONS", 5, "", "")));
                    step(0, Some(request("ACK", 6, "", "")));
                    step(0, Some(request("BYE", 2, "", "")));
                }
            }
            "early" => {
                step(0, Some(request("UPDATE", 3, SDP, "")));
                step(0, Some(response(200, "", "")));
                step(
                    0,
                    Some(request(
                        "INVITE",
                        4,
                        SDP,
                        "Session-Expires: 90;refresher=uas\r\n",
                    )),
                );
                step(0, Some(request("BYE", 2, "", "")));
            }
            "no-media" => step(0, Some(response(200, "", ""))),
            "reject-reliable" => {
                for _ in 0..2 {
                    step(0, Some(response(183, "", "RSeq: 11\r\n")));
                }
                step(0, Some(response(487, "", "")));
            }
            "refresh" | "padded-refresh" => {
                let answer = if case == "padded-refresh" {
                    response(200, SDP, "Session-Expires: 0091;refresher=uac\r\n")
                } else {
                    ok()
                };
                step(0, Some(answer));
                step(46, None);
                step(0, Some(request("BYE", 2, "", "")));
            }
            "cancel" | "stalled" => {
                step(0, Some(response(100, "", "")));
                // The same messages as in the reference, after Timer C.
                step(181, None);
                if case == "cancel" {
                    step(0, Some(response(487, "", "")));
                } else {
                    step(33, None);
                }
            }
            "unanswered" => {
                // Same three retries as the legacy capture, then tick past
                // Timer B and the late-response cleanup window.
                for _ in 0..3 {
                    step(2, None);
                }
                step(58, None);
            }
            _ => panic!("unexpected scenario"),
        }
    }
    assert!(owner.driver.done());
    trace.join("\0")
}

#[test]
fn original_persistent_calls_both_lanes() {
    let oracle = Command::new("python3")
        .args(["-I", "-S", "-B", "tests/reference.py"])
        .output()
        .unwrap();
    assert!(
        oracle.status.success(),
        "{}",
        String::from_utf8_lossy(&oracle.stderr)
    );
    let mut counts = [0; 2];
    for line in std::str::from_utf8(&oracle.stdout).unwrap().lines() {
        let [lane, case, data]: [&str; 3] =
            line.split('\t').collect::<Vec<_>>().try_into().unwrap();
        let (binding, index) = match lane {
            "a22x-volte" => (ONE, 0),
            "a22x-volte2" => (TWO, 1),
            _ => panic!("unexpected lane"),
        };
        // The reference does not know the early media of RFC 5009.
        let expected = decode(data)
            .replace("User-Agent: A22x Debian\r\n", "User-Agent: A22x\r\n")
            .replace(ALLOW, &format!("{ALLOW}P-Early-Media: supported\r\n"));
        assert_eq!(run(binding, case), expected, "{lane} {case}");
        counts[index] += 1;
    }
    assert_eq!(counts, [810, 810]);
}
