//! Strict, ordered comparison with the host's metadata-only D18 transcript.
//! Run on every owner test build. The replay gate has a shorter deadline.
use super::cases::{schedule, Case};
use std::time::Duration;

pub(super) fn check(
    methods: &[&str],
    run: impl Fn(Case, Duration) -> (&'static str, &'static str),
) {
    let rows = include_str!("d18.tsv");
    let schedule = schedule();
    assert_eq!(schedule.len(), 52);
    assert_eq!(
        rows.lines().count(),
        schedule.len(),
        "incomplete D18 transcript"
    );
    let mut exact = 0;
    let mut changed = 0;
    let mut differences = Vec::new();
    for (case, line) in schedule.into_iter().zip(rows.lines()) {
        let fields = line
            .strip_prefix(&case.prefix())
            .and_then(|s| s.strip_prefix('\t'))
            .expect("wrong D18 schedule or order");
        let mut fields = fields.split('\t');
        let limit = fields.next().unwrap().parse::<u64>().unwrap();
        let native_window = Duration::from_millis(limit);
        assert_eq!(limit, 120_000);
        assert_eq!(super::action_limit(), native_window, "requires ofono-owner");
        let result = fields.next().unwrap();
        let original = fields.next().unwrap();
        assert!(fields.next().is_none());
        assert!(matches!(
            result,
            "ok" | "sent" | "failed" | "Timedout" | "Failed"
        ));
        assert!(matches!(
            original,
            "-" | "ok" | "Timedout" | "Failed" | "Terminated"
        ));
        assert_eq!(case.held(), original != "-");
        if !methods.contains(&case.method) {
            continue;
        }
        let (actual, prior) = run(case, native_window);
        // Existing owner_mm_pair and owner_generation contracts: a stale
        // binding is unavailable. A confirmed Cancel or withdrawn binding
        // terminates the earlier USSD invocation (its own client/serial).
        // Preserve the D18 verdicts in the log and assert both sides. A
        // timeout or an ordinary MM failure must still match exactly.
        let want = match (case.method, case.event, case.ms) {
            ("Create" | "Cancel", "lost" | "lost_error", 119_999) => {
                assert_eq!((result, original), ("Failed", "-"));
                ("NotAvailable", "-")
            }
            ("Cancel", "original_lost_error", 119_999) => {
                assert_eq!((result, original), ("Failed", "Failed"));
                ("NotAvailable", "Terminated")
            }
            ("Cancel", "original", 119_999) => {
                assert_eq!((result, original), ("ok", "Failed"));
                ("ok", "Terminated")
            }
            _ => (result, original),
        };
        // Compare both raw statuses. If the owner changed, a different
        // refusal is still a difference. Finish every row before failing.
        let row = format!(
            "{}\t{limit}\t{result}\t{actual}\t{original}\t{prior}",
            case.prefix()
        );
        println!("{row}");
        if want != (actual, prior) {
            differences.push(format!("{row}\towner_changed={}", case.lost()));
        } else if want == (result, original) {
            exact += 1;
        } else {
            changed += 1;
        }
    }
    assert!(
        differences.is_empty(),
        "unexpected D18 or native contract differences\n{}",
        differences.join("\n")
    );
    let counts = match methods {
        ["Create", "Cancel"] => (24, 12),
        ["Initiate"] => (10, 0),
        ["Send"] => (6, 0),
        _ => panic!("missing method group"),
    };
    assert_eq!((exact, changed), counts);
    println!("D18_OWNER {methods:?} exact={exact} contract={changed}");
}
