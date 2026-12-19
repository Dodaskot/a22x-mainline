//! Host-only oracle. All bytes originate from the synthetic generator.
//! Failure messages contain a case index and class, never input data.
use super::*;
use std::fmt::Write as _;
use std::io::BufRead;
#[cfg(target_arch = "x86_64")]
use std::io::BufReader;
#[cfg(target_arch = "x86_64")]
use std::process::{Command, Stdio};

fn bytes(encoded: &str) -> Vec<u8> {
    (0..encoded.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&encoded[i..i + 2], 16).unwrap())
        .collect()
}

fn hex(data: &[u8]) -> String {
    let mut value = String::with_capacity(data.len() * 2);
    for b in data {
        write!(value, "{b:02x}").unwrap();
    }
    value
}

fn text(encoded: &str) -> String {
    String::from_utf8(bytes(encoded)).unwrap()
}

fn chunk(raw: &[u8]) -> String {
    let Some(part) = push_part(raw) else {
        return "-".into();
    };
    let reference = match part.reference() {
        Some(Reference::Short(n)) => format!("0,{n}"),
        Some(Reference::Long(n)) => format!("8,{n}"),
        None => "-".into(),
    };
    format!(
        "{}:{}:{}:{}:{}:{}",
        part.source_port(),
        part.dcs(),
        reference,
        part.count(),
        part.part(),
        hex(part.content())
    )
}

fn group(delta: &str, data: &str) -> String {
    let delta: i64 = delta.parse().unwrap();
    let raw: Vec<_> = data.split(',').map(bytes).collect();
    let parts = raw.iter().enumerate().map(|(i, raw)| {
        (
            i as u64,
            push_part(raw).unwrap(),
            if i == 0 { 0 } else { delta },
        )
    });
    messages(parts)
        .map(|msg| {
            let ids = msg
                .files
                .iter()
                .map(u64::to_string)
                .collect::<Vec<_>>()
                .join(",");
            format!("{}:{}", ids, hex(&msg.payload))
        })
        .collect::<Vec<_>>()
        .join(";")
}

fn candidate(kind: &str, home: &str, roaming: &str, xml: &str) -> String {
    let data = bytes(xml);
    let db = Database::Bytes(&data);
    let (providers, apns) = if kind == "apns" {
        (Database::Missing, db)
    } else {
        (db, Database::Missing)
    };
    match select_profile(&text(home), providers, apns, roaming == "1") {
        Ok(profile) => {
            let combined = if profile.combined { "1" } else { "0" };
            let settings = profile.settings();
            let joined = [
                profile.home.as_str(),
                settings[0].1,
                settings[1].1,
                settings[2].1,
                profile.protocol.as_str(),
                combined,
            ]
            .join("\x1f");
            format!("ok:{}", hex(joined.as_bytes()))
        }
        Err(reason) => reason.code().into(),
    }
}

fn admission(key: &str, value: &str) -> String {
    let value = text(value);
    let mut state = State::default();
    let request = state.prepare(ONE, 1, 0, request(&[])).unwrap();
    let mut link = context(request, SECOND);
    let family = link.v4.as_mut().unwrap();
    match key {
        "cid" => link.cid = value.parse().unwrap(),
        "role" => link.role = value,
        "slot" => link.slot = if value == "0" { Slot::One } else { Slot::Two },
        "interface" => link.interface = value,
        "apn" => link.apn = value,
        "confirmed" => link.confirmed = value == "True",
        "isolated_routes" => link.isolated_routes = value == "True",
        "expires_at" => link.expires_at_ns = value.parse::<u64>().unwrap() * SECOND,
        "address" => family.address = value,
        "gateway" => family.gateway = value,
        "prefix" => family.prefix = value.parse().unwrap(),
        "dns" => family.dns = vec!["192.0.2.53".into(); value.parse().unwrap()],
        _ => panic!("unknown case"),
    }
    state
        .observe(ONE, 0, confirm(link))
        .map_or_else(|e| e.reason.code(), |_| "ok")
        .into()
}

fn snapshot(state: &State) -> String {
    format!(
        "{}{}{}{}{}{}",
        u8::from(state.intent().is_some()),
        u8::from(state.context().is_some()),
        state.paths(true, "a", "b").count(),
        u8::from(state.reserved(Method::Connect {
            apn_type: 0,
            apn: Some("MMS.TEST")
        })),
        u8::from(state.reserved(Method::Connect {
            apn_type: 9,
            apn: None
        })),
        u8::from(state.reserved(Method::Disconnect {
            all_or_primary: false
        }))
    )
}

fn bridge_trace() -> String {
    let mut state = State::default();
    let mut trace = vec![snapshot(&state)];
    let intent = state.prepare(ONE, 1, 0, request(&[])).unwrap();
    trace.push(snapshot(&state));
    publish(&mut state, intent, 0, 4 * SECOND);
    trace.push(snapshot(&state));
    state
        .observe(ONE, 0, confirm(context(intent, 5 * SECOND)))
        .unwrap();
    trace.push(snapshot(&state));
    let err = state
        .observe(ONE, 0, confirm(context(intent, 4 * SECOND)))
        .err()
        .unwrap();
    trace.push(err.reason.code().into());
    trace.push(snapshot(&state));
    state.check(ONE, 5 * SECOND, registration());
    trace.push(snapshot(&state));
    publish(&mut state, intent, 5 * SECOND, 6 * SECOND);
    trace.push(snapshot(&state));
    state.check(REPLACED, 5 * SECOND, registration());
    trace.push(snapshot(&state));
    state
        .prepare(REPLACED, 2, 5 * SECOND, request(&[]))
        .unwrap();
    let err = state
        .observe(ONE, 5 * SECOND, confirm(context(intent, 7 * SECOND)))
        .err()
        .unwrap();
    trace.push(err.reason.code().into());
    trace.push(snapshot(&state));
    state.interrupt(REPLACED);
    trace.push(snapshot(&state));
    trace.join(",")
}

#[cfg(target_arch = "x86_64")]
#[test]
fn pinned_python_matches_synthetic_corpus() {
    let mut oracle = Command::new("python3")
        .args(["-I", "-B", "tests/differential/oracle.py"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start host oracle");
    replay(BufReader::new(oracle.stdout.take().unwrap()));
    assert!(oracle.wait().unwrap().success());
}

#[cfg(not(target_arch = "x86_64"))]
#[test]
#[ignore = "pipe the host-generated synthetic oracle into the target test binary"]
fn replay_host_corpus_from_stdin() {
    replay(std::io::stdin().lock());
}

fn replay(stream: impl BufRead) {
    let mut counts = [0usize; 6];
    let mut mismatches = Vec::new();
    for line in stream.lines() {
        let line = line.unwrap();
        let fields = line.split('\t').collect::<Vec<_>>();
        let (expected, fields) = fields.split_last().unwrap();
        let (class, output) = match fields {
            ["S", raw] => (0, chunk(&bytes(raw))),
            ["W", raw] => (1, u8::from(is_mms_push(&bytes(raw))).to_string()),
            ["G", delta, data] => (2, group(delta, data)),
            ["P", kind, home, roaming, xml] => (3, candidate(kind, home, roaming, xml)),
            ["C", key, value] => (4, admission(key, value)),
            ["B"] => (5, bridge_trace()),
            _ => panic!("unexpected case format"),
        };
        counts[class] += 1;
        if output != *expected {
            mismatches.push((class, counts[class]));
        }
    }
    println!("cases [SMS, WSP, groups, profiles, contexts, lifecycle] = {counts:?}");
    assert_eq!(counts, [14133, 9365, 65, 159, 55, 1]);
    assert!(
        mismatches.is_empty(),
        "{} cases diverged, first {:?}",
        mismatches.len(),
        mismatches.first()
    );
}
