//! Standalone test peer for response.rs. The parent supplies two private
//! pipes. The marker directory is unused. There is no transport or CP.
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};

fn main() {
    let args: Vec<_> = std::env::args().collect();
    let value = |key| &args[args.iter().position(|v| v == key).unwrap() + 1];
    let id = format!("{} {}", value("--slot"), value("--generation"));
    let fd = |key| format!("/proc/self/fd/{}", value(key));
    let events = File::open(fd("--events-fd")).unwrap();
    let mut actions = OpenOptions::new()
        .write(true)
        .open(fd("--actions-fd"))
        .unwrap();
    let addresses = "2001:db8::1 2001:db8::2 -";
    writeln!(actions, "{id} ready 1").unwrap();
    writeln!(
        actions,
        "{id} exchange 1 initial 7200 {} {addresses}",
        u64::MAX
    )
    .unwrap();
    let mut lines = BufReader::new(events).lines();
    let mut next = || lines.next().unwrap().unwrap();
    assert!(next().starts_with(&format!("{id} complete 1 grant 60 2001:db8::2 ")));
    writeln!(
        actions,
        "{id} exchange 2 withdraw 0 {} {addresses}",
        u64::MAX
    )
    .unwrap();
    assert_eq!(next(), format!("{id} complete 2 withdrawn"));
    // A benign private action proves that the peer read both completions.
    writeln!(actions, "{id} alarm-unavailable").unwrap();
    let mut quit = String::new();
    std::io::stdin().read_line(&mut quit).unwrap();
}
