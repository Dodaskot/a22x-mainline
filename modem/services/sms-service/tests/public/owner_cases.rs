//! Shared synthetic input names. Only public decisions are printed.
pub const SAMPLES: [&[u8]; 6] = [
    b"",
    b"7 4 040102\n",
    b"2 0 040102\n9 1 040102\n",
    b"8 4 040102",
    b"1 0 040102\n1 0 040102\n",
    b"4294967295 3 040102\n",
];
pub const CURSORS: [Option<u32>; 6] = [None, Some(0), Some(1), Some(7), Some(11), Some(u32::MAX)];

pub fn cases(mut run: impl FnMut(&str, &str) -> String) {
    let mut visit = |method: &str, sample: &str| {
        let answer = run(method, sample);
        assert!(!answer.contains(['\n', '\t']));
        println!("{method}\t{sample}\t{answer}");
    };
    for name in [
        "_SmsCapture.__repr__",
        "_SmsUnit.__repr__",
        "_SmsTransfer.__repr__",
    ] {
        visit(name, "redacted");
    }
    for low in [0, 1, 7] {
        for n in [0, 1, 6, 7, 8, u32::MAX as u64, u64::MAX - 1, u64::MAX] {
            visit("_sms_uint", &format!("{n}:{low}"));
        }
    }
    for kind in ["local", "settings", "auto", "other"] {
        visit("_sms_settings", kind);
        for case in [
            "anchor",
            "spent",
            "unspent",
            "run",
            "epoch",
            "boundary",
            "first",
            "closed",
            "contact",
            "ready",
            "malformed",
            "zero",
            "sentinel",
        ] {
            visit("_sms_selected", &format!("{kind}:{case}"));
        }
    }
    for case in [
        "local",
        "settings",
        "auto-direct",
        "other",
        "auto",
        "daemon",
        "flight",
        "asleep",
        "line-class",
        "line-type",
        "bus",
        "contact",
        "closed",
        "interrupted",
        "dormant",
        "no-card",
        "no-probe",
        "no-objects",
        "ready",
        "candidate",
        "fence",
        "witness",
        "regression",
    ] {
        visit("_sms_line", case);
    }
    for case in [
        "ok",
        "auto",
        "local",
        "no-line",
        "per-sim",
        "missing-begin",
        "missing-shutdown",
        "busy",
        "pair",
        "generation",
        "query",
        "no-name",
        "no-bus",
        "bus-closed",
        "begin-error",
        "attach-false",
        "attach-error",
        "foreign",
        "stopped",
        "refresh-error",
    ] {
        visit("Modemd.attach_secondary_store", case);
    }
    for lane in 0..2 {
        for cursor in 0..CURSORS.len() {
            for input in 0..SAMPLES.len() {
                visit("Modemd.sms_floor", &format!("{lane}:{cursor}:{input}"));
            }
        }
    }
}

pub fn floor_input(key: &str) -> (usize, Option<u32>, &'static [u8]) {
    let mut numbers = key.split(':').map(|x| x.parse::<usize>().unwrap());
    (
        numbers.next().unwrap(),
        CURSORS[numbers.next().unwrap()],
        SAMPLES[numbers.next().unwrap()],
    )
}
