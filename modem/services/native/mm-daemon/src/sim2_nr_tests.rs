//! Local read-only source tests. No bus, service root or command node.
use super::*;
use a22x_radio_core::access::{LTE, NR};
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::PathBuf;

const V2: &str = "version=2 run_ns=10000000 channel=195 boundary=2 card_event=3 cs_event=4 ps_event=5 epoch=1 events=5 status=READY cs=2 ps=2 cs_act=33 ps_act=33\n";
const NODE: &str = "sim2_nr_v1";

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "nr-{}-{}",
            std::process::id(),
            clock().unwrap().realtime_ns
        ));
        let dir = Self(root.join("n084"));
        for path in [&root, &dir.0] {
            DirBuilder::new().mode(0o700).create(path).unwrap();
        }
        dir.put(
            "sim-card-status",
            "SIM1 READY events=2 latest=READY\nSIM2 READY events=3 latest=READY\n",
        );
        dir.put("sim2_v2", V2);
        dir.primary(0);
        dir
    }
    fn put(&self, name: &str, text: &str) {
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(self.0.join(name))
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
    }
    fn primary(&self, scg: u8) {
        self.put("state",&format!("stop=0 finished=0 error=0 blocked=0 t_first=10\nd17q_v=1 d17d_v=1 d17e_run=10000000 d17d_run=10000000\nregistered=12 domain=3 state=2 act=33 scg={scg}\n"));
    }
    fn source(&self) -> Source {
        let uid = self.0.metadata().unwrap().uid();
        let nodes = Nodes::fixture(self.0.parent().unwrap(), uid).unwrap();
        Source::new(nodes, 10, None).unwrap()
    }
}

fn indication(sample: &str, tail: &str) -> String {
    let fields = sample.trim_end().replacen("version=2", "version=1", 1);
    let now = clock().unwrap().boot_ns;
    format!("{fields} observed_boot_ns={now} {tail}\n")
}

fn poll(s: &mut Source) -> [Radio; 2] {
    s.sample().unwrap().map(Option::unwrap)
}

#[test]
#[cfg(not(feature = "guest"))]
fn deferred_packet_restart_only_keeps_the_exact_prior_registration() {
    let f = Fixture::new();
    let mut source = f.source();
    let empty = Patience::default();
    let waited = Patience {
        until: Some(clock().unwrap().boot_ns + Patience::WINDOW_NS),
        tries: 1,
    };
    let start = "stop=0 finished=0 error=0 blocked=0 t_first=10\nd17q_v=1 d17d_v=1 d17e_run=10000000 d17d_run=10000000\nd17q_defer=1 d17q_resume=0 d17q_discard=0 d17q_expired=0 d17q_card0=2 d17q_card1=3 d17q_reg0=2 d17q_reg1=2\nregistered=12 domain=3 state=2 act=33 scg=1\nps1_v=1 ps1_valid=0\n";
    let good = start.replace("d17q_resume=0","d17q_resume=1").replace("ps1_valid=0","ps1_valid=1 ps1_run=10000000 ps1_owner=1 ps1_epoch=1 ps1_boundary=2 ps1_card=3 ps1_card_ns=10000001 ps1_event=5 ps1_ns=10000002 ps1_latest=5 ps1_code=2 ps1_act=33");
    f.put("state", &good);
    assert_eq!(
        source.publication().unwrap().lines[0].unwrap().packet_code,
        Some(2)
    );
    let attempt = |row: &str, w: &Patience| {
        restart::Restart::begin(
            &source,
            w,
            row.as_bytes(),
            source.last_primary,
            Some(V2.as_bytes()),
        )
    };
    assert!(attempt(start, &empty).is_none());
    for stale in [
        start.replace("ps1_v=1", "ps1_v=3"),
        start.replace("d17q_defer=1", "d17q_defer=0"),
        start.replace("d17q_resume=0", "d17q_resume=1"),
        start.replace("d17q_discard=0", "d17q_discard=1"),
        start.replace("d17q_expired=0", "d17q_expired=1"),
        start.replace("d17q_card0=2", "d17q_card0=4294967295"),
        start.replace("registered=12", "registered=4"),
    ] {
        assert!(attempt(&stale, &waited).is_none());
    }
    let stamp = good.as_bytes();
    let first = attempt(start, &waited)
        .unwrap()
        .finish(&waited, stamp, stamp)
        .unwrap();
    let report = packet::Evidence::from_bytes(stamp);
    assert_eq!(
        source
            .packet_history
            .continuing([first, report, report], source.last_primary),
        Some(2)
    );
    for stale in [
        good.replace("ps1_valid=1", "ps1_valid=0"),
        good.replace("ps1_epoch=1", "ps1_epoch=2"),
        good.replace("d17q_card1=3", "d17q_card1=4"),
        good.replace("d17q_reg0=2", "d17q_reg0=3"),
        good.replace("act=33", "act=36"),
        good.replace("state=2", "state=6")
            .replace("ps1_code=2", "ps1_code=6"),
    ] {
        let start_once = || attempt(start, &waited).unwrap();
        assert!(start_once()
            .finish(&waited, stale.as_bytes(), stamp)
            .is_none());
        assert!(start_once()
            .finish(&waited, stamp, stale.as_bytes())
            .is_none());
        f.put("state", &stale);
        assert!(attempt(start, &waited).is_none());
        f.put("state", &good);
    }
}

#[test]
fn each_slot_uses_only_its_own_scg_without_signal() {
    let f = Fixture::new();
    f.put(NODE, "");
    let mut s = f.source();
    for one in [1, 0] {
        f.primary(one);
        for two in [0, 1, 0] {
            f.put(NODE, &indication(V2, &format!("scg={two}")));
            let [a, b] = poll(&mut s);
            assert_eq!(a.access, if one == 1 { LTE | NR } else { LTE });
            assert_eq!(b.access, if two == 1 { LTE | NR } else { LTE });
            assert_eq!(b.quality, (0, false));
        }
    }
}

#[test]
fn optional_node_is_pinned_at_startup_and_never_redirected() {
    let f = Fixture::new();
    let mut absent = f.source();
    assert_eq!(poll(&mut absent)[1].access, LTE);
    let valid = indication(V2, "scg=1");
    f.put(NODE, &valid);
    assert_eq!(poll(&mut absent)[1].access, LTE);
    let mut present = f.source();
    let on = poll(&mut present)[1];
    assert_eq!(on.access, LTE | NR);
    fs::rename(f.0.join(NODE), f.0.join("prior-nr")).unwrap();
    let off = Radio { access: LTE, ..on };
    assert_eq!(poll(&mut present)[1], off);
    f.put(NODE, &valid);
    assert_eq!(poll(&mut present)[1], off);
    assert_eq!(poll(&mut f.source())[1], on);
}

#[test]
fn invalid_indication_preserves_registration_and_quality() {
    let f = Fixture::new();
    let valid = indication(V2, "scg=1");
    f.put(NODE, &valid);
    f.put(
        "sim2_signal_v1",
        &indication(V2, "metric=lte_rsrp quality=75"),
    );
    let mut s = f.source();
    let on = poll(&mut s)[1];
    assert_eq!(on.quality, (75, true));
    assert_eq!(on.access, LTE | NR);
    let (prefix, _) = valid.split_once(" observed_boot_ns=").unwrap();
    for invalid in [
        format!("{prefix} observed_boot_ns=9999999 scg=1\n"),
        format!("{prefix} observed_boot_ns={} scg=1\n", u64::MAX),
        valid.replace("channel=195", "channel=193"),
        valid.replace("epoch=1", "epoch=2"),
        valid.replace("scg=1", "scg=2"),
        valid.replace("ps_event=5", "ps_event=6"),
        valid.trim_end().to_owned(),
        "x".repeat(513),
    ] {
        f.put(NODE, &invalid);
        assert_eq!(poll(&mut s)[1], Radio { access: LTE, ..on });
    }
    f.put(NODE, &valid);
    assert_eq!(poll(&mut s)[1], on);
}

#[test]
fn secondary_nr_cannot_add_lte_to_another_base_technology() {
    let f = Fixture::new();
    let legacy = V2.replace("act=33", "act=2");
    f.put("sim2_v2", &legacy);
    f.put(NODE, &indication(&legacy, "scg=1"));
    f.primary(1);
    let [one, two] = poll(&mut f.source());
    assert_eq!((one.access, two.access), (LTE | NR, 1 << 3));
}

#[test]
fn different_bracketing_domain_events_retain_only_base_technology() {
    let f = Fixture::new();
    let mut s = f.source();
    let after = V2
        .replace("ps_event=5", "ps_event=6")
        .replace("events=5", "events=6");
    let record = indication(&after, "scg=1");
    s.state().unwrap();
    let mut pair = |before: &str| {
        s.pair(
            before.as_bytes(),
            after.as_bytes(),
            None,
            Some(record.as_bytes()),
        )
        .unwrap()
        .unwrap()
        .access
    };
    assert_eq!(pair(V2), LTE);
    assert_eq!(pair(&after), LTE | NR);
}

#[test]
fn ps1_on_real_source_tracks_sa_line_loss_and_epoch_without_affecting_peer() {
    let f = Fixture::new();
    let mut s = f.source();
    let raw = "stop=0 finished=0 error=0 blocked=0 t_first=10\nd17q_v=1 d17d_v=1 d17e_run=10000000 d17d_run=10000000\nregistered=12 domain=3 state=2 act=33 scg=0\n";
    let pre = "ps1_v=1 ps1_valid=1 ps1_run=10000000 ps1_owner=1 ps1_epoch=1 ps1_boundary=2 ps1_card=3 ps1_card_ns=10000001";
    let mut sample = |state: &str| {
        f.put("state", state);
        let [first, second] = poll(&mut s);
        assert_eq!((second.access, second.registration), (LTE, 1));
        first
    };
    let lte =
        format!("{raw}{pre} ps1_event=5 ps1_ns=10000002 ps1_latest=5 ps1_code=2 ps1_act=33\n");
    let nr = raw.replace("act=33", "act=36");
    let sa = format!("{nr}{pre} ps1_event=6 ps1_ns=10000003 ps1_latest=6 ps1_code=2 ps1_act=36\n");
    let cs = sa
        .replace("domain=3 state=2 act=36", "domain=2 state=2 act=33")
        .replace("ps1_latest=6", "ps1_latest=7");
    assert_eq!(sample(&lte).access, LTE);
    assert_eq!(sample(&sa).access, NR);
    assert_eq!(sample(&cs).access, NR);
    for invalid in [
        sa.clone(),
        nr.clone(),
        cs.replace("ps1_owner=1", "ps1_owner=2"),
        cs.replace("ps1_card_ns=10000001", "ps1_card_ns=10000002"),
        cs.replace("ps1_act=36", "ps1_act=33"),
    ] {
        assert_eq!(sample(&invalid).access, 0);
        assert_eq!(sample(&cs).access, NR);
    }
    let loss = sa
        .replace(
            "registered=12 domain=3 state=2",
            "registered=4 domain=3 state=0",
        )
        .replace(
            "ps1_event=6 ps1_ns=10000003 ps1_latest=6 ps1_code=2",
            "ps1_event=8 ps1_ns=10000004 ps1_latest=8 ps1_code=0",
        );
    assert_eq!(sample(&loss).access, 0);
    assert_eq!(sample(&cs).access, 0);
    let returned = lte.replace(
        "ps1_event=5 ps1_ns=10000002 ps1_latest=5",
        "ps1_event=9 ps1_ns=10000005 ps1_latest=9",
    );
    assert_eq!(sample(&returned).access, LTE);
    f.put(
        "sim-card-status",
        "SIM1 READY events=3 latest=READY\nSIM2 READY events=3 latest=READY\n",
    );
    assert_eq!(sample(&returned).access, 0);
    assert_eq!(sample(&returned).access, 0);
    let fresh = sa
        .replace(
            "ps1_epoch=1 ps1_boundary=2 ps1_card=3 ps1_card_ns=10000001",
            "ps1_epoch=2 ps1_boundary=10 ps1_card=11 ps1_card_ns=10000006",
        )
        .replace(
            "ps1_event=6 ps1_ns=10000003 ps1_latest=6",
            "ps1_event=12 ps1_ns=10000007 ps1_latest=12",
        );
    assert_eq!(sample(&fresh).access, NR);
    assert_eq!(sample(&returned).access, 0);
}

#[test]
fn the_primary_packet_report_admits_behind_cs_and_clears_on_missing_evidence() {
    let f = Fixture::new();
    let mut source = f.source();
    let ps = "stop=0 finished=0 error=0 blocked=0 t_first=10\nd17q_v=1 d17d_v=1 d17e_run=10000000 d17d_run=10000000\nregistered=12 domain=3 state=2 act=33 scg=0\nps1_v=1 ps1_valid=1 ps1_run=10000000 ps1_owner=1 ps1_epoch=1 ps1_boundary=2 ps1_card=3 ps1_card_ns=10000001 ps1_event=5 ps1_ns=10000002 ps1_latest=5 ps1_code=2 ps1_act=33\n";
    let cs = ps
        .replace("domain=3", "domain=2")
        .replace("ps1_latest=5", "ps1_latest=6");
    let mut read = |state: &str| {
        f.put("state", state);
        let sample = source.publication().unwrap();
        assert_eq!(sample.lines[1].unwrap().access, LTE);
        let radio = sample.lines[0].unwrap();
        (sample.continuing_ps, radio.packet_code, radio.access)
    };
    assert_eq!(read(ps), (None, Some(2), LTE));
    // The voice domain has reported last, and the packet report is the same.
    assert_eq!(read(&cs), (None, Some(2), LTE));
    assert_eq!(read(&cs), (None, Some(2), LTE));
    assert_eq!(read(ps), (None, None, 0));
    assert_eq!(
        read(&cs.replace("ps1_valid=1", "ps1_valid=0")),
        (None, None, LTE)
    );
    assert_eq!(
        read(
            &cs.replace("registered=12", "registered=4")
                .replace("ps1_code=2", "ps1_code=0")
        ),
        (None, None, 0)
    );
    f.put(
        "sim-card-status",
        "SIM1 READY events=3 latest=READY\nSIM2 READY events=3 latest=READY\n",
    );
    assert_eq!(read(&cs), (None, None, 0));
    assert_eq!(read(&cs), (None, None, 0));
}

/// The whole way of such a report: from the record of the module to the proof
/// for the connection which is there already. Before, the doubt itself was
/// its end.
#[test]
fn a_doubt_keeps_the_connection_for_a_moment_and_grants_nothing() {
    use crate::data::Doubt;
    const MS: u64 = 1_000_000;
    let f = Fixture::new();
    let mut source = f.source();
    let ps = "stop=0 finished=0 error=0 blocked=0 t_first=10\nd17q_v=1 d17d_v=1 d17e_run=10000000 d17d_run=10000000\nregistered=12 domain=3 state=2 act=33 scg=0\nps1_v=1 ps1_valid=1 ps1_run=10000000 ps1_owner=1 ps1_epoch=1 ps1_boundary=2 ps1_card=3 ps1_card_ns=10000001 ps1_event=5 ps1_ns=10000002 ps1_latest=5 ps1_code=2 ps1_act=33\n";
    let open = format!("{}ps1_v=1 ps1_valid=0\n", ps.split_once("ps1_").unwrap().0);
    let later = |event: u32| {
        ps.replace(
            "ps1_event=5 ps1_ns=10000002 ps1_latest=5",
            &format!("ps1_event={event} ps1_ns=1000000{event} ps1_latest={event}"),
        )
    };
    let gone = |event| {
        later(event)
            .replace("registered=12", "registered=4")
            .replace("state=2", "state=0")
            .replace("ps1_code=2", "ps1_code=0")
    };
    let mut doubt = Doubt::default();
    // The registration for everything, and the proof for what is there.
    let mut look = |state: &str, at: u64| {
        f.put("state", state);
        let sample = source.publication().unwrap();
        let known = sample.lines[0].and_then(|line| line.packet_code);
        let proof = doubt.proof(&sample, at * MS);
        // While it is open the service looks again soon, and only then.
        assert_eq!(doubt.open(), proof.is_some());
        (known, proof)
    };
    assert_eq!(look(&open, 0), (None, None));
    assert_eq!(look(ps, 100), (Some(2), None));
    // One doubt, then the answer.
    assert_eq!(look(&open, 1_000), (None, Some(2)));
    assert_eq!(look(&later(6), 1_250), (Some(2), None));
    // The next one has its own time, and it ends without an answer.
    for (at, kept) in [
        (10_000, Some(2)),
        (10_250, Some(2)),
        (11_499, Some(2)),
        (11_500, None),
        (11_750, None),
        (60_000, None),
    ] {
        assert_eq!(look(&open, at), (None, kept), "{at}");
    }
    assert_eq!(look(&later(7), 60_250), (Some(2), None));
    // A loss which the modem reports ends it at once, also amid a doubt.
    assert_eq!(look(&open, 70_000), (None, Some(2)));
    assert_eq!(look(&gone(8), 70_250), (None, None));
    assert_eq!(look(&open, 70_500), (None, None));
    assert_eq!(look(&later(9), 70_750), (Some(2), None));
    // Another card is no doubt.
    assert_eq!(look(&open, 80_000), (None, Some(2)));
    f.put(
        "sim-card-status",
        "SIM1 READY events=3 latest=READY\nSIM2 READY events=3 latest=READY\n",
    );
    assert_eq!(look(&open, 80_250).1, None);
}

#[test]
fn gf1_gaps_classify_only_the_public_witnesses_that_cannot_keep_a_grant() {
    let f = Fixture::new();
    let mut source = f.source();
    let ps = "stop=0 finished=0 error=0 blocked=0 t_first=10\nd17q_v=1 d17d_v=1 d17e_run=10000000 d17d_run=10000000\nregistered=12 domain=3 state=2 act=33 scg=1\nps1_v=1 ps1_valid=1 ps1_run=10000000 ps1_owner=1 ps1_epoch=1 ps1_boundary=2 ps1_card=3 ps1_card_ns=10000001 ps1_event=5 ps1_ns=10000002 ps1_latest=5 ps1_code=2 ps1_act=33\n";
    let cs = ps
        .replace("domain=3", "domain=2")
        .replace("ps1_latest=5", "ps1_latest=6");
    let raw = ps.split_once("ps1_").unwrap().0;
    f.put("state", ps);
    assert_eq!(source.publication().unwrap().ps_gap, None);
    f.put("state", &cs);
    let stable = source.publication().unwrap();
    assert_eq!((stable.continuing_ps, stable.ps_gap), (None, None));
    assert_eq!(stable.lines[0].unwrap().packet_code, Some(2));
    for (sample, expected) in [
        (ps.to_string(), "lte"),
        (raw.to_string(), "legacy"),
        (format!("{raw}ps1_v=1 ps1_valid=0\n"), "invalid"),
        (ps.replace("ps1_v=1", "ps1_v=3"), "malformed"),
        (ps.replace("act=33", "act=36"), "nr"),
        (
            ps.replace("state=2", "state=0")
                .replace("registered=12", "registered=4")
                .replace("ps1_code=2", "ps1_code=0"),
            "unregistered",
        ),
    ] {
        f.put("state", &sample);
        let gap = source.publication().unwrap();
        assert_eq!(gap.continuing_ps, None);
        assert!(gap.lines[0].is_some_and(|r| r.packet_code.is_none()));
        assert_eq!(gap.ps_gap, Some(([expected; 3], true, false)));
    }
}

#[test]
fn secondary_dwell_uses_two_current_ps_records_never_a_circuit_or_scg() {
    use crate::data::Controller;
    use a22x_data_service::net::PacketRat::*;
    let nr = V2.replace("ps_act=33", "ps_act=36");
    let later = |row: &str| {
        row.replace("ps_event=5", "ps_event=6")
            .replace("events=5", "events=6")
    };
    for (name, row, expected) in [
        ("home", nr.clone(), Standalone),
        ("away", nr.replace("cs=2 ps=2", "cs=6 ps=6"), Standalone),
        ("conflict", nr.replace("ps=2 ", "ps=6 "), Unconfirmed),
        (
            "stale",
            nr.replace("boundary=2", "boundary=1")
                .replace("ps_event=5", "ps_event=2"),
            Unconfirmed,
        ),
        ("lost", nr.replace("ps=2 ", "ps=0 "), Unconfirmed),
        (
            "only-cs",
            nr.replace("cs_act=33", "cs_act=36")
                .replace("ps=2 ", "ps=0 "),
            Unconfirmed,
        ),
        ("cs-lte", V2.replace("ps_act=33", "ps_act=2"), Other(2)),
        (
            "cs-nr",
            V2.replace("cs_act=33", "cs_act=36")
                .replace("ps_act=33", "ps_act=1"),
            Other(1),
        ),
        ("lte", V2.to_owned(), Lte),
        ("cs-gsm", V2.replace("cs_act=33", "cs_act=1"), Lte),
    ] {
        let f = Fixture::new();
        f.put("sim2_v2", &row);
        f.put(NODE, &indication(&row, "scg=1"));
        let mut source = f.source();
        let radio = source.publication().unwrap().lines[1].unwrap();
        assert_eq!(Controller::packet_rat(radio), expected, "{name}");
        if name == "lte" {
            assert_eq!(radio.access, LTE | NR);
        }
        if name == "home" || name == "away" {
            assert_eq!(radio.access, NR);
            let Witness::Secondary(mut expired) = radio.owner else {
                panic!("secondary")
            };
            expired.serial = 0;
            for stale in [
                Radio {
                    owner: Witness::Secondary(expired),
                    ..radio
                },
                Radio {
                    owner: Witness::Primary(1),
                    ..radio
                },
                Radio {
                    access: LTE | NR,
                    ..radio
                },
                Radio {
                    packet_act: None,
                    ..radio
                },
                Radio {
                    card: Status::Absent,
                    ..radio
                },
            ] {
                assert_eq!(Controller::packet_rat(stale), Unconfirmed);
            }
        }
    }
    for (a, b) in [
        (V2, later(&nr)),
        (nr.as_str(), later(V2)),
        (nr.as_str(), later(&nr)),
    ] {
        let f = Fixture::new();
        f.put("sim2_v2", a);
        let mut source = f.source();
        let _ = source.publication().unwrap();
        let torn = source
            .pair(a.as_bytes(), b.as_bytes(), None, None)
            .unwrap()
            .unwrap();
        assert_eq!(Controller::packet_rat(torn), Unconfirmed);
        let settled = source
            .pair(b.as_bytes(), b.as_bytes(), None, None)
            .unwrap()
            .unwrap();
        assert_eq!(
            Controller::packet_rat(settled),
            if b.contains("ps_act=36") {
                Standalone
            } else {
                Lte
            }
        );
    }
}

#[path = "../../../data-service/tests/common/mod.rs"]
mod data_cuts;

#[test]
fn secondary_packet_decision_from_file_pair_to_borrowed_profile() {
    use crate::data::Controller;
    use a22x_data_service::{bearer, net, Effect};
    use data_cuts::{ONE, S, TWO};

    let nr = V2.replace("ps_act=33", "ps_act=36");
    for (name, row, deadline) in [
        ("home", nr.clone(), Some(S / 2)),
        ("roaming", nr.replace("cs=2 ps=2", "cs=6 ps=6"), Some(S / 2)),
        ("nsa", V2.to_owned(), Some(S / 2)),
        (
            "cs-lte-only",
            V2.replace("ps_act=33", "ps_act=2"),
            Some(10 * S),
        ),
        ("conflict", nr.replace("ps=2 ", "ps=6 "), None),
        ("no-packet", nr.replace("ps=2 ", "ps=0 "), None),
        ("unconfirmed", nr.clone(), None),
        ("missing-apn", nr.clone(), None),
    ] {
        let f = Fixture::new();
        f.put("sim2_v2", &row);
        f.put(NODE, &indication(&row, "scg=1"));
        let mut source = f.source();
        let mut service = data_cuts::service();
        let mut sample = |at| {
            let radio = source.publication().unwrap().lines[1].unwrap();
            let mut cut = data_cuts::cut(at, TWO, ONE);
            let line = cut.lines[1].as_mut().unwrap();
            line.ready = radio.unlock == 1;
            line.registration = radio.packet_code.map(|packet| bearer::Registration {
                binding: TWO,
                packet,
                advertised: radio.registration,
            });
            line.rat = if name == "unconfirmed" {
                a22x_data_service::Line::new(TWO).rat
            } else {
                Controller::packet_rat(radio)
            };
            cut
        };
        let _ = service.observe(ONE, S, sample(S)).unwrap();
        let span = deadline.unwrap_or(11 * S);
        for elapsed in [span - 1, span] {
            let now = S + elapsed;
            let apn = (name != "missing-apn").then(|| net::Apn::new(6, "example", "", "").unwrap());
            let update = service.confirm(TWO, now, sample(now), apn).unwrap();
            if deadline == Some(elapsed) {
                assert!(
                    matches!(update.effects.as_slice(),[Effect::Switch{op,..}] if op.binding==TWO),
                    "{name}"
                );
            } else {
                assert!(
                    update.effects.is_empty() && service.pending().is_none(),
                    "{name}"
                );
            }
        }
    }
}

#[test]
#[cfg(not(feature = "guest"))]
fn direct_ps_tracks_initial_sa_and_both_lte_edges_independently_per_line() {
    use a22x_data_service::net::PacketRat::{Lte, Standalone};
    for slot in 0..2 {
        for code in [2, 6] {
            for first in [33, 36] {
                let f = Fixture::new();
                let mut s = f.source();
                for (offset, act) in [first, 33, 36, 33].into_iter().enumerate() {
                    let event = 5 + offset;
                    let stamp = 10000002 + offset;
                    let mut acts = [33, 33];
                    let mut codes = [2, 2];
                    acts[slot] = act;
                    codes[slot] = code;
                    let [a, b] = acts;
                    let [p, q] = codes;
                    f.put("state",&format!("stop=0 finished=0 error=0 blocked=0 t_first=10\nd17q_v=1 d17d_v=1 d17e_run=10000000 d17d_run=10000000\nregistered=12 domain=3 state={p} act={a} scg=0\nps1_v=1 ps1_valid=1 ps1_run=10000000 ps1_owner=1 ps1_epoch=1 ps1_boundary=2 ps1_card=3 ps1_card_ns=10000001 ps1_event={event} ps1_ns={stamp} ps1_latest={event} ps1_code={p} ps1_act={a}\n"));
                    f.put("sim2_v2",&format!("version=2 run_ns=10000000 channel=195 boundary=2 card_event=3 cs_event=4 ps_event={event} epoch=1 events={event} status=READY cs={q} ps={q} cs_act=3 ps_act={b}\n"));
                    let lines = poll(&mut s);
                    for i in 0..2 {
                        if acts[i] == 36 {
                            assert_eq!(lines[i].access, NR);
                        } else {
                            assert_eq!(lines[i].access & (LTE | NR), LTE);
                        }
                        assert_eq!(lines[i].registration, if codes[i] == 6 { 5 } else { 1 });
                        assert_eq!(lines[i].packet, 2);
                        assert_eq!(lines[i].packet_code, Some(codes[i]));
                    }
                    assert_eq!(
                        crate::data::Controller::packet_rat(lines[1]),
                        if b == 36 { Standalone } else { Lte }
                    );
                }
            }
        }
    }
}
