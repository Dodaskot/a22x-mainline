//! Metadata-only comparison against the independently generated D18 rows.
//! Keep both public results and MM targets visible. A refusal with another
//! error name is a contract difference, as is a different addressed method.
use super::*;
#[path = "cases.rs"]
mod cases;
#[path = "native.rs"]
mod native;
use cases::{schedule, Case};

const REFERENCE: &str = include_str!("d18.tsv");

fn expected(case: Case, reference: &str) -> (&str, &'static str) {
    match (case.method, case.event) {
        (_, "lost" | "lost_error" | "lost-while-reading") => {
            assert_eq!(reference, "Failed");
            ("NotAvailable", "mm-owner")
        }
        (_, "replacement" | "replaced-while-reading") => {
            assert_eq!(
                reference,
                if matches!(case.method, "CreateCall" | "Start") {
                    "Failed"
                } else {
                    "ok"
                }
            );
            ("NotAvailable", "sim-generation")
        }
        (_, "gone") => {
            assert_eq!(
                reference,
                if case.method == "Start" {
                    "Failed"
                } else {
                    "ok"
                }
            );
            ("NotAvailable", "missing-child")
        }
        ("CreateCall", "wrong-direction" | "ended") => {
            assert_eq!(reference, "Failed");
            ("NotAvailable", "outgoing-draft")
        }
        ("Start", "unconfirmed") => {
            assert_eq!(reference, "ok");
            ("NotAvailable", "missing-live-state")
        }
        ("Answer", "not-incoming") => {
            assert_eq!(reference, "Failed");
            ("NotAvailable", "not-incoming")
        }
        ("HangupAll", "many") => {
            assert_eq!(reference, "ok");
            ("NotImplemented", "not-single")
        }
        ("HangupAll", "empty") => {
            assert_eq!(reference, "ok");
            ("ok", "empty-line")
        }
        ("HangupAll", _) => (reference, "one-addressed-call"),
        _ => (reference, "exact"),
    }
}

#[test]
fn d18_and_native_voice_on_both_slots() {
    assert_eq!(action_limit(), Duration::from_secs(120));
    let rows = schedule();
    assert_eq!(rows.len(), REFERENCE.lines().count());
    let mut totals = [[0usize; 3]; 2];
    let mut deviations = Vec::new();
    for (case, line) in rows.into_iter().zip(REFERENCE.lines()) {
        let pair = line
            .strip_prefix(&case.prefix())
            .and_then(|s| s.strip_prefix('\t'))
            .expect("schedule mismatch");
        let mut fields = pair.split('\t');
        let limit = fields.next().unwrap().parse::<u64>().unwrap();
        let target = fields.next().unwrap();
        let status = fields.next().unwrap();
        assert!(fields.next().is_none());
        assert_eq!(limit, if target == "-" { 0 } else { 120_000 });
        let (want, reason) = expected(case, status);
        let want_target = if case.method == "HangupAll" {
            assert_eq!(target, "HangupAll");
            match case.event {
                "empty" | "many" => "-",
                _ => "Hangup",
            }
        } else {
            target
        };
        let want_limit = if want_target == "-" { 0 } else { limit };
        let (actual_limit, actual_target, actual) = native::run(case);
        let record = format!(
            "{}\t{limit}\t{actual_limit}\t{target}\t{actual_target}\t{status}\t{actual}\t{reason}",
            case.prefix()
        );
        println!("{record}");
        if (want_limit, want_target, want)
            != (actual_limit, actual_target.as_str(), actual.as_str())
        {
            deviations.push(record);
        } else {
            let column = if status != actual {
                2
            } else if target != actual_target {
                1
            } else {
                0
            };
            assert_eq!(reason == "exact", column == 0);
            totals[usize::from(case.slot - 1)][column] += 1;
        }
    }
    assert!(
        deviations.is_empty(),
        "unexpected voice differences\n{}",
        deviations.join("\n")
    );
    // Per SIM: exact, same public result with narrower target, differing public result.
    assert_eq!(totals, [[29, 7, 26]; 2]);
    println!("D18_OWNER voice rows=124 exact=58 target_only=14 result_changed=52");
}
