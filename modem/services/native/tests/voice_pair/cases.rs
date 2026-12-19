//! Both runners consume the same synthetic schedule. No identifiers,
//! phone numbers, request data or environment paths appear in the output.
#[derive(Clone, Copy, Debug)]
pub(super) struct Case {
    pub slot: u8,
    pub method: &'static str,
    pub event: &'static str,
    pub ms: u64,
}

impl Case {
    pub fn prefix(self) -> String {
        format!(
            "{}\t{}\t{}\t{}",
            self.slot, self.method, self.event, self.ms
        )
    }

    pub fn initial(self) -> i32 {
        match (self.method, self.event) {
            ("CreateCall", "live") => 1,
            ("CreateCall", "active") | ("Answer", "not-incoming") => 4,
            ("CreateCall", "wrong-direction") => 3,
            ("CreateCall", "ended") => 7,
            ("CreateCall" | "Start", _) => 0,
            ("Answer", _) => 3,
            ("GetProperties", "dialing") => 1,
            ("GetProperties", "alerting") => 2,
            ("GetProperties", "incoming") => 3,
            ("GetProperties", "held") => 5,
            ("GetProperties", "waiting") => 6,
            _ => 4,
        }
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
        for operation in ["CreateCall", "Start", "Answer", "Hangup", "HangupAll"] {
            for ms in [2_001, 119_999, 120_000, 120_001] {
                add(operation, "return", ms);
            }
            for event in ["reject", "lost", "lost_error", "replacement"] {
                add(operation, event, 119_999);
            }
        }
        for event in [
            "live",
            "active",
            "wrong-direction",
            "ended",
            "lost-while-reading",
            "replaced-while-reading",
        ] {
            add("CreateCall", event, 2_001);
        }
        for op in ["Start", "Answer", "Hangup", "HangupAll"] {
            add(op, "gone", 2_001);
        }
        add("Start", "unconfirmed", 2_001);
        add("Answer", "not-incoming", 0);
        for op in ["Hangup", "HangupAll"] {
            add(op, "ended", 2_001);
        }
        for event in ["empty", "many"] {
            add("HangupAll", event, 2_001);
        }
        for event in [
            "dialing", "alerting", "incoming", "active", "held", "waiting",
        ] {
            add("GetProperties", event, 0);
        }
    }
    assert_eq!(cases.len(), 124);
    cases
}
