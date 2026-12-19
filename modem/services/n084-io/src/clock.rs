// SPDX-License-Identifier: GPL-2.0-or-later
use crate::Error;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Clock {
    /// MM admission and timeouts, including suspend.
    pub boot_ns: u64,
    /// Compare to event timestamps only after converting to low u32 ms.
    pub monotonic_ns: u64,
    /// Wall time for user-visible timestamps, never for a timeout.
    pub realtime_ns: u64,
}

fn sample(id: libc::clockid_t) -> Result<u64, Error> {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: the target timespec is a valid, writable stack allocation.
    if unsafe { libc::clock_gettime(id, &mut time) } != 0 {
        return Err(Error::Aborted);
    }
    nanoseconds(time)
}

fn nanoseconds(time: libc::timespec) -> Result<u64, Error> {
    if !(0..1_000_000_000).contains(&time.tv_nsec) {
        return Err(Error::Protocol);
    }
    u64::try_from(time.tv_sec)
        .ok()
        .and_then(|seconds| seconds.checked_mul(1_000_000_000))
        .and_then(|ns| ns.checked_add(time.tv_nsec as u64))
        .ok_or(Error::Protocol)
}

fn collect(mut read: impl FnMut(libc::clockid_t) -> Result<u64, Error>) -> Result<Clock, Error> {
    // With no suspend offset, sampling BOOTTIME first would put the later
    // MONOTONIC reading ahead of the admission timestamp.
    let monotonic_ns = read(libc::CLOCK_MONOTONIC)?;
    let boot_ns = read(libc::CLOCK_BOOTTIME)?;
    if boot_ns < monotonic_ns {
        return Err(Error::Protocol);
    }
    Ok(Clock {
        boot_ns,
        monotonic_ns,
        realtime_ns: read(libc::CLOCK_REALTIME)?,
    })
}

/// Read MONOTONIC before BOOTTIME. Their difference includes elapsed time
/// between the reads, including any intervening suspend.
pub fn clock() -> Result<Clock, Error> {
    collect(sample)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic(mono: u64, boot: u64) -> Result<Clock, Error> {
        let mut ticks = [
            (libc::CLOCK_MONOTONIC, mono),
            (libc::CLOCK_BOOTTIME, boot),
            (libc::CLOCK_REALTIME, 17),
        ]
        .into_iter();
        collect(|id| {
            let (expected, value) = ticks.next().unwrap();
            assert_eq!(id, expected);
            Ok(value)
        })
    }

    #[test]
    fn no_suspend_keeps_the_later_admission_time() {
        for (mono, boot) in [(0, 0), (999_999_999, 1_000_000_001), (u64::MAX, u64::MAX)] {
            let t = synthetic(mono, boot).unwrap();
            assert_eq!((t.monotonic_ns, t.boot_ns, t.realtime_ns), (mono, boot, 17));
        }
        assert_eq!(synthetic(100, 99), Err(Error::Protocol));
    }

    #[test]
    fn suspend_between_reads_remains_visible_to_deadlines() {
        let mono = 10_000_000_000;
        let sleep = 5_000_000_000;
        let deadline = mono + sleep;
        for delta in [sleep - 1, sleep, sleep + 1] {
            let t = synthetic(mono, mono + delta).unwrap();
            assert_eq!(t.boot_ns - t.monotonic_ns, delta);
            assert_eq!(t.boot_ns >= deadline, delta >= sleep);
        }
    }

    #[test]
    fn timespec_conversion_rejects_invalid_fields_and_overflow() {
        let ns = |tv_sec, tv_nsec| nanoseconds(libc::timespec { tv_sec, tv_nsec });
        let sec = (u64::MAX / 1_000_000_000) as libc::time_t;
        let rem = (u64::MAX % 1_000_000_000) as libc::c_long;
        assert_eq!(ns(sec, rem), Ok(u64::MAX));
        for (s, n) in [
            (-1, 0),
            (0, -1),
            (0, 1_000_000_000),
            (sec, rem + 1),
            (sec + 1, 0),
        ] {
            assert_eq!(ns(s, n), Err(Error::Protocol));
        }
    }
}
