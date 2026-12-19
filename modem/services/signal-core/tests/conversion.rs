use a22x_signal_core::{
    from_lane, primary, secondary, Evidence, Quality, MAX_LANE, TTL_MS, TTL_NS,
};
use a22x_telephony::{
    registration::Snapshot,
    subscription::{LineState, Slot},
};

const V2: &str = "version=2 run_ns=100 channel=195 boundary=2 card_event=3 cs_event=4 ps_event=5 epoch=1 events=5 status=READY cs=2 ps=2 cs_act=33 ps_act=33\n";
const LANE: &[u8] = b"lane=1 sig1=2/6/52/80/0 sig2=1/6/93/105/1 tail=0\n";

fn evidence(text: &str) -> Evidence {
    let before = Snapshot::parse(text.as_bytes()).unwrap();
    Evidence {
        slot: Slot::Two,
        state: LineState::Home,
        confirmed: before.key(),
        before,
        after: before,
    }
}

fn record(text: &str, observed: u64, metric: &str, quality: u32) -> String {
    format!(
        "{} observed_boot_ns={observed} metric={metric} quality={quality}\n",
        text.trim_end().replacen("version=2", "version=1", 1)
    )
}

fn gsm() -> String {
    V2.replace("act=33", "act=2")
}

#[test]
fn primary_needs_its_own_registered_source_and_a_measurement() {
    for state in [LineState::Home, LineState::Roaming] {
        let q = |rsrp, nr| primary(Slot::One, state, rsrp, nr).as_tuple();
        assert_eq!(q(None, None), (0, false));
        assert_eq!(q(None, Some(-90)), (0, false));
        assert_eq!(q(Some(0), None), (0, false));
        assert_eq!(q(Some(0), Some(-81)), (97, true));
        assert_eq!(q(Some(-119), Some(-120)), (2, true));
        assert_eq!(q(Some(-121), Some(-111)), (22, true));
        assert_eq!(q(Some(i32::MIN), None), (0, true));
        assert_eq!(q(Some(-80), None), (100, true));
        assert_eq!(q(Some(-1), Some(i32::MAX)), (100, true));
        assert_eq!(
            primary(Slot::Two, state, Some(-90), Some(-85)),
            Quality::UNKNOWN
        );
    }
    for state in [
        LineState::Absent,
        LineState::Pin,
        LineState::Puk,
        LineState::Searching,
        LineState::Offline,
    ] {
        assert_eq!(primary(Slot::One, state, Some(-90), None), Quality::UNKNOWN);
    }
}

#[test]
fn direct_record_expires_at_exactly_fifteen_seconds() {
    let e = evidence(V2);
    let valid = record(V2, 100, "lte_rsrp", 0);
    let q = |now| secondary(&e, valid.as_bytes(), now).as_tuple();
    assert_eq!(q(100), (0, true));
    assert_eq!(q(99), (0, false));
    assert_eq!(q(100 + TTL_NS - 1), (0, true));
    assert_eq!(q(100 + TTL_NS), (0, false));
    assert_eq!(q(0), (0, false));
    assert_eq!(q(u64::MAX), (0, false));
    let before_run = record(V2, 99, "lte_rsrp", 100);
    assert_eq!(secondary(&e, before_run.as_bytes(), 100), Quality::UNKNOWN);
    let last = record(V2, u64::MAX - 1, "lte_rsrp", 100);
    assert_eq!(
        secondary(&e, last.as_bytes(), u64::MAX - 1).as_tuple(),
        (100, true)
    );
    assert_eq!(secondary(&e, last.as_bytes(), u64::MAX), Quality::UNKNOWN);
}

#[test]
fn only_driver_representable_percentages_are_recent() {
    for (text, metric, scale) in [(V2.to_string(), "lte_rsrp", 40), (gsm(), "gsm_asu", 31)] {
        let e = evidence(&text);
        for value in 0..=101 {
            let frame = record(&text, 200, metric, value);
            let accepted = (0..=scale).any(|n| n * 100 / scale == value);
            let q = secondary(&e, frame.as_bytes(), 200);
            assert_eq!(q.recent, accepted);
            assert_eq!(q.percent, if accepted { value } else { 0 });
        }
    }
}

#[test]
fn changed_card_clock_channel_or_private_boundary_clears_the_measurement() {
    let e = evidence(V2);
    let valid = record(V2, 100, "lte_rsrp", 50);
    assert_eq!(secondary(&e, valid.as_bytes(), 200).as_tuple(), (50, true));
    for malformed in [
        valid.replace("version=1", "version=2"),
        valid.replace("channel=195", "channel=194"),
        valid.replace("run_ns=100", "run_ns=99"),
        valid.replace("boundary=2", "boundary=1"),
        valid.replace("card_event=3", "card_event=2"),
        valid.replace("cs_event=4 ps_event=5", "cs_event=5 ps_event=4"),
        valid.replace("epoch=1", "epoch=2"),
        valid.replace("quality=50", "quality=050"),
        valid.replace("observed_boot_ns=100", "observed_boot_ns=0100"),
        valid.replace("metric=lte_rsrp", "metric=gsm_asu"),
        valid.replace("quality=50", "quality=50 extra=1"),
        valid.trim_end().to_owned(),
        valid.repeat(2),
        "x".repeat(513),
    ] {
        assert_eq!(secondary(&e, malformed.as_bytes(), 200), Quality::UNKNOWN);
    }
    assert_eq!(secondary(&e, &[0xff], 200), Quality::UNKNOWN);
    assert_eq!(secondary(&e, &[], 200), Quality::UNKNOWN);
}

#[test]
fn neither_secondary_source_can_borrow_another_line_or_prior_generation() {
    let e = evidence(V2);
    let record = record(V2, 100, "lte_rsrp", 75);
    let mut stale = e;
    stale.confirmed.epoch += 1;
    let changed = evidence(&V2.replace("boundary=2", "boundary=1")).after;
    for rejected in [
        stale,
        Evidence {
            slot: Slot::One,
            ..e
        },
        Evidence {
            state: LineState::Pin,
            ..e
        },
        Evidence {
            state: LineState::Roaming,
            ..e
        },
        Evidence {
            state: LineState::Searching,
            ..e
        },
        Evidence {
            after: changed,
            ..e
        },
        Evidence {
            before: changed,
            ..e
        },
    ] {
        assert_eq!(
            secondary(&rejected, record.as_bytes(), 100),
            Quality::UNKNOWN
        );
        assert_eq!(from_lane(&rejected, LANE, 1, 1), Quality::UNKNOWN);
    }
}

#[test]
fn domains_must_agree_and_follow_the_current_card() {
    for text in [
        V2.replace("card_event=3 cs_event=4", "card_event=4 cs_event=3"),
        V2.replace("ps=2", "ps=6"),
        V2.replace("ps_act=33", "ps_act=1"),
        V2.replace("act=33", "act=9"),
    ] {
        let e = evidence(&text);
        let frame = record(&text, 110, "lte_rsrp", 25);
        assert_eq!(secondary(&e, frame.as_bytes(), 120), Quality::UNKNOWN);
        assert_eq!(from_lane(&e, LANE, 1, 2), Quality::UNKNOWN);
    }
    let text = gsm().replace("cs_act=2", "cs_act=3");
    let e = evidence(&text);
    let frame = record(&text, 110, "gsm_asu", 32);
    // The dedicated source specifies a metric, while the lane needs one RAT.
    assert_eq!(secondary(&e, frame.as_bytes(), 120).as_tuple(), (32, true));
    assert_eq!(from_lane(&e, LANE, 1, 2), Quality::UNKNOWN);
}

#[test]
fn one_registered_domain_can_identify_lane_while_direct_needs_all_reports() {
    let text = V2.replace("cs=2", "cs=0").replace("cs_act=33", "cs_act=3");
    let e = evidence(&text);
    let frame = record(&text, 101, "lte_rsrp", 25);
    assert_eq!(secondary(&e, frame.as_bytes(), 101), Quality::UNKNOWN);
    assert_eq!(from_lane(&e, LANE, 0, 0).as_tuple(), (37, true));
    let text = V2
        .replace("cs_event=4", "cs_event=0")
        .replace("cs=2", "cs=-1")
        .replace("cs_act=33", "cs_act=-1");
    let e = evidence(&text);
    let frame = record(&text, 101, "lte_rsrp", 25);
    assert_eq!(secondary(&e, frame.as_bytes(), 101).as_tuple(), (25, true));
    let later = text.replace("events=5", "events=6");
    let frame = record(&later, 101, "lte_rsrp", 25);
    assert_eq!(
        secondary(&evidence(&later), frame.as_bytes(), 101),
        Quality::UNKNOWN
    );
}

#[test]
fn lane_accounts_for_age_plus_queue_delay_without_overflow() {
    let e = evidence(V2);
    assert_eq!(from_lane(&e, LANE, 1, TTL_MS - 1).as_tuple(), (37, true));
    assert_eq!(from_lane(&e, LANE, 1, TTL_MS), Quality::UNKNOWN);
    assert_eq!(from_lane(&e, LANE, 100, 99), Quality::UNKNOWN);
    assert_eq!(from_lane(&e, LANE, 1, u64::MAX), Quality::UNKNOWN);
    assert_eq!(
        from_lane(&e, b"lane=1 sig2=1/6/93/105/18446744073709551615", 1, 2),
        Quality::UNKNOWN
    );
}

#[test]
fn lane_scales_only_the_selected_sim2_metric() {
    for (sample, expected) in [
        (43, None),
        (44, Some(100)),
        (80, Some(100)),
        (81, Some(97)),
        (119, Some(2)),
        (120, Some(0)),
        (140, Some(0)),
        (141, None),
    ] {
        let frame = format!("lane=1 sig1=1/1/1/1/0 sig2=1/6/0/{sample}/0");
        let q = from_lane(&evidence(V2), frame.as_bytes(), 10, 10);
        assert_eq!(q.recent.then_some(q.percent), expected);
    }
    for (sample, expected) in [
        (0, None),
        (1, Some(100)),
        (51, Some(100)),
        (52, Some(96)),
        (111, Some(3)),
        (112, Some(0)),
        (126, Some(0)),
        (127, None),
    ] {
        let frame = format!("lane=1 sig1=1/1/1/1/0 sig2=1/6/{sample}/0/0");
        let q = from_lane(&evidence(&gsm()), frame.as_bytes(), 10, 10);
        assert_eq!(q.recent.then_some(q.percent), expected);
    }
}

#[test]
fn malformed_or_duplicate_lane_reports_are_unknown() {
    let e = evidence(V2);
    for line in [
        "lane=1 sig1=1/6/93/105/1",
        "lane=1 xsig2=1/6/93/105/1",
        "sig2=1/6/93/105/1",
        "lane=1 sig2= 1/6/93/105/1",
        "lane=1 sig2=0/6/93/105/1",
        "lane=1 sig2=1/6/93/105/1 sig2=1/6/93/80/2",
        "lane=1 sig2=1/6/93/105/1\nlane=1",
        "lane=1 sig2=1/6/93/105/1/3",
        "lane=1 sig2=1/6/93/105/-1",
        "lane=1 sig2=1/6/93/105/1x",
        "lane=1 sig2=1/6/93/105/2.5",
        "lane=1 sig2=1/6/93/105/15000",
        "lane=1 sig2=1/6/93/105/1\0",
    ] {
        assert_eq!(from_lane(&e, line.as_bytes(), 2, 2), Quality::UNKNOWN);
    }
    let long = "x".repeat(MAX_LANE) + " sig2=1/6/93/105/1";
    assert_eq!(from_lane(&e, long.as_bytes(), 2, 2), Quality::UNKNOWN);
}
