//! Build-host oracle. The production library and cross-target tests never
//! launch Python or depend on a reference tree at runtime.
use super::*;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

fn bytes(text: &str) -> Vec<u8> {
    text.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

fn utf8(encoded: &str) -> String {
    String::from_utf8(bytes(encoded)).unwrap()
}

fn number(text: &str) -> u64 {
    text.parse().unwrap()
}

fn message(alert: &Alert) -> String {
    format!(
        "{}:{}",
        const_hex(alert.title().as_bytes()),
        const_hex(alert.body.as_bytes())
    )
}

fn check_snapshot(fields: &[&str]) -> bool {
    let [now, finished, active, head, rows, payload, cursor, fault, decision, notifications] =
        fields
    else {
        panic!("invalid synthetic snapshot")
    };
    let mut s = State::default();
    let Intent::Apply(change) = s.prepare(OWNER, 1, 10, request(&profile(9), 10)).unwrap() else {
        panic!()
    };
    if const_hex(change.payload()) != *payload {
        return false;
    }
    s.observe(
        OWNER,
        10,
        Event::Published {
            serial: 1,
            logged_ms: 100,
        },
    )
    .unwrap();
    let result = s
        .observe(
            OWNER,
            number(now),
            Event::Dedicated {
                head: &utf8(head),
                rows: Some(&utf8(rows)),
                seen_ms: 210,
            },
        )
        .unwrap();
    let alerts = result
        .alerts
        .iter()
        .map(message)
        .collect::<Vec<_>>()
        .join(",");
    let verdict = if let Some(serial) = result.recheck {
        let context = if *active == "1" {
            context().active(CONDITIONS)
        } else {
            None
        };
        s.observe(OWNER, number(finished), Event::Finalize { serial, context })
            .unwrap()
            .verdict
    } else {
        result.verdict
    };
    let answer = match verdict {
        Some((_, Verdict::Accepted)) => "8000".to_owned(),
        Some((_, Verdict::Refused(code))) => format!("{code:04x}"),
        Some((_, Verdict::Unknown(_))) => "U".to_owned(),
        None => "P".to_owned(),
    };
    s.cursor() == Some(number(cursor))
        && result.read_fault == (*fault == "1")
        && answer == *decision
        && alerts == *notifications
}

fn agrees(fields: &[&str], pages: &mut Reassembler) -> bool {
    match fields {
        ["T", dcs, raw, expected] => cb_text(dcs.parse().unwrap(), &bytes(raw)) == utf8(expected),
        ["P", raw, expected] => {
            let actual = cb_page_parse(&bytes(raw)).map(|p| {
                format!(
                    "{},{},{},{}:{}",
                    p.serial,
                    p.channel,
                    p.number,
                    p.total,
                    const_hex(p.text.as_bytes())
                )
            });
            actual.as_deref().unwrap_or("-") == *expected
        }
        ["C", home, status, state, reports, expected] => {
            let actual =
                cb_context(&utf8(home), &utf8(status), &utf8(state), &utf8(reports)).map(|c| {
                    format!(
                        "{},{},{},{},{}",
                        c.home.digits(),
                        c.serving.digits(),
                        u8::from(c.roaming),
                        c.first_ms,
                        c.sim_events
                    )
                });
            actual.as_deref().unwrap_or("-") == *expected
        }
        ["S", raw, now, expected] => {
            let actual = cb_select(&bytes(raw), context(), INVOCATION, number(now)).map(|p| {
                let mut out = format!("{},{}", p.issued_ns, p.expires_ns);
                for (first, last) in p.ranges {
                    use std::fmt::Write;
                    write!(&mut out, ",{first},{last}").unwrap();
                }
                out
            });
            actual.as_deref().unwrap_or("-") == *expected
        }
        ["A", now, raw, expected] => {
            let actual = pages.push(number(now), &bytes(raw)).as_ref().map(message);
            actual.as_deref().unwrap_or_default() == *expected
        }
        ["D", others @ ..] => check_snapshot(others),
        ["L", raw, cursor, head, notifications] => {
            let text = utf8(raw);
            let mut s = State::default();
            s.observe(OWNER, 0, Event::Legacy("")).unwrap();
            let out = s.observe(OWNER, 1, Event::Legacy(&text)).unwrap();
            let alerts = out.alerts.iter().map(message).collect::<Vec<_>>().join(",");
            let mut admission = State::default();
            let data = profile(9);
            let mut req = request(&data, 10);
            req.boundary = Boundary::Legacy(&text);
            let accepted = admission.prepare(OWNER, 1, 10, req).is_ok();
            let actual_head = if accepted {
                admission.cursor().unwrap().to_string()
            } else {
                "-".to_owned()
            };
            s.cursor() == Some(number(cursor)) && *notifications == alerts && *head == actual_head
        }
        _ => false,
    }
}

#[test]
fn matches_python_d11_synthetic_cases() {
    let mut child = Command::new("python3")
        .args(["-I", "-B", "tests/reference.py"])
        .stdout(Stdio::piped())
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    let stream = BufReader::new(child.stdout.take().unwrap());
    let mut pages = Reassembler::default();
    let mut counts = BTreeMap::new();
    let mut mismatches = Vec::new();
    for (index, line) in stream.lines().enumerate() {
        let line = line.unwrap();
        let fields: Vec<_> = line.split('\t').collect();
        let kind = fields[0].chars().next().unwrap();
        *counts.entry(kind).or_insert(0u32) += 1;
        if !agrees(&fields, &mut pages) {
            mismatches.push((kind, index + 1));
        }
    }
    assert!(child.wait().unwrap().success());
    println!(
        "D11 synthetic comparisons {counts:?}, total {}",
        counts.values().sum::<u32>()
    );
    assert_eq!(counts.len(), 7);
    assert!(counts.values().sum::<u32>() >= 5_000);
    assert!(
        mismatches.is_empty(),
        "{} mismatches, first cases {:?}",
        mismatches.len(),
        &mismatches[..mismatches.len().min(12)]
    );
}
