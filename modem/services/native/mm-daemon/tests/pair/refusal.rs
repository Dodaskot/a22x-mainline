//! A private manager can only answer property reads. Each rejected selection
//! has an independently updated receipt lock, so a failed digest alone cannot
//! satisfy the startup tests. No fixture ever launches a host unit.
use super::*;
use manager::Fault;
#[path = "release.rs"]
mod release;

const PREPARED: &str = "run/a22x-ofono-native/prepared.v1";
const LOCK: &str = "run/a22x-selector.lock";
const STOCK: [&str; 3] = [
    "ModemManager.service",
    "dbus-org.freedesktop.ModemManager1.service",
    "ofono.service",
];

impl Fixture {
    fn write_receipt(&self, receipt: &str) {
        fs::write(self.root.join(SELECTED).join("selection.json"), receipt).unwrap();
        fs::write(self.root.join(LOCK), sha::digest(receipt.as_bytes())).unwrap();
    }

    fn unclaimed(&mut self) {
        self.manager.assert_alive(&self.bus);
        let (held,): (bool,) = daemon(&self.bus)
            .method_call(DBUS, "NameHasOwner", (MM,))
            .unwrap();
        assert!(!held);
        assert!(pending(&self.root).is_empty());
        quiet(&mut self.reader);
    }

    fn rejected(&mut self, case: &str) {
        let mut cmd = selected(&self.image, &self.root);
        limited(&mut cmd, &self.root);
        cmd.stderr(Stdio::piped());
        let mut service = Worker(cmd.spawn().unwrap());
        service.closed();
        let mut output = Vec::new();
        service
            .0
            .stdout
            .take()
            .unwrap()
            .read_to_end(&mut output)
            .unwrap();
        assert!(output.is_empty(), "unexpected READY for {case}");
        self.unclaimed();
        println!("startup refusal {case}");
    }
}

fn omit(receipt: &str, key: &str, value: &str) -> String {
    let token = format!("\"{key}\":");
    let start = receipt.find(&token).unwrap();
    let end = start + receipt[start..].find(',').unwrap() + 1;
    let mut result = receipt.to_owned();
    result.replace_range(start..end, value);
    result
}

#[test]
#[ignore = "isolated bwrap per module documentation"]
fn standin_selection_and_stock() {
    verify_namespace();
    let mut f = fixture(100, true, None);
    let selected_dir = f.root.join(SELECTED);
    let canonical = fs::read_to_string(selected_dir.join("selection.json")).unwrap();
    for key in [
        "ofono",
        "mm_ofono_pair",
        "ofono_component",
        "ofono_native_sha256",
        "mm_native_sha256",
        "mm_data_native",
        "mm_inbox_native",
    ] {
        f.write_receipt(&omit(&canonical, key, ""));
        f.rejected(&format!("missing {key}"));
        let bad = if canonical.contains(&format!("\"{key}\":true")) {
            "1".to_string()
        } else {
            format!("\"{}\"", "a".repeat(64))
        };
        f.write_receipt(&omit(&canonical, key, &format!("\"{key}\":{bad},")));
        f.rejected(&format!("invalid {key}"));
    }
    let runtime = selected_dir.join("runtime.json");
    let unmodified = fs::read_to_string(&runtime).unwrap();
    let previous = unmodified.replace("0.3.0+r.1", "0.2.1+rust.13");
    assert_ne!(unmodified, previous);
    fs::write(&runtime, &previous).unwrap();
    f.write_receipt(&canonical.replace("0.3.0+r.1", "0.2.1+rust.13").replace(
        &sha::digest(unmodified.as_bytes()),
        &sha::digest(previous.as_bytes()),
    ));
    f.rejected("previous version");
    fs::write(&runtime, unmodified).unwrap();
    for (field, marker, next) in [
        ("mm_mode_read", "mm.mode.read", "mm_native_sha256"),
        ("mm_cs_multi", "mm.cs.multi", "mm_data_native"),
    ] {
        let marker = selected_dir.join(marker);
        files::put(&marker, b"1\n", 0o644);
        let row = canonical.replace(
            &format!("\"{next}\":"),
            &format!("\"{field}\":true,\"{next}\":"),
        );
        assert_ne!(canonical, row);
        f.write_receipt(&row);
        f.rejected(field);
        fs::remove_file(marker).unwrap();
    }
    f.write_receipt(&canonical);
    for path in [
        "run/a22x-selected/ofono.native",
        "run/a22x-selected/ofono.enabled",
        &OWNER[1..],
        "run/a22x-selected/libexec/a22x-ofono/component.json",
        &READY[1..],
        &LAUNCH[1..],
        PINS,
        "run/systemd/system/a22x-ofono.service",
        "run/a22x/share/dbus-1/system.d/a22x-ofono.conf",
        "etc/dbus-1/system.d/a22x-ofono.conf",
        LOCK,
    ] {
        let target = f.root.join(path);
        let mut bytes = fs::read(&target).unwrap();
        bytes[0] ^= 1;
        fs::write(&target, &bytes).unwrap();
        f.rejected(path);
        bytes[0] ^= 1;
        fs::write(&target, bytes).unwrap();
    }
    for path in [
        PREPARED,
        GUARD,
        "etc/systemd/system/ofono.service",
        "run/systemd/system/a22x-ofono-native.service",
        "usr/lib/systemd/system/ModemManager.service",
        "usr/lib/systemd/system/dbus-org.freedesktop.ModemManager1.service",
        "etc/dbus-1/system-services/org.ofono.service",
        "usr/share/dbus-1/system-services/org.freedesktop.ModemManager1.service",
        "usr/share/dbus-1/system.d/a22x-ofono.conf",
    ] {
        let target = f.root.join(path);
        files::put(&target, b"stale", 0o600);
        f.rejected(path);
        fs::remove_file(target).unwrap();
    }
    for name in STOCK {
        f.manager.set(Fault::Enabled(name));
        f.rejected(&format!("enabled {name}"));
    }
    for name in STOCK.into_iter().chain([
        "a22x-ofono.service",
        "a22x-ofono-native.service",
        "a22x-sms-store.service",
    ]) {
        f.manager.set(Fault::Active(name));
        f.rejected(&format!("active {name}"));
    }
    f.manager.set(Fault::None);
    assert_eq!(
        f.bus.request_name(OF, false, false, true).unwrap(),
        RequestNameReply::PrimaryOwner
    );
    f.rejected("other oFono owner");
    f.bus.release_name(OF).unwrap();
    let _mm = Worker::run(&mut selected(&f.image, &f.root), &f.root, "READY");
    assert!(snapshot(&f.bus).1.is_empty());
    quiet(&mut f.reader);
    let mut activatable = fixture(101, true, Some(OF));
    let (names,): (Vec<String>,) = daemon(&activatable.bus)
        .method_call(DBUS, "ListActivatableNames", ())
        .unwrap();
    assert!(names.iter().any(|name| name == OF));
    activatable.rejected("activatable oFono");
    println!("startup refusals, controlled valid startup OFFLINE_PASS");
}

#[test]
#[ignore = "isolated bwrap per module documentation"]
fn package_selection() {
    verify_namespace();
    let substitutions = [
        ("\"source\":\"boot\"", "\"source\":\"package\""),
        (
            "\"origin\":\"/run/a22x/native-r\"",
            "\"origin\":\"/usr/lib/a22x/native-r\"",
        ),
        (
            "\"reason\":\"boot-selected\"",
            "\"reason\":\"package-selected\"",
        ),
    ];
    for (serial, case) in [(102, Case::RealOwner), (103, Case::RealHotplug)] {
        let mut f = fixture(serial, true, None);
        let canonical = fs::read_to_string(f.root.join(SELECTED).join("selection.json")).unwrap();
        let mut package = canonical.clone();
        for (old, new) in substitutions {
            assert_eq!(canonical.matches(old).count(), 1);
            package = package.replace(old, new);
        }
        if serial == 102 {
            // Neither kind of partial transition may become an implicit fallback.
            for (old, new) in substitutions {
                f.write_receipt(&canonical.replace(old, new));
                f.rejected(&format!("boot with {new}"));
                f.write_receipt(&package.replace(new, old));
                f.rejected(&format!("package with {old}"));
            }
        }
        f.write_receipt(&package);
        let mut mm = Worker::run(&mut selected(&f.image, &f.root), &f.root, "READY");
        let (identity,): (String,) = daemon(&f.bus)
            .method_call(DBUS, "GetNameOwner", (MM,))
            .unwrap();
        assert!(snapshot(&f.bus).1.is_empty());
        unauthorized(&f.bus, 1);
        real(&f.root, &f.bus, &identity, &mut mm, case);
        quiet(&mut f.reader);
        println!("package {case:?} OFFLINE_PASS");
    }
}

#[derive(Debug, Copy, Clone)]
enum Peer {
    Unit(&'static str),
    Missing,
    Bus,
    Process,
    Name,
    Account,
    Generation,
    Noncanonical,
    Prepared,
    Mode,
    Executable,
    LiveGuard,
    LiveLock,
    LiveManager,
    LiveReclaim,
}

fn refused_peer(n: usize, fault: Peer) {
    let mut f = fixture(n + 200, true, None);
    let mut mm = Worker::run(&mut selected(&f.image, &f.root), &f.root, "READY");
    assert!(snapshot(&f.bus).1.is_empty());
    if let Peer::Unit(property) = fault {
        f.manager.set(Fault::Native(property));
    }
    let (mut id,): (String,) = daemon(&f.bus).method_call(DBUS, "GetId", ()).unwrap();
    let (mut name,): (String,) = daemon(&f.bus)
        .method_call(DBUS, "GetNameOwner", (MM,))
        .unwrap();
    let mut pid = mm.0.id();
    let mut account = 23456;
    let mut generation = 1;
    let mut mode = 0o600;
    match fault {
        Peer::Bus => id = "0".repeat(32),
        Peer::Process => pid += 1,
        Peer::Name => name = ":1.9999".to_string(),
        Peer::Account => account = 9999,
        Peer::Generation => generation = 2,
        Peer::Mode => mode = 0o644,
        _ => {}
    }
    files::private(&f.root.join("run/a22x-ofono-native"));
    files::private(&f.root.join("var/lib/a22x-ofono-native"));
    let mut row = format!("1 {id} {name} {pid} {account} 1 {generation}\n");
    if matches!(fault, Peer::Noncanonical) {
        row = row.replacen(' ', "  ", 1);
    }
    if !matches!(fault, Peer::Missing) {
        files::put(&f.root.join(GUARD), row.as_bytes(), mode);
    }
    if matches!(fault, Peer::Prepared) {
        files::put(&f.root.join(PREPARED), row.as_bytes(), 0o600);
    }
    let exe = f.root.join(format!("proc/{}/exe", std::process::id()));
    fs::create_dir_all(exe.parent().unwrap()).unwrap();
    let target = if matches!(fault, Peer::Executable) {
        f.image.clone()
    } else {
        f.root.join(&OWNER[1..])
    };
    symlink(target, exe).unwrap();
    let claim = || {
        assert_eq!(
            f.bus.request_name(OF, false, false, true).unwrap(),
            RequestNameReply::PrimaryOwner
        );
    };
    claim();
    if matches!(
        fault,
        Peer::LiveGuard | Peer::LiveLock | Peer::LiveManager | Peer::LiveReclaim
    ) {
        // A draft is a dispatch barrier with no transport side effects.
        // This distinguishes a live revocation from an initial refusal.
        create(&f.bus, 1).unwrap();
        match fault {
            Peer::LiveManager => f.manager.set(Fault::Lost),
            Peer::LiveReclaim => {
                f.bus.release_name(OF).unwrap();
                claim();
            }
            _ => {
                let file = f.root.join(if matches!(fault, Peer::LiveGuard) {
                    GUARD
                } else {
                    LOCK
                });
                let next = file.with_extension("other");
                files::put(&next, &fs::read(&file).unwrap(), 0o600);
                fs::rename(next, file).unwrap();
            }
        }
    }
    mm.closed();
    f.unclaimed();
    if !matches!(fault, Peer::Missing) {
        assert_eq!(fs::read_to_string(f.root.join(GUARD)).unwrap(), row);
    }
    println!("peer refusal {fault:?}");
}

#[test]
#[ignore = "isolated bwrap per module documentation"]
fn standin_peer_and_revocation() {
    verify_namespace();
    let unit_faults = [
        "MainPID",
        "DropInPaths",
        "User",
        "Group",
        "Type",
        "ExecStart",
        "ExecStartPost",
        "Restart",
        "FragmentPath",
        "BusName",
        "ActiveState",
        "missing",
    ];
    let files = [
        Peer::Missing,
        Peer::Bus,
        Peer::Process,
        Peer::Name,
        Peer::Account,
        Peer::Generation,
        Peer::Noncanonical,
        Peer::Prepared,
        Peer::Mode,
        Peer::Executable,
    ];
    let live = [
        Peer::LiveGuard,
        Peer::LiveLock,
        Peer::LiveManager,
        Peer::LiveReclaim,
    ];
    for (n, fault) in unit_faults
        .into_iter()
        .map(Peer::Unit)
        .chain(files)
        .chain(live)
        .enumerate()
    {
        refused_peer(n, fault);
    }
    println!(
        "{} peer refusals and {} live revocations OFFLINE_PASS",
        unit_faults.len() + files.len(),
        live.len()
    );
}

fn masked(f: &Fixture) {
    // The real Debian descriptor is parsed below the synthetic root only.
    // The private bus can see only a descriptor with a nonexistent Exec.
    let (pid,): (u32,) = daemon(&f.bus)
        .method_call(DBUS, "GetConnectionUnixProcessID", (DBUS,))
        .unwrap();
    assert_eq!(pid, f.broker.0.id());
    let dir = f.root.join(format!("proc/{pid}"));
    let daemon = f.root.join("usr/bin/dbus-daemon");
    let mask = f.root.join("etc/systemd/system/ModemManager.service");
    fs::create_dir_all(mask.parent().unwrap()).unwrap();
    symlink("/dev/null", mask).unwrap();
    files::put(
        &f.root
            .join("usr/share/dbus-1/system-services/org.freedesktop.ModemManager1.service"),
        include_bytes!("../../../tests/debian13-mm-activation.fixture"),
        0o644,
    );
    files::put(&daemon, b"inert fixture", 0o700);
    files::put(&dir.join("cmdline"),b"/usr/bin/dbus-daemon\0--system\0--address=systemd:\0--nofork\0--nopidfile\0--systemd-activation\0--syslog-only\0",0o600);
    symlink(daemon, dir.join("exe")).unwrap();
}

#[test]
#[ignore = "isolated bwrap per module documentation"]
fn standin_masked() {
    verify_namespace();
    let mut f = fixture(104, true, Some(MM));
    let (names,): (Vec<String>,) = daemon(&f.bus)
        .method_call(DBUS, "ListActivatableNames", ())
        .unwrap();
    assert!(names.iter().any(|name| name == MM));
    f.rejected("MM activatable without mask or descriptor");
    masked(&f);
    f.rejected("mask and manager disagree");
    f.manager.set(Fault::Masked);
    let mut mm = Worker::run(&mut selected(&f.image, &f.root), &f.root, "READY");
    assert!(snapshot(&f.bus).1.is_empty());
    unauthorized(&f.bus, 1);
    // A changed systemd answer invalidates the previously proven seal.
    f.manager.set(Fault::None);
    let result: Result<(u32, Lines, Objects), _> =
        f.bus
            .with_proxy(MM, ROOT, TIMEOUT)
            .method_call(AUTH, "GetSnapshot", ());
    assert!(result.is_err());
    mm.closed();
    f.unclaimed();
    println!("masked manager disagreement and live revocation OFFLINE_PASS");
}

#[test]
#[ignore = "isolated bwrap per module documentation"]
fn masked_real_owner() {
    verify_namespace();
    for (serial, case) in [(105, Case::RealOwner), (106, Case::RealHotplug)] {
        let mut f = fixture(serial, true, Some(MM));
        masked(&f);
        f.manager.set(Fault::Masked);
        let mut mm = Worker::run(&mut selected(&f.image, &f.root), &f.root, "READY");
        let (identity,): (String,) = daemon(&f.bus)
            .method_call(DBUS, "GetNameOwner", (MM,))
            .unwrap();
        assert!(snapshot(&f.bus).1.is_empty());
        unauthorized(&f.bus, 1);
        real(&f.root, &f.bus, &identity, &mut mm, case);
        quiet(&mut f.reader);
        println!("masked {case:?} OFFLINE_PASS");
    }
}
