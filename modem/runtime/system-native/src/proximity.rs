// SPDX-License-Identifier: GPL-2.0-or-later
//! The distance at which iio-sensor-proxy calls the A22x sensor "near".
//!
//! The driver offers 200. The proxy needs 1.1 times the level for one near
//! reading, so an ear that reads 195 is missed. Measured on this phone:
//! 85 to 98 uncovered, also in bright light, 195 at an ear, 270 to 370 under a
//! hand. With 150 the proxy reports near above 165 and far again below 135.
//!
//! The rule is written to /run at each start, never to /etc or /usr (W08). A
//! rule of the same name in /etc/udev/rules.d replaces it.
use crate::{Result, files::Files, powerd};
use std::process::{Command, Stdio};

const RULE: &str = "/run/udev/rules.d/85-a22x-proximity.rules";
const TEXT: &str = "# Built into the A22x BOOT, see a22x-system.\n\
SUBSYSTEM==\"iio\", ATTR{name}==\"mn78911\", ENV{PROXIMITY_NEAR_LEVEL}=\"150\"\n";

/// The device may have been announced before the rule existed.
const COMMANDS: [&[&str]; 2] = [
    &["control", "--reload"],
    &[
        "trigger",
        "--action=change",
        "--subsystem-match=iio",
        "--attr-match=name=mn78911",
    ],
];

pub fn level(files: &Files) -> Result<()> {
    level_with(files, udevadm)
}

fn level_with(files: &Files, run: impl Fn(&[&str]) -> bool) -> Result<()> {
    powerd::replace(&files.path(RULE), TEXT.as_bytes())
        .map_err(|e| format!("proximity level: {e}"))?;
    if !COMMANDS.iter().all(|args| run(args)) {
        eprintln!("a22x-system: udev did not take the proximity level, it applies at the next event");
    }
    Ok(())
}

fn udevadm(args: &[&str]) -> bool {
    Command::new("udevadm")
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::testing::Tree;
    use std::cell::RefCell;
    use std::fs;

    #[test]
    fn rule_is_in_run_and_the_device_is_read_again_once() {
        let tree = Tree::new();
        let calls = RefCell::new(Vec::new());
        level_with(&tree.files(), |args| {
            assert!(tree.files().exists(RULE), "the rule comes first");
            calls.borrow_mut().push(args.join(" "));
            true
        })
        .unwrap();
        assert_eq!(
            *calls.borrow(),
            [
                "control --reload",
                "trigger --action=change --subsystem-match=iio --attr-match=name=mn78911"
            ]
        );
        assert_eq!(fs::read_to_string(tree.files().path(RULE)).unwrap(), TEXT);
        assert!(!tree.files().exists("/etc") && !tree.files().exists("/usr"));
    }

    #[test]
    fn a_refusal_by_udev_is_no_failure_of_the_start() {
        let tree = Tree::new();
        level_with(&tree.files(), |_| false).unwrap();
        assert!(tree.files().exists(RULE));
    }

    /// The comparison of iio-sensor-proxy 3.7 to 3.9, drv-iio-poll-proximity.c.
    fn near(level: f64, readings: &[i32]) -> Vec<bool> {
        let mut last = 0;
        readings
            .iter()
            .map(|&now| {
                let mark = if f64::from(last) > level { 0.9 } else { 1.1 };
                last = now;
                f64::from(now) > level * mark
            })
            .collect()
    }

    #[test]
    fn measured_readings_with_the_old_and_the_new_level() {
        let level: f64 = TEXT.rsplit('"').nth(1).unwrap().parse().unwrap();
        let (free, ear) = ([85, 87, 98, 86], [87, 195, 195, 195]);
        assert_eq!(near(level, &free), [false; 4]);
        assert_eq!(near(level, &ear), [false, true, true, true]);
        assert_eq!(near(200.0, &ear), [false; 4], "the defect of 11 December");
        // One reading between the marks changes nothing in either direction.
        assert_eq!(near(level, &[87, 160, 87]), [false; 3]);
        assert_eq!(near(level, &[195, 140, 130]), [true, true, false]);
    }
}
