// SPDX-License-Identifier: GPL-2.0-or-later
//! t2-powerd's hooks around a sleep: deep sleep on and off, and one line each
//! in the sleep log with the fuel gauge's counter.
use crate::{Result, files::Files, registers, sleep, wowlan};
use std::fs::OpenOptions;
use std::io::Write;
use std::time::{SystemTime, UNIX_EPOCH};

const BATTERY: &str = "/sys/class/power_supply/battery";
const LOG: &str = "/var/log/a22x-sleep.log";
const REPORTS: &str = "/sys/kernel/debug/a22x_sms/reports";
/// A test asks for a sleep that the computer on the cable does not end.
const USB_OFF: &str = "/run/a22x-usb-off";
/// Between the two hooks: failed suspends so far, and how many of the last
/// ones in a row failed at Wi-Fi.
const STATE: &str = "/run/a22x-sleep.state";
const IDLE: &str = "/sys/devices/platform/c55fce0.power-controller/s2idle_counters";
const STATS: &str = "/sys/power/suspend_stats";
/// So many times in a row Wi-Fi may refuse before one sleep goes without it.
const WIFI_TRIES: u32 = 3;

fn battery(files: &Files) -> String {
    ["charge_now", "voltage_now", "status"]
        .map(|name| files.text(&format!("{BATTERY}/{name}")))
        .join(" ")
}

/// Seconds with two decimals, the width the log has always had.
fn stamp() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format!("{}.{:02}", now.as_secs(), now.subsec_millis() / 10)
}

fn log(files: &Files, line: &str) -> Result<()> {
    OpenOptions::new()
        .append(true)
        .create(true)
        .open(files.path(LOG))
        .and_then(|mut f| f.write_all(format!("{line}\n").as_bytes()))
        .map_err(|e| format!("sleep log: {e}"))
}

fn state(files: &Files) -> (u32, u32) {
    let text = files.text(STATE);
    let mut words = text.split(' ').map(|w| w.parse().unwrap_or(0));
    (words.next().unwrap_or(0), words.next().unwrap_or(0))
}

fn failures(files: &Files) -> u32 {
    files.text(&format!("{STATS}/fail")).parse().unwrap_or(0)
}

fn keep(files: &Files, refusals: u32) {
    let text = format!("{} {refusals}\n", failures(files));
    if let Err(e) = std::fs::write(files.path(STATE), text) {
        eprintln!("a22x-system: {STATE}: {e}");
    }
}

pub fn before_sleep(files: &Files) -> Result<()> {
    let battery = battery(files);
    let mut refusals = state(files).1;
    let deep = match sleep::on(files, files.exists(USB_OFF)) {
        Ok(()) => "deep",
        Err(e) => {
            eprintln!("a22x-system: {e}");
            "ordinary"
        }
    };
    // A chip that will not be handed over makes the kernel give up the whole
    // sleep. A shallow one is better than none; the next one asks again.
    if refusals >= WIFI_TRIES {
        eprintln!(
            "a22x-system: Wi-Fi refused {refusals} sleeps, this one leaves it alone and is not deep"
        );
        sleep::keep_wifi(files);
        refusals = 0;
    }
    keep(files, refusals);
    let wifi = if wowlan::before_sleep(files) {
        " wifi"
    } else {
        ""
    };
    log(files, &format!("sleep {} {battery} {deep}{wifi}", stamp()))
}

/// How often the processors have come out of the deep idle state since the
/// start, and what woke the SoC last. A quiet sleep adds one per processor.
fn exits(files: &Files, spm: &str) -> String {
    let text = files.text(IDLE);
    let counts = text
        .split_whitespace()
        .filter_map(|w| w.strip_prefix("resumes="));
    let sum: u64 = counts.filter_map(|n| n.parse::<u64>().ok()).sum();
    let wake = spm.split_whitespace().find(|w| w.starts_with("bk_wake="));
    format!("{} idle_exits={sum}", wake.unwrap_or("bk_wake=?"))
}

pub fn after_sleep(files: &Files) -> Result<()> {
    registers::ignore_signals();
    wake(files, registers::apart, |key| std::env::var(key).ok())
}

/// Measure before the sleep controls are restored, restore before the log.
fn wake(
    files: &Files,
    read: impl Fn(&str) -> String,
    env: impl Fn(&str) -> Option<String>,
) -> Result<()> {
    let battery = battery(files);
    let stamp = stamp();
    let spm = read("spm");
    let dpm = read("dpm");
    let reports = files.text(REPORTS);
    sleep::off(files);
    let (failed, refusals) = state(files);
    let at_wifi = failures(files) > failed
        && files
            .text(&format!("{STATS}/last_failed_dev"))
            .ends_with(".wifi");
    if at_wifi {
        let error = files.text(&format!("{STATS}/last_failed_errno"));
        eprintln!(
            "a22x-system: no sleep, Wi-Fi did not hand over its chip (error {error}, {} in a row)",
            refusals + 1
        );
    }
    keep(files, if at_wifi { refusals + 1 } else { 0 });

    let exits = exits(files, &spm);
    let spm = spm.lines().last().unwrap_or_default();
    let downlink = dpm.lines().find(|l| l.starts_with("ao-dl"));
    let downlink: String = downlink.unwrap_or_default().chars().take(200).collect();
    let rows: Vec<_> = reports.lines().filter(|l| l.starts_with("dpm")).collect();
    // The environment never adds a field or a row.
    let class = env("T2_WAKE_CLASS").unwrap_or_default();
    let sources = env("T2_WAKE_SOURCES").unwrap_or_default();
    let plain = |s: &str| !s.contains(|c: char| c == '|' || c.is_control());
    let (class, sources) = if plain(&class) && plain(&sources) {
        (&*class, &*sources)
    } else {
        ("-", "")
    };
    log(
        files,
        &format!(
            "wake {stamp} {battery} {class} {sources} | {spm} | {exits}\n  {} | {}",
            rows.join("\n"),
            downlink
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::testing::Tree;

    fn phone(ready: bool) -> Tree {
        let tree = crate::sleep::tests::phone(ready);
        tree.add("/sys/class/power_supply/battery/charge_now", "4834353\n");
        tree.add("/sys/class/power_supply/battery/voltage_now", "4273750\n");
        tree.add("/sys/class/power_supply/battery/status", "Not charging\n");
        tree.add(LOG, "");
        tree
    }

    fn logged(files: &Files) -> String {
        let text = files.text(LOG);
        // "word 1797285106.67 rest": the time itself is not compared.
        let (word, rest) = text.split_once(' ').unwrap();
        let (time, rest) = rest.split_once(' ').unwrap();
        assert_eq!((time.len(), time.find('.')), (13, Some(10)));
        format!("{word} {rest}")
    }

    #[test]
    fn the_log_says_which_sleep_it_was() {
        for (ready, kind) in [(true, "deep"), (false, "ordinary")] {
            let tree = phone(ready);
            before_sleep(&tree.files()).unwrap();
            assert_eq!(
                logged(&tree.files()),
                format!("sleep 4834353 4273750 Not charging {kind}")
            );
        }
        let tree = phone(true);
        tree.add("/sys/class/udc/musb/state", "configured\n");
        tree.add(USB_OFF, "");
        before_sleep(&tree.files()).unwrap();
        assert_eq!(tree.files().text(sleep::USB), "disabled");
    }

    #[test]
    fn a_wifi_that_refuses_does_not_keep_the_phone_awake() {
        const WIFI: &str = "/sys/module/wlan_6833_axi/parameters/suspend_fw_own";
        let tree = phone(true);
        tree.add("/run/x", "");
        let files = tree.files();
        let round = |fail: u32, device: &str| {
            before_sleep(&files).unwrap();
            let handed = files.text(WIFI);
            tree.add(&format!("{STATS}/fail"), format!("{fail}\n"));
            tree.add(&format!("{STATS}/last_failed_dev"), format!("{device}\n"));
            wake(&files, |_| String::new(), |_| None).unwrap();
            handed
        };
        // Older failures, then three at Wi-Fi: the fourth sleep goes without.
        tree.add(&format!("{STATS}/fail"), "7\n");
        assert_eq!(round(8, "18000000.wifi"), "Y");
        assert_eq!(round(9, "18000000.wifi"), "Y");
        assert_eq!(round(10, "18000000.wifi"), "Y");
        assert_eq!(round(10, "18000000.wifi"), "N");
        // After it Wi-Fi is asked again.
        assert_eq!(round(11, "18000000.wifi"), "Y");
        // A sleep that worked, or another device, starts the count over.
        assert_eq!(round(11, "18000000.wifi"), "Y");
        assert_eq!(round(12, "18000000.wifi"), "Y");
        assert_eq!(round(13, "11200000.usb"), "Y");
        assert_eq!(round(14, "18000000.wifi"), "Y");
        assert_eq!(round(15, "18000000.wifi"), "Y");
        assert_eq!(round(15, "18000000.wifi"), "Y");
        assert_eq!(state(&files), (15, 0));
    }

    #[test]
    fn a_wake_is_measured_before_the_controls_are_restored() {
        let tree = phone(true);
        tree.add(REPORTS, "other 1\ndpm rx=896 bad=0\nxdpm\n");
        tree.add(
            IDLE,
            "cpu0 attempts=3 resumes=2 errors=1\ncpu7 attempts=9 resumes=40 errors=0\n",
        );
        let files = tree.files();
        sleep::on(&files, false).unwrap();
        let read = |set: &str| {
            assert_eq!(files.text(sleep::USB), "disabled");
            match set {
                "spm" => "pwr=0x1 bk_wake=0x60 bk_misc=0x0\nlast sleep 54.5 s, 26 MHz off 0.00 %\n"
                    .into(),
                _ => "ao-ul 000=1\nao-dl 400=000104ff\npd-ul\n".to_owned(),
            }
        };
        let env = |key: &str| {
            Some(
                if key == "T2_WAKE_CLASS" {
                    "other"
                } else {
                    "irq133:x"
                }
                .into(),
            )
        };
        wake(&files, read, env).unwrap();
        assert_eq!(files.text(sleep::USB), "enabled");
        assert_eq!(
            logged(&files),
            "wake 4834353 4273750 Not charging other irq133:x | last sleep 54.5 s, 26 MHz off 0.00 % | bk_wake=0x60 idle_exits=42\n  dpm rx=896 bad=0 | ao-dl 400=000104ff"
        );
    }

    #[test]
    fn failed_readings_and_odd_wake_sources_keep_the_rows() {
        for bad in ["a|b", "a\nb"] {
            let tree = phone(true);
            let files = tree.files();
            sleep::on(&files, false).unwrap();
            wake(&files, |_| String::new(), |_| Some(bad.into())).unwrap();
            assert_eq!(files.text(sleep::USB), "enabled");
            assert_eq!(
                logged(&files),
                "wake 4834353 4273750 Not charging -  |  | bk_wake=? idle_exits=0\n   |"
            );
        }
    }
}
