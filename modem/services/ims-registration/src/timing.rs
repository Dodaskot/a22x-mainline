//! Optional local timing. The caller supplies clock readings and already
//! separated timestamp fields. Neither absolute readings nor messages are logged.
use super::{sip, Error, SECOND};
use std::collections::VecDeque;

const MILLIS: u64 = 1_000_000;

#[derive(Clone, Copy)]
pub struct Sample {
    boot: u64,
    wall: u64,
    offset: i128,
}

impl Sample {
    /// The wall clock was sampled between two CLOCK_BOOTTIME readings.
    pub fn new(left_ns: u64, wall_ns: u64, right_ns: u64) -> Option<Self> {
        let span = right_ns.checked_sub(left_ns)?;
        if span > MILLIS {
            return None;
        }
        Some(Self {
            boot: right_ns,
            wall: wall_ns,
            offset: i128::from(wall_ns) - i128::from(left_ns + span / 2),
        })
    }
}

/// One instance for a single source. A wall clock jump starts a new window.
pub struct ArrivalClock {
    since: u64,
    offset: i128,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Arrival {
    pub received_ns: u64,
    pub age_ns: u64,
}

impl ArrivalClock {
    pub fn new(initial: Sample) -> Self {
        Self {
            since: initial.wall,
            offset: initial.offset,
        }
    }

    /// The supplied values are only the timestamp fields, each a native-endian
    /// pair of signed 64-bit seconds and nanoseconds. Ignore ambiguous samples.
    pub fn observe(
        &mut self,
        sample: Option<Sample>,
        stamps: &[&[u8]],
        truncated: bool,
    ) -> Option<Arrival> {
        let now = sample?;
        if truncated {
            return None;
        }
        if now.offset.abs_diff(self.offset) > 2_000_000 {
            self.since = now.wall;
            self.offset = now.offset;
            return None;
        }
        let [stamp] = stamps else { return None };
        let (s, n) = stamp.split_at_checked(8)?;
        let seconds = u64::try_from(i64::from_ne_bytes(s.try_into().ok()?)).ok()?;
        let fraction = u64::try_from(i64::from_ne_bytes(n.try_into().ok()?)).ok()?;
        if fraction >= SECOND {
            return None;
        }
        let created = seconds.checked_mul(SECOND)?.checked_add(fraction)?;
        let age_ns = now.wall.checked_sub(created)?;
        (created >= self.since && age_ns < 60 * SECOND).then_some(Arrival {
            received_ns: now.boot,
            age_ns,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Event {
    TcpOpen,
    TcpOther,
    UdpSubscribeOk,
    UdpNotify,
    UdpInvite,
    UdpCancel,
}

impl Event {
    /// Only inspected header metadata enters here. The path owner decides
    /// whether the already validated header belongs to the local endpoint.
    pub fn tcp(local: bool, header_bytes: usize, available: usize, flags: u8) -> Option<Self> {
        if !(20..=60).contains(&header_bytes)
            || !header_bytes.is_multiple_of(4)
            || header_bytes > available
        {
            return None;
        }
        Some(if local && flags & 0x17 == 0x02 {
            Self::TcpOpen
        } else {
            Self::TcpOther
        })
    }

    pub fn udp(message: &str) -> Option<Self> {
        if message.starts_with("NOTIFY ") {
            Some(Self::UdpNotify)
        } else if message.starts_with("INVITE ") {
            Some(Self::UdpInvite)
        } else if message.starts_with("CANCEL ") {
            Some(Self::UdpCancel)
        } else if message.starts_with("SIP/2.0 200 ")
            && sip::headers(message, "CSeq").any(|s| {
                let mut words = s.split([' ', '\t']).filter(|s| !s.is_empty());
                words
                    .next()
                    .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
                    && words
                        .next()
                        .is_some_and(|m| m.eq_ignore_ascii_case("SUBSCRIBE"))
                    && words.next().is_none()
            })
        {
            Some(Self::UdpSubscribeOk)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Relative {
    pub event: Event,
    pub offset_ms: u32,
}

#[derive(Default)]
pub struct DeliveryTimes {
    start: Option<u64>,
    remaining: u8,
}

impl DeliveryTimes {
    /// Expose at most 24 relative offsets in each observation window.
    pub fn emit(&mut self, now_ns: u64, event: Event, timing: Option<Arrival>) -> Option<Relative> {
        let at = timing
            .filter(|t| t.received_ns <= now_ns)
            .and_then(|t| t.received_ns.checked_sub(t.age_ns))
            .unwrap_or(now_ns);
        if self
            .start
            .is_none_or(|s| now_ns.saturating_sub(s) >= 60 * SECOND)
        {
            self.start = Some(at);
            self.remaining = 24;
        }
        let delta = at.checked_sub(self.start?)?;
        if self.remaining == 0 || delta >= 120 * SECOND {
            return None;
        }
        self.remaining -= 1;
        Some(Relative {
            event,
            offset_ms: (delta / MILLIS) as u32,
        })
    }
}

pub struct Arrived {
    pub message: String,
    pub timing: Option<Arrival>,
}

impl Arrived {
    pub fn new(message: String, timing: Option<Arrival>) -> Self {
        let timing =
            timing.filter(|_| message.starts_with("INVITE ") || message.starts_with("CANCEL "));
        Self { message, timing }
    }
}

impl AsRef<str> for Arrived {
    fn as_ref(&self) -> &str {
        &self.message
    }
}

/// One queue for the current registration. A timestamp travels with its own
/// message even when a matching CANCEL is extracted out of order.
#[derive(Default)]
pub struct Pending {
    queue: VecDeque<Arrived>,
}

impl Pending {
    pub fn pop(&mut self) -> Option<Arrived> {
        self.queue.pop_front()
    }
    pub fn has_pending(&self) -> bool {
        !self.queue.is_empty()
    }
    pub fn scan_budget(&self) -> usize {
        (sip::MAX_RECORDS - self.queue.len()).min(8)
    }

    /// During a synchronous exchange only unrelated requests are deferred.
    pub fn defer_request(&mut self, arrived: Arrived) -> Result<bool, Error> {
        if arrived.message.starts_with("SIP/2.0") {
            return Ok(false);
        }
        self.defer_unique(arrived)
    }

    pub(crate) fn defer_unique(&mut self, arrived: Arrived) -> Result<bool, Error> {
        if self.queue.iter().any(|a| a.message == arrived.message) {
            return Ok(false);
        }
        self.push(arrived)?;
        Ok(true)
    }

    /// Standalone compatibility with a bounded deque. The previous oldest
    /// item is returned to its owner instead of silently losing a delivery.
    /// The CANCEL scan always uses the strict no-eviction path below.
    pub fn defer_request_with(
        &mut self,
        arrived: Arrived,
        displaced: impl FnOnce(Arrived),
    ) -> Result<bool, Error> {
        if arrived.message.starts_with("SIP/2.0") {
            return Ok(false);
        }
        self.defer_bounded(arrived, displaced)
    }

    pub(crate) fn defer_bounded(
        &mut self,
        arrived: Arrived,
        displaced: impl FnOnce(Arrived),
    ) -> Result<bool, Error> {
        if self.queue.iter().any(|a| a.message == arrived.message) {
            return Ok(false);
        }
        Self::validate(&arrived)?;
        if self.queue.len() == sip::MAX_RECORDS {
            displaced(self.queue.pop_front().ok_or(Error::WrongState)?);
        }
        self.queue.push_back(arrived);
        Ok(true)
    }

    /// A caller checking for CANCEL may also have to preserve responses.
    pub fn push(&mut self, arrived: Arrived) -> Result<(), Error> {
        if self.queue.len() >= sip::MAX_RECORDS {
            return Err(Error::TooMany);
        }
        Self::validate(&arrived)?;
        self.queue.push_back(arrived);
        Ok(())
    }

    fn validate(arrived: &Arrived) -> Result<(), Error> {
        if arrived.message.is_empty()
            || arrived.message.len() > sip::MAX_HEADER + 4 + sip::MAX_BODY
            || arrived.message.contains('\0')
        {
            return Err(Error::Protocol);
        }
        Ok(())
    }

    pub fn queued_cancel(&mut self, invite: &str) -> Option<Arrived> {
        let n = self
            .queue
            .iter()
            .position(|a| sip::matches_cancel(invite, &a.message))?;
        self.queue.remove(n)
    }

    /// Inspect at most eight immediately available deliveries. A malformed
    /// INVITE or a full queue cannot trigger a new read. No older record is
    /// displaced, and an unmatched response retains its original position.
    pub fn queued_cancel_with(
        &mut self,
        invite: &str,
        mut available: impl FnMut() -> Result<Option<Arrived>, Error>,
    ) -> Result<Option<Arrived>, Error> {
        let Some(key) = sip::PendingInvite::parse(invite) else {
            return Ok(None);
        };
        if let Some(n) = self.queue.iter().position(|a| key.matches(&a.message)) {
            return Ok(self.queue.remove(n));
        }
        for _ in 0..self.scan_budget() {
            let Some(arrived) = available()? else { break };
            if key.matches(&arrived.message) {
                return Ok(Some(arrived));
            }
            self.push(arrived)?;
        }
        Ok(None)
    }

    /// A single receive turn, preferring deferred traffic. A consumed
    /// reg-event packet ends the turn without reading a second packet.
    pub fn receive(
        &mut self,
        timeout_ns: u64,
        read: impl FnOnce(u64) -> Result<Option<Arrived>, Error>,
        mut subscription: impl FnMut(&str) -> Result<bool, Error>,
    ) -> Result<Option<Arrived>, Error> {
        let packet = match self.queue.pop_front() {
            Some(p) => Some(p),
            None => read(timeout_ns)?,
        };
        if let Some(p) = packet.as_ref() {
            if sip::subscription_packet(&p.message) && subscription(&p.message)? {
                return Ok(None);
            }
        }
        Ok(packet)
    }
}
