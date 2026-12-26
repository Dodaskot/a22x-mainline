mod support;
use a22x_data_files::*;
use std::fs::{self, File, Permissions};
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use support::*;

const A: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};
const B: Binding = Binding {
    slot: Slot::Two,
    generation: 2,
};
const BOOT: u64 = 3_000_000_000;
const MONO: u64 = 500_000_000;

fn config(f: &Fixture) -> Config {
    Config {
        sms: f.dir("sms"),
        interface: Some(f.dir("interface")),
        settings: f.dir("settings"),
        markers: f.dir("markers"),
    }
}

fn open(f: &Fixture) -> Files {
    let mut files = Files::open(config(f)).unwrap();
    files.bind(A).unwrap();
    files.bind(B).unwrap();
    files
}

fn read(files: &mut Files) -> Snapshot {
    files.snapshot(BOOT, MONO).unwrap()
}

fn operation(binding: Binding, serial: u64) -> Operation {
    Operation { binding, serial }
}

fn store(binding: Binding, serial: u64, selected: Slot) -> Effect<'static> {
    Effect::Store(Store {
        op: operation(binding, serial),
        selected,
    })
}

fn switch(binding: Binding, serial: u64, s: Snapshot) -> Effect<'static> {
    Effect::Switch {
        op: operation(binding, serial),
        from: s.lane.unwrap(),
        apn: (binding.slot == Slot::Two).then(|| Apn::new(6, "fixture", "", "").unwrap()),
    }
}

#[test]
fn setting_missing_invalid_or_explicit_and_owner_are_independent() {
    let f = Fixture::new();
    let mut files = open(&f);
    let s = read(&mut files);
    assert!(matches!(s.setting(), Setting::Missing));
    assert_eq!(
        (s.selected, s.explicit, s.owner),
        (Some(Slot::One), None, Some(Slot::One))
    );
    for bad in [b"".as_slice(), b"3", b"1 2", b"\xff", b"01", &[b'2'; 4097]] {
        f.write("settings/data-sim", bad);
        let s = read(&mut files);
        assert!(matches!(s.setting(), Setting::Invalid));
        assert_eq!((s.selected, s.explicit, s.owner), (None, None, None));
    }
    f.write("settings/data-sim", " 2\r\n");
    let s = read(&mut files);
    assert_eq!(s.setting().explicit(), Some(Slot::Two));
    assert_eq!(
        (s.selected, s.explicit, s.owner),
        (Some(Slot::Two), Some(Slot::Two), None)
    );
    f.write("sms/data_lane", LANE.replace("lane=0", "lane=1"));
    assert_eq!(read(&mut files).owner, Some(Slot::Two));
    for (k, v) in [
        ("phase=5", "phase=4"),
        ("want=0", "want=1"),
        ("step=0", "step=1"),
    ] {
        f.write(
            "sms/data_lane",
            LANE.replace("lane=0", "lane=1").replace(k, v),
        );
        assert_eq!(read(&mut files).owner, None);
    }
}

#[test]
fn settings_write_uses_poll_binding_and_reports_exact_durable_file() {
    let f = Fixture::new();
    let mut files = open(&f);
    let s = read(&mut files);
    assert_eq!(
        files.apply(A, 11, BOOT, MONO, store(A, 1, Slot::Two), &s),
        Ok(Outcome::Confirmed)
    );
    let target = f.0.join("settings/data-sim");
    assert!(fs::read(&target).unwrap() == b"2\n");
    assert!(!f.0.join("settings/data-sim.new").exists());
    let old = File::open(&target).unwrap();
    let s = read(&mut files);
    assert_eq!(s.explicit, Some(Slot::Two));
    assert_eq!(
        files.apply(A, 12, BOOT, MONO, store(A, 2, Slot::Two), &s),
        Ok(Outcome::Confirmed)
    );
    assert_eq!(
        fs::metadata(&target).unwrap().ino(),
        old.metadata().unwrap().ino()
    );
    let s = read(&mut files);
    assert_eq!(
        files.apply(B, 13, BOOT, MONO, store(B, 1, Slot::One), &s),
        Ok(Outcome::Confirmed)
    );
    assert_ne!(
        fs::metadata(&target).unwrap().ino(),
        old.metadata().unwrap().ino()
    );
    assert!(fs::read(&target).unwrap() == b"1\n");
    assert!(files.uncertain().is_none());
}

#[test]
fn every_write_needs_one_fresh_unmodified_observation() {
    let f = Fixture::new();
    let mut files = open(&f);
    for case in 0..5 {
        let s = read(&mut files);
        match case {
            0 => f.write("settings/data-sim", "2\n"),
            1 => f.write("markers/a22x-data-off", ""),
            2 => f.write("sms/data_lane", LANE.replace("fail=0", "fail=1")),
            3 => f.write("interface/ifalias", "fixture ::\n"),
            _ => f.write("sms/state", STATE.replace("registered=12", "registered=13")),
        }
        assert_eq!(
            files.apply(A, 1, BOOT, MONO, store(A, 1, Slot::One), &s),
            Err(Error::Changed)
        );
        assert_eq!(
            files.apply(A, 1, BOOT, MONO, store(A, 1, Slot::One), &s),
            Err(Error::Stale)
        );
        assert!(files.uncertain().is_none());
    }
    assert!(fs::read(f.0.join("settings/data-sim")).unwrap() == b"2\n");
}

#[test]
fn writes_exactly_one_command_for_each_explicit_target() {
    for binding in [A, B] {
        let f = Fixture::new();
        if binding == A {
            f.write("settings/data-sim", "1");
            f.write("sms/data_lane", LANE.replace("lane=0", "lane=1"));
        } else {
            f.write("settings/data-sim", "2");
        }
        let mut files = open(&f);
        let s = read(&mut files);
        assert_eq!(
            files.apply(binding, 1, BOOT, MONO, switch(binding, 3, s), &s),
            Ok(Outcome::Confirmed)
        );
        // A regular synthetic file preserves the unwritten suffix. The port
        // never opens a lane with O_TRUNC, appends, or pads the command.
        let data = fs::read(f.0.join("sms/data_lane")).unwrap();
        let wanted = if binding == A {
            b"0".as_slice()
        } else {
            b"1 ipv4v6 fixture"
        };
        assert!(data.starts_with(wanted));
        assert_eq!(data.len(), LANE.len());
        assert_eq!(
            files.apply(binding, 2, BOOT, MONO, switch(binding, 3, s), &s),
            Err(Error::Stale)
        );
    }
}

#[test]
fn disabled_wrong_slot_or_missing_apn_never_switches() {
    for case in 0..7 {
        let f = Fixture::new();
        if case != 0 {
            f.write("settings/data-sim", "2")
        }
        match case {
            1 => f.write("markers/a22x-data-off", ""),
            2 => f.write("markers/a22x-radio-off", ""),
            3 => f.write("sms/data_lane", LANE.replace("want=0", "want=1")),
            4 => f.write("sms/data_lane", LANE.replace("lane=0", "lane=1")),
            _ => (),
        }
        let mut files = open(&f);
        let s = read(&mut files);
        let original = fs::read(f.0.join("sms/data_lane")).unwrap();
        let effect = match case {
            5 => Effect::Switch {
                op: operation(B, 1),
                from: s.lane.unwrap(),
                apn: None,
            },
            6 => switch(A, 1, s),
            _ => switch(B, 1, s),
        };
        assert!(files.apply(B, 1, BOOT, MONO, effect, &s).is_err());
        assert!(fs::read(f.0.join("sms/data_lane")).unwrap() == original);
        assert!(files.uncertain().is_none());
    }
}

#[test]
fn lost_interface_is_read_only_until_a_new_descriptor_is_validated() {
    let f = Fixture::new();
    let mut files = open(&f);
    let old = read(&mut files);
    files.replace_interface(None).unwrap();
    assert_eq!(
        files.apply(A, 1, BOOT, MONO, store(A, 1, Slot::Two), &old),
        Err(Error::Stale)
    );
    let s = read(&mut files);
    assert!(s.session.is_none());
    assert_eq!(
        files.apply(A, 1, BOOT, MONO, store(A, 1, Slot::Two), &s),
        Err(Error::ReadOnly)
    );
    files.replace_interface(Some(f.dir("interface"))).unwrap();
    let s = read(&mut files);
    assert!(s.session.is_some());
    assert_eq!(
        files.apply(A, 1, BOOT, MONO, store(A, 1, Slot::Two), &s),
        Ok(Outcome::Confirmed)
    );
}

#[test]
fn pdn_alias_and_monotonic_epoch_are_distinct() {
    let f = Fixture::new();
    let mut files = open(&f);
    let early = files.snapshot(BOOT, 122_000_000).unwrap();
    assert!(early.session.unwrap().ipv6.is_some());
    let live = files.snapshot(BOOT, 123_000_000).unwrap();
    assert!(live.session.unwrap().ipv6.is_none());
    assert!(live.session.unwrap().ipv4.is_some());
    let mut primary = Primary::default();
    primary.removed(69);
    assert!(!live.fresh(&mut primary, false, true, true));
    assert!(live.fresh(&mut primary, false, false, true));
    f.write("interface/ifalias", "\n");
    assert!(read(&mut files).session.unwrap().family().is_none());
    f.write("sms/state", STATE.replace("pdn=5", "pdn=3"));
    let down = read(&mut files);
    assert!(down.session.is_none());
    assert!(!down.fresh(&mut primary, false, false, true));
}

#[test]
fn missing_legacy_lane_is_never_an_explicit_owner() {
    let f = Fixture::new();
    fs::remove_file(f.0.join("sms/data_lane")).unwrap();
    let mut files = open(&f);
    let s = read(&mut files);
    assert_eq!((s.selected, s.owner, s.lane), (Some(Slot::One), None, None));
    f.write("sms/data_lane", LANE);
    assert_eq!(files.snapshot(BOOT, MONO).err(), Some(Error::Changed));
}

#[test]
fn unsafe_entries_do_not_become_missing_files_or_receive_writes() {
    for case in 0..5 {
        let f = Fixture::new();
        let mut files = open(&f);
        let path = f.0.join("settings/data-sim");
        f.write("settings/target", "1\n");
        let target = f.0.join("settings/target");
        match case {
            0 => symlink(&target, &path).unwrap(),
            1 => fs::hard_link(&target, &path).unwrap(),
            2 => fs::create_dir(&path).unwrap(),
            3 => {
                f.write("settings/data-sim", "1");
                fs::set_permissions(&path, Permissions::from_mode(0o666)).unwrap();
            }
            _ => symlink("missing", &path).unwrap(),
        }
        assert_eq!(files.snapshot(BOOT, MONO).err(), Some(Error::Node));
        assert!(fs::read(&target).unwrap() == b"1\n");
    }
}

#[test]
fn untrusted_or_replaced_directories_and_nodes_are_rejected() {
    let f = Fixture::new();
    let mut bad = config(&f);
    bad.settings = f.dir("sms/state");
    assert_eq!(Files::open(bad).err(), Some(Error::Root));
    let mut files = open(&f);
    fs::set_permissions(f.0.join("settings"), Permissions::from_mode(0o777)).unwrap();
    assert_eq!(files.snapshot(BOOT, MONO).err(), Some(Error::Root));
    assert_eq!(Files::open(config(&f)).err(), Some(Error::Root));
    for name in ["sms/state", "sms/data_lane", "interface/ifalias"] {
        let f = Fixture::new();
        let mut files = open(&f);
        let path = f.0.join(name);
        let original = fs::read(&path).unwrap();
        fs::rename(&path, f.0.join("old")).unwrap();
        f.write(name, original);
        assert_eq!(files.snapshot(BOOT, MONO).err(), Some(Error::Changed));
    }
}

#[test]
fn inode_replacement_fails_preflight_even_when_setting_text_matches() {
    let f = Fixture::new();
    f.write("settings/data-sim", "2\n");
    let mut files = open(&f);
    let s = read(&mut files);
    f.write("settings/replacement", "2\n");
    fs::rename(
        f.0.join("settings/replacement"),
        f.0.join("settings/data-sim"),
    )
    .unwrap();
    assert_eq!(
        files.apply(B, 1, BOOT, MONO, switch(B, 1, s), &s),
        Err(Error::Changed)
    );
    assert!(fs::read(f.0.join("sms/data_lane")).unwrap() == LANE.as_bytes());
}

#[test]
fn stage_collision_never_clobbers_or_follows_a_name() {
    for link in [false, true] {
        let f = Fixture::new();
        f.write("settings/data-sim", "1\n");
        let mut files = open(&f);
        let s = read(&mut files);
        if link {
            symlink("data-sim", f.0.join("settings/data-sim.new")).unwrap();
        } else {
            f.write("settings/data-sim.new", "held");
        }
        assert!(files
            .apply(A, 1, BOOT, MONO, store(A, 1, Slot::Two), &s)
            .is_err());
        assert!(files.uncertain().is_none());
        assert!(fs::read(f.0.join("settings/data-sim")).unwrap() == b"1\n");
        assert!(f.0.join("settings/data-sim.new").exists());
    }
}

#[test]
fn malformed_or_oversized_telemetry_never_publishes_an_observation() {
    let f = Fixture::new();
    let mut files = open(&f);
    for bad in [
        LANE.trim_end().to_owned(),
        LANE.replace("phase=5", "phase=5 phase=5"),
        LANE.replace("lane=0", "lane=2"),
        "lane=0\n".into(),
        "x".repeat(4097),
    ] {
        f.write("sms/data_lane", bad);
        assert!(files.snapshot(BOOT, MONO).is_err());
    }
    f.write("sms/data_lane", LANE);
    for bad in [
        STATE.trim_end().to_owned(),
        STATE.replace("pdn=5", "pdn=5 pdn=5"),
        "state=2\n".into(),
        "x".repeat(8193),
    ] {
        f.write("sms/state", bad);
        assert!(files.snapshot(BOOT, MONO).is_err());
    }
    f.write("sms/state", STATE);
    for bad in [
        "fixture invalid\n".to_owned(),
        format!("{ALIAS}{ALIAS}"),
        "x".repeat(513),
        "fixture :: v4=192.0.2.1 v4=192.0.2.1\n".into(),
    ] {
        f.write("interface/ifalias", bad);
        assert!(files.snapshot(BOOT, MONO).is_err());
    }
}

#[test]
fn dns64_is_optional_bounded_and_all_or_none() {
    let f = Fixture::new();
    let mut files = open(&f);
    assert_eq!(read(&mut files).dns64.servers().count(), 0);
    f.write("settings/dns64", "2001:db8::1\r\n2001:db8::2\n");
    assert_eq!(read(&mut files).dns64.servers().count(), 2);
    for bad in [
        "2001:db8::1\n::1",
        "2001:db8::1\n2001:db8::1",
        "fe80::1",
        "::ffff:c000:201",
        "::",
        "ff02::1",
    ] {
        f.write("settings/dns64", bad);
        assert_eq!(read(&mut files).dns64.servers().count(), 0);
    }
    f.write("settings/dns64", vec![b'1'; 257]);
    assert_eq!(read(&mut files).dns64.servers().count(), 0);
    f.write("settings/other", "2001:db8::1\n");
    fs::remove_file(f.0.join("settings/dns64")).unwrap();
    symlink("other", f.0.join("settings/dns64")).unwrap();
    assert_eq!(read(&mut files).dns64.servers().count(), 0);
}

#[test]
fn serial_generation_and_clock_rollback_invalidate_prior_authority() {
    let f = Fixture::new();
    let mut files = open(&f);
    let old = read(&mut files);
    assert_eq!(files.snapshot(BOOT, MONO - 1).err(), Some(Error::Clock));
    assert_eq!(
        files.apply(A, 1, BOOT, MONO, store(A, 2, Slot::Two), &old),
        Err(Error::Stale)
    );
    assert_eq!(files.snapshot(BOOT - 1, MONO).err(), Some(Error::Clock));
    assert_eq!(files.snapshot(BOOT, BOOT + 1).err(), Some(Error::Clock));
    let s = read(&mut files);
    assert_eq!(
        files.apply(A, 0, BOOT, MONO, store(A, 1, Slot::Two), &s),
        Err(Error::Stale)
    );
    assert_eq!(
        files.apply(B, 1, BOOT, MONO, store(A, 1, Slot::Two), &s),
        Err(Error::Stale)
    );
    files.interrupt(A).unwrap();
    assert_eq!(files.bind(A), Err(Error::Stale));
    let newer = Binding { generation: 3, ..A };
    files.bind(newer).unwrap();
    assert_eq!(
        files.apply(A, 1, BOOT, MONO, store(A, 1, Slot::Two), &s),
        Err(Error::Stale)
    );
    assert_eq!(
        files.apply(newer, 1, BOOT, MONO, store(newer, 1, Slot::Two), &s),
        Err(Error::Stale)
    );
    files.owner_lost();
    assert_eq!(files.snapshot(BOOT, MONO).err(), Some(Error::OwnerLost));
    assert_eq!(files.bind(newer), Err(Error::OwnerLost));
}

// n084 emits a single summary spread over lines. It carries run and
// registration fields alongside the counters used by data-files.
const N084_STATE: &str = concat!(
    "stop=0 finished=0 error=0 blocked=0 t_first=20\n",
    "d17q_v=1 d17d_v=1 d17e_run=20000000 d17d_run=20000000\n",
    "registered=12 domain=3 state=2 act=33 scg=0 rsrp=-92 nr_rsrp=0\n",
    "call=0xabc fs_total=18446744073709551615\n",
    "pdn=5 t_def=50 t_act=60 t_cfg=70 t_rs=7 t_ra=8 t_up=100\n",
);

#[test]
fn multiline_state_preserves_pdn_and_epoch_across_records() {
    let f = Fixture::new();
    let mut files = open(&f);
    let expected = read(&mut files);
    f.write("sms/state", N084_STATE);
    let observed = read(&mut files);
    assert!(observed == expected);
    assert!(observed.session.unwrap().ipv6.is_none());
    assert!(observed.session.unwrap().ipv4.is_some());
    f.write("sms/state", N084_STATE.replace("pdn=5", "pdn=0"));
    let down = read(&mut files);
    assert_eq!(down.status.pdn, Some(0));
    assert!(down.session.is_none());
}

#[test]
fn multiline_state_is_one_bounded_record_with_unique_complete_fields() {
    let f = Fixture::new();
    let mut files = open(&f);
    for bad in [
        N084_STATE.trim_end().to_owned(),
        N084_STATE.replace("pdn=5 ", ""),
        N084_STATE.replace("pdn=5", "pdn=\n5"),
        N084_STATE.replace("t_def=50", "t_def="),
        N084_STATE.replace("state=2", "state=2\r"),
        N084_STATE.replace("state=2", "state=2\0"),
        N084_STATE.replace("domain=3", "domain"),
        format!("\n{N084_STATE}"),
        format!("{N084_STATE}\n"),
        format!("{N084_STATE}pdn=5\n"),
        format!("{N084_STATE}registered=1\n"),
        format!("{N084_STATE}t_rs=8\n"),
        format!("{N084_STATE}d17d_run=20000000\n"),
        N084_STATE.replace("domain=3", "\n \t\n"),
    ] {
        f.write("sms/state", bad);
        assert_eq!(files.snapshot(BOOT, MONO).err(), Some(Error::Protocol));
    }
    let mut full = N084_STATE.to_owned();
    for index in 0.. {
        let field = format!("aux{index}=0\n");
        if full.len() + field.len() + 8 > 8192 {
            break;
        }
        full.push_str(&field);
    }
    full.push_str(&format!("extra={}\n", "1".repeat(8192 - full.len() - 7)));
    assert_eq!(full.len(), 8192);
    f.write("sms/state", &full);
    assert_eq!(read(&mut files).status.pdn, Some(5));
    full.insert(full.len() - 1, '1');
    f.write("sms/state", full);
    assert_eq!(files.snapshot(BOOT, MONO).err(), Some(Error::TooLarge));
}

#[test]
fn multiline_exception_excludes_data_lane_and_ifalias() {
    let f = Fixture::new();
    let mut files = open(&f);
    f.write("sms/data_lane", LANE.replacen(' ', "\n", 1));
    assert_eq!(files.snapshot(BOOT, MONO).err(), Some(Error::Protocol));
    f.write("sms/data_lane", LANE);
    f.write("interface/ifalias", ALIAS.replacen(' ', "\n", 1));
    assert_eq!(files.snapshot(BOOT, MONO).err(), Some(Error::Protocol));
}

// A 150 ms modes probe can land inside a directed settings read.
// The generation, underlying records and both slots are unchanged.
#[test]
fn replacing_the_controllers_snapshot_during_settings_read_refuses_store() {
    let f = Fixture::new();
    f.write("settings/data-sim", "2\n");
    f.write("sms/data_lane", LANE.replace("lane=0", "lane=1"));
    let mut files = open(&f);
    let initial = read(&mut files);
    assert_eq!(initial.owner, Some(Slot::Two));
    let mut later = files
        .snapshot(BOOT + 150_000_000, MONO + 150_000_000)
        .unwrap();
    later.now_ns = initial.now_ns;
    later.monotonic_ms = initial.monotonic_ms;
    assert!(later == initial);
    assert_eq!(
        files.apply(
            B,
            1,
            BOOT + 250_000_000,
            MONO + 250_000_000,
            store(B, 1, Slot::One),
            &initial
        ),
        Err(Error::Stale)
    );
    assert!(fs::read(f.0.join("settings/data-sim")).unwrap() == b"2\n");
    assert!(files.uncertain().is_none());
}

#[test]
fn passive_mode_reads_preserve_the_original_store_and_never_grant_a_new_one() {
    for case in ["original", "passive", "none", "clock", "late"] {
        let f = Fixture::new();
        f.write("settings/data-sim", "2\n");
        f.write("sms/data_lane", LANE.replace("lane=0", "lane=1"));
        let mut files = open(&f);
        let prior = (case != "none").then(|| read(&mut files));
        for n in 1..=3 {
            let at = n * 150_000_000;
            let v = files.inspect(BOOT + at, MONO + at).unwrap();
            assert_eq!(v.now_ns, BOOT + at);
            assert_eq!(v.monotonic_ms, (MONO + at) / 1_000_000);
            assert_eq!(v.owner, Some(Slot::Two));
        }
        let current = files
            .inspect(BOOT + 460_000_000, MONO + 460_000_000)
            .unwrap();
        let authority = if case == "passive" {
            current
        } else {
            prior.unwrap_or(current)
        };
        if case == "late" {
            f.write("markers/a22x-data-off", "");
        }
        let time = if case == "clock" {
            400_000_000
        } else {
            500_000_000
        };
        let result = files.apply(
            B,
            1,
            BOOT + time,
            MONO + time,
            store(B, 1, Slot::One),
            &authority,
        );
        assert_eq!(
            result,
            match case {
                "original" => Ok(Outcome::Confirmed),
                "clock" => Err(Error::Clock),
                "late" => Err(Error::Changed),
                _ => Err(Error::Stale),
            },
            "{case}"
        );
        let after = fs::read(f.0.join("settings/data-sim")).unwrap();
        assert!(after == if case == "original" { b"1\n" } else { b"2\n" });
        assert!(files.uncertain().is_none());
    }
}

#[test]
fn any_intervening_drift_or_error_during_mode_reads_revokes_the_original_store() {
    for case in [
        "lane", "marker", "state", "epoch", "identity", "failure", "clock", "binding",
    ] {
        let f = Fixture::new();
        f.write("settings/data-sim", "2\n");
        let mut files = open(&f);
        let original = read(&mut files);
        match case {
            "lane" => f.write("sms/data_lane", LANE.replace("switches=7", "switches=8")),
            "marker" => f.write("markers/a22x-data-off", ""),
            "state" => f.write("sms/state", STATE.replace("registered=12", "registered=13")),
            "epoch" => f.write("sms/state", STATE.replace("t_ra=8", "t_ra=9")),
            "identity" => {
                f.write("settings/replacement", "2\n");
                fs::rename(
                    f.0.join("settings/replacement"),
                    f.0.join("settings/data-sim"),
                )
                .unwrap();
            }
            "failure" => f.write("sms/state", "invalid\n"),
            "binding" => files.interrupt(A).unwrap(),
            _ => {}
        }
        let now = if case == "clock" { BOOT - 1 } else { BOOT + 1 };
        let observed = files.inspect(now, MONO);
        assert_eq!(
            observed.is_err(),
            matches!(case, "failure" | "clock"),
            "{case}"
        );
        match case {
            "marker" => fs::remove_file(f.0.join("markers/a22x-data-off")).unwrap(),
            "state" | "epoch" | "failure" => f.write("sms/state", STATE),
            "lane" => f.write("sms/data_lane", LANE),
            _ => {}
        }
        files.inspect(BOOT + 2, MONO + 2).unwrap();
        assert_eq!(
            files.apply(B, 1, BOOT + 3, MONO + 3, store(B, 1, Slot::One), &original),
            Err(Error::Stale),
            "{case}"
        );
        assert!(fs::read(f.0.join("settings/data-sim")).unwrap() == b"2\n");
        assert!(files.uncertain().is_none());
    }
}
