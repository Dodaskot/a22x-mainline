//! Generate on the host. A cross test reads the same immutable corpus.
mod common;
use a22x_ims_outgoing::dispatch::{
    mo::{Input, Output},
    Outcome,
};
use common::{fixture::*, owner};
use std::process::Command;

fn run(binding: a22x_ims_outgoing::Binding, case: &str) -> String {
    let version = case.strip_prefix('v').map(|s| s.parse().unwrap());
    let mut call = owner(binding, false, version.unwrap_or(2));
    let mut trace = Vec::new();
    let mut issue = |input| {
        let mut output = call.step(input);
        loop {
            let mut next = None;
            for item in output {
                let serial = match item {
                    Output::Report(report) => {
                        trace.push(report.to_string());
                        continue;
                    }
                    Output::Inviting => {
                        next = Some(Input::Permit(true));
                        continue;
                    }
                    Output::Plan { serial, plan } => {
                        if version.is_some() {
                            trace.extend(plan_event(binding, serial, plan));
                        }
                        serial
                    }
                    Output::Packet { serial, text, .. } => {
                        if version.is_some() {
                            trace.push(text);
                        }
                        serial
                    }
                    _ => panic!("unexpected driver output"),
                };
                next = Some(Input::Complete {
                    serial,
                    outcome: Outcome::Confirmed,
                });
            }
            let Some(input) = next else { break };
            output = call.step(input);
        }
    };
    issue(Input::Tick);
    if let Some(version) = version {
        let packets = [
            request("UPDATE", 3, SDP, ""),
            response(200, "", ""),
            request("INVITE", 4, SDP, "Session-Expires: 90;refresher=uas\r\n"),
            request("BYE", 2, "", ""),
        ];
        for packet in &packets {
            issue(Input::Packet(packet));
        }
        assert_eq!(call.driver.next_sdp_version(), version + 2);
    } else {
        let (code, ring) = case.split_once('-').unwrap();
        let ringing = response(180, "", "");
        let refusal = response(code.parse().unwrap(), "", "");
        if ring == "1" {
            issue(Input::Packet(&ringing));
        }
        issue(Input::Packet(&refusal));
    }
    assert!(call.driver.done());
    trace.join("\0")
}

#[test]
fn original_service_in_both_slots() {
    let records = if let Some(path) = std::env::var_os("A22X_OUTGOING_CORPUS") {
        std::fs::read_to_string(path).unwrap()
    } else {
        let output = Command::new("python3")
            .args(["-I", "-S", "-B", "tests/reference.py"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let mut counts = [[0; 2]; 2];
    let mut seen = std::collections::BTreeSet::new();
    for record in records.lines() {
        let [lane, case, hex]: [&str; 3] =
            record.split('\t').collect::<Vec<_>>().try_into().unwrap();
        assert!(seen.insert((lane, case)));
        let (binding, i) = match lane {
            "a22x-volte" => (ONE, 0),
            "a22x-volte2" => (TWO, 1),
            _ => panic!("unknown lane"),
        };
        let (pairs, tail) = hex.as_bytes().as_chunks::<2>();
        assert!(tail.is_empty());
        let oracle = pairs
            .iter()
            .map(|p| u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16).unwrap())
            .collect();
        let mut expected = String::from_utf8(oracle).unwrap();
        if case.starts_with('v') {
            // Both local requests belong to a large INVITE transaction.
            // Pin only their old UDP Via lines and distribution-specific UA.
            // In particular, never rewrite the simulated peer's Via.
            let via = "]:4321;branch=";
            let ua = "User-Agent: A22x Debian\r\n";
            assert_eq!(expected.matches("Via: SIP/2.0/UDP [").count(), 2);
            assert_eq!(expected.matches(via).count(), 2);
            assert_eq!(expected.matches(";rport\r\n").count(), 2);
            assert_eq!(expected.matches(ua).count(), 2);
            // The reference does not know the early media of RFC 5009.
            let allow = "Allow: INVITE,ACK,CANCEL,BYE,UPDATE,PRACK,OPTIONS\r\n";
            assert_eq!(expected.matches(allow).count(), 1);
            expected = expected
                .replace("Via: SIP/2.0/UDP [", "Via: SIP/2.0/TCP [")
                .replace(";rport\r\n", "\r\n")
                .replace(via, "]:4322;branch=")
                .replace(ua, "User-Agent: A22x\r\n")
                .replace(allow, &format!("{allow}P-Early-Media: supported\r\n"));
        }
        assert_eq!(run(binding, case), expected, "{lane} {case}");
        counts[i][usize::from(case.starts_with('v'))] += 1;
    }
    assert_eq!(counts, [[800, 6]; 2]);
}
