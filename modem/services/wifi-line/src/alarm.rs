// SPDX-License-Identifier: GPL-2.0-or-later
//! One alarm which wakes a sleeping phone.
use crate::SECOND;
use std::{
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
};

pub struct Alarm(OwnedFd);

impl Alarm {
    /// Needs CAP_WAKE_ALARM.
    pub fn open() -> io::Result<Self> {
        Self::on(libc::CLOCK_BOOTTIME_ALARM)
    }

    fn on(clock: libc::clockid_t) -> io::Result<Self> {
        // SAFETY: a plain system call. The descriptor has one owner.
        unsafe {
            let fd = libc::timerfd_create(clock, libc::TFD_NONBLOCK | libc::TFD_CLOEXEC);
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(OwnedFd::from_raw_fd(fd)))
        }
    }

    /// Absolute, CLOCK_BOOTTIME. None takes it back, also one which has rung.
    pub fn set(&self, at: Option<u64>) -> io::Result<()> {
        let at = at.unwrap_or(0);
        let zero = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let spec = libc::itimerspec {
            it_interval: zero,
            it_value: libc::timespec {
                tv_sec: (at / SECOND) as _,
                tv_nsec: (at % SECOND) as _,
            },
        };
        let flags = libc::TFD_TIMER_ABSTIME;
        // SAFETY: the value lives until the call returns.
        let done = unsafe {
            libc::timerfd_settime(self.0.as_raw_fd(), flags, &spec, std::ptr::null_mut())
        };
        match done {
            0 => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    }
}

impl AsRawFd for Alarm {
    /// Readable once it has rung.
    fn as_raw_fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rings(alarm: &Alarm, wait_ms: i32) -> bool {
        let mut fd = libc::pollfd {
            fd: alarm.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid element.
        unsafe { libc::poll(&mut fd, 1, wait_ms) == 1 }
    }

    #[test]
    fn it_rings_at_its_time_and_until_it_is_set_again() {
        // Without the right to wake the machine of the test.
        let alarm = Alarm::on(libc::CLOCK_BOOTTIME).unwrap();
        assert!(!rings(&alarm, 0));
        alarm.set(Some(1)).unwrap();
        assert!(rings(&alarm, 1000) && rings(&alarm, 0));
        alarm.set(None).unwrap();
        assert!(!rings(&alarm, 10));
        alarm.set(Some(u64::MAX / 4)).unwrap();
        assert!(!rings(&alarm, 10));
    }
}
