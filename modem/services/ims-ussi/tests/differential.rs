//! The host oracle selects protocol definitions by AST without importing
//! the worker. QEMU can replay its generated traces without invoking Python.

mod common;
use a22x_ims_ussi::{wire::Mode, xml, Dialogs};
use common::Fake;
use std::process::Command;

fn unhex(data: &str) -> String {
    let (pairs, trailing) = data.as_bytes().as_chunks::<2>();
    assert!(trailing.is_empty());
    let bytes = pairs
        .iter()
        .map(|b| u8::from_str_radix(std::str::from_utf8(b).unwrap(), 16).unwrap())
        .collect();
    String::from_utf8(bytes).unwrap()
}

fn trace(name: &str) -> String {
    if let Some(dir) = std::env::var_os("USSI_TRACE_DIR") {
        return std::fs::read_to_string(
            std::path::PathBuf::from(dir).join(format!("{name}.trace")),
        )
        .expect("generated oracle input");
    }
    let root = std::env::var("USSI_REFERENCE")
        .unwrap_or_else(|_| "../modem-userspace/root-usr/lib/a22x/lib".to_string());
    let response = Command::new("python3")
        .args(["-I", "-B", "tests/oracle.py", &root, name])
        .output()
        .expect("host Python for reference");
    assert!(
        response.status.success(),
        "oracle error {}",
        String::from_utf8_lossy(&response.stderr)
    );
    String::from_utf8(response.stdout).unwrap()
}

fn run(name: &str) {
    let mut io = Fake::default();
    let mut state = Dialogs::default();
    let mut packets = 0;
    let mut cases = 0;
    let mut checks = 0;
    for (index, line) in trace(name).lines().enumerate() {
        let mut fields = line.split(' ');
        let op = fields.next().unwrap();
        let data: Vec<_> = fields.map(unhex).collect();
        let n = |i: usize| data[i].parse::<u64>().unwrap();
        let b = |i: usize| data[i] == "1";
        let equal = |condition: bool| {
            assert!(
                condition,
                "{name} mismatch at oracle line {} ({op})",
                index + 1
            )
        };
        match op {
            "registered" => state.registered(n(0), Mode::parse(&data[1]), &mut io),
            "reset" => state.reset(b(0), &mut io),
            "control" => state.control(n(0), b(1), b(2), &data[3..], &mut io),
            "receive" => {
                packets += 1;
                equal(state.receive(n(0), &data[1], &mut io) == b(2));
            }
            "expire" => state.expire(n(0), &mut io),
            "rekey" => {
                io.port = 5071;
                io.server = "new-agreement";
            }
            "check" => {
                checks += 1;
                equal(io.output.is_empty());
                equal(state.deadline_ms() == data[0].parse().ok());
                equal(state.timeout_ms(n(1), n(2)) == n(3));
            }
            "answer" | "send" | "event" => {
                let (kind, actual) = io
                    .output
                    .pop_front()
                    .unwrap_or_else(|| panic!("missing {op} at {}", index + 1));
                equal(kind == op && actual == data[0]);
            }
            "read" => {
                cases += 1;
                match xml::read(&data[0]) {
                    Ok(xml::Body::Text(value)) => equal(data[1] == "text" && value == data[2]),
                    Ok(xml::Body::Error(code)) => {
                        equal(data[1] == "error" && code.to_string() == data[2])
                    }
                    Err(_) => equal(data[1] == "invalid"),
                }
            }
            "text" | "error" => {
                cases += 1;
                let output = if op == "text" {
                    xml::text(&data[0])
                } else {
                    xml::error(data[0].parse().unwrap())
                };
                equal(output.as_deref().unwrap_or_default() == data[1]);
            }
            _ => panic!("unknown oracle step"),
        }
    }
    assert!(io.output.is_empty() && packets >= 40 && checks >= 65 && cases >= 50);
    eprintln!(
        "{name} matched {packets} SIP packets, {checks} state checkpoints, {cases} XML cases"
    );
}

#[test]
fn sim1_reference() {
    run("a22x-volte");
}

#[test]
fn sim2_reference() {
    run("a22x-volte2");
}
