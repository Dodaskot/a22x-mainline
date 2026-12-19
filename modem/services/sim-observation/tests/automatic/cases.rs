// SPDX-License-Identifier: MIT
//! Shared, entirely synthetic input vectors for the two passive implementations.
pub const KEY: &str = "8000000,1,2";
pub const FLAG: &str = "one:8000000,1,2";
pub const START: u64 = 30_000_000_000;
pub const CLEAR:&str="version=2 run_ns=8000000 channel=195 boundary=1 card_event=2 cs_event=0 ps_event=0 epoch=1 events=2 status=READY cs=-1 ps=-1 cs_act=-1 ps_act=-1\n";
pub const OLD_PS:&str="version=2 run_ns=8000000 channel=195 boundary=1 card_event=2 cs_event=0 ps_event=3 epoch=1 events=3 status=READY cs=-1 ps=1 cs_act=-1 ps_act=255\n";
pub const OLD_CS:&str="version=2 run_ns=8000000 channel=195 boundary=1 card_event=2 cs_event=3 ps_event=0 epoch=1 events=3 status=READY cs=1 ps=-1 cs_act=255 ps_act=-1\n";
pub const LTE:&str="version=2 run_ns=8000000 channel=195 boundary=1 card_event=2 cs_event=3 ps_event=4 epoch=1 events=4 status=READY cs=2 ps=2 cs_act=33 ps_act=33\n";
pub type Launch = (
    &'static str,
    &'static str,
    Option<&'static str>,
    Option<&'static str>,
);
pub const STARTS: &[Launch] = &[
    ("disabled", KEY, None, None),
    ("signal", KEY, Some("1"), None),
    ("voice", KEY, None, Some(FLAG)),
    ("both", KEY, Some("1"), Some(FLAG)),
    ("wrong-selector", KEY, Some("0"), Some("one:8000000,1,3")),
    ("wrong-flag", KEY, Some("true"), Some("1")),
    ("whitespace", KEY, Some("1 "), Some("one:8000000,1,2 ")),
    ("empty", "", Some("1"), Some("one:")),
    ("zero", "0,1,2", None, Some("one:0,1,2")),
    (
        "noncanonical",
        "08000000,1,2",
        None,
        Some("one:08000000,1,2"),
    ),
    (
        "max",
        "18446744073709551615,1,2",
        None,
        Some("one:18446744073709551615,1,2"),
    ),
    (
        "upper-bound",
        "18446744073709551614,1,2",
        None,
        Some("one:18446744073709551614,1,2"),
    ),
];
pub type Reading = (u8, u8);
pub const IDLE: Reading = (1, 255);
pub const HOME: Reading = (2, 33);
pub const ROAM: Reading = (6, 33);
#[derive(Clone, Copy)]
pub struct Case {
    pub name: &'static str,
    pub row: &'static str,
    pub ps: Reading,
    pub cs: Reading,
    pub facility: bool,
    pub lost: u8,
    pub voice: Option<u8>,
}
pub fn cases() -> Vec<Case> {
    let base = Case {
        name: "idle-off",
        row: CLEAR,
        ps: IDLE,
        cs: IDLE,
        facility: false,
        lost: 0,
        voice: None,
    };
    vec![
        base,
        Case {
            name: "idle-on",
            facility: true,
            ..base
        },
        Case {
            name: "existing-ps",
            row: OLD_PS,
            ..base
        },
        Case {
            name: "existing-cs",
            row: OLD_CS,
            facility: true,
            ..base
        },
        Case {
            name: "ps-only",
            ps: HOME,
            ..base
        },
        Case {
            name: "cs-only",
            cs: HOME,
            facility: true,
            ..base
        },
        Case {
            name: "conflict",
            ps: HOME,
            cs: ROAM,
            ..base
        },
        Case {
            name: "roaming",
            ps: ROAM,
            cs: ROAM,
            ..base
        },
        Case {
            name: "not-idle",
            ps: (3, 255),
            cs: (4, 255),
            ..base
        },
        Case {
            name: "different-access",
            ps: (1, 33),
            ..base
        },
        Case {
            name: "matching",
            row: LTE,
            ps: HOME,
            cs: HOME,
            facility: true,
            ..base
        },
        Case {
            name: "voice-empty",
            ps: HOME,
            cs: HOME,
            voice: Some(0),
            ..base
        },
        Case {
            name: "voice-published",
            ps: HOME,
            cs: HOME,
            voice: Some(1),
            facility: true,
            ..base
        },
        Case {
            name: "no-ps",
            lost: 3,
            ..base
        },
        Case {
            name: "no-cs",
            lost: 2,
            ..base
        },
        Case {
            name: "no-setting",
            lost: 1,
            ..base
        },
    ]
}
