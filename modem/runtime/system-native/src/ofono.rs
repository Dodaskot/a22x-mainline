// SPDX-License-Identifier: GPL-2.0-or-later
//! Keep the oFono adapter running next to the ModemManager service.
//!
//! The adapter binds itself to one exact, idle view of both SIMs. SIM2 is
//! read again soon after the start, so that view can be outdated before the
//! adapter runs. It then ends, and its markers refused every later start
//! until the next boot: the desktop had no telephony. Here each attempt gets
//! a fresh view. The adapter's own checks and its single instance stay.
use crate::files::Files;
use std::fs;
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::Duration;

const MM: &str = "a22x-modemd.service";
const ADAPTER: &str = "a22x-ofono.service";
const PREPARE: &str = "a22x-ofono-prepare.service";
const PREPARED: &str = "/run/a22x-ofono-native/prepared.v1";
const ACTIVE: &str = "/var/lib/a22x-ofono-native/active.v1";
const TICKET: &str = "/run/a22x-ofono-prepare.";

const WATCH: Duration = Duration::from_secs(10);
const FIRST: Duration = Duration::from_millis(500);
const LONGEST: Duration = Duration::from_secs(15);

trait Units {
    fn state(&mut self, unit: &str) -> String;
    fn run(&mut self, args: &[&str]) -> bool;
}

struct Systemctl;

impl Units for Systemctl {
    fn state(&mut self, unit: &str) -> String {
        Command::new("systemctl")
            .args(["show", "-P", "ActiveState", unit])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
            .unwrap_or_default()
    }

    fn run(&mut self, args: &[&str]) -> bool {
        Command::new("systemctl")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
}

#[derive(Default)]
struct Keeper {
    failures: u32,
}

impl Keeper {
    /// One look at both services. Returns the time until the next one.
    fn turn(&mut self, units: &mut impl Units, files: &Files) -> Duration {
        if units.state(MM) != "active" {
            self.failures = 0;
            return FIRST;
        }
        match units.state(ADAPTER).as_str() {
            "active" => {
                self.failures = 0;
                return WATCH;
            }
            // Only an adapter that is certainly gone may lose its markers.
            "inactive" | "failed" => {}
            _ => return FIRST,
        }
        self.tidy(units, files);
        if units.run(&["--job-mode=fail", "start", ADAPTER]) {
            if self.failures != 0 {
                eprintln!("oFono adapter started after {} retries", self.failures);
            }
            self.failures = 0;
            return WATCH;
        }
        self.failures = self.failures.saturating_add(1);
        if self.failures == 1 {
            eprintln!("oFono adapter did not start, trying again");
        }
        (FIRST * (1 << self.failures.min(5))).min(LONGEST)
    }

    /// The preparation retires its own record when it can. Whatever is left
    /// belongs to a process that no longer exists.
    fn tidy(&self, units: &mut impl Units, files: &Files) {
        let leftover = |path: &str| files.path(path).symlink_metadata().is_ok();
        let tickets: Vec<_> = files
            .list("/run")
            .into_iter()
            .filter(|name| name.starts_with(TICKET))
            .collect();
        if tickets.is_empty() && !leftover(PREPARED) && !leftover(ACTIVE) {
            return;
        }
        units.run(&["stop", PREPARE]);
        for path in tickets.iter().map(String::as_str).chain([PREPARED, ACTIVE]) {
            if leftover(path) {
                let _ = fs::remove_file(files.path(path));
            }
        }
        units.run(&["reset-failed", PREPARE, ADAPTER]);
    }
}

pub fn keep(files: &Files) -> ! {
    let mut keeper = Keeper::default();
    loop {
        sleep(keeper.turn(&mut Systemctl, files));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::testing::Tree;

    #[derive(Default)]
    struct Fake {
        mm: &'static str,
        adapter: &'static str,
        starts: bool,
        calls: Vec<String>,
    }

    impl Units for Fake {
        fn state(&mut self, unit: &str) -> String {
            if unit == MM { self.mm } else { self.adapter }.into()
        }
        fn run(&mut self, args: &[&str]) -> bool {
            self.calls.push(args.join(" "));
            if args.contains(&"start") {
                self.adapter = if self.starts { "active" } else { "failed" };
                return self.starts;
            }
            true
        }
    }

    const START: &str = "--job-mode=fail start a22x-ofono.service";

    fn marked() -> Tree {
        let tree = Tree::new();
        for path in [
            PREPARED,
            ACTIVE,
            "/run/a22x-ofono-prepare.0011",
            "/run/keep",
        ] {
            tree.add(path, "1\n");
        }
        tree
    }

    #[test]
    fn the_first_start_is_immediate_and_a_running_adapter_is_left_alone() {
        let tree = Tree::new();
        let mut units = Fake {
            mm: "active",
            adapter: "inactive",
            starts: true,
            ..Fake::default()
        };
        let mut keeper = Keeper::default();
        assert_eq!(keeper.turn(&mut units, &tree.files()), WATCH);
        assert_eq!(units.calls, [START]);
        let tree = marked();
        assert_eq!(keeper.turn(&mut units, &tree.files()), WATCH);
        assert_eq!(units.calls, [START]);
        assert!(tree.files().exists(ACTIVE));
    }

    #[test]
    fn a_failed_start_gets_a_fresh_view_and_waits_longer_each_time() {
        let tree = marked();
        let mut units = Fake {
            mm: "active",
            adapter: "failed",
            ..Fake::default()
        };
        let mut keeper = Keeper::default();
        let mut waits = Vec::new();
        for _ in 0..7 {
            waits.push(keeper.turn(&mut units, &tree.files()).as_millis());
        }
        assert_eq!(waits, [1000, 2000, 4000, 8000, 15000, 15000, 15000]);
        assert_eq!(
            units.calls[..3],
            [
                "stop a22x-ofono-prepare.service",
                "reset-failed a22x-ofono-prepare.service a22x-ofono.service",
                START
            ]
        );
        for gone in [PREPARED, ACTIVE, "/run/a22x-ofono-prepare.0011"] {
            assert!(!tree.files().exists(gone));
        }
        assert!(tree.files().exists("/run/keep"));
        units.starts = true;
        assert_eq!(keeper.turn(&mut units, &tree.files()), WATCH);
        assert_eq!(keeper.failures, 0);
    }

    #[test]
    fn no_marker_is_touched_while_the_adapter_or_the_service_changes_state() {
        for (mm, adapter) in [
            ("activating", "inactive"),
            ("", "failed"),
            ("active", "activating"),
            ("active", "deactivating"),
            ("active", ""),
        ] {
            let tree = marked();
            let mut units = Fake {
                mm,
                adapter,
                ..Fake::default()
            };
            assert_eq!(Keeper::default().turn(&mut units, &tree.files()), FIRST);
            assert!(units.calls.is_empty());
            assert!(tree.files().exists(PREPARED) && tree.files().exists(ACTIVE));
        }
    }
}
