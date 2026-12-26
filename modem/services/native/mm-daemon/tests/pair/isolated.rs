// SPDX-License-Identifier: GPL-2.0-or-later
//! One invocation per fixture, with an empty private bus and filesystem.
use super::*;

// The selected executable has a 4 MiB limit, including in the private rig.
// In a debug test run, build the release provider offline from this crate.
// Keep the test runner itself in the profile chosen by the caller.
fn provider() -> PathBuf {
    let exe = Path::new(env!("CARGO_BIN_EXE_a22x-modemd"));
    if !cfg!(debug_assertions) {
        return exe.to_owned();
    }
    let target = exe.ancestors().nth(2).unwrap();
    let status = Command::new(env!("CARGO"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args([
            "build",
            "--frozen",
            "--release",
            "--bin",
            "a22x-modemd",
            "--target-dir",
        ])
        .arg(target)
        .status()
        .unwrap();
    assert!(status.success());
    target.join("release/a22x-modemd")
}

pub(super) fn run(case_name: &str, body: fn()) {
    if std::env::current_exe().unwrap() != Path::new("/fixture/test") {
        let exe = std::env::current_exe().unwrap();
        let mm = provider();
        let output = Command::new("/usr/bin/bwrap")
            .args([
                "--clearenv",
                "--unshare-all",
                "--new-session",
                "--die-with-parent",
                "--uid",
                "0",
                "--gid",
                "0",
                "--cap-drop",
                "ALL",
                "--ro-bind",
                "/usr",
                "/usr",
                "--symlink",
                "usr/bin",
                "/bin",
                "--symlink",
                "usr/lib",
                "/lib",
                "--symlink",
                "usr/lib",
                "/lib64",
                "--tmpfs",
                "/etc",
                "--dev",
                "/dev",
                "--proc",
                "/proc",
                "--tmpfs",
                "/tmp",
                "--tmpfs",
                "/run",
                "--setenv",
                "PATH",
                "/usr/bin",
                "--setenv",
                "TMPDIR",
                "/tmp",
                "--setenv",
                "DBUS_SESSION_BUS_ADDRESS",
                "unix:path=/disabled",
                "--setenv",
                "DBUS_SYSTEM_BUS_ADDRESS",
                "unix:path=/disabled",
                "--ro-bind",
                "/usr/bin/false",
                "/fixture/owner",
                "--ro-bind",
            ])
            .arg(exe)
            .args(["/fixture/test", "--ro-bind"])
            .arg(mm)
            .args([
                "/fixture/a22x-modemd",
                "--chdir",
                "/fixture",
                "--",
                "/usr/bin/bash",
                "-euc",
                r#"printf 'root:x:0:0:synthetic:/tmp:/bin/false\n' > /etc/passwd
                   printf 'root:x:0:\n' > /etc/group
                   printf '90909090909090909090909090909090\n' > /etc/machine-id
                   umask 022
                   exec "$@""#,
                "private-bus",
                "/usr/bin/timeout",
                "150",
                "/fixture/test",
                "--exact",
                case_name,
                "--test-threads=1",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed"));
        return;
    }
    verify_namespace();
    body();
}
