// SPDX-License-Identifier: GPL-2.0-or-later
//! All directories are synthetic. Units only receives an in-memory query.
use super::*;
use a22x_admission_native::R1Host;
use a22x_provider_native::{Output, Show};
use std::fs::{self, Permissions};
use std::os::unix::fs::{symlink, DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

#[allow(dead_code)]
#[path = "../../admission-native/tests/support/mod.rs"]
mod reference;

const DEBIAN: &[u8] = include_bytes!("../../native/tests/debian13-mm-activation.fixture");
const SERVICE: &str = "usr/share/dbus-1/system-services/org.freedesktop.ModemManager1.service";
const ETC: &str = "etc/systemd/system";
const RUN: &str = "run/systemd/system";
const IDS: [&str; 5] = [
    "ModemManager.service",
    "dbus-org.freedesktop.ModemManager1.service",
    "ofono.service",
    "a22x-ofono-native.service",
    "dbus-org.ofono.service",
];
const PROPERTIES: [&str; 6] = [
    "Id",
    "LoadState",
    "ActiveState",
    "FragmentPath",
    "DropInPaths",
    "Names",
];

struct Fixture {
    path: PathBuf,
    owner: u32,
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "a22x-stock-{}-{}-{id}",
            std::env::consts::ARCH,
            std::process::id()
        ));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let owner = path.metadata().unwrap().uid();
        Self { path, owner }
    }

    fn put(&self, name: &str, data: &[u8]) -> PathBuf {
        let path = self.path.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, data).unwrap();
        path
    }

    fn link(&self, name: &str, target: &str) -> PathBuf {
        let path = self.path.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        symlink(target, &path).unwrap();
        path
    }

    fn mask(&self, manager: &mut Manager, directory: &str, index: usize) -> PathBuf {
        let name = format!("{directory}/{}", IDS[index]);
        manager.paths[index] = format!("/{name}");
        self.link(&name, "/dev/null")
    }

    fn capture(&self, manager: &mut Manager, mm: bool, ofono: bool) -> Result<Snapshot> {
        Snapshot::capture_with(&self.path, self.owner, manager, mm, ofono)
    }

    fn denied_before_query(&self, mm: bool) {
        let mut manager = Manager::default();
        assert!(self.capture(&mut manager, mm, false).is_err());
        assert_eq!(manager.calls, 0);
    }
}

#[derive(Default)]
struct Manager {
    paths: [String; 5],
    change_field: Option<(usize, usize, &'static str)>,
    /// systemd's answer beyond a plain mask: (unit, field, value).
    overrides: Vec<(usize, usize, String)>,
    fault: Option<&'static str>,
    during: Option<Box<dyn FnOnce()>>,
    calls: usize,
}

impl Units for Manager {
    fn run(&mut self, request: Show<'_>) -> a22x_provider_native::Result<Output> {
        self.calls += 1;
        assert_eq!(self.calls, 1);
        assert_eq!(request.names(), IDS);
        assert_eq!(request.fields(), PROPERTIES);
        assert_eq!(request.timeout(), Duration::from_secs(13));
        let argv = request.argv();
        assert_eq!(&argv[..3], ["/usr/bin/systemctl", "show", "--no-pager"]);
        assert_eq!(&argv[3 + PROPERTIES.len()..], IDS);
        if let Some(action) = self.during.take() {
            action();
        }
        let mut rows = Vec::new();
        for (i, &id) in IDS.iter().enumerate() {
            let path = self.paths[i].as_str();
            let load = if path.is_empty() {
                "not-found"
            } else {
                "masked"
            };
            let mut values = [id, load, "inactive", path, "", id];
            for (index, field, value) in &self.overrides {
                if *index == i {
                    values[*field] = value;
                }
            }
            if let Some((index, field, value)) = self.change_field {
                if index == i {
                    values[field] = value;
                }
            }
            rows.push(
                PROPERTIES
                    .into_iter()
                    .zip(values)
                    .map(|(key, value)| format!("{key}={value}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
        }
        let mut stdout = rows.join("\n\n").into_bytes();
        match self.fault {
            Some("timeout") => return Err("unavailable".into()),
            Some("duplicate") => stdout.extend_from_slice(b"\nLoadState=not-found"),
            Some("missing") => stdout = rows[..4].join("\n\n").into_bytes(),
            Some("changed-order") => {
                rows.swap(3, 4);
                stdout = rows.join("\n\n").into_bytes();
            }
            Some("invalid-encoding") => stdout.push(0xff),
            Some("oversize") => stdout = vec![b'x'; (1 << 20) + 1],
            Some("missing-names") => {
                stdout = rows
                    .join("\n\n")
                    .replace("Names=ofono.service", "")
                    .into_bytes()
            }
            _ => (),
        }
        Ok(Output {
            success: self.fault != Some("nonzero"),
            stdout,
        })
    }
}

fn r1(snapshot: &Snapshot, launching: bool) -> R1Host<'_> {
    R1Host {
        stock: snapshot.stock(),
        legacy: snapshot.legacy(),
        adapter_alias: snapshot.adapter_alias(),
        extra_provider: snapshot.extra_provider(),
        ..reference::r1(launching)
    }
}

fn verify_both(snapshot: &Snapshot) {
    let before = r1(snapshot, false)
        .before_selection(reference::PIN, reference::OTHER)
        .unwrap();
    let launch = r1(snapshot, true)
        .native_start(reference::MM.pid, reference::PIN, reference::OTHER)
        .unwrap();
    assert_ne!(before, launch);
    assert_ne!(before, [0; 32]);
    assert_ne!(launch, [0; 32]);
    assert_eq!(snapshot.extra_provider(), Mark::Absent);
}

const START_GATE: &str = "a22x-ofono-start.service";
const PREPARE_GATE: &str = "a22x-ofono-prepare.service";
const GATES: [(&str, &[u8]); 2] = [
    (
        START_GATE,
        include_bytes!("../../portable/units/a22x-ofono-start-r1.service.in"),
    ),
    (
        PREPARE_GATE,
        include_bytes!("../../portable/units/a22x-ofono-prepare-r1.service.in"),
    ),
];

fn cold_fixture() -> Fixture {
    let f = Fixture::new();
    for (unit, data) in GATES {
        let p = f.put(&format!("{RUN}/{unit}"), data);
        fs::set_permissions(p, Permissions::from_mode(0o644)).unwrap();
    }
    f.put(
        &format!("{RUN}/a22x-ofono.service"),
        include_bytes!("../../portable/units/a22x-ofono-r1.service.in"),
    );
    f.link(
        &format!("{RUN}/multi-user.target.wants/{START_GATE}"),
        &format!("../{START_GATE}"),
    );
    f.link(
        &format!("{RUN}/a22x-ofono.service.requires/{PREPARE_GATE}"),
        &format!("../{PREPARE_GATE}"),
    );
    f
}

#[test]
fn cold_exact_ofono_launcher_and_prepare_are_not_competing_providers() {
    for masked in [false, true] {
        let f = cold_fixture();
        let mut manager = Manager::default();
        if masked {
            f.mask(&mut manager, ETC, 0);
            f.put(SERVICE, DEBIAN);
        }
        let snapshot = f.capture(&mut manager, masked, false).unwrap();
        assert_eq!(manager.calls, 1);
        verify_both(&snapshot);
    }
}

#[test]
fn cold_gate_pin_is_local_to_a_single_unmodified_runtime_file_per_unit() {
    for (unit, data) in GATES {
        let canonical = format!("{RUN}/{unit}");
        for folder in [ETC, "usr/lib/systemd/system", "run/systemd/transient"] {
            let f = cold_fixture();
            f.put(&format!("{folder}/{unit}"), data);
            f.denied_before_query(false);
        }
        let f = cold_fixture();
        f.put(&canonical, &[data, b"\n"].concat());
        f.denied_before_query(false);
        let f = cold_fixture();
        fs::set_permissions(f.path.join(&canonical), Permissions::from_mode(0o600)).unwrap();
        f.denied_before_query(false);
        let f = cold_fixture();
        f.link(&format!("{RUN}/alternate.service"), unit);
        f.denied_before_query(false);
        let f = cold_fixture();
        fs::hard_link(f.path.join(&canonical), f.path.join("second")).unwrap();
        f.denied_before_query(false);
        let f = cold_fixture();
        let path = f.path.join(&canonical);
        let mut manager = Manager {
            during: Some(Box::new(move || fs::write(path, b"[Unit]\n").unwrap())),
            ..Manager::default()
        };
        assert!(f.capture(&mut manager, false, false).is_err());
        assert_eq!(manager.calls, 1);
        let f = cold_fixture();
        f.put(
            &format!("{RUN}/{unit}.d/hidden.conf"),
            b"[Service]\nEnvironment=FOO=x\n",
        );
        f.denied_before_query(false);
        let f = cold_fixture();
        f.put(
            &format!("{RUN}/other.service"),
            format!("[Unit]\nAlias={unit}\n").as_bytes(),
        );
        f.denied_before_query(false);
        let f = Fixture::new();
        let p = f.put(&canonical, data);
        fs::set_permissions(p, Permissions::from_mode(0o644)).unwrap();
        f.denied_before_query(false);
    }
    let f = cold_fixture();
    f.put(&format!("{RUN}/renamed.service"), GATES[0].1);
    f.denied_before_query(false);
}

#[test]
fn empty_and_masked_results_reach_real_r1_decisions() {
    let f = Fixture::new();
    let mut manager = Manager::default();
    let snapshot = f.capture(&mut manager, false, false).unwrap();
    assert_eq!(manager.calls, 1);
    let expected = reference::r1(false);
    assert_eq!(snapshot.stock(), expected.stock);
    assert_eq!(snapshot.legacy(), expected.legacy);
    assert_eq!(snapshot.adapter_alias(), expected.adapter_alias);
    verify_both(&snapshot);
    for folder in [
        "etc/systemd/system.control",
        "run/systemd/system.control",
        "run/systemd/transient",
        "run/systemd/generator.early",
        ETC,
        "etc/systemd/system.attached",
        RUN,
        "run/systemd/system.attached",
        "run/systemd/generator",
        "usr/local/lib/systemd/system",
        "usr/lib/systemd/system",
        "run/systemd/generator.late",
    ] {
        let f = Fixture::new();
        let mut manager = Manager::default();
        for index in 0..IDS.len() {
            f.mask(&mut manager, folder, index);
        }
        let masked = f.capture(&mut manager, false, false).unwrap();
        verify_both(&masked);
        for (index, unit) in [
            masked.stock().manager,
            masked.stock().alias,
            masked.stock().adapter,
            masked.legacy(),
            masked.adapter_alias(),
        ]
        .iter()
        .enumerate()
        {
            assert_eq!(unit.file, FileState::Masked(&manager.paths[index]));
            assert_eq!(unit.fragment, manager.paths[index]);
        }
    }
}

#[test]
fn exact_debian_activation_matches_the_bus_and_requires_one_mask() {
    for folder in [ETC, RUN] {
        for alias in [false, true] {
            for listed in [false, true] {
                let f = Fixture::new();
                let mut manager = Manager::default();
                f.mask(&mut manager, folder, 0);
                if alias {
                    f.mask(&mut manager, ETC, 1);
                }
                f.put(SERVICE, DEBIAN);
                f.put(
                    "usr/lib/systemd/system/ModemManager.service",
                    b"[Service]\nExecStart=/usr/sbin/ModemManager\n",
                );
                let captured = f.capture(&mut manager, listed, false);
                // The administrator's mask in /etc or BOOT's runtime mask.
                let good = !alias && listed;
                assert_eq!(captured.is_ok(), good);
                assert_eq!(manager.calls, usize::from(good));
                if let Ok(snapshot) = captured {
                    assert_eq!(
                        snapshot.stock().manager_descriptor,
                        Activation::Single {
                            path: DEBIAN_FILE,
                            sha256: DEBIAN_MM
                        }
                    );
                    verify_both(&snapshot);
                }
            }
        }
    }
    let f = Fixture::new();
    f.denied_before_query(true);
    let mut model = Manager::default();
    assert!(f.capture(&mut model, false, true).is_err());
    assert_eq!(model.calls, 0);
    f.put(SERVICE, DEBIAN);
    f.denied_before_query(true);
}

#[test]
fn all_pid_one_fields_must_match_each_individual_observation() {
    let f = Fixture::new();
    for index in 0..5 {
        for (field, wrong) in [
            "other.service",
            "loaded",
            "active",
            "/other",
            "/other.conf",
            "extra.service",
        ]
        .into_iter()
        .enumerate()
        {
            let mut manager = Manager {
                change_field: Some((index, field, wrong)),
                ..Default::default()
            };
            assert_eq!(f.capture(&mut manager, false, false).err(), Some(COMPETING));
            assert_eq!(manager.calls, 1);
        }
    }
    for fault in [
        "timeout",
        "duplicate",
        "missing",
        "changed-order",
        "invalid-encoding",
        "oversize",
        "missing-names",
        "nonzero",
    ] {
        let mut manager = Manager {
            fault: Some(fault),
            ..Default::default()
        };
        assert!(f.capture(&mut manager, false, false).is_err());
        assert_eq!(manager.calls, 1);
    }
}

#[test]
fn both_additional_names_have_the_same_mask_and_parent_requirements() {
    for index in [3, 4] {
        for directory in [ETC, RUN] {
            let name = format!("{directory}/{}", IDS[index]);
            for target in ["../dev/null", "/dev/null/", "other.service", "missing"] {
                let f = Fixture::new();
                f.link(&name, target);
                f.denied_before_query(false);
            }
            let f = Fixture::new();
            f.put(&name, b"[Service]\n");
            f.denied_before_query(false);
            let f = Fixture::new();
            let mask = f.mask(&mut Manager::default(), directory, index);
            fs::hard_link(mask, f.path.join("second")).unwrap();
            f.denied_before_query(false);
            let f = Fixture::new();
            f.mask(&mut Manager::default(), directory, index);
            fs::set_permissions(f.path.join(directory), Permissions::from_mode(0o777)).unwrap();
            f.denied_before_query(false);
        }
    }
}

#[test]
fn every_activation_directory_and_noncanonical_name_is_inspected() {
    for directory in [
        "etc/dbus-1/system-services",
        "run/dbus-1/system-services",
        "usr/local/share/dbus-1/system-services",
        "usr/share/dbus-1/system-services",
        "lib/dbus-1/system-services",
    ] {
        for other in [
            "Name=org.ofono",
            "Name=org.freedesktop.ModemManager1",
            "Name=org.example.Other\nExec=/usr/sbin/ModemManager",
            "Name=org.example.Other\nSystemdService=dbus-org.ofono.service",
            "Name=org.example.Other\nExec=/run/a22x/libexec/a22x-mm-launch",
            "Name=org.example.Other\nName=org.example.Other",
        ] {
            let f = Fixture::new();
            f.put(
                &format!("{directory}/other.service"),
                format!("[D-BUS Service]\n{other}\n").as_bytes(),
            );
            f.denied_before_query(false);
        }
        let f = Fixture::new();
        f.put(
            &format!("{directory}/org.ofono.service"),
            b"[D-BUS Service]\nName=org.example.Other\n",
        );
        f.denied_before_query(false);
        let f = Fixture::new();
        f.put(
            &format!("{directory}/org.freedesktop.ModemManager1.service"),
            DEBIAN,
        );
        if directory != "usr/share/dbus-1/system-services" {
            f.put(SERVICE, DEBIAN);
        }
        f.mask(&mut Manager::default(), ETC, 0);
        f.denied_before_query(directory != "usr/share/dbus-1/system-services");
    }
}

#[test]
fn merged_usr_is_resolved_inside_the_fixture_and_unknown_metadata_refuses() {
    for target in ["usr/lib", "/usr/lib"] {
        let f = Fixture::new();
        f.link("lib", target);
        f.put(
            "usr/lib/dbus-1/system-services/other.service",
            b"[D-BUS Service]\nName=org.example.Other\nExec=/bin/other\n# org.ofono\n",
        );
        verify_both(&f.capture(&mut Manager::default(), false, false).unwrap());
        f.put(
            "usr/lib/dbus-1/system-services/other.service",
            b"[D-BUS Service]\nName=org.ofono\n",
        );
        f.denied_before_query(false);
    }
    for content in [
        b"".as_slice(),
        b"no name",
        b"Name=a\0",
        b"Name=\xff",
        &[b'x'; 8193],
    ] {
        let f = Fixture::new();
        f.put("run/dbus-1/system-services/other.service", content);
        f.denied_before_query(false);
    }
    let f = Fixture::new();
    f.link("run/dbus-1/system-services/other.service", "unreadable");
    f.denied_before_query(false);
    let f = Fixture::new();
    let service = f.put(
        "run/dbus-1/system-services/other.service",
        b"Name=org.example.Other\n",
    );
    fs::set_permissions(service, Permissions::from_mode(0o666)).unwrap();
    f.denied_before_query(false);
    let f = Fixture::new();
    f.link("etc/systemd", "../other");
    f.denied_before_query(false);
    let f = Fixture::new();
    assert!(
        Snapshot::capture_with(&f.path, f.owner ^ 1, &mut Manager::default(), false, false)
            .is_err()
    );
}

#[test]
fn aliases_and_launch_directives_are_conflicts_but_descriptions_are_not() {
    for name in IDS
        .into_iter()
        .chain(["a22x-modemd.service", "a22x-ofono.service"])
    {
        for prefix in ["", "/usr/lib/systemd/system/"] {
            let f = Fixture::new();
            f.link(
                "etc/systemd/system/other.service",
                &format!("{prefix}{name}"),
            );
            f.denied_before_query(false);
        }
    }
    for line in [
        "BusName=org.ofono",
        "BusName = org.freedesktop.ModemManager1",
        "ExecStart=/usr/sbin/ofonod -n",
        "ExecStartPost=-/usr/sbin/ModemManager",
        "ExecStart=/usr/bin/env \\\n /run/a22x-selected/libexec/a22x-ofono/a22x-ofono-owner",
        "Alias=dbus-org.ofono.service",
        "Unit=a22x-ofono-native.service",
    ] {
        let f = Fixture::new();
        f.put(
            "run/systemd/system/other.service",
            format!("[Service]\n{line}\n").as_bytes(),
        );
        f.denied_before_query(false);
    }
    let f = Fixture::new();
    f.put("run/systemd/system/other.service",
        b"[Unit]\nDescription=ModemManager support\nAfter=ofono.service\n[Service]\n# BusName=org.ofono\nExecStart=/bin/other\n");
    f.link("etc/systemd/system/masked-other.service", "/dev/null");
    verify_both(&f.capture(&mut Manager::default(), false, false).unwrap());
}

#[test]
fn direct_and_shared_drop_ins_refuse_except_the_exact_r1_layout_condition() {
    // The type-wide "service" directory follows the drop_in rule, below.
    for stem in IDS.into_iter().chain([
        "a22x-.service",
        "a22x-ofono-.service",
        "dbus-.service",
        "a22x-modemd.service",
        "a22x-ofono.service",
    ]) {
        for directory in [ETC, RUN, "usr/lib/systemd/system"] {
            let f = Fixture::new();
            f.put(&format!("{directory}/{stem}.d/extra.conf"), b"[Service]\n");
            f.denied_before_query(false);
        }
    }
    let f = Fixture::new();
    const DROP: &str = "run/systemd/system/a22x-modemd.service.d/00-a22x-boot-layout.conf";
    f.put(
        DROP,
        b"[Service]\nExecCondition=/run/a22x/libexec/a22x-layout %n\n",
    );
    verify_both(&f.capture(&mut Manager::default(), false, false).unwrap());
    f.put(DROP, b"[Service]\nExecCondition=/bin/other\n");
    f.denied_before_query(false);
}

#[test]
fn changes_during_manager_query_are_not_retried_or_hidden() {
    for variant in 0..5 {
        let f = Fixture::new();
        let mut manager = Manager::default();
        let original = f.mask(&mut manager, ETC, 3);
        let root = f.path.clone();
        let other = f.put(
            "run/dbus-1/system-services/other.service",
            b"Name=org.example.Other\n",
        );
        manager.during = Some(Box::new(move || match variant {
            0 => {
                fs::rename(&original, root.join("held")).unwrap();
                symlink("/dev/null", original).unwrap();
            }
            1 => {
                fs::rename(&other, root.join("held")).unwrap();
                fs::write(&other, b"Name=org.example.Other\n").unwrap();
            }
            2 => fs::write(&other, b"Name=org.ofono\n").unwrap(),
            3 => {
                let detached = root.with_extension("detached");
                fs::rename(&root, &detached).unwrap();
                fs::create_dir(&root).unwrap();
            }
            4 => {
                let dir = root.join("etc/systemd/system/ofono.service.d");
                fs::create_dir_all(&dir).unwrap();
                fs::write(dir.join("extra.conf"), b"[Service]\n").unwrap();
            }
            _ => unreachable!(),
        }));
        let error = f.capture(&mut manager, false, false).err().unwrap();
        if matches!(variant, 0 | 1 | 3) {
            assert_eq!(error, CHANGED);
        }
        assert_eq!(manager.calls, 1);
    }
}

#[test]
fn secondary_launcher_in_another_unit_drop_in_or_timer_is_a_conflict() {
    for name in [
        "etc/systemd/system/another.service.d/run.conf",
        "run/systemd/system/another.timer.d/target.conf",
        "usr/lib/systemd/system/another.timer",
        "run/systemd/system/another.socket",
        "etc/systemd/system/another.path",
    ] {
        let f = Fixture::new();
        f.put(name, b"[Unit]\nDescription=other service\n");
        verify_both(&f.capture(&mut Manager::default(), false, false).unwrap());
        for body in [
            "ExecStart=-ofonod",
            "Service=ofono.service",
            "Unit=a22x-modemd.service",
        ] {
            f.put(name, body.as_bytes());
            f.denied_before_query(false);
        }
    }
}

#[test]
fn active_pair_is_reserved_for_the_one_runtime_location() {
    for name in ["a22x-modemd.service", "a22x-ofono.service"] {
        let f = Fixture::new();
        f.put(&format!("{RUN}/{name}"), b"[Service]\n");
        verify_both(&f.capture(&mut Manager::default(), false, false).unwrap());
        f.put(&format!("{ETC}/{name}"), b"[Service]\n");
        f.denied_before_query(false);
    }
}

const ALIAS: &str = "dbus-org.freedesktop.ModemManager1.service";
const VENDOR: &str = "usr/lib/systemd/system/ModemManager.service";
const TWEAKS: &str = "usr/lib/systemd/system/ModemManager.service.d/mobile-tweaks.conf";
const TWEAKS_BODY: &[u8] =
    b"# mobile-tweaks\n[Service]\nExecStart=\nExecStart=/usr/sbin/ModemManager --test-quick-suspend-resume\n";

/// Mobian with BOOT's runtime mask: the package's vendor unit, its enabled
/// alias in /etc and the Debian activation descriptor.
fn mobian(manager: &mut Manager, alias: Option<&str>) -> Fixture {
    let f = Fixture::new();
    f.mask(manager, RUN, 0);
    f.put(VENDOR, b"[Service]\nExecStart=/usr/sbin/ModemManager\n");
    f.link(
        &format!("{ETC}/multi-user.target.wants/ModemManager.service"),
        &format!("/{VENDOR}"),
    );
    if let Some(target) = alias {
        f.link(&format!("{ETC}/{ALIAS}"), target);
        manager.paths[1] = format!("/{RUN}/ModemManager.service");
        manager.overrides.push((1, 1, "error".into()));
    }
    f.put(SERVICE, DEBIAN);
    f
}

#[test]
fn an_enabled_alias_naming_the_masked_manager_reaches_r1() {
    for target in [
        "ModemManager.service",
        "/usr/lib/systemd/system/ModemManager.service",
    ] {
        for load in ["error", "masked"] {
            let mut manager = Manager::default();
            let f = mobian(&mut manager, Some(target));
            manager.overrides[0].2 = load.into();
            let snapshot = f.capture(&mut manager, true, false).unwrap();
            assert_eq!(manager.calls, 1);
            let alias = snapshot.stock().alias;
            assert_eq!(
                alias.file,
                FileState::NamesManager(&format!("/{ETC}/{ALIAS}"))
            );
            assert_eq!(alias.fragment, format!("/{RUN}/ModemManager.service"));
            verify_both(&snapshot);
        }
    }
}

#[test]
fn an_alias_naming_the_manager_is_refused_otherwise() {
    // The manager is not masked: no mask, or only the vendor unit.
    let mut manager = Manager::default();
    let f = mobian(&mut manager, Some("ModemManager.service"));
    fs::remove_file(f.path.join(RUN).join("ModemManager.service")).unwrap();
    f.denied_before_query(true);
    fs::remove_file(f.path.join(VENDOR)).unwrap();
    f.denied_before_query(true);
    f.denied_before_query(false);
    for target in [
        "other.service",
        "/usr/lib/systemd/system/other.service",
        "/lib/systemd/system/ModemManager.service",
        "../../../usr/lib/systemd/system/ModemManager.service",
        "/usr/lib/systemd/system/ModemManager.service/",
    ] {
        let f = mobian(&mut Manager::default(), Some(target));
        f.denied_before_query(true);
    }
    // A hard link, or a file instead of a symlink.
    let f = mobian(&mut Manager::default(), Some("ModemManager.service"));
    fs::hard_link(f.path.join(ETC).join(ALIAS), f.path.join("second")).unwrap();
    f.denied_before_query(true);
    let f = mobian(&mut Manager::default(), None);
    f.put(&format!("{ETC}/{ALIAS}"), b"ModemManager.service");
    f.denied_before_query(true);
    // systemd's view must follow the manager's mask exactly.
    for (field, value) in [
        (1, "loaded"),
        (1, "not-found"),
        (2, "active"),
        (3, "/etc/systemd/system/ModemManager.service"),
        (3, "/usr/lib/systemd/system/ModemManager.service"),
        (
            3,
            "/etc/systemd/system/dbus-org.freedesktop.ModemManager1.service",
        ),
        (4, "/usr/lib/systemd/system/other.service.d/x.conf"),
    ] {
        let mut manager = Manager::default();
        let f = mobian(&mut manager, Some("ModemManager.service"));
        manager.overrides.push((1, field, value.into()));
        assert_eq!(
            f.capture(&mut manager, true, false).err(),
            Some(COMPETING),
            "{value}"
        );
        assert_eq!(manager.calls, 1);
    }
}

#[test]
fn vendor_drop_ins_of_a_masked_stock_unit_are_inert() {
    for alias in [None, Some("ModemManager.service")] {
        let mut manager = Manager::default();
        let f = mobian(&mut manager, alias);
        let path = f.put(TWEAKS, TWEAKS_BODY);
        fs::set_permissions(path, Permissions::from_mode(0o644)).unwrap();
        manager.overrides.push((0, 4, format!("/{TWEAKS}")));
        let snapshot = f.capture(&mut manager, true, false).unwrap();
        assert_eq!(snapshot.stock().manager.drop_ins, format!("/{TWEAKS}"));
        verify_both(&snapshot);
        // The drop-in exists on disk, systemd need not have read it yet.
        let mut manager = Manager::default();
        let f = mobian(&mut manager, alias);
        f.put(TWEAKS, TWEAKS_BODY);
        verify_both(&f.capture(&mut manager, true, false).unwrap());
    }
    // The alias following the manager may list the manager's drop-ins.
    let mut manager = Manager::default();
    let f = mobian(&mut manager, Some("ModemManager.service"));
    f.put(TWEAKS, TWEAKS_BODY);
    manager.overrides.push((1, 4, format!("/{TWEAKS}")));
    verify_both(&f.capture(&mut manager, true, false).unwrap());
    // oFono, masked, with its own package's drop-in.
    let mut manager = Manager::default();
    let f = Fixture::new();
    f.mask(&mut manager, ETC, 2);
    f.put(
        "usr/lib/systemd/system/ofono.service.d/tweaks.conf",
        b"[Service]\n",
    );
    manager.overrides.push((
        2,
        4,
        "/usr/lib/systemd/system/ofono.service.d/tweaks.conf".into(),
    ));
    verify_both(&f.capture(&mut manager, false, false).unwrap());
}

#[test]
fn drop_ins_of_unmasked_stock_units_or_our_own_units_are_refused() {
    // The manager is not masked: the drop-in changes a startable unit.
    let f = Fixture::new();
    f.put(TWEAKS, TWEAKS_BODY);
    f.denied_before_query(false);
    let f = Fixture::new();
    f.put("etc/systemd/system/ofono.service.d/x.conf", b"[Service]\n");
    f.denied_before_query(false);
    let f = Fixture::new();
    f.mask(&mut Manager::default(), RUN, 0);
    f.put(&format!("{ETC}/{ALIAS}.d/x.conf"), b"[Service]\n");
    f.denied_before_query(false);
    // systemd lists a drop-in the scan did not find.
    let mut manager = Manager::default();
    let f = mobian(&mut manager, None);
    manager.overrides.push((0, 4, format!("/{TWEAKS}")));
    assert_eq!(f.capture(&mut manager, true, false).err(), Some(COMPETING));
    let mut manager = Manager::default();
    let f = mobian(&mut manager, None);
    f.put(TWEAKS, TWEAKS_BODY);
    manager
        .overrides
        .push((0, 4, format!("/{TWEAKS} /etc/other.conf")));
    assert_eq!(f.capture(&mut manager, true, false).err(), Some(COMPETING));
    // A writable drop-in is untrusted even under the mask.
    let mut manager = Manager::default();
    let f = mobian(&mut manager, None);
    let path = f.put(TWEAKS, TWEAKS_BODY);
    fs::set_permissions(path, Permissions::from_mode(0o666)).unwrap();
    f.denied_before_query(true);
    // R1's own units keep the exact single drop-in rule, masked or not.
    for (index, stem) in [(3, IDS[3]), (4, IDS[4])] {
        let f = Fixture::new();
        f.mask(&mut Manager::default(), ETC, index);
        f.put(
            &format!("usr/lib/systemd/system/{stem}.d/x.conf"),
            b"[Service]\n",
        );
        f.denied_before_query(false);
    }
    let f = cold_fixture();
    f.put(
        "run/systemd/system/a22x-modemd.service.d/extra.conf",
        b"[Service]\n",
    );
    f.denied_before_query(false);
}

const FEDORA: &str = "usr/lib/systemd/system/service.d/10-timeout-abort.conf";
const FEDORA_TEXT: &[u8] = b"# This file is part of the systemd package.\n\
#\n\
[Service]\n\
TimeoutStopFailureMode=abort\n";

fn digests(snapshot: &Snapshot) -> [a22x_admission_native::Digest; 2] {
    [
        r1(snapshot, false)
            .before_selection(reference::PIN, reference::OTHER)
            .unwrap(),
        r1(snapshot, true)
            .native_start(reference::MM.pid, reference::PIN, reference::OTHER)
            .unwrap(),
    ]
}

#[test]
fn a_verified_type_wide_drop_in_is_ignored_on_every_unit() {
    // Fedora: BOOT's runtime mask of the manager, the masked legacy name.
    let setup = |fedora: bool| {
        let mut manager = Manager::default();
        let f = cold_fixture();
        f.mask(&mut manager, RUN, 0);
        f.mask(&mut manager, ETC, 3);
        if fedora {
            f.put(FEDORA, FEDORA_TEXT);
            f.put("etc/systemd/system/service.d/zz.conf", b"[Unit]\n");
        }
        (f, manager)
    };
    let (f, mut manager) = setup(false);
    let plain = digests(&f.capture(&mut manager, false, false).unwrap());
    let both = format!("/{FEDORA} /etc/systemd/system/service.d/zz.conf");
    for (index, listed) in [
        (0, format!("/{FEDORA}")),
        (3, format!("/{FEDORA}")),
        (0, both.clone()),
        (3, both),
    ] {
        let (f, mut manager) = setup(true);
        manager.overrides.push((index, 4, listed.clone()));
        let snapshot = f.capture(&mut manager, false, false).unwrap();
        assert_eq!(snapshot.stock().manager.drop_ins, "");
        assert_eq!(snapshot.legacy().drop_ins, "");
        assert_eq!(digests(&snapshot), plain, "{index} {listed}");
    }
    // Among the manager's own inert drop-ins, in either order.
    let mut manager = Manager::default();
    let f = mobian(&mut manager, None);
    f.put(TWEAKS, TWEAKS_BODY);
    f.put(FEDORA, FEDORA_TEXT);
    for listed in [
        format!("/{FEDORA} /{TWEAKS}"),
        format!("/{TWEAKS} /{FEDORA}"),
    ] {
        manager.overrides = vec![(0, 4, listed)];
        manager.calls = 0;
        let snapshot = f.capture(&mut manager, true, false).unwrap();
        assert_eq!(snapshot.stock().manager.drop_ins, format!("/{TWEAKS}"));
        verify_both(&snapshot);
    }
}

#[test]
fn any_other_type_wide_drop_in_still_refuses() {
    for text in [
        &b"[Service]\nExecStartPre=/bin/true\n"[..],
        b"[Service]\nEnvironment=LD_PRELOAD=/x.so\n",
        b"[Service]\nUser=nobody\n",
        b"[Install]\nWantedBy=multi-user.target\n",
        b"[Service]\nTimeoutStopFailureMode=abort \\\nExecStartPre=/bin/true\n",
        b"[Service]\nTimeoutStopFailureMode=ab\xffort\n",
        b"",
    ] {
        let f = Fixture::new();
        f.put(FEDORA, text);
        f.denied_before_query(false);
    }
    let f = Fixture::new();
    let mut long = FEDORA_TEXT.to_vec();
    long.resize(4097, b'#');
    f.put(FEDORA, &long);
    f.denied_before_query(false);
    // Group-writable, a symlink, a hard link, a writable directory.
    let f = Fixture::new();
    let path = f.put(FEDORA, FEDORA_TEXT);
    fs::set_permissions(path, Permissions::from_mode(0o664)).unwrap();
    f.denied_before_query(false);
    let f = Fixture::new();
    f.put("usr/lib/systemd/system/real.conf", FEDORA_TEXT);
    f.link(FEDORA, "../real.conf");
    f.denied_before_query(false);
    let f = Fixture::new();
    let path = f.put(FEDORA, FEDORA_TEXT);
    fs::hard_link(path, f.path.join("copy.conf")).unwrap();
    f.denied_before_query(false);
    let f = Fixture::new();
    let path = f.put(FEDORA, FEDORA_TEXT);
    fs::set_permissions(path.parent().unwrap(), Permissions::from_mode(0o775)).unwrap();
    f.denied_before_query(false);
    // Prefix directories aimed at our names keep refusing.
    for dir in [
        "a22x-.service.d",
        "a22x-ofono-.service.d",
        "dbus-.service.d",
    ] {
        let f = Fixture::new();
        f.put(
            &format!("usr/lib/systemd/system/{dir}/10-timeout-abort.conf"),
            FEDORA_TEXT,
        );
        f.denied_before_query(false);
    }
    // systemd lists one the scan did not verify, or another directory.
    for listed in [
        "/usr/lib/systemd/system/service.d/other.conf",
        "/opt/service.d/10-timeout-abort.conf",
    ] {
        let mut manager = Manager::default();
        let f = Fixture::new();
        f.mask(&mut manager, RUN, 0);
        f.put(FEDORA, FEDORA_TEXT);
        manager.overrides.push((0, 4, listed.into()));
        assert_eq!(f.capture(&mut manager, false, false).err(), Some(COMPETING));
    }
}

#[test]
fn a_hard_linked_foreign_unit_is_scanned_like_any_other() {
    // Fedora's RPMs install identical units under two names (podman).
    let f = Fixture::new();
    let path = f.put(
        "usr/lib/systemd/system/podman-auto-update.service",
        b"[Service]\nExecStart=/usr/bin/podman auto-update\n",
    );
    fs::create_dir_all(f.path.join("usr/lib/systemd/user")).unwrap();
    fs::hard_link(&path, f.path.join("usr/lib/systemd/user/podman-auto-update.service")).unwrap();
    verify_both(&f.capture(&mut Manager::default(), false, false).unwrap());
    // Its content is still examined under both names.
    let f = Fixture::new();
    let path = f.put(
        "usr/lib/systemd/system/other.service",
        b"[Service]\nExecStart=/usr/sbin/ModemManager\n",
    );
    fs::hard_link(&path, f.path.join("second")).unwrap();
    f.denied_before_query(false);
}
