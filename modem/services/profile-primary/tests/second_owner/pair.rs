//! Compare the two projections for D18 from a locked, isolated test package.
//!
//! The three columns of expected.tsv are case id, original Python observations
//! and Rust observations. Generate the reference with the host's CPython 3.14
//! and rustc --edition 2021 oracle.rs -o "$TMPDIR/oracle". Supply the unchanged
//! a22x-modemd.py path and line offset 0 for 17a5639, 59 for 57038bc. Keep
//! the resulting TSV and per-method stderr counts. Run cargo test --offline
//! --locked --lib -- --nocapture on each architecture and compare TRACE rows.
//!
//! The reducer does not implement the owner's external radio, receiver or
//! file operations. A synthetic callback never issues transport. In particular
//! a request to assess an observation is not a request to emit a command.
//! Timers, repeated callbacks and rejected operations retain their own rows.
#![cfg(test)]
#![forbid(unsafe_code)]

mod cases;
mod profiles;
mod radio;

use cases::{cases, compare, Case, Row};

fn observe(c: Case) -> Row {
    match c {
        Case::Poll(read, change) => profiles::poll(read, change),
        Case::Enable(g) => profiles::enable(g),
        Case::Flight(e) => radio::changed(e),
        Case::Follow(f) => radio::follow(f),
    }
}

#[test]
fn owner_trace() {
    let rows = cases();
    assert_eq!(rows.len(), 94);
    let mut reference = include_str!("expected.tsv").lines();
    let mut matched = [0; 4];
    for case in rows {
        let row = observe(case);
        let group = match case {
            Case::Poll(..) => 0,
            Case::Enable(_) => 1,
            Case::Flight(_) => 2,
            Case::Follow(_) => 3,
        };
        matched[group] += usize::from(compare(case, &row, reference.next().unwrap(), false));
        print!("TRACE\t{}", row.tsv(case));
    }
    assert!(reference.next().is_none());
    assert_eq!(matched, [29, 16, 0, 10]);
}
