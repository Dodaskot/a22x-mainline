// SPDX-License-Identifier: GPL-2.0-or-later
//! Shared *inputs* to two independent implementations.
pub const START: u64 = 100;
pub const STEP: u64 = 60_000_000;
pub const END: u64 = START + 4_000_000_000;
pub const ALIVE: [&str; 11] = [
    "ok", "closed", "contact", "owner", "last", "objects", "radio", "fresh", "changed", "locked",
    "newer",
];
pub const STAGES: [&str; 10] = [
    "enabled", "disabled", "pending", "lost", "stale", "bad", "expired", "radio", "owner", "moved",
];
pub const NOTES: [&str; 10] = [
    "",
    "badfs_total=9",
    "  fs_total=1234\n",
    "fs_total=01",
    "fs_total=1 fs_total=1",
    "fs_total=-2",
    "fs_total=012345678901234567890",
    "fs_total=99999999999999999999",
    "fs_total=72a",
    "\tfs_total=0\t",
];

pub fn line(op: u8, issued: u64, pending: bool, enabled: bool) -> String {
    let (phase, observed, en, reg, act, fence) = if pending {
        (1, 0, -1, -1, -1, 0)
    } else {
        match op {
            1 => (2, issued + 1, i32::from(enabled), -1, -1, 0),
            2 | 3 => (2, issued + 1, -1, 2, 33, 0),
            _ => (2, issued + 1, -1, -1, -1, 1),
        }
    };
    format!("version=1 channel=195 run_ns=9 epoch=1 card_event=1 issued={issued} op={op} phase={phase} observed={observed} enabled={en} reg={reg} act={act} fenced={fence}\n")
}

pub fn replies(mut test: impl FnMut(&str, u8, u64, &[u8])) {
    let mut count = 0;
    for op in 1..=5 {
        for pending in [false, true] {
            let raw = line(op, START, pending, false);
            let mut probe = |now, bytes: &[u8]| {
                count += 1;
                test(&format!("receipt.{count:04}"), op, now, bytes)
            };
            for now in [START - 1, START, START + 1, END - 1, END, END + 1] {
                probe(now, raw.as_bytes())
            }
            let mut row: Vec<_> = raw.trim_end().split(' ').collect();
            for old in row.iter().copied() {
                let key = old.split_once('=').unwrap().0;
                for value in [
                    "-2",
                    "-1",
                    "0",
                    "00",
                    "1",
                    "2",
                    "3",
                    "4",
                    "5",
                    "9",
                    "99",
                    "100",
                    "101",
                    "102",
                    "195",
                    "255",
                    "256",
                    "257",
                    "+1",
                    "",
                    "99999999999999999999",
                    "184467440737095516160",
                ] {
                    let token = format!("{key}={value}");
                    if token != old {
                        let sample = raw.replacen(old, &token, 1);
                        assert_ne!(sample, raw);
                        probe(START + 1, sample.as_bytes());
                    }
                }
            }
            row.swap(0, 1);
            probe(START + 1, format!("{}\n", row.join(" ")).as_bytes());
            for bytes in [
                raw.trim_end().as_bytes(),
                b"",
                b"\n",
                b"\xff\n",
                &vec![b'a'; 513],
                raw.replace(" ", "  ").as_bytes(),
                format!("{raw}\n").as_bytes(),
                raw.replace('\n', " phase=2\n").as_bytes(),
                raw.replace("channel=195 ", "").as_bytes(),
                raw.replace("channel=195", "channel195").as_bytes(),
            ] {
                probe(START + 1, bytes)
            }
        }
    }
}

pub fn nodes(mut test: impl FnMut(&str, bool, u32, u32)) {
    let mut n = 0;
    for request in [false, true] {
        for mode in [
            0o100400, 0o100200, 0o100600, 0o100220, 0o100404, 0o104200, 0o040400, 0o120200,
            0o020200, 0o010400, 0o100000,
        ] {
            for uid in [0, 1] {
                n += 1;
                test(&format!("open.{n:02}"), request, mode, uid)
            }
        }
    }
}
