// SPDX-License-Identifier: GPL-2.0-or-later
#![forbid(unsafe_code)]
mod support;
use a22x_admission_native::*;
use std::cell::Cell;
use support::*;

#[cfg(all(
    feature = "pair-fixture",
    not(any(feature = "standalone", feature = "legacy-writer"))
))]
#[path = "support/pair.rs"]
mod pair;

fn verify(s: Snapshot<'_>) -> Result<Digest> {
    evaluate(&s.observed, s)
}

#[test]
fn profiles_and_phases() {
    use Profile::*;
    let profiles = [PythonMm, PythonBoth, Adapter, Manager, Pair];
    let mut allowed = 0;
    for from in profiles {
        for to in profiles {
            let s = snapshot(from, to);
            let mut digests = [None; 3];
            let seen = Cell::new(0);
            let verifier = Admission(|i: &Intent<'_>| {
                seen.set(seen.get() + 1);
                let mut sample = s;
                sample.observed.phase = i.phase;
                Ok(sample)
            });
            for (index, phase) in [Phase::Review, Phase::Commit, Phase::Publish]
                .into_iter()
                .enumerate()
            {
                let intent = Intent {
                    phase,
                    ..s.observed
                };
                let got = verifier.check(&intent);
                if to == Pair && !FIXTURES {
                    assert_eq!(got, Err("unreviewed-pair"));
                } else {
                    let sum = got.unwrap();
                    assert_ne!(sum, [0; 32]);
                    digests[index] = Some(sum);
                    allowed += 1;
                }
            }
            assert_eq!(seen.get(), 3);
            assert!(digests.windows(2).all(|pair| pair[0] == pair[1]));
        }
    }
    assert_eq!(allowed, if FIXTURES { 75 } else { 60 });
    println!("profiles: {allowed} accepted of 75 phase checks");
}

#[test]
fn phase_failure_is_not_cached() {
    let s = snapshot(Profile::Manager, Profile::PythonMm);
    let stale = Admission(|_: &Intent<'_>| Ok(s));
    let publish = Intent {
        phase: Phase::Publish,
        ..s.observed
    };
    assert!(stale.check(&s.observed).is_ok());
    assert_eq!(stale.check(&publish), Err("stale-admission"));
    let fresh = Admission(|i: &Intent<'_>| {
        let mut sample = s;
        sample.observed.phase = i.phase;
        match i.phase {
            Phase::Review => Ok(sample),
            Phase::Commit => Err("collector-failed"),
            Phase::Publish => {
                sample.host.guards.mm_pending = Mark::Present;
                Ok(sample)
            }
        }
    });
    assert!(fresh.check(&s.observed).is_ok());
    assert_eq!(
        fresh.check(&Intent {
            phase: Phase::Commit,
            ..s.observed
        }),
        Err("collector-failed")
    );
    assert_eq!(fresh.check(&publish), Err("mm-transition-pending"));
}

#[test]
fn intent_changes_and_bad_versions() {
    let s = snapshot(Profile::PythonMm, Profile::Manager);
    let intent = s.observed;
    for newer in [
        Intent {
            running: Profile::Adapter,
            ..intent
        },
        Intent {
            target: Profile::Pair,
            ..intent
        },
        Intent {
            boot_pin: OTHER,
            ..intent
        },
        Intent {
            running_receipt: PIN,
            ..intent
        },
        Intent {
            target_manifest: OTHER,
            ..intent
        },
        Intent { mm: None, ..intent },
        Intent {
            ofono: Some(PIN),
            ..intent
        },
    ] {
        assert_eq!(evaluate(&newer, s), Err("stale-admission"));
    }
    for pin in [
        "",
        "abc",
        "A".repeat(64).as_str(),
        "0".repeat(64).as_str(),
        &PIN[..63],
    ] {
        let bad = Intent {
            mm: Some(pin),
            ..intent
        };
        assert_eq!(
            verify(Snapshot { observed: bad, ..s }),
            Err("wrong-components")
        );
        let bad = Intent {
            boot_pin: pin,
            ..intent
        };
        assert_eq!(
            verify(Snapshot { observed: bad, ..s }),
            Err("invalid-intent")
        );
    }
    for version in [
        "0.1.0", "0.1.1", "0.1.2", "0.1.3", "0.1.4", "0.1.5", "0.1.8",
    ] {
        let legacy = matches!(version, "0.1.0" | "0.1.1");
        let mut v = s;
        v.versions.manager = Some(version);
        v.host.manager.unit_hash = if legacy { MM_UNIT } else { INBOX_UNIT };
        assert!(verify(v).is_ok());
        v.host.manager.unit_hash = if legacy { INBOX_UNIT } else { MM_UNIT };
        assert_eq!(verify(v), Err("wrong-mm-profile"));
    }
    for version in [
        None,
        Some("0.1.9"),
        Some("0.1.6"),
        Some("0.1.7"),
        Some("0.1.8\n"),
    ] {
        let mut bad = s;
        bad.versions.manager = version;
        assert!(verify(bad).is_err());
    }
}

#[test]
fn synthetic_profile_has_no_shipping_exception() {
    let mut s = snapshot(Profile::PythonMm, Profile::Pair);
    assert_eq!(verify(s).is_ok(), FIXTURES);
    assert_eq!(check_start([&cold(1), &cold(2)]).is_ok(), FIXTURES);
    for f in [
        (PIN, MANAGER, ADAPTER),
        (MANIFEST, OTHER, ADAPTER),
        (MANIFEST, MANAGER, OTHER),
    ] {
        let mut bad = s;
        bad.observed.target_manifest = f.0;
        bad.observed.mm = Some(f.1);
        bad.observed.ofono = Some(f.2);
        assert!(verify(bad).is_err());
    }
    let mut older = s;
    older.versions.adapter = Some("0.1.5");
    assert!(verify(older).is_err());
    let mut older = s;
    older.versions.userspace = "0.2.1+rust.12";
    assert!(verify(older).is_err());
    s.observed.target = Profile::Manager;
    s.observed.ofono = None;
    s.versions.adapter = None;
    assert_eq!(verify(s).is_ok(), FIXTURES);
    s.versions.manager = Some("0.1.8");
    assert!(verify(s).is_err());
}

#[test]
fn run_ns_validation_is_independent_of_line_tokens() {
    for g in [1, 2, 100, u64::MAX - 1] {
        assert_eq!(generation([g, g]), Ok(g));
    }
    for values in [[0, 0], [1, 0], [1, 2], [u64::MAX; 2]] {
        assert_eq!(generation(values), Err("mm-generation"));
    }
}

type Change = fn(&mut Snapshot<'static>);
fn denied(changes: &[Change]) {
    let base = snapshot(Profile::Pair, Profile::Manager);
    assert!(verify(base).is_ok());
    for (i, change) in changes.iter().enumerate() {
        let mut s = base;
        change(&mut s);
        assert!(verify(s).is_err(), "unexpected admission at mutation {i}");
    }
    println!("rejected all {} mutations", changes.len());
}

#[test]
fn mandatory_retirement_and_clean_guards() {
    denied(&[
        |s| s.attempts = None,
        |s| s.attempts = Some(3),
        |s| s.host.guards.mm_pending = Mark::Present,
        |s| s.host.guards.inbox_entry = Mark::Unknown,
        |s| s.host.guards.confirming = Mark::Present,
        |s| s.host.guards.archive_pending = Mark::Unknown,
        |s| s.host.guards.prepared = Mark::Present,
        |s| s.host.guards.active = Mark::Present,
        |s| s.host.guards = Guards::default(),
        |s| s.host.manager.unit.active = "active",
        |s| s.host.manager.unit.main_pid = 123,
        |s| s.host.manager.unit.control_pid = 123,
        |s| s.host.manager.unit.restarts = 1,
        |s| s.host.adapter.unit.active = "activating",
        |s| s.host.adapter.unit.main_pid = 200,
        |s| s.host.adapter.unit.restarts = 1,
        |s| s.host.adapter.python.active = "active",
        |s| s.retired.manager = None,
        |s| s.retired.adapter = None,
        |s| s.retired.manager.as_mut().unwrap().restarts = 1,
        |s| s.retired.manager.as_mut().unwrap().receipt = PIN,
        |s| s.retired.adapter.as_mut().unwrap().bus_id = "changed",
        |s| s.retired.adapter.as_mut().unwrap().status = Seal::default(),
        |s| s.retired.adapter.as_mut().unwrap().pending = Some(1),
        |s| s.retired.adapter.as_mut().unwrap().pending = None,
        |s| s.retired.adapter.as_mut().unwrap().uncertain = Some(1),
        |s| s.retired.adapter.as_mut().unwrap().clean_exit = false,
        |s| s.retired.adapter.as_mut().unwrap().owner = MM,
        |s| s.retired.adapter.as_mut().unwrap().ordinal = 20,
        |s| s.retired.manager.as_mut().unwrap().ordinal = 18,
        |s| s.retired.run_ns = Some([41, 42]),
        |s| s.retired.run_ns = None,
        |s| s.retired.generations = None,
        |s| s.retired.generations = Some([1, 0]),
    ]);
    for p in [Profile::Manager, Profile::Adapter] {
        let mut s = snapshot(p, Profile::PythonMm);
        assert!(verify(s).is_ok());
        s.retired = snapshot(Profile::PythonMm, Profile::PythonBoth).retired;
        assert_eq!(verify(s), Err("missing-retirement"));
    }
}

#[test]
fn all_material_changes_bind_the_receipt() {
    let base = snapshot(Profile::Pair, Profile::Manager);
    let expected = verify(base).unwrap();
    assert_eq!(
        expected.map(|b| format!("{b:02x}")).join(""),
        "abf631455c002ebd287748088d48335629bd2efc09f40566873c7b1847ab7df8"
    );
    let changes: &[Change] = &[
        |s| s.host.inventory.policy = seal(12),
        |s| s.host.inventory.guard = seal(13),
        |s| s.host.inventory.selector = seal(14),
        |s| s.host.inventory.layout = seal(15),
        |s| {
            s.host.bus.systemd = [Owner {
                name: ":1.1",
                pid: 1,
                uid: 0,
            }; 2]
        },
        |s| s.host.bus.exe_stamp += 1,
        |s| s.host.bus.exe_size += 1,
        |s| s.host.manager.unit.active = "failed",
        |s| s.attempts = Some(2),
        |s| s.observed.target_manifest = OTHER,
        |s| s.observed.mm = Some(PIN),
        |s| s.observed.boot_pin = OTHER,
        |s| s.retired.manager.as_mut().unwrap().owner.pid += 2,
        |s| s.retired.adapter.as_mut().unwrap().owner.name = ":1.55",
        |s| s.retired.run_ns = Some([456; 2]),
        |s| s.retired.generations = Some([102, 101]),
        |s| s.retired.manager.as_mut().unwrap().status = seal(10),
        |s| debian(&mut s.host),
    ];
    let mut seen = std::collections::BTreeSet::from([expected]);
    for change in changes {
        let mut s = base;
        change(&mut s);
        assert!(seen.insert(verify(s).unwrap()));
    }
    assert_eq!(seen.len(), changes.len() + 1);
    println!(
        "baseline transcript {}",
        expected.map(|b| format!("{b:02x}")).join("")
    );
}

#[test]
fn pid_one_dbus_and_unit_conflicts() {
    denied(&[
        |s| s.host.inventory.policy.measured = [0; 32],
        |s| s.host.inventory.layout.expected = [99; 32],
        |s| s.host.inventory.guard = seal(0),
        |s| s.host.inventory.selector.measured = [7; 32],
        |s| s.host.bus.id = "invalid",
        |s| s.host.bus.systemd[0].name = ":1.9",
        |s| {
            s.host.bus.systemd = [Owner {
                name: ":1.0",
                uid: 1,
                pid: 1,
            }; 2]
        },
        |s| {
            s.host.bus.systemd = [Owner {
                name: ":1.0",
                uid: 0,
                pid: 2,
            }; 2]
        },
        |s| {
            s.host.bus.systemd = [Owner {
                name: "org.freedesktop.systemd1",
                uid: 0,
                pid: 1,
            }; 2]
        },
        |s| s.host.bus.daemon_pid = 1,
        |s| s.host.bus.daemon_pid = 25,
        |s| s.host.bus.daemon[1].process.ino += 1,
        |s| s.host.bus.daemon[1].main_pid += 1,
        |s| s.host.bus.daemon.iter_mut().for_each(|d| d.kind = "simple"),
        |s| {
            s.host
                .bus
                .daemon
                .iter_mut()
                .for_each(|d| d.active = "activating")
        },
        |s| {
            s.host
                .bus
                .daemon
                .iter_mut()
                .for_each(|d| d.drop_ins = "override.conf")
        },
        |s| s.host.bus.trusted_metadata = false,
        |s| s.host.bus.trusted_exe.ino += 1,
        |s| s.host.bus.exe_stamp = 0,
        |s| s.host.mm_owner = Name::Taken(MM),
        |s| s.host.mm_owner = Name::Unknown,
        |s| s.host.ofono_owner = Name::Taken(OFONO),
        |s| s.host.ofono_owner = Name::Unknown,
        |s| s.host.manager.unit.id = "other.service",
        |s| s.host.manager.unit.load = "masked",
        |s| s.host.manager.unit.fragment = "/etc/systemd/system/a22x-modemd.service",
        |s| s.host.manager.unit.drop_ins = "",
        |s| s.host.manager.kind = "simple",
        |s| s.host.manager.bus_name = "org.ofono",
        |s| s.host.manager.restart = "on-failure",
        |s| s.host.manager.unit_hash = PIN,
        |s| s.host.manager.generation_hash = PIN,
        |s| s.host.manager.dispatch_hash = PIN,
        |s| s.host.manager.policy_hash = PIN,
        |s| s.host.manager.boot_policy_hash = PIN,
        |s| s.host.manager.installed_policy_count = 2,
        |s| s.host.manager.installed_policy_count = 0,
        |s| s.host.adapter.unit_hash = PIN,
        |s| s.host.adapter.python_hash = PIN,
        |s| s.host.adapter.ready_hash = PIN,
        |s| s.host.adapter.kind = "dbus",
        |s| s.host.adapter.bus_name = "org.ofono",
        |s| s.host.adapter.restart = "always",
        |s| s.host.store.sub_state = "running",
        |s| s.host.store.unit.active = "failed",
        |s| s.host.store.unit.main_pid = 123,
        |s| s.host.store.unit.control_pid = 123,
        |s| s.host.store.unit_hash = PIN,
        |s| s.host.store.job = (1, "/"),
        |s| s.host.store.job = (0, "/pending"),
    ]);
}

#[test]
fn stock_activation_has_only_the_checked_debian_exception() {
    let mut baseline = snapshot(Profile::Adapter, Profile::Manager);
    debian(&mut baseline.host);
    assert!(verify(baseline).is_ok());
    let changes: &[Change] = &[
        |s| s.host.stock.manager_descriptor = Activation::Multiple,
        |s| s.host.stock.manager_descriptor = Activation::Unknown,
        |s| s.host.stock.manager_descriptor = Activation::Absent,
        |s| {
            s.host.stock.manager_descriptor = Activation::Single {
                path: "/other",
                sha256: DEBIAN_MM,
            }
        },
        |s| {
            s.host.stock.manager_descriptor = Activation::Single {
                path: DEBIAN_FILE,
                sha256: PIN,
            }
        },
        |s| s.host.stock.manager_activatable = Some(false),
        |s| s.host.stock.manager_activatable = None,
        |s| s.host.stock.manager.load = "not-found",
        |s| s.host.stock.manager.file = FileState::Unknown,
        |s| s.host.stock.manager.file = FileState::Other,
        |s| s.host.stock.manager.active = "active",
        |s| s.host.stock.manager.drop_ins = "90-extra.conf",
        |s| s.host.stock.manager.fragment = "/other",
        |s| s.host.stock.manager = host().stock.manager,
        // A runtime mask in /run (BOOT's own) is accepted; see below.
        |s| s.host.stock.alias.load = "loaded",
        |s| s.host.stock.alias.fragment = "/other",
        |s| {
            let u = &mut s.host.stock.alias;
            u.load = "masked";
            u.fragment = "/etc/systemd/system/dbus-org.freedesktop.ModemManager1.service";
            u.file = FileState::Masked(u.fragment)
        },
        |s| {
            s.host.stock.adapter_descriptor = Activation::Single {
                path: DEBIAN_FILE,
                sha256: DEBIAN_MM,
            }
        },
        |s| s.host.stock.adapter_activatable = Some(true),
        |s| s.host.stock.adapter_activatable = None,
        |s| s.host.stock.adapter.id = STOCK_MM,
        |s| s.host.stock.adapter.active = "activating",
    ];
    for (i, change) in changes.iter().enumerate() {
        let mut s = baseline;
        change(&mut s);
        assert!(verify(s).is_err(), "unexpected activation accepted at {i}");
    }
    println!("rejected all {} activation mutations", changes.len());
    // BOOT's runtime mask stands in for the administrator's.
    let mut s = baseline;
    let u = &mut s.host.stock.manager;
    u.fragment = "/run/systemd/system/ModemManager.service";
    u.file = FileState::Masked(u.fragment);
    assert!(verify(s).is_ok(), "runtime mask");
}

const ETC_ALIAS: &str = "/etc/systemd/system/dbus-org.freedesktop.ModemManager1.service";
const RUN_MASK: &str = "/run/systemd/system/ModemManager.service";
const TWEAKS: &str = "/usr/lib/systemd/system/ModemManager.service.d/mobile-tweaks.conf";

/// Mobian: BOOT's runtime mask, and the package's enabled alias in /etc.
fn mobian(s: &mut Snapshot<'static>, load: &'static str) {
    debian(&mut s.host);
    let m = &mut s.host.stock.manager;
    m.fragment = RUN_MASK;
    m.file = FileState::Masked(RUN_MASK);
    let u = &mut s.host.stock.alias;
    u.file = FileState::NamesManager(ETC_ALIAS);
    u.load = load;
    u.fragment = RUN_MASK;
}

#[test]
fn an_enabled_alias_follows_only_the_masked_manager() {
    let base = snapshot(Profile::Adapter, Profile::Manager);
    let mut plain = base;
    debian(&mut plain.host);
    let mut runtime = plain;
    runtime.host.stock.manager.fragment = RUN_MASK;
    runtime.host.stock.manager.file = FileState::Masked(RUN_MASK);
    let runtime = verify(runtime).unwrap();
    let mut error = base;
    mobian(&mut error, "error");
    let error = verify(error).unwrap();
    let mut masked = base;
    mobian(&mut masked, "masked");
    // The transcript binds the followed fragment, not the load wording.
    assert_eq!(verify(masked).unwrap(), error);
    assert_ne!(error, runtime);
    // The administrator's mask, and no activation descriptor at all.
    let mut etc = base;
    mobian(&mut etc, "error");
    etc.host.stock.manager.fragment = "/etc/systemd/system/ModemManager.service";
    etc.host.stock.manager.file = FileState::Masked(etc.host.stock.manager.fragment);
    etc.host.stock.alias.fragment = etc.host.stock.manager.fragment;
    assert!(verify(etc).is_ok());
    let mut quiet = base;
    mobian(&mut quiet, "error");
    quiet.host.stock.manager_descriptor = Activation::Absent;
    quiet.host.stock.manager_activatable = Some(false);
    assert!(verify(quiet).is_ok());
    let changes: &[Change] = &[
        // The manager is not masked.
        |s| s.host.stock.manager = host().stock.manager,
        |s| s.host.stock.manager.file = FileState::Other,
        |s| s.host.stock.manager.file = FileState::NamesManager(RUN_MASK),
        // systemd's view differs from the manager's mask.
        |s| s.host.stock.alias.fragment = "/etc/systemd/system/ModemManager.service",
        |s| s.host.stock.alias.fragment = "/usr/lib/systemd/system/ModemManager.service",
        |s| s.host.stock.alias.fragment = ETC_ALIAS,
        |s| s.host.stock.alias.fragment = "",
        |s| s.host.stock.alias.load = "loaded",
        |s| s.host.stock.alias.load = "not-found",
        |s| s.host.stock.alias.active = "active",
        |s| s.host.stock.alias.active = "failed",
        |s| s.host.stock.alias.id = STOCK_MM,
        |s| s.host.stock.alias.drop_ins = "/other.conf",
        // Its own place: an alias name in a unit directory only.
        |s| {
            s.host.stock.alias.file =
                FileState::NamesManager("/tmp/dbus-org.freedesktop.ModemManager1.service")
        },
        |s| s.host.stock.alias.file = FileState::NamesManager("/etc/systemd/system/other.service"),
        |s| s.host.stock.alias.file = FileState::NamesManager("relative"),
        |s| s.host.stock.alias.file = FileState::Other,
        |s| s.host.stock.alias.file = FileState::Masked(RUN_MASK),
        // Only the MM alias may name the manager.
        |s| {
            let u = &mut s.host.stock.adapter;
            u.file = FileState::NamesManager("/etc/systemd/system/ofono.service");
            u.load = "error";
            u.fragment = RUN_MASK;
        },
    ];
    let mut baseline = base;
    mobian(&mut baseline, "error");
    for (i, change) in changes.iter().enumerate() {
        let mut s = baseline;
        change(&mut s);
        assert!(verify(s).is_err(), "unexpected alias accepted at {i}");
    }
    let mut r1 = r1(false);
    r1.legacy.file = FileState::NamesManager("/etc/systemd/system/a22x-ofono-native.service");
    r1.legacy.load = "error";
    assert!(r1.before_selection(PIN, OTHER).is_err());
}

#[test]
fn vendor_drop_ins_are_inert_only_on_a_masked_stock_unit() {
    let base = snapshot(Profile::Adapter, Profile::Manager);
    let mut masked = base;
    mobian(&mut masked, "error");
    let plain = verify(masked).unwrap();
    for paths in [
        TWEAKS,
        "/usr/lib/systemd/system/ModemManager.service.d/mobile-tweaks.conf /etc/systemd/system/ModemManager.service.d/override.conf",
    ] {
        let mut s = masked;
        s.host.stock.manager.drop_ins = paths;
        // Inert files: the same approval as without them.
        assert_eq!(verify(s), Ok(plain), "{paths}");
    }
    let mut s = masked;
    s.host.stock.alias.drop_ins = TWEAKS;
    assert!(verify(s).is_ok());
    let mut ofono = base;
    let u = &mut ofono.host.stock.adapter;
    u.load = "masked";
    u.fragment = "/etc/systemd/system/ofono.service";
    u.file = FileState::Masked(u.fragment);
    u.drop_ins = "/usr/lib/systemd/system/ofono.service.d/tweaks.conf";
    assert!(verify(ofono).is_ok());
    for paths in [
        "90-extra.conf",
        "/usr/lib/systemd/system/ModemManager.service.d/mobile-tweaks.txt",
        "/usr/lib/systemd/system/ModemManager.service.d/.conf",
        "/usr/lib/systemd/system/ofono.service.d/tweaks.conf",
        "/usr/lib/systemd/system/service.d/tweaks.conf",
        "/usr/lib/systemd/system/ModemManager.service.d/sub/x.conf",
        "/tmp/ModemManager.service.d/x.conf",
        "/usr/lib/systemd/system/ModemManager.service.d/a.conf  /x.conf",
        " /usr/lib/systemd/system/ModemManager.service.d/a.conf",
    ] {
        let mut s = masked;
        s.host.stock.manager.drop_ins = paths;
        assert!(verify(s).is_err(), "{paths}");
    }
    // Not masked: the drop-in would change a startable unit.
    let mut s = base;
    s.host.stock.manager.drop_ins = TWEAKS;
    assert!(verify(s).is_err());
    let mut s = base;
    s.host.stock.adapter.drop_ins = "/usr/lib/systemd/system/ofono.service.d/tweaks.conf";
    assert!(verify(s).is_err());
    // R1's own units keep refusing any drop-in, masked or not.
    let mut h = r1(false);
    h.legacy.load = "masked";
    h.legacy.fragment = "/etc/systemd/system/a22x-ofono-native.service";
    h.legacy.file = FileState::Masked(h.legacy.fragment);
    assert!(h.before_selection(PIN, OTHER).is_ok());
    h.legacy.drop_ins = "/etc/systemd/system/a22x-ofono-native.service.d/x.conf";
    assert!(h.before_selection(PIN, OTHER).is_err());
}

#[test]
fn exact_exec_and_daemon_arguments() {
    let base = snapshot(Profile::Adapter, Profile::PythonMm);
    for argv in [
        &ARGS[..ARGS.len() - 1],
        b"/usr/bin/dbus-daemon\0--system\0--address=systemd:\0",
        b"/usr/bin/dbus-daemon\0--system\0--address=systemd:\0--systemd-activation\0--system\0",
        b"/usr/bin/dbus-daemon\0--system\0--address=systemd:\0--systemd-activation\0--extra\0",
        b"/bin/dbus-daemon\0--system\0--address=systemd:\0--systemd-activation\0",
        &[0u8; 1025],
    ] {
        let mut s = base;
        s.host.bus.argv = argv;
        assert_eq!(verify(s), Err("unverified-system-bus"));
    }
    let mut accepted = base;
    accepted.host.bus.argv =
        b"/usr/bin/dbus-daemon\0--systemd-activation\0--nofork\0--system\0--address=systemd:\0";
    assert_eq!(verify(accepted), verify(base));
    for e in [
        EXEC.replace("mm-exec", "other"),
        EXEC.replace("status", "argv[]="),
        EXEC.replace("status", "path="),
        EXEC.replace(" }", " } extra"),
        EXEC.replace("status", "\n"),
    ] {
        let mut s = base;
        s.host.manager.exec_start = &e;
        assert_eq!(verify(s), Err("wrong-mm-exec"));
    }
    for n in [
        ":1.",
        ":1.01",
        ":1.4294967296",
        ":1.+0",
        ":1.3\0",
        ":2.1",
        "org.ofono",
    ] {
        let mut s = base;
        s.retired.adapter.as_mut().unwrap().owner.name = n;
        assert_eq!(verify(s), Err("bad-unique-name"));
    }
}

#[test]
fn same_version_syntax_as_the_selector() {
    let base = snapshot(Profile::PythonMm, Profile::Adapter);
    for v in ["", "-x", ".x", "1:3", "β", "1/a", "a\n", &"x".repeat(64)] {
        let mut s = base;
        s.versions.userspace = v;
        assert_eq!(verify(s), Err("component-version"));
        let mut s = base;
        s.versions.adapter = Some(v);
        assert_eq!(verify(s), Err("component-version"));
    }
    let mut allowed = base;
    let version = "x".repeat(63);
    allowed.versions.userspace = &version;
    assert!(verify(allowed).is_ok());
}

fn active_python(s: &mut Snapshot<'static>) {
    s.host.manager.unit.active = "active";
    s.host.manager.unit.main_pid = MM.pid;
    s.host.mm_owner = Name::Taken(MM);
}

#[test]
fn planning_never_confers_the_right_to_handover() {
    use Profile::*;
    for running in [PythonMm, PythonBoth, Adapter, Manager, Pair] {
        let mut s = snapshot(running, Manager);
        let stopped = handover(&s.observed, s).unwrap();
        assert_ne!(stopped, verify(s).unwrap());
        active_python(&mut s);
        let mut expected = None;
        for phase in [Phase::Review, Phase::Commit, Phase::Publish] {
            s.observed.phase = phase;
            if matches!(running, Manager | Pair) {
                assert!(verify(s).is_err());
            } else {
                let digest = verify(s).unwrap();
                assert_ne!(digest, stopped);
                assert_eq!(*expected.get_or_insert(digest), digest);
            }
            assert!(handover(&s.observed, s).is_err());
        }
        s.host.manager.unit.active = "inactive";
        s.host.manager.unit.main_pid = 0;
        assert!(verify(s).is_err());
        assert!(handover(&s.observed, s).is_err());
        s.host.mm_owner = Name::Free;
        assert_eq!(handover(&s.observed, s).unwrap(), stopped);
    }
}

#[test]
fn live_python_requires_the_existing_root_owner_and_its_pinned_service() {
    let mut baseline = snapshot(Profile::Adapter, Profile::Manager);
    active_python(&mut baseline);
    let digest = verify(baseline).unwrap();
    let changes: &[Change] = &[
        |s| s.host.mm_owner = Name::Unknown,
        |s| s.host.mm_owner = Name::Free,
        |s| s.host.mm_owner = Name::Taken(Owner { uid: 1, ..MM }),
        |s| s.host.mm_owner = Name::Taken(Owner { pid: 99, ..MM }),
        |s| s.host.mm_owner = Name::Taken(Owner { name: ":1.0", ..MM }),
        |s| s.host.manager.unit.main_pid = 0,
        |s| s.host.manager.unit.main_pid = 1,
        |s| s.host.manager.unit.control_pid = 2,
        |s| s.host.manager.unit.active = "activating",
        |s| s.host.manager.unit.restarts = 1,
        |s| s.host.manager.unit.fragment = "/other",
        |s| s.host.inventory.policy.measured = [9; 32],
        |s| s.host.guards.prepared = Mark::Present,
        |s| s.host.ofono_owner = Name::Taken(OFONO),
        |s| s.retired.adapter = None,
        |s| s.retired.adapter.as_mut().unwrap().owner = MM,
        |s| s.retired.adapter.as_mut().unwrap().pending = None,
    ];
    for f in changes {
        let mut sample = baseline;
        f(&mut sample);
        assert!(verify(sample).is_err());
        assert!(handover(&sample.observed, sample).is_err());
    }
    let mut changed = baseline;
    changed.host.mm_owner = Name::Taken(Owner {
        name: ":1.777",
        ..MM
    });
    assert_ne!(verify(changed).unwrap(), digest);
}

#[test]
fn separate_native_start_never_relaxes_the_previous_profile() {
    const EXECUTABLE: &str = "{ path=/run/a22x/libexec/a22x-mm-launch ; argv[]=/run/a22x/libexec/a22x-mm-launch ; ignore_errors=no ; status=0/0 }";
    let old = cold(1).host;
    assert!(old.native_start(MM.pid, PIN, &[73]).is_err());
    let mut native = old;
    native.manager.unit_hash = LAUNCH_UNIT;
    native.manager.dispatch_hash = PIN;
    native.manager.exec_start = EXECUTABLE;
    let digest = native.native_start(MM.pid, PIN, &[73]).unwrap();
    assert_ne!(digest, [0; 32]);
    assert!(native.native_start(OFONO.pid, PIN, &[73]).is_err());
    assert!(native.native_start(MM.pid, OTHER, &[73]).is_err());
    assert!(native.native_start(MM.pid, PIN, &[73, 74]).is_err());
    let mut previous = snapshot(Profile::PythonMm, Profile::Manager);
    previous.host.manager.unit_hash = LAUNCH_UNIT;
    previous.host.manager.dispatch_hash = PIN;
    previous.host.manager.exec_start = EXECUTABLE;
    assert_eq!(verify(previous), Err("wrong-mm-exec"));
    let changes: &[fn(&mut Host<'static>)] = &[
        |h| h.manager.exec_start = EXEC,
        |h| h.manager.dispatch_hash = DISPATCH,
        |h| h.manager.unit_hash = INBOX_UNIT,
        |h| h.manager.generation_hash = PIN,
        |h| h.manager.boot_policy_hash = PIN,
        |h| h.manager.restart = "on-failure",
        |h| h.manager.unit.active = "active",
        |h| h.manager.unit.restarts = 1,
        |h| h.bus.systemd[1].pid = 2,
        |h| h.mm_owner = Name::Taken(MM),
        |h| h.ofono_owner = Name::Unknown,
        |h| h.stock.manager_activatable = Some(true),
        |h| h.store.conditions = &[],
        |h| h.guards.confirming = Mark::Present,
        |h| h.guards.mm_pending = Mark::Unknown,
        |h| h.guards.prepared = Mark::Present,
        |h| h.adapter.unit.active = "active",
    ];
    for f in changes {
        let mut h = native;
        f(&mut h);
        assert!(h.native_start(MM.pid, PIN, &[73]).is_err());
    }
    for blocked in [DISPATCH, GENERATION] {
        let mut h = native;
        h.manager.dispatch_hash = blocked;
        assert!(h.native_start(MM.pid, blocked, &[73]).is_err());
    }
}

#[test]
fn cold_store_queue_is_bound_to_the_preselection_receipt_only() {
    let unit = (
        "a22x-sms-store.service",
        "/org/freedesktop/systemd1/unit/a22x_2dsms_2dstore_2eservice",
    );
    let job = (42, "/org/freedesktop/systemd1/job/42");
    let check = |job, id| WaitingStore::checked(job, id, unit, "start", "waiting").unwrap();
    let mut cold = r1(false);
    let idle = cold.before_selection(PIN, OTHER).unwrap();
    cold.store.job = job;
    cold.store.conditions = &[Condition {
        result: 0,
        ..SKIPPED
    }];
    cold.store.condition_result = Some(true);
    assert!(cold.before_selection(PIN, OTHER).is_err());
    cold.store.waiting_start = Some(check(job, 42));
    let admitted = cold.before_selection(PIN, OTHER).unwrap();
    assert_ne!(idle, admitted);
    let mut changed = cold;
    changed.store.job = (43, "/org/freedesktop/systemd1/job/43");
    assert!(changed.before_selection(PIN, OTHER).is_err());
    changed.store.waiting_start = Some(check(changed.store.job, 43));
    assert_ne!(admitted, changed.before_selection(PIN, OTHER).unwrap());
    let edits: [fn(&mut Store<'_>); 8] = [
        |s| s.job = (0, "/"),
        |s| s.unit.main_pid = 200,
        |s| s.unit.control_pid = 200,
        |s| s.unit.active = "active",
        |s| s.sub_state = "running",
        |s| s.conditions = &[SKIPPED],
        |s| s.condition_result = None,
        |s| s.unit_hash = PIN,
    ];
    for edit in edits {
        let mut bad = cold;
        edit(&mut bad.store);
        assert!(bad.before_selection(PIN, OTHER).is_err());
    }
    let mut launching = r1(true);
    launching.store.job = cold.store.job;
    launching.store.waiting_start = cold.store.waiting_start;
    assert_eq!(
        launching.native_start(MM.pid, PIN, OTHER),
        Err("store-job-pending")
    );
    let mut legacy = snapshot(Profile::PythonMm, Profile::PythonMm);
    legacy.host.store = cold.store;
    assert_eq!(verify(legacy), Err("store-job-pending"));
}

#[test]
fn r1_boundaries_do_not_substitute_for_one_another() {
    let mut idle = r1(false);
    idle.store.condition_result = None;
    idle.store.conditions = &[];
    let approved = idle.before_selection(PIN, OTHER).unwrap();
    assert_ne!(approved, [0; 32]);
    assert!(idle.native_start(MM.pid, PIN, OTHER).is_err());
    let active = r1(true);
    assert!(active.before_selection(PIN, OTHER).is_err());
    assert!(active.native_start(OFONO.pid, PIN, OTHER).is_err());
    let launch = active.native_start(MM.pid, PIN, OTHER).unwrap();
    assert_ne!(launch, approved);
    let mut previous = host();
    previous.manager = active.manager;
    assert!(previous.native_start(MM.pid, PIN, &[73]).is_err());
    let mut changed = active;
    changed.inventory.policy = seal(88);
    assert_ne!(launch, changed.native_start(MM.pid, PIN, OTHER).unwrap());
    for (launcher, ready) in [
        (PIN, PIN),
        (OTHER, PIN),
        (DISPATCH, OTHER),
        (PIN, OFONO_READY),
        ("", OTHER),
    ] {
        let mut sample = active;
        sample.manager.dispatch_hash = launcher;
        sample.adapter.ready_hash = ready;
        if launcher == OTHER {
            assert!(sample.native_start(MM.pid, PIN, OTHER).is_err());
        } else {
            assert!(sample.native_start(MM.pid, launcher, ready).is_err());
        }
    }
}

#[test]
fn r1_competitors_or_uncertain_inventory_always_refuse() {
    let changes: &[fn(&mut R1Host<'static>)] = &[
        |h| h.legacy.file = FileState::Other,
        |h| h.legacy.drop_ins = "x",
        |h| h.adapter_alias.active = "active",
        |h| h.adapter_alias.load = "loaded",
        |h| h.adapter_alias.id = "ofono.service",
        |h| h.stock.adapter_activatable = Some(true),
        |h| h.stock.adapter_descriptor = Activation::Multiple,
        |h| h.stock.adapter.file = FileState::Unknown,
        |h| h.stock.manager_descriptor = Activation::Unknown,
        |h| h.stock.manager_activatable = None,
        |h| h.direct_competitor = Mark::Unknown,
        |h| h.direct_competitor = Mark::Present,
        |h| h.extra_provider = Mark::Present,
        |h| h.extra_provider = Mark::Unknown,
        |h| h.bus.systemd[0].pid = 2,
        |h| h.bus.daemon[0].main_pid = MM.pid,
        |h| h.inventory.guard.measured = [0; 32],
        |h| h.mm_owner = Name::Taken(MM),
        |h| h.ofono_owner = Name::Unknown,
        |h| h.ofono_owner = Name::Taken(OFONO),
        |h| h.guards.prepared = Mark::Present,
        |h| h.guards.active = Mark::Unknown,
        |h| h.guards.mm_pending = Mark::Present,
        |h| h.guards.archive_pending = Mark::Unknown,
        |h| h.store.job = (7, "/job"),
        |h| h.store.unit.active = "active",
        |h| h.manager.exec_start = EXEC,
        |h| h.manager.unit_hash = INBOX_UNIT,
        |h| h.manager.drop_in_hash = MM_DROP_IN,
        |h| h.manager.boot_policy_hash = OTHER,
        |h| h.manager.generation_hash = PIN,
        |h| h.manager.restart = "no",
        |h| h.prevent_exit = &[],
        |h| h.prevent_exit = &[73],
        |h| h.prevent_exit = &[78, 73],
        |h| h.prevent_exit = &[78, 78],
        |h| h.condition = &[],
        |h| h.condition = &[&["/run/a22x/libexec/a22x-layout", "other.service"]],
        |h| h.adapter.unit_hash = OFONO_UNIT,
        |h| h.adapter.unit.fragment = "/run/systemd/system/a22x-ofono-native.service",
        |h| h.adapter.unit.drop_ins = "/other.conf",
        |h| h.adapter.unit.active = "active",
        |h| h.adapter.unit.control_pid = 41,
        |h| h.adapter.kind = "dbus",
        |h| h.adapter.bus_name = "org.ofono",
        |h| h.adapter.restart = "always",
        |h| h.adapter.start = &[],
        |h| h.adapter.post = &[&["/run/a22x/libexec/a22x-ofono-ready", "41"]],
        |h| h.adapter.ready_hash = OFONO_READY,
    ];
    for (i, change) in changes.iter().enumerate() {
        let mut pre = r1(false);
        change(&mut pre);
        assert!(
            pre.before_selection(PIN, OTHER).is_err(),
            "before_selection {i}"
        );
        let mut start = r1(true);
        change(&mut start);
        assert!(
            start.native_start(MM.pid, PIN, OTHER).is_err(),
            "native_start {i}"
        );
    }
    let mut start = r1(true);
    start.store.conditions = &[];
    assert!(start.native_start(MM.pid, PIN, OTHER).is_err());
    let mut start = r1(true);
    start.store.condition_result = Some(true);
    assert!(start.native_start(MM.pid, PIN, OTHER).is_err());
}
