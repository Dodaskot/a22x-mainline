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

/// A full local scan may be shared only while the same generation's
/// call, card, registration and packet counters have not moved.
#[cfg(all(feature = "service", not(feature = "guest")))]
#[derive(Default)]
pub(super) struct Walk {
    mark: Option<crate::source::Mark>,
    left: u8,
}

#[cfg(all(feature = "service", not(feature = "guest")))]
impl Walk {
    pub(super) fn after_scan(mark: Option<crate::source::Mark>) -> Self {
        Self { mark, left: 4 }
    }

    pub(super) fn take(&mut self, current: impl FnOnce() -> Option<crate::source::Mark>) -> bool {
        if self.left == 0 || self.mark.is_none() || self.mark != current() {
            self.left = 0;
            return false;
        }
        self.left -= 1;
        true
    }
}

impl Deadline {
    /// A peer drain is already in the poll budget. Bring the publication
    /// into that turn too. Do not retain the hint across intervening work.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(super) fn with_inspection(self, at: Option<u64>) -> Self {
        at.map_or(self, |at| self.min(Self(at)))
    }

    /// A new survey requires a fresh publication and a normal poll.
    /// Keep any earlier deadlines. No extra wake is retained.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(super) fn include_pair(next: &mut Self, progress: &mut Self, paired: Option<u64>) {
        if let Some(at) = paired {
            *next = (*next).min(Self(at));
            *progress = (*progress).min(Self(at));
        }
    }

    pub(super) fn after(budget: impl FnOnce() -> Duration) -> Result<Self> {
        let base = clock().map_err(|_| "MM wait clock")?.boot_ns;
        Self::at(base, budget())
    }

    pub(super) fn at(base: u64, budget: Duration) -> Result<Self> {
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
    wait_or_stop(channel, deadline, ims, || false)
}

/// Whether one of these has something now. Nothing is taken from them.
#[cfg(feature = "swu")]
pub(super) fn readable(fds: &[RawFd]) -> Result<bool> {
    let mut fds: Vec<_> = fds
        .iter()
        .map(|&fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        })
        .collect();
    wait_io_until(&mut fds, 0).map_err(|_| "MM wait failed")?;
    Ok(fds.iter().any(|fd| fd.revents != 0))
}

/// `wait`, which also returns at once when `stop` says so after a signal
/// interrupted the poll: a resting service sleeps up to ten seconds.
pub(super) fn wait_or_stop(
    channel: &Channel,
    deadline: Deadline,
    ims: &[RawFd],
    stop: impl Fn() -> bool,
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
        if ready || request.is_some() || deadline.due()? || stop() {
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

    #[cfg(all(feature = "service", not(feature = "guest")))]
    #[test]
    fn a_walk_needs_a_full_scan_and_cannot_bridge_a_counter_change() {
        use crate::source::Mark;
        let current = || Some(Mark::fixture(8));
        assert!(!Walk::default().take(|| unreachable!()));
        assert!(!Walk::after_scan(None).take(|| unreachable!()));
        let mut walk = Walk::after_scan(current());
        for _ in 0..4 {
            assert!(walk.take(current));
        }
        assert!(!walk.take(|| unreachable!()));
        for lost in [None, Some(Mark::fixture(9))] {
            let mut walk = Walk::after_scan(current());
            assert!(walk.take(current));
            assert!(!walk.take(|| lost));
            assert!(!walk.take(current));
        }
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    #[test]
    fn peer_drain_needs_a_full_sample_on_the_first_due_turn_only() {
        let at = 5_500_000_000;
        for ms in 0..150 {
            let period = Deadline(at + ms * 1_000_000);
            let scan = period.with_inspection(Some(at));
            assert_eq!(scan.0, at);
            assert!(!scan.expired(at - 1) && scan.expired(at));
            assert_eq!(scan.min(Deadline(at - 1)).0, at - 1);
            // After a revocation recompute from the unchanged regular scan.
            assert_eq!(period.with_inspection(None).0, period.0);
            assert_eq!(period.with_inspection(Some(u64::MAX)).0, period.0);
        }
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    #[test]
    fn a_watched_pair_advances_both_clocks_only_once_without_deferring_other_work() {
        let start = 10_000_000_000;
        for delay in [98, 110, 113, 150, 1000] {
            let at = start + delay * 1_000_000;
            let mut next = Deadline(at);
            let mut progress = Deadline(at);
            Deadline::include_pair(&mut next, &mut progress, None);
            assert!(next.0 == at && progress.0 == at);
            let second = start + 25_000_000;
            Deadline::include_pair(&mut next, &mut progress, Some(second));
            assert!(next.expired(second) && progress.expired(second));
            assert_eq!(next.0.min(progress.0), second);
            // The normal turn establishes new deadlines. The wake is
            // not a periodic source and a late signal cannot defer them.
            let mut next = Deadline(second + 150_000_000);
            let mut progress = Deadline(second + 12_000_000);
            Deadline::include_pair(&mut next, &mut progress, None);
            Deadline::include_pair(&mut next, &mut progress, Some(u64::MAX));
            assert_eq!(next.0, second + 150_000_000);
            assert_eq!(progress.0, second + 12_000_000);
        }
    }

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
