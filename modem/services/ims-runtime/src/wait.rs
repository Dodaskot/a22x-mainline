//! Optional shared wait for a standalone owner. The normal MM event loop
//! borrows poll_fds and deadline_ns and drives step itself.
use crate::{clock, Error};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::time::Duration;

pub const MAX_EXTERNAL: usize = 64;

fn timer(at: u64) -> Result<OwnedFd, Error> {
    // SAFETY: timerfd_create has no pointers. A successful descriptor is
    // newly allocated and moved immediately to one RAII owner.
    let fd = unsafe {
        libc::timerfd_create(libc::CLOCK_BOOTTIME, libc::TFD_CLOEXEC | libc::TFD_NONBLOCK)
    };
    if fd < 0 {
        return Err(Error::Aborted);
    }
    // SAFETY: checked fresh owned descriptor above.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let spec = libc::itimerspec {
        it_interval: libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        },
        it_value: libc::timespec {
            tv_sec: (at / 1_000_000_000)
                .try_into()
                .map_err(|_| Error::InvalidArgs)?,
            tv_nsec: (at % 1_000_000_000) as _,
        },
    };
    // SAFETY: the live fd is a timer, spec is initialized and the output
    // pointer is intentionally omitted. A single absolute arming per wait.
    if unsafe {
        libc::timerfd_settime(
            fd.as_raw_fd(),
            libc::TFD_TIMER_ABSTIME,
            &spec,
            std::ptr::null_mut(),
        )
    } != 0
    {
        return Err(Error::Aborted);
    }
    Ok(fd)
}
fn input(fd: RawFd) -> libc::pollfd {
    libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    }
}

fn publish(
    fds: &[libc::pollfd; MAX_EXTERNAL + 5],
    external: &mut [libc::pollfd],
) -> Result<(), Error> {
    let timer = &fds[external.len() + 4];
    // The absolute timer belongs to this wait alone. A failed clock
    // cannot be treated as an ordinary wake, even with simultaneous input.
    // Worker and external pipe errors remain for their respective owners.
    if timer.fd >= 0 && timer.revents & (libc::POLLNVAL | libc::POLLHUP | libc::POLLERR) != 0 {
        return Err(Error::Aborted);
    }
    for (dst, src) in external.iter_mut().zip(fds) {
        dst.revents = src.revents;
    }
    Ok(())
}

pub(crate) fn once(
    workers: [RawFd; 4],
    deadline: Option<u64>,
    external: &mut [libc::pollfd],
    cap: Option<Duration>,
) -> Result<(), Error> {
    if external.len() > MAX_EXTERNAL {
        return Err(Error::TooMany);
    }
    for p in &mut *external {
        p.revents = 0;
        if p.fd >= 0 && workers.contains(&p.fd) {
            return Err(Error::InvalidArgs);
        }
    }
    let now = clock()?.boot_ns;
    let limit = cap.map(|d| now.saturating_add(d.as_nanos().min(u128::from(u64::MAX)) as u64));
    let end = deadline.into_iter().chain(limit).min();
    let mut fds = [input(-1); MAX_EXTERNAL + 5];
    let n = external.len();
    fds[..n].copy_from_slice(external);
    fds[n..n + 4].copy_from_slice(&workers.map(input));
    let alarm = end.filter(|&t| t > now).map(timer).transpose()?;
    fds[n + 4] = input(alarm.as_ref().map_or(-1, AsRawFd::as_raw_fd));
    if end.is_none() && fds[..n + 4].iter().all(|p| p.fd < 0) {
        return Err(Error::WrongState);
    }
    let timeout = if end.is_some_and(|t| t <= now) { 0 } else { -1 };
    // SAFETY: n+5 initialized entries are borrowed until poll returns.
    // EINTR yields one normal turn. No retry loop, no read of external FDs.
    let count = unsafe { libc::poll(fds.as_mut_ptr(), (n + 5) as libc::nfds_t, timeout) };
    if count < 0 {
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return Err(Error::Aborted);
        }
    } else {
        publish(&fds, external)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_failed_private_timer_aborts_the_shared_wait() {
        for n in [0, 1, MAX_EXTERNAL] {
            let mut fds = [input(-1); MAX_EXTERNAL + 5];
            let mut external = vec![input(10); n];
            for entry in &mut fds[..n] {
                entry.revents = libc::POLLHUP;
            }
            for (index, entry) in fds[n..n + 4].iter_mut().enumerate() {
                entry.fd = 20 + index as RawFd;
                entry.revents = libc::POLLERR;
            }
            fds[n + 4] = input(30);
            for error in [libc::POLLNVAL, libc::POLLHUP, libc::POLLERR] {
                for extra in [0, libc::POLLIN] {
                    fds[n + 4].revents = error | extra;
                    assert_eq!(publish(&fds, &mut external), Err(Error::Aborted));
                    assert!(external.iter().all(|p| p.revents == 0));
                }
            }
            fds[n + 4].revents = libc::POLLIN;
            assert_eq!(publish(&fds, &mut external), Ok(()));
            assert!(external.iter().all(|p| p.revents == libc::POLLHUP));
            fds[n + 4] = input(-1);
            assert_eq!(publish(&fds, &mut external), Ok(()));
        }
    }
}
