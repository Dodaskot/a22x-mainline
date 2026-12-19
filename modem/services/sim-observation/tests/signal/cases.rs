// SPDX-License-Identifier: MIT
//! The offline Rust and D18 observers use the same synthetic inputs.
pub const NOW: u64 = 30_000_000_000;
pub const TTL: u64 = 15_000_000_000;
pub const ANCHOR: &str = "8000000,1,2";
pub const EMPTY:&str="version=2 run_ns=8000000 channel=195 boundary=1 card_event=2 cs_event=0 ps_event=0 epoch=1 events=2 status=READY cs=-1 ps=-1 cs_act=-1 ps_act=-1\n";
pub const LTE:&str="version=2 run_ns=8000000 channel=195 boundary=1 card_event=2 cs_event=3 ps_event=4 epoch=1 events=4 status=READY cs=2 ps=2 cs_act=33 ps_act=33\n";
pub const PRE:&str="version=2 run_ns=8000000 channel=195 boundary=1 card_event=4 cs_event=0 ps_event=3 epoch=1 events=4 status=READY cs=-1 ps=2 cs_act=-1 ps_act=33\n";
pub const PS:&str="version=2 run_ns=8000000 channel=195 boundary=1 card_event=2 cs_event=0 ps_event=4 epoch=1 events=4 status=READY cs=-1 ps=2 cs_act=-1 ps_act=33\n";

pub fn lane(gsm: u32, lte: u32, age: u64) -> String {
    format!("lane=0 phase=5 want=0 step=0 fail=0 switches=0 sig2=7/6/{gsm}/{lte}/{age}\n")
}
pub fn report(row: &str, age: u64, quality: u32) -> String {
    let prefix = row.trim_end().replacen("version=2", "version=1", 1);
    let metric = if row.contains("_act=33") {
        "lte_rsrp"
    } else {
        "gsm_asu"
    };
    format!(
        "{prefix} observed_boot_ns={} metric={metric} quality={quality}\n",
        NOW - age
    )
}
pub fn rows() -> Vec<(String, String, String)> {
    let mut list = Vec::new();
    for x in 0..=255 {
        list.push((format!("lte-{x}"), LTE.to_string(), lane(71, x, 14999)));
        list.push((
            format!("gsm-{x}"),
            LTE.replace("_act=33", "_act=1"),
            lane(x, 95, 0),
        ));
    }
    for (name, row, raw) in [
        ("prior-card", PRE.into(), lane(75, 90, 0)),
        ("no-domains", EMPTY.into(), lane(75, 90, 0)),
        ("ps-only", PS.into(), lane(75, 90, 0)),
        (
            "roaming",
            LTE.replace("cs=2 ps=2", "cs=6 ps=6"),
            lane(75, 105, 14),
        ),
        ("bad-act", LTE.replace("act=33", "act=8"), lane(75, 105, 14)),
        (
            "two-acts",
            LTE.replace("cs_act=33", "cs_act=1"),
            lane(75, 105, 14),
        ),
        ("two-states", LTE.replace("cs=2", "cs=6"), lane(75, 105, 14)),
        (
            "no-count",
            LTE.into(),
            lane(75, 90, 0).replace("sig2=7", "sig2=0"),
        ),
        ("expired", LTE.into(), lane(75, 90, 15000)),
        ("empty", LTE.into(), String::new()),
        (
            "duplicate",
            LTE.into(),
            lane(75, 90, 0).replace('\n', " sig2=2/6/19/80/0\n"),
        ),
        ("misplaced", LTE.into(), "sig2=1/6/91/88/1\n".into()),
        (
            "card-absent",
            EMPTY
                .replace("card_event=2", "card_event=1")
                .replace("READY", "CARD_NOT_PRESENT"),
            lane(75, 90, 0),
        ),
        (
            "other-lane",
            LTE.into(),
            lane(75, 100, 0).replace("lane=0", "lane=1"),
        ),
    ] {
        list.push((name.into(), row, raw));
    }
    list
}

pub const CASES: &[&str] = &[
    "latest",
    "same",
    "stronger",
    "recent-zero",
    "expired-zero",
    "ttl-before",
    "ttl-at",
    "ttl-after",
    "stale-fallback",
    "missing-fallback",
    "missing-stale",
    "missing-empty",
    "bad-content",
    "post-read-loss",
    "reported-lost",
    "confirmed-domains",
    "domains-before-start",
    "domains-hidden",
    "domains-fallback",
    "one-domain",
    "old-ps",
    "no-domains",
    "gsm",
    "roaming",
    "no-primary",
    "no-objects",
    "disabled",
    "wrong-line",
    "wrong-bus",
    "owner-lost",
    "radio-off",
    "interrupted",
    "closed",
    "changed-selection",
    "changed-fence",
    "contact-lost",
    "ready-lost",
    "binding-lost",
    "query",
    "dormant",
    "notification-failed",
    "track-only",
    "poll-failed",
    "close-published",
    "close-tracked",
    "stop",
    "stop-disabled",
    "withdraw",
    "withdraw-unpublished",
];
pub struct Case {
    pub name: &'static str,
    pub row: String,
    pub initial: bool,
    pub raw: Option<String>,
    pub lane: Option<String>,
    pub prime: bool,
    pub enabled: bool,
    pub published: bool,
    pub listening: bool,
    pub tracking: bool,
    pub voice: bool,
}
impl Case {
    pub fn new(name: &'static str) -> Self {
        let row = match name {
            "old-ps" => PRE.into(),
            "no-domains" => EMPTY.into(),
            "one-domain" => PS.into(),
            "gsm" => LTE.replace("_act=33", "_act=3"),
            "roaming" => LTE.replace("cs=2 ps=2", "cs=6 ps=6"),
            _ => LTE.into(),
        };
        let initial =
            name.starts_with("domains-") || matches!(name, "confirmed-domains" | "old-ps");
        let raw = match name {
            "missing-fallback" | "missing-stale" | "missing-empty" | "no-primary" => None,
            "bad-content" => Some(report(&row, 1, 49)),
            "stale-fallback" | "ttl-at" | "expired-zero" => Some(report(&row, TTL, 0)),
            "ttl-after" => Some(report(&row, TTL + 1, 75)),
            "ttl-before" => Some(report(&row, TTL - 1, 75)),
            "same" => Some(report(&row, 0, 50)),
            "recent-zero" => Some(report(&row, 0, 0)),
            "gsm" => Some(report(&row, 0, 61)),
            _ => Some(report(&row, 0, 75)),
        };
        let lane = match name {
            "domains-fallback" | "old-ps" | "stale-fallback" | "missing-fallback"
            | "recent-zero" => Some(lane(70, 90, 14999)),
            "missing-stale" => Some(lane(70, 90, 15000)),
            _ => None,
        };
        let published = !matches!(name, "no-objects" | "withdraw-unpublished");
        let prime = published
            && !initial
            && !matches!(
                name,
                "latest"
                    | "recent-zero"
                    | "ttl-before"
                    | "gsm"
                    | "roaming"
                    | "one-domain"
                    | "no-domains"
                    | "reported-lost"
            );
        Self {
            name,
            row,
            initial,
            raw,
            lane,
            prime,
            published,
            enabled: !matches!(name, "disabled" | "stop-disabled" | "track-only"),
            listening: matches!(
                name,
                "track-only" | "poll-failed" | "stop" | "stop-disabled" | "withdraw"
            ),
            tracking: name == "close-tracked",
            voice: name == "close-published",
        }
    }
}
