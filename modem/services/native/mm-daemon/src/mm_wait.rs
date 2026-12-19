//! One owner reads libdbus. IMS descriptors only wake that owner's next turn.
use crate::Result;
use a22x_ims_runtime::{clock, wait_io_until, MAX_EXTERNAL};
use dbus::{blocking::Connection, channel::Channel, Message};
use std::os::fd::RawFd;
use std::time::Duration;

/// Keep the same absolute BOOTTIME target over partial reads, EINTR and
/// system suspend. Capture the base before computing a relative budget.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Deadline(u64);

impl Deadline {
    pub(super) fn after(budget: impl FnOnce() -> Duration) -> Result<Self> {
        let base = clock().map_err(|_| "MM wait clock")?.boot_ns;
        Self::at(base, budget())
    }

    fn at(base: u64, budget: Duration) -> Result<Self> {
        let span = u64::try_from(budget.as_nanos())?;
        Ok(Self(base.checked_add(span).ok_or("MM wait overflow")?))
    }

    pub(super) fn due(self) -> Result<bool> {
        Ok(self.expired(clock().map_err(|_| "MM wait clock")?.boot_ns))
    }

    fn expired(self, now: u64) -> bool {
        now >= self.0
    }
}

pub(super) fn connect(address: &str) -> Result<Connection> {
    // Same private open and Hello as Connection::new_address. Watch tracking
    // must be enabled before the channel moves into the blocking connection.
    let mut channel = Channel::open_private(address)?;
    channel.register()?;
    channel.set_watch_enabled(true);
    Ok(channel.into())
}

pub(super) fn wait(
    channel: &Channel,
    deadline: Deadline,
    ims: &[RawFd],
) -> Result<(Option<Message>, bool)> {
    // Reserve one slot for the single libdbus watch.
    if ims.len() >= MAX_EXTERNAL {
        return Err("too many watched descriptors".into());
    }
    let mut fds = [libc::pollfd {
        fd: -1,
        events: libc::POLLIN,
        revents: 0,
    }; MAX_EXTERNAL];
    let fds = &mut fds[..=ims.len()];
    for (i, &fd) in ims.iter().enumerate() {
        if fd < 0 || ims[..i].contains(&fd) {
            return Err("invalid IMS descriptor".into());
        }
        fds[i + 1].fd = fd;
    }
    // A request can already be in libdbus even when the socket is quiet.
    // Probe IMS on every such turn so an endless GetAll burst cannot starve it.
    let mut request = channel.pop_message();
    loop {
        if !channel.is_connected() {
            return Err("bus disconnected".into());
        }
        let watch = channel.watch();
        if ims.contains(&watch.fd) {
            return Err("bus descriptor reused by IMS".into());
        }
        fds[0].fd = watch.fd;
        fds[0].events = if watch.read { libc::POLLIN } else { 0 };
        if watch.write && channel.has_messages_to_send() {
            fds[0].events |= libc::POLLOUT;
        }
        let until = if request.is_some() { 0 } else { deadline.0 };
        wait_io_until(fds, until).map_err(|_| "MM wait failed")?;
        if fds.iter().any(|fd| fd.revents & libc::POLLNVAL != 0) {
            return Err("invalid watched descriptor".into());
        }
        if fds[0].revents & (libc::POLLHUP | libc::POLLERR) != 0 {
            return Err("bus disconnected".into());
        }
        if request.is_none() && fds[0].revents != 0 {
            channel
                .read_write(Some(Duration::ZERO))
                .map_err(|_| "bus disconnected")?;
            request = channel.pop_message();
        }
        // IMS owns input and hangup processing. Never consume a byte here.
        let ready = fds[1..].iter().any(|fd| fd.revents != 0);
        if ready || request.is_some() || deadline.due()? {
            return Ok((request, ready));
        }
        // EINTR, a partial frame or a write alone leaves the deadline intact.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::Write,
        os::{fd::AsRawFd, unix::net::UnixStream},
    };

    #[test]
    fn first_turn_after_suspend_keeps_the_original_expiry() -> Result<()> {
        let boot = 27_800_000_000;
        let radio = Deadline::at(boot, Duration::from_millis(150))?;
        let part = Deadline::at(boot, Duration::from_millis(12))?;
        let next = radio.min(part);
        assert!(!next.expired(boot + 11_999_999));
        assert!(next.expired(boot + 12_000_000));
        assert!(!radio.expired(boot + 12_000_000));
        // No monotonic progress while asleep, both BOOTTIME targets passed.
        let resume = boot + 18_000_000_000;
        assert!(next.expired(resume) && radio.expired(resume));
        assert!(Deadline::at(u64::MAX, Duration::from_nanos(1)).is_err());
        assert!(Deadline::at(boot, Duration::MAX).is_err());
        Ok(())
    }

    #[test]
    fn an_overdue_turn_still_observes_ready_fds_without_consuming_data() -> Result<()> {
        let (mut writer, reader) = UnixStream::pair()?;
        let mut fds = [libc::pollfd {
            fd: reader.as_raw_fd(),
            events: libc::POLLIN,
            revents: libc::POLLNVAL,
        }];
        wait_io_until(&mut fds, 0).unwrap();
        assert_eq!(fds[0].revents, 0);
        writer.write_all(b"1")?;
        for end in [0, 1] {
            wait_io_until(&mut fds, end).unwrap();
            assert_eq!(fds[0].revents, libc::POLLIN);
        }
        Ok(())
    }
}
