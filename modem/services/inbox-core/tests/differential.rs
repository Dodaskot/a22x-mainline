//! Compare against the unmodified D18 functions on synthetic input only.
//! The subprocess belongs only to this test target.
use a22x_inbox_core::*;
use std::fmt::Write as _;
use std::process::Command;

fn hex(bytes: &[u8]) -> String {
    let mut result = String::new();
    for byte in bytes {
        write!(result, "{byte:02x}").unwrap();
    }
    result
}

fn rendered(message: Option<Decoded>) -> String {
    let Some(m) = message else {
        return "-".to_owned();
    };
    let group = m
        .group
        .map(|g| format!("{},{},{}", g.reference, g.total, g.index))
        .unwrap_or_default();
    let ports = m
        .ports
        .iter()
        .map(|(id, b)| format!("{id}/{}", hex(b)))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{}|{}|{}|{}|{}|{}|{}",
        hex(m.sender.as_bytes()),
        m.timestamp,
        hex(m.text.as_bytes()),
        group,
        m.pid,
        m.dcs,
        ports
    )
}

fn delivery(m: Delivery) -> String {
    format!(
        "{}|{}|{}|{}|{}",
        m.owner.slot.number(),
        m.files.join(","),
        hex(m.sender.as_bytes()),
        m.timestamp,
        hex(m.text.as_bytes())
    )
}

#[test]
fn d18_codec_and_spool_consumer() {
    let corpus = Command::new("python3")
        .args(["-I", "-S", "-B", "tests/differential.py"])
        .output()
        .expect("Python 3 test oracle unavailable");
    assert!(
        corpus.status.success() && corpus.stderr.is_empty(),
        "D18 test oracle failed"
    );
    let mut s = State::default();
    let mut now = Clock {
        realtime_ns: 0,
        boottime_ns: 100,
    };
    let mut copies = Vec::new();
    let mut deliveries = Vec::new();
    let mut counts = [0; 5];
    for (number, line) in std::str::from_utf8(&corpus.stdout)
        .unwrap()
        .lines()
        .enumerate()
    {
        let fields: Vec<_> = line.split('\t').collect();
        match fields.as_slice() {
            ["D", raw, expected] => {
                counts[0] += 1;
                let decoded = decode_hex(raw.as_bytes()).unwrap();
                assert!(
                    rendered(decoded) == *expected,
                    "decoded record differs at row {number}"
                );
            }
            ["B", clock] => {
                counts[1] += 1;
                s = State::default();
                copies.clear();
                deliveries.clear();
                now.realtime_ns = clock.parse().unwrap();
                for slot in Slot::ALL {
                    assert!(s
                        .bind(Binding {
                            slot,
                            generation: 1
                        })
                        .unwrap()
                        .files
                        .is_empty());
                }
            }
            [kind @ ("R" | "L"), name, time, raw] => {
                let entry = Entry {
                    name,
                    mtime_ns: time.parse().unwrap(),
                    message: decode_hex(raw.as_bytes()).unwrap().unwrap(),
                };
                let owner = Binding {
                    slot: entry.source().unwrap().unwrap_or(Slot::One),
                    generation: 1,
                };
                if *kind == "R" {
                    counts[2] += 1;
                    s.remember_read(owner, now, entry).unwrap();
                } else {
                    counts[3] += 1;
                    match s.observe(owner, now, entry).unwrap() {
                        Update::Received(m) => deliveries.push(delivery(m)),
                        Update::Pending => (),
                        Update::Duplicate => copies.push(*name),
                        Update::Known => panic!("unexpected repeat at row {number}"),
                    }
                }
            }
            ["E", duplicates, expected] => {
                counts[4] += 1;
                deliveries.extend(s.drain(now.boottime_ns).into_iter().map(delivery));
                assert!(
                    copies.join(",") == *duplicates,
                    "archive requests differ at row {number}"
                );
                assert!(
                    deliveries.join(";") == *expected,
                    "received objects differ at row {number}"
                );
                assert!(s.drain(now.boottime_ns).is_empty());
            }
            _ => panic!("bad fixture framing at row {number}"),
        }
    }
    assert_eq!(counts, [4360, 48, 48, 1056, 48]);
    println!(
        "D18 offline comparisons: {} frames, {} scans, {} read records, {} live records",
        counts[0], counts[1], counts[2], counts[3]
    );
}
