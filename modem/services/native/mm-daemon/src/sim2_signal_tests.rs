//! No controller, device, socket or service is involved. The driver read
//! boundary and both clocks are explicit for every synthetic observation.
use super::*;
use a22x_radio_core::access::{LTE, NR};
use a22x_telephony::Error;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};

const V2: &str = "version=2 run_ns=10000000 channel=195 boundary=2 card_event=3 cs_event=4 ps_event=5 epoch=1 events=5 status=READY cs=2 ps=2 cs_act=33 ps_act=33\n";
const BASE: u64 = 20_000_000_000;
const MS: u64 = 1_000_000;

fn tick(ms: u64) -> Clock {
    Clock {
        boot_ns: BASE + ms * MS,
        monotonic_ns: BASE / 2 + ms * MS,
        realtime_ns: 0,
    }
}
fn version1() -> String {
    V2.trim_end().replacen("version=2", "version=1", 1)
}
fn dual() -> String {
    let line = format!(
        "{} gaps=0 card_ns=12000000 cs_ns=13000000 ps_ns=14000000\n",
        version1()
    );
    line.replace("channel=195", "channel=193")
        .replace("status=READY", "status=CARD_NOT_PRESENT")
        + &line
}
fn direct(observed: u64, quality: u32) -> Vec<u8> {
    format!(
        "{} observed_boot_ns={observed} metric=lte_rsrp quality={quality}\n",
        version1()
    )
    .into_bytes()
}
fn lane(count: u32, lte: u32, age: u64) -> Vec<u8> {
    format!("lane=0 phase=5 want=0 step=0 fail=0 switches=0 sig2={count}/6/0/{lte}/{age}\n")
        .into_bytes()
}
fn evidence() -> Evidence {
    let before = Snapshot::parse(V2.as_bytes()).unwrap();
    let after = Snapshot::parse(V2.as_bytes()).unwrap();
    Evidence {
        slot: Slot::Two,
        state: LineState::Home,
        confirmed: before.key(),
        before,
        after,
    }
}
fn read(ms: u64, count: u32, lte: u32, age: u64) -> LaneRead {
    let metric = Metric::read(
        V2.as_bytes(),
        Err(Error::NotFound),
        |node| match node {
            Node::Dual => Some(dual().into_bytes()),
            Node::SignalLane => Some(lane(count, lte, age)),
            _ => panic!(),
        },
        || Some(tick(ms)),
    );
    let Some(Metric::Lane(r)) = metric else {
        panic!()
    };
    r
}
fn apply(old: &mut Option<LaneHistory>, serial: u64, input: LaneRead, now: Clock) -> (u32, bool) {
    let e = evidence();
    LaneHistory::measure(
        old,
        Generation {
            card: e.confirmed,
            serial,
        },
        &e,
        input,
        now,
    )
    .unwrap_or(Quality::UNKNOWN)
    .as_tuple()
}

#[test]
fn pinned_lane_is_read_only_bounded_and_replacement_is_not_a_measurement() {
    let root = std::env::temp_dir().join(format!(
        "signal-lane-{}-{}",
        std::process::id(),
        clock().unwrap().realtime_ns
    ));
    let dir = root.join("n084");
    for path in [&root, &dir] {
        DirBuilder::new().mode(0o700).create(path).unwrap();
    }
    let path = dir.join("data_lane");
    let uid = dir.metadata().unwrap().uid();
    let missing = Nodes::fixture(&root, uid).unwrap();
    let raw = lane(3, 105, 1);
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .unwrap()
        .write_all(&raw)
        .unwrap();
    assert!(missing.read(Node::SignalLane).is_err());
    let nodes = Nodes::fixture(&root, uid).unwrap();
    assert_eq!(nodes.read(Node::SignalLane).unwrap(), raw);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    assert!(nodes.read(Node::SignalLane).is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&path, [b'x'; 4097]).unwrap();
    assert_eq!(nodes.read(Node::SignalLane), Err(Error::TooMany));
    fs::rename(&path, dir.join("original")).unwrap();
    fs::write(&path, &raw).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(nodes.read(Node::SignalLane).is_err());
    assert_eq!(fs::read(path).unwrap(), raw);
}

#[test]
fn only_absent_metric_or_valid_expiry_can_select_a_gap_free_lane() {
    let now = tick(0);
    for direct in [
        Err(Error::Stale),
        Err(Error::Protocol),
        Err(Error::Aborted),
        Ok(Vec::new()),
    ] {
        assert!(Metric::read(V2.as_bytes(), direct, |_| panic!(), || Some(now)).is_none());
    }
    let good = direct(now.boot_ns - signal::TTL_NS + 1, 0);
    assert!(matches!(
        Metric::read(V2.as_bytes(), Ok(good), |_| panic!(), || Some(now)),
        Some(Metric::Direct(_))
    ));
    for second in [false, true] {
        for fault in [
            dual().replace("gaps=0", "gaps=1"),
            dual().replace("channel=195", "channel=193"),
            dual().replace("ps_ns=14000000", "ps_ns=14000001"),
            dual().replace("epoch=1", "epoch=2"),
            dual().replace("boundary=2", "boundary=3"),
            dual().replace("ps_ns=14000000", "ps_ns=013000000"),
            dual().replace("cs_ns=13000000", "cs_ns=1"),
            dual().replace("card_ns=12000000", "card_ns=15000000"),
            dual().replace("ps_ns=14000000", "ps_ns=18446744073709551615"),
            dual() + &dual(),
        ] {
            let mut reads = 0;
            let source = Metric::read(
                V2.as_bytes(),
                Err(Error::NotFound),
                |node| match node {
                    Node::Dual => {
                        reads += 1;
                        Some(if (reads == 2) == second {
                            fault.as_bytes().to_vec()
                        } else {
                            dual().into_bytes()
                        })
                    }
                    Node::SignalLane => Some(lane(1, 90, 0)),
                    _ => panic!(),
                },
                || Some(now),
            );
            assert!(source.is_none());
        }
    }
}

#[test]
fn first_count_is_a_boundary_and_expiry_is_not_extended_by_an_unchanged_counter() {
    let mut old = None;
    let unknown = (0, false);
    assert_eq!(apply(&mut old, 1, read(0, 7, 90, 1), tick(0)), unknown);
    assert_eq!(apply(&mut old, 1, read(50, 7, 90, 51), tick(50)), unknown);
    assert_eq!(
        apply(&mut old, 1, read(100, 8, 90, 100), tick(100)),
        unknown
    );
    assert_eq!(
        apply(&mut old, 1, read(200, 9, 90, 100), tick(200)),
        (75, true)
    );
    assert_eq!(
        apply(&mut old, 1, read(15099, 9, 90, 14999), tick(15099)),
        (75, true)
    );
    assert_eq!(
        apply(&mut old, 1, read(15100, 9, 90, 14999), tick(15100)),
        unknown
    );
    assert_eq!(
        apply(&mut old, 1, read(15101, 9, 90, 15000), tick(15101)),
        unknown
    );
    assert_eq!(
        apply(&mut old, 1, read(15120, 10, 120, 0), tick(15120)),
        (0, true)
    );
    assert_eq!(
        apply(&mut old, 2, read(15121, 10, 120, 1), tick(15121)),
        unknown
    );
    assert_eq!(
        apply(&mut old, 2, read(15122, 11, 100, 2), tick(15122)),
        unknown
    );
    assert_eq!(
        apply(&mut old, 2, read(15125, 12, 100, 0), tick(15125)),
        (50, true)
    );
    assert_eq!(
        apply(&mut old, 2, read(15126, 12, 99, 1), tick(15126)),
        unknown
    );
}

#[test]
fn untrusted_age_wrong_card_and_wakeup_never_reuse_the_prior_sample() {
    for case in 0..10 {
        let mut old = None;
        apply(&mut old, 1, read(0, 3, 111, 0), tick(0));
        assert_eq!(apply(&mut old, 1, read(20, 4, 90, 1), tick(20)), (75, true));
        let mut sample = read(40, 5, 90, 1);
        let mut now = tick(40);
        match case {
            0 => sample.raw = lane(5, 90, u64::MAX),
            1 => sample.raw = lane(u32::MAX, 90, 0),
            2 => sample.raw = lane(1, 90, 0),
            3 => sample.raw = b"lane=0 sig2=4294967296/6/0/90/0\n".to_vec(),
            4 => sample.expired = Some(direct(now.boot_ns - signal::TTL_NS, 49)),
            5 => sample.stamps[1] += 1,
            6 => now.boot_ns += 100 * MS,
            7 => now.monotonic_ns = tick(39).monotonic_ns,
            8 => sample.raw = b"lane=0 sig2=5/6/0/90/0 sig2=5/6/0/90/0\n".to_vec(),
            _ => sample.raw = b"lane=0 sig2=5/6/0/90/0/0\n".to_vec(),
        }
        assert_eq!(apply(&mut old, 1, sample, now), (0, false));
    }
}

#[test]
fn real_pair_expires_a_valid_record_and_clears_quality_when_ps_moves_during_nsa() {
    let root = std::env::temp_dir().join(format!(
        "signal-pair-{}-{}",
        std::process::id(),
        clock().unwrap().realtime_ns
    ));
    let dir = root.join("n084");
    for path in [&root, &dir] {
        DirBuilder::new().mode(0o700).create(path).unwrap();
    }
    let nodes = Nodes::fixture(&root, dir.metadata().unwrap().uid()).unwrap();
    let mut s = Source::new(nodes, 10, Some(10_000_000)).unwrap();
    let now = tick(0);
    let nr = format!("{} observed_boot_ns={} scg=1\n", version1(), now.boot_ns);
    let at = |s: &mut Source, a: &str, b: &str, metric, ms| {
        s.pair_with_clock(
            a.as_bytes(),
            b.as_bytes(),
            metric,
            Some(nr.as_bytes()),
            || Ok(tick(ms)),
        )
        .unwrap()
        .unwrap()
    };
    let fresh = at(
        &mut s,
        V2,
        V2,
        Some(Metric::Direct(direct(now.boot_ns, 75))),
        0,
    );
    assert_eq!((fresh.quality, fresh.access), ((75, true), LTE | NR));
    let expired = at(
        &mut s,
        V2,
        V2,
        Some(Metric::Direct(direct(now.boot_ns, 75))),
        15_000,
    );
    assert_eq!((expired.quality, expired.access), ((0, false), LTE | NR));
    for (n, ms, expected) in [(1, 15_001, (0, false)), (2, 15_200, (50, true))] {
        let report = Metric::read(
            V2.as_bytes(),
            Ok(direct(now.boot_ns, 75)),
            |node| match node {
                Node::Dual => Some(dual().into_bytes()),
                Node::SignalLane => Some(lane(n, 100, 2)),
                _ => panic!(),
            },
            || Some(tick(ms)),
        );
        let fallback = at(&mut s, V2, V2, report, ms);
        assert_eq!((fallback.quality, fallback.access), (expected, LTE | NR));
    }
    let missing = at(&mut s, V2, V2, None, 15_201);
    assert_eq!((missing.quality, missing.access), ((0, false), LTE | NR));
    let restart = at(
        &mut s,
        V2,
        V2,
        Some(Metric::Lane(read(15_202, 3, 100, 0))),
        15_202,
    );
    // A restarted counter is no measurement, the last one stands.
    assert_eq!(restart.quality, (50, true));
    let moved = V2
        .replace("ps_event=5", "ps_event=6")
        .replace("events=5", "events=6");
    let changed = at(
        &mut s,
        V2,
        &moved,
        Some(Metric::Direct(direct(tick(15_203).boot_ns, 75))),
        15_203,
    );
    // The record is void and 5G is gone, but the line is still registered:
    // the measurement of 15_200 ms stands until the next one.
    assert_eq!((changed.quality, changed.access), ((50, true), LTE));

    // The same LTE measurement must not describe a standalone NR cell.
    // The optional SCG record still belongs to the old LTE anchor.
    let sa = moved
        .replace("ps_event=6", "ps_event=7")
        .replace("events=6", "events=7")
        .replace("ps_act=33", "ps_act=36");
    let stale = || Some(Metric::Direct(direct(tick(15_203).boot_ns, 75)));
    let crossed = at(&mut s, &moved, &sa, stale(), 15_204);
    assert_eq!((crossed.access, crossed.quality), (0, (0, false)));
    let standalone = at(&mut s, &sa, &sa, stale(), 15_205);
    assert_eq!((standalone.access, standalone.quality), (NR, (0, false)));
    assert_eq!(standalone.packet_code, Some(2));
    assert_eq!(standalone.status, LineState::Home);
    let next = sa
        .replace("ps_event=7", "ps_event=8")
        .replace("events=7", "events=8")
        .replace("ps_act=36", "ps_act=33");
    let restored = at(&mut s, &next, &next, stale(), 15_206);
    assert_eq!((restored.access, restored.quality), (LTE, (0, false)));
}
