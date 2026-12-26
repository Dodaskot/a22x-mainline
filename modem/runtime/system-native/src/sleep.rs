// SPDX-License-Identifier: GPL-2.0-or-later
//! Deep sleep of the A22x.
//! In ordinary s2idle the CPUs are off but the SoC keeps running. Its
//! firmware can put the whole SoC to sleep (26 MHz crystal off); the kernel's
//! mt6833-lpm driver leaves that off until it is prepared. The steps and their
//! order are those of the October 2026 measurements (11.3 mA, modem off).
//!   boot   once after a start: prepare the firmware, for the whole start
//!   on     right before a sleep        off   right after it
//! When a step is refused everything is put back, and the phone sleeps in
//! the ordinary way.
use crate::{Result, files::Files};
use std::time::Duration;

const LPM: &str = "/sys/devices/platform/c55fce0.power-controller";
pub const USB: &str = "/sys/devices/platform/11200000.usb/musb-hdrc.2.auto/power/wakeup";
const WIFI: &str = "/sys/module/wlan_6833_axi/parameters/suspend_fw_own";
/// The Wi-Fi interfaces of the driver: station and hotspot.
const WIFI_LINKS: [&str; 2] = ["/sys/class/net/wlan0/flags", "/sys/class/net/swlan0/flags"];
const POLICIES: &str = "/sys/devices/system/cpu/cpufreq";
const STATUS: [&str; 7] = [
    "status",
    "s2idle_enabled",
    "boot_peripherals_gated",
    "boot_ufs_gated",
    "ufs_request_cleanup",
    "ufs_source_sleep_gate",
    "power_policy",
];

fn get(files: &Files, name: &str) -> String {
    files.text(&format!("{LPM}/{name}"))
}

fn put(files: &Files, name: &str, value: &str) -> Result<()> {
    files
        .put(&format!("{LPM}/{name}"), value)
        .map_err(|_| format!("deep sleep: {name}={value} refused"))
}

fn ready(files: &Files) -> bool {
    get(files, "status").lines().any(|l| l == "ready=1")
}

pub fn run(files: &Files, job: &str) -> Result<()> {
    match job {
        "boot" => boot(files, Duration::from_secs(1)),
        "on" => on(files, std::env::var_os("A22X_USB_OFF").is_some()),
        "off" => {
            off(files);
            Ok(())
        }
        "status" => {
            for name in STATUS {
                println!("{name}: {}", get(files, name).replace('\n', " "));
            }
            Ok(())
        }
        _ => Err(crate::USAGE.into()),
    }
}

fn boot(files: &Files, settle: Duration) -> Result<()> {
    if ready(files) {
        return Ok(());
    }
    // The firmware is prepared while the CPUs run at fixed clocks.
    let governors: Vec<_> = files
        .list(POLICIES)
        .into_iter()
        .filter(|p| p[POLICIES.len()..].starts_with("/policy"))
        .map(|p| format!("{p}/scaling_governor"))
        .map(|p| (files.text(&p), p))
        .collect();
    for (_, path) in &governors {
        let _ = files.put(path, "powersave");
    }
    std::thread::sleep(settle);
    let prepared = [
        ("initialize", "1"),
        ("wake_irqs", "1"),
        ("resources", "1"),
        ("fixed_voltage", "1"),
        ("prepare", "0x6360"),
    ]
    .into_iter()
    .try_for_each(|(name, value)| put(files, name, value));
    for (old, path) in &governors {
        let _ = files.put(path, old);
    }
    prepared?;
    if !ready(files) {
        return Err("deep sleep: the firmware is not ready".into());
    }
    // Clocks that nothing on this board uses; their registers are reachable
    // while the screen is on.
    if let Err(e) = put(files, "boot_peripherals_gated", "1") {
        eprintln!("a22x-system: {e}");
    }
    Ok(())
}

/// Wi-Fi is switched on (IFF_UP), with or without a network.
fn wifi_on(files: &Files) -> bool {
    WIFI_LINKS.iter().any(|link| {
        let flags = files.text(link);
        u32::from_str_radix(flags.trim_start_matches("0x"), 16).is_ok_and(|f| f & 1 != 0)
    })
}

/// Leaves the chip with the driver for this sleep.
pub fn keep_wifi(files: &Files) {
    if files.exists(WIFI) {
        let _ = files.put(WIFI, "N");
    }
}

/// Every step is tried, whatever happened to the one before.
pub fn off(files: &Files) {
    for name in [
        "s2idle_enabled",
        "ufs_source_sleep_gate",
        "boot_ufs_gated",
        "power_policy",
    ] {
        if let Err(e) = put(files, name, "0") {
            eprintln!("a22x-system: {e}");
        }
    }
    for (path, value) in [(USB, "enabled"), (WIFI, "N")] {
        if files.exists(path) {
            let _ = files.put(path, value);
        }
    }
}

pub fn on(files: &Files, usb_off: bool) -> Result<()> {
    if !ready(files) {
        return Err("deep sleep: the firmware is not prepared".into());
    }
    for name in ["s2idle_enabled", "ufs_source_sleep_gate", "boot_ufs_gated"] {
        let _ = put(files, name, "0");
    }
    let gated = get(files, "boot_peripherals_gated") == "1";
    let steps = [
        ("boot_peripherals_gated", "1"),
        ("ufs_request_cleanup", "1"),
        ("boot_ufs_gated", "1"),
        ("ufs_source_sleep_gate", "1"),
        ("power_policy", "15"),
        ("s2idle_enabled", "1"),
    ];
    if let Err(e) = steps
        .into_iter()
        .skip(usize::from(gated))
        .try_for_each(|(name, value)| put(files, name, value))
    {
        off(files);
        return Err(e);
    }
    // Without a computer on the cable the USB controller need not wake the
    // phone; with wakeup on, its clocks stay on.
    let computer = files
        .list("/sys/class/udc")
        .iter()
        .any(|udc| files.text(&format!("{udc}/state")) == "configured");
    if usb_off || !computer {
        let _ = files.put(USB, "disabled");
    }
    // The driver lets the last scan end and hands the chip to its firmware.
    // Otherwise a request of the chip nobody can answer takes the SoC out of
    // its sleep thousands of times. Being connected says nothing about that:
    // each sleep drops the network, and the next one comes while it scans.
    if wifi_on(files) && files.exists(WIFI) {
        let _ = files.put(WIFI, "Y");
    }
    Ok(())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::files::testing::Tree;

    const GOVERNOR: &str = "/sys/devices/system/cpu/cpufreq/policy0/scaling_governor";

    pub fn phone(ready: bool) -> Tree {
        let tree = Tree::new();
        for name in [
            "initialize",
            "wake_irqs",
            "resources",
            "fixed_voltage",
            "prepare",
            "s2idle_enabled",
            "boot_peripherals_gated",
            "boot_ufs_gated",
            "ufs_request_cleanup",
            "ufs_source_sleep_gate",
            "power_policy",
        ] {
            tree.add(&format!("{LPM}/{name}"), "0\n");
        }
        let status = format!("mode=guarded-bringup\nready={}\nx=1\n", u8::from(ready));
        tree.add(&format!("{LPM}/status"), status);
        tree.add(GOVERNOR, "schedutil\n");
        tree.add(USB, "enabled\n");
        tree.add(WIFI, "N\n");
        tree.add("/sys/class/net/wlan0/operstate", "up\n");
        tree.add(WIFI_LINKS[0], "0x1003\n");
        tree.add("/sys/class/udc/musb/state", "not attached\n");
        tree
    }

    fn refuse(files: &Files, name: &str) {
        let path = files.path(&format!("{LPM}/{name}"));
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
    }

    fn values(files: &Files) -> Vec<String> {
        STATUS[1..].iter().map(|name| get(files, name)).collect()
    }

    #[test]
    fn sleep_and_wake() {
        let tree = phone(true);
        let files = tree.files();
        on(&files, false).unwrap();
        assert_eq!(values(&files), ["1", "1", "1", "1", "1", "15"]);
        assert_eq!(
            (files.text(USB), files.text(WIFI)),
            ("disabled".into(), "Y".into())
        );
        off(&files);
        assert_eq!(values(&files), ["0", "1", "0", "1", "0", "0"]);
        assert_eq!(
            (files.text(USB), files.text(WIFI)),
            ("enabled".into(), "N".into())
        );
    }

    #[test]
    fn a_computer_on_the_cable_may_wake_the_phone() {
        let tree = phone(true);
        tree.add("/sys/class/udc/musb/state", "configured\n");
        tree.add("/sys/class/net/wlan0/operstate", "down\n");
        tree.add(WIFI_LINKS[0], "0x1002\n");
        let files = tree.files();
        on(&files, false).unwrap();
        assert_eq!(
            (files.text(USB), files.text(WIFI)),
            ("enabled".into(), "N".into())
        );
        on(&files, true).unwrap();
        assert_eq!(files.text(USB), "disabled");
    }

    /// The night of 24 December: 22 of 31 sleeps began during a scan, and
    /// none of them was deep.
    #[test]
    fn wifi_is_handed_over_whenever_it_is_on() {
        for (state, station, hotspot, handed) in [
            ("up", "0x1003", "0x1002", "Y"),
            ("down", "0x1003", "0x1002", "Y"),
            ("dormant", "0x1003", "0x1002", "Y"),
            ("down", "0x1002", "0x1003", "Y"),
            ("down", "0x1002", "0x1002", "N"),
            ("", "", "", "N"),
        ] {
            let tree = phone(true);
            tree.add("/sys/class/net/wlan0/operstate", format!("{state}\n"));
            tree.add(WIFI_LINKS[0], format!("{station}\n"));
            tree.add(WIFI_LINKS[1], format!("{hotspot}\n"));
            let files = tree.files();
            on(&files, false).unwrap();
            assert_eq!(files.text(WIFI), handed, "{state} {station} {hotspot}");
            off(&files);
            assert_eq!(files.text(WIFI), "N");
        }
    }

    #[test]
    fn any_refused_step_is_put_back() {
        for name in [
            "boot_peripherals_gated",
            "ufs_request_cleanup",
            "boot_ufs_gated",
            "ufs_source_sleep_gate",
            "power_policy",
            "s2idle_enabled",
        ] {
            let tree = phone(true);
            let files = tree.files();
            refuse(&files, name);
            let error = on(&files, false).unwrap_err();
            assert!(error.contains(name), "{error}");
            for left in ["s2idle_enabled", "boot_ufs_gated", "power_policy"] {
                assert!(matches!(&*get(&files, left), "" | "0"), "{name}: {left}");
            }
            assert_eq!(
                (files.text(USB), files.text(WIFI)),
                ("enabled".into(), "N".into())
            );
        }
        let tree = phone(false);
        assert!(on(&tree.files(), false).is_err());
        assert_eq!(values(&tree.files()), ["0"; 6]);
    }

    #[test]
    fn preparation_runs_once_and_always_restores_the_clocks() {
        let tree = phone(true);
        let files = tree.files();
        boot(&files, Duration::ZERO).unwrap();
        assert_eq!(get(&files, "prepare"), "0");

        let tree = phone(false);
        let files = tree.files();
        assert!(boot(&files, Duration::ZERO).is_err());
        assert_eq!(get(&files, "prepare"), "0x6360");
        assert_eq!(get(&files, "boot_peripherals_gated"), "0");
        assert_eq!(files.text(GOVERNOR), "schedutil");

        let tree = phone(false);
        let files = tree.files();
        refuse(&files, "wake_irqs");
        assert!(
            boot(&files, Duration::ZERO)
                .unwrap_err()
                .contains("wake_irqs")
        );
        assert_eq!(get(&files, "initialize"), "1");
        assert_eq!(get(&files, "resources"), "0");
        assert_eq!(files.text(GOVERNOR), "schedutil");
    }
}
