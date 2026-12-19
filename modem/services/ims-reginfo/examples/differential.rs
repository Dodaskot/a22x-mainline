//! Test-only probe for tests/differential.py. Inputs are synthetic hex strings.
//! Return only closed diagnostic values and counts, never peer identifiers.
use ims_reginfo::{uri_key, xml, BindingDetail, BindingEvent, RegInfo};
use std::io::{self, BufRead, Write};

fn bytes(encoded: &str) -> Vec<u8> {
    (0..encoded.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&encoded[i..i + 2], 16).unwrap())
        .collect()
}

fn text(encoded: &str) -> String {
    String::from_utf8(bytes(encoded)).unwrap()
}

fn main() -> io::Result<()> {
    let mut out = io::BufWriter::new(io::stdout().lock());
    let mut dialog = None;
    for line in io::stdin().lock().lines() {
        let line = line?;
        let mut args = line.split('\t');
        match args.next().unwrap() {
            "key" => {
                let left = uri_key(&text(args.next().unwrap()));
                let right = uri_key(&text(args.next().unwrap()));
                writeln!(
                    out,
                    "{} {} {}",
                    left.is_some(),
                    right.is_some(),
                    left == right
                )?;
            }
            "xml" => {
                writeln!(
                    out,
                    "{}",
                    xml::parse(&text(args.next().unwrap()), |_| {}).is_ok()
                )?;
            }
            "new" => {
                dialog =
                    RegInfo::new(&text(args.next().unwrap()), &text(args.next().unwrap())).ok();
                writeln!(out, "{}", dialog.is_some())?;
            }
            "apply" => {
                let state = dialog.as_mut().unwrap();
                let result = state.apply(bytes(args.next().unwrap()));
                writeln!(
                    out,
                    "{}\t{}\t{}\t{}\t{}\t{}\t{}",
                    result,
                    state
                        .version()
                        .map_or_else(|| "-".into(), |v| v.to_string()),
                    state.synced(),
                    state.active_count(),
                    state.binding_event().map_or("-", BindingEvent::as_str),
                    state.detail().map_or("-", BindingDetail::as_str),
                    state.profile().unwrap_or("-")
                )?;
            }
            _ => panic!("unexpected test operation"),
        }
    }
    out.flush()
}
