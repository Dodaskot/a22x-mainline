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
