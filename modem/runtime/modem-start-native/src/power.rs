// SPDX-License-Identifier: GPL-2.0-or-later
//! The timing-sensitive pair (restore, edge record, unpark) runs in this
//! program: `pair` is a line-by-line port of the qualified C helper, so no
//! shared object is loaded and the starter can be static (W10).
use super::{Error, Result, ensure, files};
use a22x_boot_state_native::observation;
use std::os::fd::AsRawFd;
use std::time::Duration;

const PARKED: &str = "/sys/bus/platform/devices/10209000.modem/parked";
const STATE: &str = "/sys/bus/platform/devices/10209000.modem/status";
const SAVED: &str = "/sys/kernel/debug/a22x_mt6315_restore/status";
const CONTROL: &str = "/sys/kernel/debug/a22x_mt6315_restore/control";
const EDGE: &str = "/sys/kernel/debug/a22x_mt6315_restore/c18_edge";
const POST: &str = "/sys/kernel/debug/a22x_ccci_memory_prep/post_power";

const PARK_LIMIT: Duration = Duration::from_secs(25);
const PARK_PERIOD: Duration = Duration::from_millis(50);

pub(super) fn parked() -> Result<bool> {
    match files::read(PARKED, 16)?.as_slice() {
        b"0" | b"0\n" => Ok(false),
        b"1" | b"1\n" => Ok(true),
        _ => Err(Error::Unknown),
    }
}
pub(super) fn off() -> Result<bool> {
    observation::power(&files::read(STATE, 16384)?, false)
}

use crate::pair::{self, Pair};

fn deadline() -> Result<u64> {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: time is a valid, exclusive output timespec.
    ensure(unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) } == 0)?;
    ensure((0..1_000_000_000).contains(&time.tv_nsec))?;
    u64::try_from(time.tv_sec)
        .ok()
        .and_then(|s| s.checked_add(5))
        .and_then(|s| s.checked_mul(1_000_000_000))
        .and_then(|s| s.checked_add(time.tv_nsec as u64))
        .ok_or(Error::Clock)
}

struct Priority {
    cpus: libc::cpu_set_t,
    changed: bool,
    fifo: bool,
}
impl Priority {
    fn begin() -> Result<Self> {
        // SAFETY: cpu_set_t is a plain bitset. All affinity buffers have
        // exactly libc's size. 0 refers to the current thread only.
        unsafe {
            let mut original: libc::cpu_set_t = std::mem::zeroed();
            let size = std::mem::size_of::<libc::cpu_set_t>();
            // musl's sched_getscheduler() is a stub too: ask the kernel.
            ensure(libc::syscall(libc::SYS_sched_getscheduler, 0) == libc::SCHED_OTHER as libc::c_long)?;
            ensure(libc::sched_getaffinity(0, size, &mut original) == 0)?;
            let index = (0..libc::CPU_SETSIZE as usize)
                .rev()
                .find(|&i| libc::CPU_ISSET(i, &original))
                .ok_or(Error::Unknown)?;
            let mut one: libc::cpu_set_t = std::mem::zeroed();
            libc::CPU_SET(index, &mut one);
            let changed = libc::sched_setaffinity(0, size, &one) == 0;
            let fifo = changed
                && set_scheduler(0, libc::SCHED_FIFO, 60);
            Ok(Self {
                cpus: original,
                changed,
                fifo,
            })
        }
    }
    fn finish(self) -> Result<()> {
        // SAFETY: return to the original scheduler and CPU set. Both
        // restorations are attempted, once, even if the first fails.
        unsafe {
            let normal = !self.fifo
                || set_scheduler(0, libc::SCHED_OTHER, 0);
            let restored = !self.changed
                || libc::sched_setaffinity(0, std::mem::size_of_val(&self.cpus), &self.cpus) == 0;
            ensure(normal && restored)
        }
    }
}

#[derive(Default, Debug, PartialEq, Eq)]
pub(super) enum Rails {
    #[default]
    Initial,
    Off,
    Transition,
    On,
    Parking,
}

/// Code 5 is the helper's explicit "restored but not unparked" result.
/// Never submit another unpark if the helper might already have issued it.
fn checked_outcome(code: i32, pair: &Pair) -> Result<bool> {
    ensure(
        pair.outcome == code
            && pair.edge_len <= pair.edge.len() as u64
            && pair.restore_attempted == 1
            && pair.restore_count == 10
            && pair.restore_errno == 0
            && pair.unpark_errno == 0,
    )?;
    match code {
        8 if pair.unpark_attempted == 1 && pair.unpark_count == 2 => Ok(false),
        // The helper initializes both count fields to -1. It records
        // unpark_begin *before* checking the gap, even if it skips the write.
        5 if pair.unpark_attempted == 0 && pair.unpark_count == -1 => Ok(true),
        _ => Err(Error::Power),
    }
}

impl Rails {
    pub(super) fn park(&mut self) -> Result<()> {
        match self {
            Self::Parking => return Err(Error::Unknown),
            Self::Off => return ensure(off()?),
            _ => {}
        }
        // The kernel keeps every power domain of the boot loader on until all
        // drivers that share the controller have started, Wi-Fi as the last
        // about 9 s after power on. Until then the driver answers EIO and has
        // already restored the domain. Nothing else is accepted as a reason.
        files::wait(PARK_LIMIT, PARK_PERIOD, || {
            let fd = files::open(PARKED, true)?;
            *self = Self::Parking;
            if files::send_unless_io(fd, b"1\n")? {
                return Ok(true);
            }
            ensure(!parked()?)?;
            *self = Self::Initial;
            Ok(false)
        })?;
        ensure(off()?)?;
        *self = Self::Off;
        Ok(())
    }

    pub(super) fn restore(&mut self) -> Result<()> {
        ensure(*self == Self::Off)?;
        let values = observation::saved(&files::read(SAVED, 32768)?)?;
        let control = files::open(CONTROL, true)?;
        let edge = files::open(EDGE, false)?;
        let unpark = files::open(PARKED, true)?;
        let mut output = Pair::zeroed();
        let priority = Priority::begin()?;
        let code = deadline().map(|limit| {
            *self = Self::Transition;
            // Three live descriptors, none released before the pair returns.
            pair::run(
                &mut pair::Real,
                control.as_raw_fd(),
                edge.as_raw_fd(),
                unpark.as_raw_fd(),
                &values,
                limit,
                &mut output,
            )
        });
        priority.finish()?;
        let late = checked_outcome(code?, &output)?;
        drop((control, edge, unpark));
        if late {
            files::send_once(files::open(PARKED, true)?, b"0\n")?;
        }
        ensure(observation::power(&files::read(STATE, 16384)?, true)?)?;
        *self = Self::On;
        files::phase(
            &files::read(POST, 65536)?,
            b"post_power_result=0 post_sram_mismatches=0",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn original_abi() {
        assert_eq!(std::mem::size_of::<Pair>(), 8296);
        assert_eq!(std::mem::offset_of!(Pair, restore_count), 24);
        assert_eq!(std::mem::offset_of!(Pair, flight0_end), 72);
        assert_eq!(std::mem::offset_of!(Pair, edge), 104);
    }
    #[test]
    fn a_late_result_cannot_repeat_an_unpark() {
        // SAFETY: Pair consists solely of integer fields.
        let mut p: Pair = unsafe { std::mem::zeroed() };
        assert!(checked_outcome(5, &p).is_err());
        p.outcome = 5;
        p.restore_count = 10;
        p.restore_attempted = 1;
        p.unpark_begin = 9_000_000;
        assert!(checked_outcome(5, &p).is_err());
        p.unpark_count = -1;
        assert!(checked_outcome(5, &p).unwrap());
        p.unpark_attempted = 1;
        assert!(checked_outcome(5, &p).is_err());
        p.outcome = 8;
        assert!(checked_outcome(8, &p).is_err());
        p.unpark_count = 2;
        assert!(!checked_outcome(8, &p).unwrap());
        p.restore_count = 9;
        assert!(checked_outcome(8, &p).is_err());
        p.restore_count = 10;
        for v in -1..=12 {
            if v != 8 {
                assert!(checked_outcome(v, &p).is_err());
            }
        }
        p.unpark_errno = 4;
        assert!(checked_outcome(8, &p).is_err());
    }
}

/// The kernel writer has 20 ms to settle each batch of modem events. When
/// the boot load delays it past that, it forgets the state of both SIMs until
/// the modem reports a card again, which normally never happens. This is an
/// improvement only: the modem also starts without it.
pub(super) fn prefer_writer() {
    const NAME: &[u8] = b"a22x-modem\n";
    let found = (0..20).find_map(|_| {
        let pid = std::fs::read_dir("/proc").ok()?.flatten().find_map(|e| {
            let pid: libc::pid_t = e.file_name().to_str()?.parse().ok()?;
            let read = |name: &str| std::fs::read(format!("/proc/{pid}/{name}")).ok();
            // Kernel threads have an empty command line.
            (read("comm")? == NAME && read("cmdline")?.is_empty()).then_some(pid)
        });
        if pid.is_none() {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        pid
    });
    let set = found.is_some_and(|pid| {
        set_scheduler(pid, libc::SCHED_FIFO, 10)
    });
    eprintln!(
        "a22x-modem: writer priority {}",
        if set { "set" } else { "unchanged" }
    );
}

/// The kernel call itself: musl's sched_setscheduler() is a stub that
/// always fails, and its sched_param has more fields than glibc's (W10).
fn set_scheduler(pid: libc::pid_t, policy: libc::c_int, priority: libc::c_int) -> bool {
    // SAFETY: an all-zero sched_param is valid on both C libraries.
    let mut param: libc::sched_param = unsafe { std::mem::zeroed() };
    param.sched_priority = priority;
    // SAFETY: the parameter lives across the call; the kernel only reads it.
    unsafe {
        libc::syscall(
            libc::SYS_sched_setscheduler,
            pid,
            policy,
            &param as *const libc::sched_param,
        ) == 0
    }
}

