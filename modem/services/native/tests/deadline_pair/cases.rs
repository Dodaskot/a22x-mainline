//! Shared synthetic schedule. No identifiers, user text or paths in the rows.
#[derive(Clone, Copy, Debug)]
pub(super) struct Case {
    pub slot: u8,
    pub method: &'static str,
    pub event: &'static str,
    pub ms: u64,
}

impl Case {
    pub fn held(self) -> bool {
        self.event.starts_with("original")
    }

    pub fn lost(self) -> bool {
        self.event.ends_with("lost") || self.event.ends_with("lost_error")
    }

    pub fn rejected(self) -> bool {
        self.event.ends_with("reject") || self.event.ends_with("lost_error")
    }

    pub fn prefix(self) -> String {
        format!(
            "{}\t{}\t{}\t{}",
            self.slot, self.method, self.event, self.ms
        )
    }
}

pub(super) fn schedule() -> Vec<Case> {
    let mut cases = Vec::new();
    for slot in 1..=2 {
        let mut add = |method, event, ms| {
            cases.push(Case {
                slot,
                method,
                event,
                ms,
            })
        };
        for op in ["Create", "Cancel"] {
            for ms in [2_001, 119_999, 120_000, 120_001] {
                add(op, "return", ms);
            }
            for event in ["reject", "lost", "lost_error"] {
                add(op, event, 119_999);
            }
        }
        // The outstanding Initiate fails just before the Cancel result.
        // A pending error, the cancellation and the client have distinct IDs.
        for event in ["original", "original_reject", "original_lost_error"] {
            add("Cancel", event, 119_999);
        }
        add("Cancel", "original", 120_000);
        for op in ["Initiate", "Send"] {
            for ms in [31_001, 119_999] {
                add(op, "return", ms);
            }
            add(op, "reject", 119_999);
        }
        add("Initiate", "return", 120_000);
        add("Initiate", "return", 120_001);
    }
    cases
}
