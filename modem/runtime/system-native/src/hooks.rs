// SPDX-License-Identifier: GPL-2.0-or-later
//! t2-powerd's hooks around a sleep: deep sleep on and off, and one line each
//! in the sleep log with the fuel gauge's counter.
use crate::{Result, files::Files, registers, sleep};
use std::fs::OpenOptions;
use std::io::Write;
use std::time::{SystemTime, UNIX_EPOCH};

const BATTERY: &str = "/sys/class/power_supply/battery";
const LOG: &str = "/var/log/a22x-sleep.log";
const REPORTS: &str = "/sys/kernel/debug/a22x_sms/reports";
/// A test asks for a sleep that the computer on the cable does not end.
const USB_OFF: &str = "/run/a22x-usb-off";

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

pub fn before_sleep(files: &Files) -> Result<()> {
    let battery = battery(files);
    let deep = match sleep::on(files, files.exists(USB_OFF)) {
        Ok(()) => "deep",
        Err(e) => {
            eprintln!("a22x-system: {e}");
            "ordinary"
        }
    };
    log(files, &format!("sleep {} {battery} {deep}", stamp()))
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
            "wake {stamp} {battery} {class} {sources} | {spm}\n  {} | {}",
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
    fn a_wake_is_measured_before_the_controls_are_restored() {
        let tree = phone(true);
        tree.add(REPORTS, "other 1\ndpm rx=896 bad=0\nxdpm\n");
        let files = tree.files();
        sleep::on(&files, false).unwrap();
        let read = |set: &str| {
            assert_eq!(files.text(sleep::USB), "disabled");
            match set {
                "spm" => "pwr=0x1\nlast sleep 54.5 s, 26 MHz off 0.00 %\n".into(),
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
            "wake 4834353 4273750 Not charging other irq133:x | last sleep 54.5 s, 26 MHz off 0.00 %\n  dpm rx=896 bad=0 | ao-dl 400=000104ff"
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
                "wake 4834353 4273750 Not charging -  | \n   |"
            );
        }
    }
}
