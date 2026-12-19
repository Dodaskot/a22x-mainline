// SPDX-License-Identifier: GPL-2.0-or-later
//! Separate driver so the deployed binary has no test flags or path overrides.
#![forbid(unsafe_code)]

#[path = "../src/watchdog/mod.rs"]
mod watchdog;

use dbus::blocking::Connection;
use std::env;
use std::process::{Command, ExitCode};

fn main() -> ExitCode {
    if env::args().nth(1).as_deref() == Some("--fixture") {
        let root = env::current_dir().unwrap();
        let address = "unix:path=/proc/self/cwd/bus";
        return watchdog::run(
            &root.join("once"),
            &root.join("systemctl"),
            &root.join("journalctl"),
            || Connection::new_address(address),
        );
    }

    let result = Command::new("python3")
        .args(["-IB", "tests/differential.py"])
        .arg(env::current_exe().unwrap())
        .arg(env::consts::ARCH)
        .status()
        .expect("Python 3 with PyGObject is needed by the offline oracle");
    if result.success() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
