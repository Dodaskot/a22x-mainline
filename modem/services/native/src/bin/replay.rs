//! A bounded test-stream reader. Input is a monotonic timestamp, one space,
//! and a complete v2 sample. Output carries no payload or subscriber data.
#![forbid(unsafe_code)]
use a22x_telephony::registration::{BadRecord, Observer, Registration, MAX_RECORD};
use std::io::{self, BufRead, Read, Write};

fn record(obs: &mut Observer, row: &[u8]) -> Result<Registration, BadRecord> {
    let i = row
        .iter()
        .position(|b| *b == b' ')
        .ok_or(BadRecord::Format)?;
    let ns = std::str::from_utf8(&row[..i]).map_err(|_| BadRecord::Format)?;
    if ns.len() > 20 || !ns.bytes().all(|b| b.is_ascii_digit()) {
        return Err(BadRecord::Format);
    }
    obs.observe(ns.parse().map_err(|_| BadRecord::Range)?, &row[i + 1..])
}

fn main() -> io::Result<()> {
    let mut obs = Observer::default();
    let mut input = io::stdin().lock();
    let mut output = io::BufWriter::new(io::stdout().lock());
    let mut row = Vec::with_capacity(MAX_RECORD + 22);
    loop {
        row.clear();
        let size = (&mut input)
            .take((MAX_RECORD + 22) as u64)
            .read_until(b'\n', &mut row)?;
        if size == 0 {
            break;
        }
        if size > MAX_RECORD + 21 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "oversize replay row",
            ));
        }
        if row == b"reset\n" {
            obs = Observer::default();
            continue;
        }
        let response = match record(&mut obs, &row) {
            Ok(Registration::Wait) => "wait",
            Ok(Registration::Packet) => "ps",
            Ok(Registration::Circuit) => "cs",
            Err(BadRecord::Regression) => "regression",
            Err(BadRecord::Clock) => "clock",
            Err(_) => {
                obs.interrupt();
                "invalid"
            }
        };
        writeln!(output, "{response}")?;
    }
    output.flush()
}
