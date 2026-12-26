//! Run unchanged Python functions in a host-only synthetic harness. Neither
//! the ARM64 tests nor the released library start an external interpreter.
#![cfg(not(target_arch = "aarch64"))]

mod support;
use a22x_ims_volte_call::*;
use std::process::Command;
use support::*;

const ALLOW: &str = "Allow: INVITE,ACK,CANCEL,BYE,UPDATE,PRACK,OPTIONS\r\n";

fn decode(s: &str) -> String {
    let (pairs, leftover) = s.as_bytes().as_chunks::<2>();
    assert!(leftover.is_empty());
    String::from_utf8(
        pairs
            .iter()
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect(),
    )
    .unwrap()
}

fn run(mode: Mode, case: &str) -> String {
    let detailed = !case.starts_with(|c: char| c.is_ascii_digit());
    let (mut call, start) = Outgoing::new(mode, 0, true, Some(NUMBER));
    let mut trace: Vec<String> = Vec::new();
    let mut record = |intents: Vec<Intent>| {
        for intent in intents {
            if let Intent::Report(report) = intent {
                trace.push(report.to_string());
                continue;
            }
            if !detailed {
                continue;
            }
            match intent {
                Intent::RegistrationState(on) => {
                    trace.push(format!("state {}", if on { "True" } else { "False" }))
                }
                Intent::Register => trace.push("register".into()),
                Intent::Deregister => trace.push("deregister".into()),
                Intent::Mark(on) => {
                    trace.push(format!("mark {}", if on { "True" } else { "False" }))
                }
                Intent::Send(v) => trace.push(v.to_string()),
                Intent::Reply(v) => trace.push(v),
                Intent::StartMedia { .. } => trace.push("media start".into()),
                Intent::StopMedia => trace.push("media stop".into()),
                Intent::CallList(state) => trace.push(format!(
                    "list {}",
                    state
                        .value()
                        .map_or_else(|| "None".to_owned(), |v| v.to_string())
                )),
                Intent::Prepare | Intent::EndVoice | Intent::DisableVoice => {}
                _ => panic!("unexpected intent"),
            }
        }
    };
    record(start);
    record(call.observe(0, Event::Ready(session())).unwrap());
    record(call.observe(START, Event::Tick).unwrap());
    record(call.observe(START, Event::Prepared(true)).unwrap());
    let mut at = START;
    let mut step = |seconds, event: Event<'_>| {
        at += seconds * SECOND;
        record(call.observe(at, event).unwrap());
    };
    let reliable = || {
        Event::Response(Response {
            rseq: Some(11),
            ..response(183)
        })
    };
    let bye = || Event::Request(request("BYE"));
    if !detailed {
        let (code, ring) = case.split_once('-').unwrap();
        if ring == "1" {
            step(0, Event::Response(response(180)));
        }
        step(0, Event::Response(response(code.parse().unwrap())));
    } else {
        match case {
            "refusal" => {
                step(0, reliable());
                step(0, Event::Response(response(180)));
                step(0, Event::Response(response(486)));
            }
            "normal" => {
                step(0, reliable());
                step(0, Event::Response(response(180)));
                step(0, Event::Response(answered()));
                step(0, Event::MediaStarted(true));
                step(0, Event::Response(answered()));
                step(0, Event::Request(request("OPTIONS")));
                step(0, Event::Request(request("ACK")));
                step(0, bye());
            }
            "early" => {
                step(
                    0,
                    Event::Request(Request {
                        body: SDP,
                        answer_sdp: Some(SDP),
                        remote: Some(endpoint()),
                        ..request("UPDATE")
                    }),
                );
                step(0, Event::Response(response(200)));
                step(0, Event::MediaStarted(true));
                step(
                    0,
                    Event::Request(Request {
                        body: SDP,
                        answer_sdp: Some(SDP),
                        remote: Some(endpoint()),
                        session_expires: Some("90;refresher=uas"),
                        ..request("INVITE")
                    }),
                );
                step(0, bye());
            }
            "no-media" => step(0, Event::Response(response(200))),
            "reject-reliable" => {
                step(0, Event::Rejected);
                step(0, reliable());
                step(0, reliable());
                step(0, Event::Response(response(487)));
            }
            "refresh" | "padded-refresh" => {
                let mut ok = answered();
                if case == "padded-refresh" {
                    ok.session_expires = Some("0091;refresher=uac");
                }
                step(0, Event::Response(ok));
                step(0, Event::MediaStarted(true));
                step(46, Event::Tick);
                step(0, bye());
            }
            "cancel" | "stalled" => {
                step(0, Event::Response(response(100)));
                // The reference gives up after 10 s. The messages are the
                // same, but a persistent call waits for Timer C.
                let wait = if mode == PERSIST { 181 } else { 11 };
                step(wait, Event::Tick);
                if case == "cancel" {
                    step(0, Event::Response(response(487)));
                } else {
                    step(33, Event::Tick);
                }
            }
            "unanswered" => {
                // Compare exactly three observed retransmissions and the
                // terminal report. Timer A/B cadence and the subsequent
                // late-answer window are tested in transactions.rs.
                for _ in 0..3 {
                    step(2, Event::Tick);
                }
                step(58, Event::Tick);
            }
            _ => panic!("unknown case"),
        }
    }
    if mode == Mode::Standalone {
        step(0, Event::Deregistered(true));
        trace.push(format!("exit {}", call.exit_code().unwrap()));
    }
    assert_eq!(call.phase(), Phase::Done);
    trace.join("\0")
}

#[test]
fn original_functions_in_both_sim_trees() {
    let oracle = Command::new("python3")
        .args(["-I", "-B", "-S", "tests/oracle.py"])
        .output()
        .unwrap();
    assert!(
        oracle.status.success(),
        "{}",
        String::from_utf8_lossy(&oracle.stderr)
    );
    let mut counts = [[0; 4]; 2];
    for line in std::str::from_utf8(&oracle.stdout).unwrap().lines() {
        let fields: Vec<_> = line.split('\t').collect();
        let lane = match fields[0] {
            "a22x-volte" => 0,
            "a22x-volte2" => 1,
            _ => panic!(),
        };
        match fields[1] {
            "number" => {
                counts[lane][0] += 1;
                assert_eq!(
                    full_number(fields[3], fields[2]).unwrap_or_default(),
                    fields[4]
                );
            }
            "codec" => {
                counts[lane][1] += 1;
                let body = decode(fields[2]);
                let (pt, codec) = body_codec(&body);
                assert_eq!(
                    (pt.unwrap_or(""), codec.unwrap_or("")),
                    (fields[3], fields[4])
                );
            }
            "persistent" | "standalone" => {
                let mode = if fields[1] == "persistent" {
                    PERSIST
                } else {
                    Mode::Standalone
                };
                counts[lane][if mode == PERSIST { 3 } else { 2 }] += 1;
                assert_eq!(
                    run(mode, fields[2]),
                    // The reference still names one distribution and does
                    // not know the early media of RFC 5009.
                    decode(fields[3])
                        .replace("User-Agent: A22x Debian\r\n", "User-Agent: A22x\r\n")
                        .replace(ALLOW, &format!("{ALLOW}P-Early-Media: supported\r\n")),
                    "lane {} {:?} case {}",
                    lane,
                    mode,
                    fields[2]
                );
            }
            _ => panic!(),
        }
    }
    assert_eq!(counts, [[234, 7, 809, 810]; 2]);
}
