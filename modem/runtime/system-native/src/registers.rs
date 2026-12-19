// SPDX-License-Identifier: GPL-2.0-or-later
//! Registers of the SoC through /dev/mem: the bootloader's restart marker and
//! read-only looks at the sleep and modem data path hardware.
use crate::Result;
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const PAGE: usize = 4096;

struct Window {
    base: *mut libc::c_void,
    writable: bool,
}

impl Window {
    fn open(address: i64, writable: bool) -> Result<Self> {
        let failed = |what: &str| format!("{what}: {}", std::io::Error::last_os_error());
        let file: File = OpenOptions::new()
            .read(true)
            .write(writable)
            .custom_flags(libc::O_SYNC)
            .open("/dev/mem")
            .map_err(|e| format!("/dev/mem: {e}"))?;
        let access = libc::PROT_READ | if writable { libc::PROT_WRITE } else { 0 };
        // SAFETY: a new shared mapping of one page at an address chosen by
        // the kernel; the result is checked before use.
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                PAGE,
                access,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                address as libc::off_t,
            )
        };
        if base == libc::MAP_FAILED {
            return Err(failed("register mapping"));
        }
        Ok(Self { base, writable })
    }

    fn cell(&self, offset: usize) -> *mut u32 {
        assert!(offset.is_multiple_of(4) && offset < PAGE);
        self.base.cast::<u32>().wrapping_add(offset / 4)
    }

    fn read(&self, offset: usize) -> u32 {
        // SAFETY: an aligned word inside the live mapping.
        unsafe { self.cell(offset).read_volatile() }
    }

    fn write(&self, offset: usize, value: u32) {
        assert!(self.writable);
        // SAFETY: an aligned word inside the live writable mapping.
        unsafe { self.cell(offset).write_volatile(value) }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: exactly the mapping made in open; nothing borrows it.
        unsafe { libc::munmap(self.base, PAGE) };
    }
}

const SRAM: i64 = 0x11d000;
const MAGIC: (usize, u32) = (0x534, 0x1234_5678);
const REASON: usize = 0x538;

/// The two words in their order of writing, or nothing to write.
fn marker_words(job: &str, queued: impl Fn(&[&str]) -> bool) -> Result<Option<[(usize, u32); 2]>> {
    let reason = match job {
        "normal" => 0x1234_5670,
        "download" => 0x1234_5671,
        "recovery" => 0x1234_5674,
        // A real power-off must keep the charger behaviour, so the markers
        // of the start go. A restart needs them.
        "leave" if !queued(&["poweroff.target", "halt.target"]) => return Ok(None),
        "clear" | "leave" => return Ok(Some([(MAGIC.0, 0), (REASON, 0)])),
        _ => return Err(crate::USAGE.into()),
    };
    Ok(Some([MAGIC, (REASON, reason)]))
}

pub fn marker(job: &str, queued: impl Fn(&[&str]) -> bool) -> Result<()> {
    if let Some(words) = marker_words(job, queued)? {
        let sram = Window::open(SRAM, true)?;
        for (offset, value) in words {
            sram.write(offset, value);
        }
    }
    Ok(())
}

const SPM: i64 = 0x1000_6000;
const SPM_NAMES: [(&str, usize); 18] = [
    ("pwr", 0x16c),
    ("src0", 0x114),
    ("src1", 0x118),
    ("src2", 0x11c),
    ("src3", 0x168),
    ("src4", 0x12c),
    ("vtcxo_ev", 0x17c),
    ("infra_ev", 0x180),
    ("vrf18_ev", 0x184),
    ("apsrc_ev", 0x188),
    ("ddren_ev", 0x18c),
    ("bk_flag0", 0x62c),
    ("bk_wake", 0x634),
    ("bk_26m_off", 0x638),
    ("bk_misc", 0x63c),
    ("bk_timer", 0x640),
    ("debug0", 0x84c),
    ("debug1", 0x850),
];

const DPMAIF_ALWAYS_ON: i64 = 0x1001_4000;
const DPMAIF_POWERED: i64 = 0x1022_d000;

fn spm(read: impl Fn(usize) -> u32) -> String {
    let words: Vec<_> = SPM_NAMES.iter().map(|&(n, o)| (n, read(o))).collect();
    let value = |name| words.iter().find(|(n, _)| *n == name).map_or(0, |w| w.1);
    let mut out = words
        .iter()
        .map(|(n, v)| format!("{n}={v:#x}"))
        .collect::<Vec<_>>()
        .join(" ");
    let timer = f64::from(value("bk_timer"));
    if timer > 0.0 {
        out += &format!(
            "\nlast sleep {:.1} s, 26 MHz off {:.2} %",
            timer / 32768.0,
            100.0 * f64::from(value("bk_26m_off")) / timer
        );
    }
    out
}

/// How often the modem asks for the crystal, the buses and the memory.
fn requests(read: impl Fn() -> u32, time: Duration, step: Duration) -> String {
    let mut seen = BTreeMap::<u32, u32>::new();
    let start = Instant::now();
    while start.elapsed() < time {
        *seen.entry(read() & 0x77).or_default() += 1;
        std::thread::sleep(step);
    }
    let all = f64::from(seen.values().sum::<u32>());
    let rows: Vec<_> = seen
        .iter()
        .map(|(k, n)| format!("{k:#04x}={:.1}%", 100.0 * f64::from(*n) / all))
        .collect();
    format!(
        "modem requests over {} s: {}",
        time.as_secs(),
        rows.join(" ")
    )
}

fn dpm(on: impl Fn(usize) -> u32, powered: impl Fn(usize) -> u32) -> String {
    let row = |name: &str, read: &dyn Fn(usize) -> u32, offsets: &[usize]| {
        offsets.iter().fold(name.to_owned(), |line, &o| {
            format!("{line} {o:03x}={:08x}", read(o))
        })
    };
    let step = |from: usize, to: usize| (from..to).step_by(4).collect::<Vec<_>>();
    [
        row("ao-ul", &on, &step(0x00, 0x60)),
        row("ao-irq", &on, &step(0x80, 0xa0)),
        row("ao-dl", &on, &step(0x400, 0x434)),
        row(
            "pd-ul",
            &powered,
            &[step(0x80, 0xa4), step(0xa8, 0xc0)].concat(),
        ),
        row(
            "pd-dl",
            &powered,
            &[
                0x100, 0x104, 0x10c, 0x120, 0x124, 0x12c, 0x134, 0x1b0, 0x1b4,
            ],
        ),
        row("pd-ms", &powered, &[0x400, 0x450, 0x460, 0x468, 0x46c]),
    ]
    .join("\n")
}

pub fn print(set: &str) -> Result<()> {
    let text = match set {
        "spm" => {
            let w = Window::open(SPM, false)?;
            spm(|o| w.read(o))
        }
        "modem" => {
            let w = Window::open(SPM, false)?;
            requests(
                || w.read(0x114),
                Duration::from_secs(10),
                Duration::from_millis(5),
            )
        }
        "dpm" => {
            let on = Window::open(DPMAIF_ALWAYS_ON, false)?;
            let powered = Window::open(DPMAIF_POWERED, false)?;
            dpm(|o| on.read(o), |o| powered.read(o))
        }
        _ => return Err(crate::USAGE.into()),
    };
    println!("{text}");
    Ok(())
}

/// Read in a child: a register that cannot be reached must not take the
/// other reading or the restoring of the sleep controls down with it.
pub fn apart(set: &str) -> String {
    Command::new("/proc/self/exe")
        .args(["registers", set])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim_end().to_owned())
        .unwrap_or_default()
}

/// A stopped service must not leave the sleep controls half restored.
pub fn ignore_signals() {
    for signal in [libc::SIGHUP, libc::SIGINT, libc::SIGTERM] {
        // SAFETY: SIG_IGN installs no handler code.
        unsafe { libc::signal(signal, libc::SIG_IGN) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_markers() {
        let never = |_: &[&str]| -> bool { panic!("no query") };
        for (job, reason) in [
            ("normal", 0x12345670),
            ("download", 0x12345671),
            ("recovery", 0x12345674),
        ] {
            assert_eq!(
                marker_words(job, never),
                Ok(Some([(0x534, 0x12345678), (0x538, reason)]))
            );
        }
        let cleared = Ok(Some([(0x534, 0), (0x538, 0)]));
        assert_eq!(marker_words("clear", never), cleared);
        assert_eq!(marker_words("leave", |_| true), cleared);
        assert_eq!(marker_words("leave", |_| false), Ok(None));
        assert!(marker_words("", never).is_err());
    }

    #[test]
    fn sleep_record() {
        let text = spm(|o| match o {
            0x640 => 32768 * 2,
            0x638 => 32768,
            0x114 => 0x77,
            _ => 0,
        });
        assert!(text.starts_with("pwr=0x0 src0=0x77 src1=0x0 "));
        assert!(text.ends_with(" debug1=0x0\nlast sleep 2.0 s, 26 MHz off 50.00 %"));
        assert_eq!(spm(|_| 0).lines().count(), 1);
    }

    #[test]
    fn modem_requests_are_shares_of_the_samples() {
        let n = std::cell::Cell::new(0);
        let read = || {
            n.set(n.get() + 1);
            if n.get() % 2 == 0 { 0xff88 } else { 0x1 }
        };
        let text = requests(read, Duration::from_millis(20), Duration::ZERO);
        assert!(text.starts_with("modem requests over 0 s: 0x00="), "{text}");
        assert!(text.contains(" 0x01="));
        assert_eq!(text.matches('%').count(), 2);
    }

    #[test]
    fn data_path_rows() {
        let text = dpm(|o| o as u32, |o| 0x1000 + o as u32);
        let rows: Vec<_> = text.lines().collect();
        assert_eq!(rows.len(), 6);
        assert!(rows[0].starts_with("ao-ul 000=00000000 004=00000004 "));
        assert_eq!(rows[0].split(' ').count(), 25);
        assert!(rows[1].ends_with(" 09c=0000009c"));
        assert!(rows[2].starts_with("ao-dl 400=") && rows[2].ends_with(" 430=00000430"));
        assert!(
            rows[3].contains(" 0a0=000010a0 0a8=000010a8 ") && rows[3].ends_with("0bc=000010bc")
        );
        assert_eq!(rows[4].split(' ').count(), 10);
        assert!(rows[5].ends_with(" 46c=0000146c"));
    }
}
