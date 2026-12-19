//! Both raw CALLS readers, owner callbacks and in-memory input errors.
mod support;
use std::process::{Command, Stdio};
use support::*;

#[derive(Default)]
struct Sink {
    flags: u8,
    stages: Vec<String>,
    reads: usize,
    announced: usize,
}

impl PollSink for Sink {
    fn ussd_poll(&mut self) -> Result<(), Error> {
        self.stages.push("u".into());
        if self.flags & 1 != 0 {
            Err(Error::Protocol)
        } else {
            Ok(())
        }
    }
    fn radio_fault(&mut self) {
        self.stages.push("f".into());
    }
    fn sms_reply(&mut self, owner: Binding, frame: cs::wire::Frame<'_>) -> bool {
        assert!(matches!(owner, ONE | TWO));
        let body = frame
            .data
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        self.stages.push(format!(
            "s{}:{}:{:04x}{:02x}{body}",
            owner.slot as u8, frame.sequence, frame.command, frame.kind
        ));
        self.flags & 2 != 0
    }
    fn voice(&mut self, owner: Binding, value: Result<Update<'static>, Error>) {
        let update = match value {
            Ok(u) => u,
            Err(Error::Protocol) => return,
            Err(e) => panic!("unexpected row failure {e:?}"),
        };
        if let Some(intent) = update.intent {
            let Intent::Cs(cs::Intent::Read(read)) = intent else {
                panic!("unexpected write")
            };
            assert_eq!(read.binding, owner);
            self.reads += 1;
        }
        self.announced += update.announce.into_iter().flatten().count();
    }
}

fn packets(source: &str) -> Vec<Vec<u8>> {
    if matches!(source, "!" | "?" | "") {
        return Vec::new();
    }
    source
        .split('.')
        .map(|s| {
            (0..s.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
                .collect()
        })
        .collect()
}
fn rows(packets: &[Vec<u8>]) -> Vec<Row<'_>> {
    packets
        .iter()
        .enumerate()
        .map(|(i, bytes)| Row {
            sequence: i as u64 + 1,
            bytes,
        })
        .collect()
}
fn source<'a>(s: &str, rows: &'a [Row<'a>]) -> Poll<'a> {
    match s {
        "!" => Poll::Missing,
        "?" => Poll::Transient,
        _ => Poll::Rows(rows),
    }
}
fn batch(r: &mut Rig, sink: &mut Sink, first: &str, second: &str) -> String {
    let a = packets(first);
    let b = packets(second);
    let (a, b) = (rows(&a), rows(&b));
    let _ =
        r.s.poll_pair(
            &mut r.b,
            r.now,
            (ONE, source(first, &a)),
            (TWO, source(second, &b)),
            sink,
        )
        .unwrap();
    let visible = |owner| {
        r.s.list(&r.b, owner)
            .unwrap()
            .iter()
            .map(|&id| r.state(id).mm().to_string())
            .collect::<String>()
    };
    let cursor = |owner| {
        r.s.cursor(owner)
            .unwrap()
            .map_or_else(|| "None".into(), |v| v.to_string())
    };
    format!(
        "{},{},{},{},{},{},{}",
        cursor(ONE),
        cursor(TWO),
        visible(ONE),
        visible(TWO),
        sink.stages.join(";"),
        sink.reads,
        sink.announced
    )
}

#[test]
fn shared_readers_match_d18_order_cursors_failures_and_visibility() {
    let output = Command::new("python3")
        .args(["-I", "-B", "tests/cs_oracle.py", "pair"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let trace = std::env::var_os("A22X_VOICE_TRACE").is_some();
    let mut total = 0;
    for row in std::str::from_utf8(&output.stdout).unwrap().lines() {
        let f: Vec<_> = row.split('|').collect();
        let mut r = Rig::new(ONE, false);
        let mut sink = Sink {
            flags: f[1].parse().unwrap(),
            ..Sink::default()
        };
        let mut replay = vec![batch(&mut r, &mut sink, f[2], f[3])];
        if [f[2], f[3]].iter().any(|s| matches!(*s, "!" | "?")) {
            for packets in ["020203", "020203.040102"] {
                replay.push(batch(&mut r, &mut sink, packets, packets));
            }
        } else {
            replay.push(batch(&mut r, &mut sink, f[2], f[3]));
        }
        let actual = replay.join("/");
        if trace {
            println!("VOICE|{row}|{actual}");
        }
        assert_eq!(actual, f[4], "{row}");
        total += 1;
    }
    assert_eq!(total, 576);
    eprintln!("paired shared CALLS batches={total}");
}

#[test]
fn stale_swapped_or_retired_binding_cannot_run_any_callbacks() {
    let mut r = Rig::new(ONE, false);
    let mut sink = Sink::default();
    let rows = [Row {
        sequence: 1,
        bytes: &[2, 2, 3],
    }];
    for (a, b) in [
        (TWO, ONE),
        (
            ONE,
            Binding {
                generation: 10,
                ..TWO
            },
        ),
        (ONE, ONE),
    ] {
        assert_eq!(
            r.s.poll_pair(
                &mut r.b,
                r.now,
                (a, Poll::Rows(&rows)),
                (b, Poll::Rows(&rows)),
                &mut sink
            ),
            Err(Error::Stale)
        );
        assert!(sink.stages.is_empty());
        assert_eq!(r.s.cursor(ONE), Ok(Some(0)));
        assert_eq!(r.s.cursor(TWO), Ok(Some(0)));
    }
    assert!(r.s.interrupt(TWO).is_none());
    assert_eq!(
        r.s.poll_pair(
            &mut r.b,
            r.now,
            (ONE, Poll::Rows(&rows)),
            (TWO, Poll::Rows(&rows)),
            &mut sink
        ),
        Err(Error::Stale)
    );
    assert!(sink.stages.is_empty());
}
