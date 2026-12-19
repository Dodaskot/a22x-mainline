//! Offline probe for tests/differential.py. All inputs are synthetic.
use a22x_signal_core::{from_lane, primary, secondary, Evidence, Quality};
use a22x_telephony::{
    registration::Snapshot,
    subscription::{LineState, Slot},
};
use std::io::{self, BufRead, Write};

fn decode(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|n| u8::from_str_radix(&hex[n..n + 2], 16).unwrap())
        .collect()
}

fn run(line: &str) -> Quality {
    let args: Vec<_> = line.split('\t').collect();
    let state = match args[1] {
        "home" => LineState::Home,
        "roaming" => LineState::Roaming,
        "searching" => LineState::Searching,
        _ => panic!("test state"),
    };
    if args[0] == "primary" {
        let optional = |value: &str| (value != "-").then(|| value.parse::<i32>().unwrap());
        return primary(Slot::One, state, optional(args[2]), optional(args[3]));
    }
    let Ok(before) = Snapshot::parse(&decode(args[2])) else {
        return Quality::UNKNOWN;
    };
    let evidence = Evidence {
        slot: Slot::Two,
        state,
        confirmed: before.key(),
        before,
        after: before,
    };
    let text = decode(args[3]);
    let time = args[4].parse().unwrap();
    match args[0] {
        "secondary" => secondary(&evidence, &text, time),
        "lane" => from_lane(&evidence, &text, time, args[5].parse().unwrap()),
        _ => panic!("test operation"),
    }
}

fn main() -> io::Result<()> {
    let mut out = io::BufWriter::new(io::stdout().lock());
    for line in io::stdin().lock().lines() {
        let value = run(&line?);
        writeln!(out, "{} {}", value.percent, value.recent)?;
    }
    out.flush()
}
