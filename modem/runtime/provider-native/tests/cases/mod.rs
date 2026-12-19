// SPDX-License-Identifier: GPL-2.0-or-later
//! Shared synthetic inputs for the Rust target and the host oracle.
use std::fs::{self, DirBuilder};
use std::os::unix::fs::{symlink, DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
static NEXT: AtomicU32 = AtomicU32::new(0);
pub const MAIN: &str = "ModemManager.service";
pub const ALIAS: &str = "dbus-org.freedesktop.ModemManager1.service";
pub const ALT: &str = "ofono.service";
pub const DAEMON: &str = "dbus.service";
pub const UNIT: &str = "/usr/lib/systemd/system/dbus.service";
pub const UNIT_FIELDS: [&str; 4] = ["LoadState", "ActiveState", "FragmentPath", "DropInPaths"];
pub const BUS_FIELDS: [&str; 6] = [
    "LoadState",
    "ActiveState",
    "MainPID",
    "Type",
    "FragmentPath",
    "DropInPaths",
];
pub const BUS_OK: [&str; 6] = ["loaded", "active", "231", "notify", UNIT, ""];
pub const BAD_FIELDS: [&str; 6] = [
    "masked",
    "failed",
    "1",
    "simple",
    "/etc/other.service",
    "/etc/extra.conf",
];
pub const MASK_FAULTS: [(usize, &str); 6] = [
    (0, "loaded"),
    (1, "active"),
    (1, "activating"),
    (1, "failed"),
    (2, "/wrong.service"),
    (3, "/override.conf"),
];
pub const INPUTS: [(&str, &str, bool); 13] = [
    (
        "order",
        "Id=one\nDropInPaths=\n\nId=two\nDropInPaths=/file\n",
        true,
    ),
    (
        "reversed",
        "DropInPaths=/p=q\nId=one\n\nId=two\nDropInPaths=/file\n\n",
        true,
    ),
    (
        "spaces",
        "Id=one\nDropInPaths=  \n\nId=two\nDropInPaths= \n",
        true,
    ),
    (
        "same",
        "Id=one\nDropInPaths=\n\nId=one\nDropInPaths=\n",
        true,
    ),
    ("invalid", "Id=one\nDropInPaths=\n\nId=two\nOther=\n", true),
    (
        "duplicate",
        "Id=one\nDropInPaths=\n\nId=two\nId=two\n",
        true,
    ),
    ("missing", "Id=one\nDropInPaths=\n\nId=two\n", true),
    (
        "third",
        "Id=one\nDropInPaths=\n\nId=two\nDropInPaths=\n\nId=three\n",
        true,
    ),
    (
        "merged",
        "Id=one\nDropInPaths=\nId=two\nDropInPaths=\n",
        true,
    ),
    ("keyless", "Id=one\nbad\n\nId=two\nDropInPaths=\n", true),
    (
        "nonzero",
        "Id=one\nDropInPaths=\n\nId=two\nDropInPaths=/file\n",
        false,
    ),
    (
        "linebreak",
        "Id=one\u{2028}DropInPaths=\n\nId=two\r\nDropInPaths=/file\n",
        true,
    ),
    ("empty", "", true),
];
pub const ARG_CASES: [&str; 16] = [
    "ok",
    "minimal",
    "reordered",
    "missing",
    "session",
    "address",
    "extra",
    "duplicate",
    "no-null",
    "large",
    "empty",
    "wrong-exe",
    "untrusted",
    "aliased",
    "mode",
    "program",
];

pub fn mask(unit: &str, masked: bool) -> String {
    if masked {
        format!("/etc/systemd/system/{unit}")
    } else {
        String::new()
    }
}
pub fn reply(unit: &str, masked: bool) -> [String; 4] {
    [
        (if masked { "masked" } else { "not-found" }).into(),
        "inactive".into(),
        mask(unit, masked),
        String::new(),
    ]
}

/// Synthetic binary, PID and command line. The executable is inert data.
/// Keep all observations under the process-private test directory.
pub fn fixture(case: &str) -> (PathBuf, u32) {
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "provider-fixture-{}-{}-{n}",
        std::env::consts::ARCH,
        std::process::id()
    ));
    DirBuilder::new().mode(0o700).create(&path).unwrap();
    let binary = path.join("usr/bin/dbus-daemon");
    let proc = path.join("proc/231");
    fs::create_dir_all(binary.parent().unwrap()).unwrap();
    fs::create_dir_all(&proc).unwrap();
    fs::write(&binary, b"synthetic file").unwrap();
    let mode = match case {
        "mode" => 0o644,
        "untrusted" => 0o777,
        _ => 0o755,
    };
    fs::set_permissions(&binary, fs::Permissions::from_mode(mode)).unwrap();
    let mut args = vec![
        "/usr/bin/dbus-daemon",
        "--system",
        "--address=systemd:",
        "--systemd-activation",
        "--nofork",
        "--nopidfile",
        "--syslog-only",
    ];
    match case {
        "minimal" => args.truncate(4),
        "reordered" => args[1..].reverse(),
        "missing" => {
            args.remove(3);
        }
        "session" => args[1] = "--session",
        "address" => args[2] = "--address=other",
        "extra" => args.push("--extra"),
        "duplicate" => args.push("--system"),
        "program" => args[0] = "/other",
        "aliased" => fs::hard_link(&binary, path.join("alias")).unwrap(),
        _ => (),
    }
    let mut raw = args.join("\0").into_bytes();
    if case != "no-null" {
        raw.push(0)
    }
    if case == "large" {
        raw.resize(1025, 0)
    }
    if case == "empty" {
        raw.clear()
    }
    let cmd = proc.join("cmdline");
    fs::write(&cmd, raw).unwrap();
    // The bus's parent: systemd for dbus-daemon.
    fs::write(proc.join("stat"), b"231 (dbus-daemon) S 1 231 231 0 -1\n").unwrap();
    symlink(
        if case == "wrong-exe" { &cmd } else { &binary },
        proc.join("exe"),
    )
    .unwrap();
    let owner = fs::metadata(&binary).unwrap().uid();
    (path, owner)
}
