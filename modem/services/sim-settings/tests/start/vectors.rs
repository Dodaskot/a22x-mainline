// SPDX-License-Identifier: GPL-2.0-or-later
//! Shared immutable wire inputs to independent D18 and native runners.
pub const BEGIN: u64 = 30_000_000_000;
pub const PERIOD: u64 = 60_000_000;
pub const KEY: &str = "8000000,1,2";
pub const BASE:&str="version=2 run_ns=8000000 channel=195 boundary=1 card_event=2 cs_event=0 ps_event=0 epoch=1 events=2 status=READY cs=-1 ps=-1 cs_act=-1 ps_act=-1\n";
pub const NEXT:&str="version=2 run_ns=8000000 channel=195 boundary=3 card_event=4 cs_event=0 ps_event=0 epoch=2 events=4 status=READY cs=-1 ps=-1 cs_act=-1 ps_act=-1\n";
pub const PS:&str="version=2 run_ns=8000000 channel=195 boundary=1 card_event=2 cs_event=0 ps_event=3 epoch=1 events=3 status=READY cs=-1 ps=2 cs_act=-1 ps_act=33\n";
pub const CS:&str="version=2 run_ns=8000000 channel=195 boundary=1 card_event=2 cs_event=3 ps_event=0 epoch=1 events=3 status=READY cs=1 ps=-1 cs_act=255 ps_act=-1\n";

#[derive(Clone, Copy)]
pub struct Case {
    pub name: &'static str,
    pub stage: u8,
}
pub fn cases() -> Vec<Case> {
    let mut list = Vec::new();
    for name in [
        "idle-off",
        "idle-on",
        "registered",
        "not-idle",
        "existing-cs",
        "existing-ps",
        "bad-enabled",
        "after-success",
    ] {
        list.push(Case { name, stage: 1 });
    }
    for name in [
        "pending",
        "timeout",
        "busy",
        "short",
        "fenced",
        "bad-issued",
        "wrong-channel",
        "stale-card",
        "new-ps",
        "fenced-pending",
        "after-closed",
    ] {
        for stage in [3, 2, 1] {
            list.push(Case { name, stage });
        }
    }
    list
}
impl Case {
    pub fn row(self) -> &'static str {
        match self.name {
            "existing-ps" => PS,
            "existing-cs" => CS,
            _ => BASE,
        }
    }
    pub fn update(self, op: u8) -> Option<&'static str> {
        match (self.name, self.stage == op) {
            ("stale-card", true) => Some(NEXT),
            ("new-ps", true) => Some(PS),
            _ => None,
        }
    }
    pub fn event(self, op: u8) -> &'static str {
        if op == self.stage {
            self.name
        } else {
            ""
        }
    }
    pub fn interval(self, op: u8) -> u64 {
        if self.event(op) == "timeout" {
            4_000_000_000
        } else {
            PERIOD
        }
    }
    pub fn reply(self, op: u8, stamp: u64, attempt: u8) -> String {
        let event = self.event(op);
        let pending = attempt == 0 && matches!(event, "pending" | "fenced-pending");
        let (phase, observed, en, reg, act) = if pending {
            (1, 0, -1, -1, -1)
        } else {
            let (en, reg, act) = match (op, self.name) {
                (1, "bad-enabled") => (2, -1, -1),
                (1, "idle-on") => (1, -1, -1),
                (1, _) => (0, -1, -1),
                (3, "registered" | "existing-ps") => (-1, 2, 33),
                (2, "not-idle") => (-1, 1, 33),
                _ => (-1, 1, 255),
            };
            (2, stamp + 2_000_000, en, reg, act)
        };
        let issued = if event == "bad-issued" {
            stamp - 1
        } else {
            stamp
        };
        let channel = if event == "wrong-channel" { 193 } else { 195 };
        let fenced = u8::from(
            event == "fenced" || event == "after-closed" || (event == "fenced-pending" && pending),
        );
        format!("version=1 channel={channel} run_ns=8000000 epoch=1 card_event=2 issued={issued} op={op} phase={phase} observed={observed} enabled={en} reg={reg} act={act} fenced={fenced}\n")
    }
}
pub fn packet(bytes: &[u8]) -> (u8, u64) {
    assert_eq!(bytes.len(), 56);
    let words = bytes
        .as_chunks::<8>()
        .0
        .iter()
        .copied()
        .map(u64::from_le_bytes)
        .collect::<Vec<_>>();
    assert_eq!(words[0..4], [1, 8_000_000, 1, 2]);
    assert_eq!(words[6], 0);
    assert!((1..=3).contains(&words[5]));
    (words[5] as u8, words[4])
}
