// SPDX-License-Identifier: GPL-2.0-or-later
mod fixture;

use super::*;
use a22x_admission_native::{R1_DROP_IN, R1_OFONO_UNIT, STORE_UNIT};
use a22x_bootformat_native::{pack_newc, unpack_newc};

const SMS: &str = "a22x-sms-store.service";
const POWER: &str = "t2-powerd.service";
const MULTI: &str = "multi-user.target.wants";
const OLD_DROP: &[u8] = b"[Service]\nExecCondition=/bin/sh /run/a22x/libexec/a22x-layout %n\n";

fn key(name: &str) -> String {
    format!("{ROOT}{name}")
}

fn fixture_tree() -> Entries {
    let mut tree = Entries::new();
    for dir in ["run", "run/systemd", "run/systemd/system"] {
        tree.insert(dir.into(), Entry::empty(DIR));
    }
    for &(name, data) in fixture::FILES {
        tree.insert(key(name), Entry::new(FILE, data));
    }
    for id in CONDITIONAL {
        tree.insert(key(&format!("{id}.d")), Entry::empty(DIR));
        tree.insert(
            key(&format!("{id}.d/{CONDITION}")),
            Entry::new(FILE, OLD_DROP),
        );
    }
    let mut conn = String::from("[Service]\n");
    for module in [
        "btif.ko",
        "wmt_drv.ko",
        "wmt_chrdev_wifi.ko",
        "wlan_6833_axi.ko",
        "btmtk_stp.ko",
    ] {
        conn.push_str(&format!("BindReadOnlyPaths=-/run/a22x/conn/kernels/%v/{module}:/run/a22x/conn/{module}:norbind\n"));
    }
    conn.push_str("ExecStart=\nExecStart=/usr/bin/python3 -IB /run/a22x/conn/a22x-conn-select.py start\nExecStartPost=/usr/bin/python3 -IB /run/a22x/conn/a22x-conn-select.py post\n");
    tree.insert(key(CONN), Entry::new(FILE, conn.into_bytes()));
    tree.insert(key("a22x-modem.service.d/90-e4bt-selection.conf"),
        Entry::new(FILE,b"[Service]\nBindReadOnlyPaths=-/run/a22x/lib/a22x-modem/kernel-16609/%v/a22x-modem:/run/a22x/lib/a22x-modem/a22x-modem:norbind\n".as_slice()));
    let mut wants = |dir: &str, names: &[&str]| {
        tree.insert(key(dir), Entry::empty(DIR));
        for id in names {
            tree.insert(
                key(&format!("{dir}/{id}")),
                Entry::new(LINK, format!("../{id}").into_bytes()),
            );
        }
    };
    wants(
        MULTI,
        &[
            "a22x-charger-mode.service",
            "a22x-conn.service",
            "a22x-deep-sleep.service",
            IMS,
            MODEM,
            MM,
            OFONO,
            "a22x-sim.service",
            SMS,
            "a22x-usbnet.service",
            POWER,
        ],
    );
    wants(
        "sysinit.target.wants",
        &["a22x-provision.service", "a22x-sram.service"],
    );
    wants("timers.target.wants", &["a22x-sim2-kick.timer"]);
    tree
}

fn mm() -> Vec<u8> {
    include_bytes!("../../../portable/units/a22x-modemd-r1.service.in").to_vec()
}

/// The unit before r8.0, which the fixed texts below describe. The present
/// one has a single line more.
fn old_mm() -> Vec<u8> {
    let text = String::from_utf8(mm()).unwrap();
    assert_eq!(text.matches("TimeoutStopSec=100\n").count(), 1);
    text.replace("TimeoutStopSec=100\n", "").into_bytes()
}

fn native() -> Entries {
    let mut tree = fixture_tree();
    replace(&mut tree, &mm()).unwrap();
    validate(&tree).unwrap();
    tree
}

fn body<'a>(tree: &'a Entries, name: &str) -> &'a str {
    std::str::from_utf8(&tree[&key(name)].data).unwrap()
}

fn refused(mut tree: Entries, input: &[u8]) {
    let copy = tree.clone();
    assert!(replace(&mut tree, input).is_err());
    assert_eq!(tree, copy);
}

#[test]
fn original_fixture_reproduces_all_four_public_pins() {
    let tree = fixture_tree();
    let mut raw = Vec::new();
    let mut layout = String::new();
    for (name, entry) in tree.iter().filter(|(_, e)| !e.is_dir()) {
        let kind = if entry.data.windows(7).any(|s| s == b"python3") {
            "reference"
        } else {
            "file"
        };
        layout.push_str(&format!(
            "{kind}\t{:o}\t{}\t{name}\n",
            entry.mode,
            entry.data.len()
        ));
        if name.starts_with("run/systemd/system/a22x-") && entry.mode == FILE {
            raw.extend_from_slice(format!("### {name}\n").as_bytes());
            raw.extend_from_slice(&entry.data);
            raw.push(b'\n');
        }
    }
    assert_eq!(
        digest(raw),
        "ce27ea020707bfe1d3c315f6aec6a53b9b0e4bfefc56f171799b546f13b491fc"
    );
    assert_eq!(
        digest(layout.into_bytes()),
        "000033933156b86ef9d6a506cbed113fd817f5f975b18f5b5be980f0eef78bb1"
    );
    assert_eq!(
        digest(tree[&key(POWER)].data.clone()),
        "1aecd712b0defe1e5a11a6ce6ecd98e84a1fc94cd00e77a8ceefcf1e180e3cd9"
    );
    assert_eq!(digest(mm()), R1_MM_UNIT);
    assert_eq!(view(&tree).unwrap().len(), 59);
    assert!(validate(&tree).is_err());
}

#[test]
fn replacement_roundtrips_with_exact_sms_and_unchanged_auxiliaries() {
    let old = fixture_tree();
    let mut tree = old.clone();
    let sms = tree[&key(SMS)].data.as_ptr();
    replace(&mut tree, &old_mm()).unwrap();
    assert_eq!(tree[&key(SMS)].data.as_ptr(), sms);
    assert_eq!(digest(tree[&key(SMS)].data.clone()), STORE_UNIT);
    assert!(body(&tree, SMS).contains("ConditionPathExists=!/run/a22x-selected/mm.inbox.native\n"));
    assert_eq!(tree[&key(MM)].data, old_mm());
    for name in [
        SMS,
        "a22x-sim.service",
    ] {
        assert_eq!(old[&key(name)], tree[&key(name)]);
    }
    let packed = pack_newc(&tree).unwrap();
    let decoded = unpack_newc(&packed).unwrap();
    assert_eq!(decoded, tree);
    assert_eq!(view(&decoded).unwrap().len(), COUNT);
    validate(&decoded).unwrap();
    assert_eq!(
        digest(packed),
        "ce1d1f76b061f44fe87ef5d72c2e34849dcd697d253ccec9594dae1af69d31f7"
    );
    refused(tree, &old_mm());
}

#[test]
fn cold_selector_loads_the_adapter_without_requesting_a_job() {
    let source = fixture_tree();
    let changes = edits(&view(&source).unwrap(), &mm()).unwrap();
    let select = std::str::from_utf8(&changes[SELECT].data).unwrap();
    assert_eq!(
        select
            .lines()
            .filter(|s| s.contains(OFONO))
            .collect::<Vec<_>>(),
        ["Before=a22x-ofono.service"]
    );
    assert!(select.contains("\nRemainAfterExit=yes\n"));
    assert_eq!(
        digest(select.as_bytes().to_vec()),
        "3463030440f7765093aebd3564f7f42481ab019ac44117d5254d7e804f918127"
    );
    let start = std::str::from_utf8(&changes["a22x-ofono-start.service"].data).unwrap();
    assert!(start.contains("\nAfter=a22x-modemd.service dbus.service\n"));
    assert!(!start.contains("Before=a22x-ofono.service"));
    // Independently frame the projected public unit inventory, including
    // names, links and old units intentionally retained without replacement.
    let mut projected = view(&source).unwrap();
    projected.retain(|name, _| !REMOVE.contains(name));
    projected.extend(changes.iter().map(|(name, entry)| (name.as_str(), entry)));
    let mut record = b"A22x R1 units v1\0".to_vec();
    for (name, entry) in projected {
        record.extend_from_slice(&entry.mode.to_be_bytes());
        record.extend_from_slice(&(name.len() as u32).to_be_bytes());
        record.extend_from_slice(&(entry.data.len() as u32).to_be_bytes());
        record.extend_from_slice(name.as_bytes());
        record.extend_from_slice(&entry.data);
    }
    assert_eq!(digest(record), R1);
}

/// The images before r8.0 are packed again from their own unit.
#[test]
fn the_unit_without_a_stop_limit_still_gives_the_old_set() {
    let old = String::from_utf8(old_mm()).unwrap();
    assert_eq!(digest(old_mm()), OLD_MM_UNIT);
    let mut tree = fixture_tree();
    replace(&mut tree, old.as_bytes()).unwrap();
    assert!(validate(&tree).is_ok());
    for other in ["TimeoutStopSec=99\n", "TimeoutStopSec=100\n\n"] {
        let mut tree = fixture_tree();
        let text = format!("{old}{other}");
        assert_eq!(replace(&mut tree, text.as_bytes()), Err("units-mm-pin"));
    }
}

#[test]
fn the_modem_starts_beside_the_selection_and_its_service_after_both() {
    let tree = native();
    let modem = body(&tree, MODEM);
    let row = |unit: &str, field: &str| {
        unit.lines()
            .filter_map(|l| l.strip_prefix(field))
            .flat_map(str::split_ascii_whitespace)
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert_eq!(row(modem, "Requires="), ["a22x-binding.service"]);
    assert!(!modem.contains(SELECT));
    assert!(row(modem, "After=").contains(&"a22x-binding.service".to_owned()));
    assert_eq!(row(modem, "DefaultDependencies="), ["no"]);
    assert_eq!(row(modem, "Conflicts="), ["shutdown.target"]);
    let uapi = body(&tree, "a22x-uapi.service");
    for field in ["Requires=", "After="] {
        for unit in [SELECT, MODEM] {
            assert!(row(uapi, field).contains(&unit.to_owned()), "{field}{unit}");
        }
        assert!(row(body(&tree, MM), field).contains(&"a22x-uapi.service".to_owned()));
    }
    let binding = body(&tree, "a22x-binding.service");
    assert!(row(binding, "Requires=").is_empty());
    assert_eq!(row(binding, "After="), ["local-fs.target"]);
}

#[test]
fn the_manager_restarts_with_a_growing_delay_and_stops_only_on_a_layout_refusal() {
    let tree = native();
    let mm = body(&tree, MM);
    let fields: Vec<_> = mm
        .lines()
        .filter(|l| l.starts_with("Restart") || l.starts_with("StartLimit"))
        .collect();
    let prevent = a22x_admission_native::R1_MM_PREVENT_EXIT
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(" ");
    // StartLimitIntervalSec=0: a D-Bus activation skips the delay, and the
    // manager must never run out of restarts for a passing cause.
    assert_eq!(
        fields,
        [
            "StartLimitIntervalSec=0",
            "Restart=on-failure",
            "RestartSec=1",
            "RestartSteps=5",
            "RestartMaxDelaySec=60",
            &format!("RestartPreventExitStatus={prevent}"),
        ]
    );
    assert_eq!(prevent, "78");
}

#[test]
fn ofono_is_queued_only_via_start_after_mm_and_requires_prepare() {
    let tree = native();
    for name in REMOVE {
        assert!(!tree.contains_key(&key(name)));
    }
    assert_eq!(digest(tree[&key(OFONO)].data.clone()), R1_OFONO_UNIT);
    assert_eq!(
        tree[&key("a22x-ofono-start.service")].data,
        include_bytes!("../../../portable/units/a22x-ofono-start-r1.service.in")
    );
    assert_eq!(
        tree[&key("a22x-ofono-prepare.service")].data,
        include_bytes!("../../../portable/units/a22x-ofono-prepare-r1.service.in")
    );
    let requires = "a22x-ofono.service.requires";
    assert_eq!(tree[&key(requires)], Entry::empty(DIR));
    for (dir, id) in [
        (MULTI, "a22x-ofono-start.service"),
        (requires, "a22x-ofono-prepare.service"),
    ] {
        assert_eq!(
            tree[&key(&format!("{dir}/{id}"))],
            Entry::new(LINK, format!("../{id}").into_bytes())
        );
    }
    assert!(body(&tree, "a22x-ofono-start.service")
        .contains("\nAfter=a22x-modemd.service dbus.service\n"));
    assert!(!tree
        .values()
        .any(|e| e.mode == LINK && e.data == b"../a22x-ofono.service"));
    assert!(!tree
        .keys()
        .any(|s| s.starts_with(&key("a22x-ofono.service.d"))));
}

#[test]
fn nine_layout_conditions_and_exact_native_commands() {
    let tree = native();
    assert_eq!(tree.keys().filter(|s| s.ends_with(CONDITION)).count(), 9);
    for name in CONDITIONAL.into_iter().filter(|&s| s != OFONO) {
        let e = &tree[&key(&format!("{name}.d/{CONDITION}"))];
        assert_eq!(e.mode, FILE);
        assert_eq!(
            e.data,
            b"[Service]\nExecCondition=/run/a22x/libexec/a22x-layout %n\n"
        );
        assert_eq!(digest(e.data.clone()), R1_DROP_IN);
    }
    for (name, verb) in [
        ("a22x-provision.service", "prepare"),
        ("a22x-select.service", "select"),
        ("a22x-sim2-kick.service", "sim2-kick"),
        ("a22x-uapi.service", "check-module"),
    ] {
        assert!(body(&tree, name).ends_with(&format!(
            "ExecStart=/run/a22x/libexec/a22x-runtime {verb}\n"
        )));
    }
    assert!(body(&tree,MODEM).contains("ExecStart=/run/a22x/lib/a22x-modem/a22x-modem\nExecStartPost=-/run/a22x/libexec/a22x-system firewall\nExecStop=/run/a22x/lib/a22x-modem/a22x-modem stop\nExecStopPost=-/run/a22x/lib/a22x-modem/a22x-modem settle\n"));
    assert!(body(&tree, MODEM).contains("\nRestart=no\nLimitCORE=0\n"));
    assert_eq!(body(&tree, CONN).matches("BindReadOnlyPaths=").count(), 5);
    assert!(body(&tree,CONN).ends_with("ExecStart=\nExecStart=/run/a22x/conn/a22x-conn-select start\nExecStartPost=/run/a22x/conn/a22x-conn-select post\n"));
    assert!(body(&tree,IMS).contains("Environment=A22X_RUNTIME=/run/a22x\nExecStart=/run/a22x/libexec/a22x-ims-net\nRestart=no\n"));
    assert!(!body(&tree, IMS).contains("RestartSec="));
    assert!(tree.values().all(|e| !script_reference(&e.data)));
}

#[test]
fn small_jobs_have_one_program_and_no_shell() {
    let tree = native();
    for (name, job) in [
        ("a22x-binding.service", "device-check"),
        ("a22x-charger-mode.service", "charger start"),
        ("a22x-deep-sleep.service", "sleep boot"),
        ("a22x-sram.service", "restart-marker normal"),
        ("a22x-usbnet.service", "usb-network"),
    ] {
        let unit = body(&tree, name);
        assert!(
            unit.contains(&format!("\nExecStart={SYSTEM} {job}\n")),
            "{name}"
        );
        assert_eq!(unit.matches("\nExecStart=").count(), 1);
    }
    assert!(body(&tree, "a22x-charger-mode.service")
        .contains(&format!("\nExecStop={SYSTEM} charger stop\n")));
    let sram = body(&tree, "a22x-sram.service");
    assert!(sram.contains("\nConflicts=shutdown.target\nBefore=sysinit.target shutdown.target\n"));
    assert!(sram.contains(&format!("\nExecStop={SYSTEM} restart-marker leave\n")));
    let power = body(&tree, POWER);
    for hook in ["pre-suspend", "post-resume"] {
        assert!(power.contains(&format!(
            "\nBindReadOnlyPaths={SYSTEM}:/etc/t2-powerd/hooks/{hook}:norbind\n"
        )));
    }
    // The settings are made before each start and given with -c.
    assert!(power.contains(&format!("\nExecStartPre=-{SYSTEM} powerd-conf\nExecStart=/run/a22x/bin/t2-powerd -c /run/a22x/etc/t2-powerd.conf -f\n")));
    assert_eq!(power.matches("\nExecStart=").count(), 1);
    assert_eq!(power.matches("t2-powerd -f").count(), 0);
    let key_unit = body(&tree, "a22x-power-key.service");
    assert!(key_unit.contains(&format!("\nExecStart={SYSTEM} power-key\n")));
    assert!(key_unit.contains("\nBefore=systemd-logind.service sysinit.target shutdown.target\n"));
    assert!(key_unit.contains("\nType=oneshot\n"));
    assert_eq!(
        tree[&key("sysinit.target.wants/a22x-power-key.service")],
        Entry::new(LINK, b"../a22x-power-key.service".as_slice())
    );
    assert!(!key_unit.contains("/etc/"));
    assert_eq!(
        tree[&key("sleep.target.wants/a22x-sleep.service")],
        Entry::new(LINK, b"../a22x-sleep.service".as_slice())
    );
    assert!(!tree.values().any(|e| shell(&e.data)));
    for line in [
        "ExecStart=/bin/sh x",
        "ExecStop=-/a/b.sh stop",
        "ExecStartPost=/usr/bin/sh",
    ] {
        assert!(shell(line.as_bytes()), "{line}");
    }
    assert!(!shell(
        b"Description=a shell.sh\nExecStart=/run/shell show\n"
    ));
}

#[test]
fn every_source_entry_is_pinned_before_mutation() {
    let source = fixture_tree();
    let input = mm();
    for path in source.keys().filter(|s| s.starts_with(ROOT)) {
        let mut bad = source.clone();
        bad.remove(path).unwrap();
        refused(bad, &input);
        let mut bad = source.clone();
        bad.get_mut(path).unwrap().mode ^= 0o020;
        refused(bad, &input);
        let mut bad = source.clone();
        let data = &mut bad.get_mut(path).unwrap().data;
        if let Some(first) = data.first_mut() {
            *first ^= 1;
        } else {
            data.push(0)
        }
        refused(bad, &input);
    }
}

#[test]
fn every_native_entry_is_pinned_including_link_target_and_order() {
    let original = native();
    for path in original.keys().filter(|s| s.starts_with(ROOT)) {
        let mut bad = original.clone();
        bad.remove(path).unwrap();
        assert!(validate(&bad).is_err(), "removed {path}");
        let mut bad = original.clone();
        bad.get_mut(path).unwrap().mode ^= 0o001;
        assert!(validate(&bad).is_err(), "mode {path}");
        let mut bad = original.clone();
        let data = &mut bad.get_mut(path).unwrap().data;
        if let Some(last) = data.last_mut() {
            *last ^= 1;
        } else {
            data.push(b'x')
        }
        assert!(validate(&bad).is_err(), "bytes {path}");
    }
}

#[test]
fn unknown_early_activation_or_untrusted_paths_are_never_silently_removed() {
    for name in [
        "a22x-ofono.service.wants/a22x-ofono-prepare.service",
        "multi-user.target.wants/a22x-ofono-prepare.service",
        "sysinit.target.wants/a22x-ofono.service",
        "a22x-modemd.service.d/99-extra.conf",
        "dbus-org.ofono.service",
        "a22x-ofono.service.requires/../a22x-ofono.service",
        "a22x-ofono.service.d//custom",
        "",
    ] {
        let mut source = fixture_tree();
        let mut after = native();
        for tree in [&mut source, &mut after] {
            tree.insert(
                key(name),
                Entry::new(LINK, b"../a22x-ofono.service".as_slice()),
            );
        }
        refused(source, &mm());
        assert!(validate(&after).is_err());
    }
    for path in [
        "multi-user.target.wants/a22x-ofono.service",
        "a22x-ofono-native.service",
    ] {
        let mut after = native();
        after.insert(key(path), fixture_tree().remove(&key(path)).unwrap());
        assert!(validate(&after).is_err());
    }
    for root in [
        Entry::empty(FILE),
        Entry::new(LINK, b"elsewhere".as_slice()),
        Entry::empty(0o040777),
    ] {
        let mut source = fixture_tree();
        source.insert("run/systemd/system".into(), root);
        refused(source, &mm());
    }
}

#[test]
fn invalid_mm_and_partial_migrations_leave_inputs_intact() {
    let mut wrong = mm();
    wrong[123] ^= 1;
    for data in [
        vec![],
        wrong,
        mm()[..617].to_vec(),
        [&mm()[..], b"\n"].concat(),
        vec![0u8; 65536],
    ] {
        let mut source = fixture_tree();
        let before = source.clone();
        assert_eq!(replace(&mut source, &data), Err("units-mm-pin"));
        assert_eq!(source, before);
    }
    let mut mixed = fixture_tree();
    mixed.insert(key(MODEM), native().remove(&key(MODEM)).unwrap());
    refused(mixed, &mm());
    let mut source = fixture_tree();
    source.insert(key(SMS), Entry::new(FILE, vec![b'x'; 2049]));
    refused(source, &mm());
}

#[test]
fn interpreter_check_rejects_embedded_references() {
    for text in [
        "PYTHONPATH",
        "python3",
        "/program.PY",
        "Gi.Repository",
        "from gi import",
        "GIRequireVersion gi",
        "girepository",
        "pygobject",
        "GObject-Introspection",
        "a\0b",
    ] {
        let mut tree = native();
        tree.get_mut(&key(POWER)).unwrap().data = text.as_bytes().to_vec();
        assert_eq!(validate(&tree), Err("units-interpreter"), "{text:?}");
    }
}

#[test]
fn unrelated_entries_are_neither_read_as_units_nor_replaced() {
    let mut tree = fixture_tree();
    let unrelated = [
        "other",
        "run/systemd/system-old",
        "run/systemd/systematic/a22x-ofono.service",
        "run/a22x/filler",
    ];
    let mut pointers = Vec::new();
    for path in unrelated {
        tree.insert(
            path.into(),
            Entry::new(0o100600, b"python3 gi.repository".repeat(512)),
        );
        pointers.push(tree[path].data.as_ptr());
    }
    replace(&mut tree, &mm()).unwrap();
    validate(&tree).unwrap();
    for (i, path) in unrelated.iter().enumerate() {
        assert_eq!(tree[*path].data.as_ptr(), pointers[i]);
        assert_eq!(
            tree[*path],
            Entry::new(0o100600, b"python3 gi.repository".repeat(512))
        );
    }
}
