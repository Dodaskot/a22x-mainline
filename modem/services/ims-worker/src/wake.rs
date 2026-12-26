//! Single-shot BOOTTIME alarm policy and typed wake lease acknowledgements.
//! No descriptors, clocks or transport are opened here.
use crate::{registration::Lease, Binding, Error, SECOND};
use std::io;

#[cfg(all(test, target_os = "linux"))]
mod tests;

/// Seconds and nanoseconds for an absolute timer. The interval is always zero.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Absolute {
    pub seconds: u64,
    pub nanos: u32,
}

#[cfg(target_os = "linux")]
pub const TIMER_FLAGS: libc::c_int = libc::TFD_NONBLOCK | libc::TFD_CLOEXEC;

#[cfg(target_os = "linux")]
impl Absolute {
    /// libc supplies the platform layout. There is no dependency on a
    /// language runtime's timerfd bindings or on the size of c_long.
    pub fn timer_spec(self) -> io::Result<libc::itimerspec> {
        if u64::from(self.nanos) >= SECOND {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let seconds = self
            .seconds
            .try_into()
            .map_err(|_| io::ErrorKind::InvalidInput)?;
        Ok(libc::itimerspec {
            it_interval: libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
            it_value: libc::timespec {
                tv_sec: seconds,
                tv_nsec: self.nanos as _,
            },
        })
    }
}

#[derive(Default)]
pub struct OneShot {
    due: Option<u64>,
}

impl OneShot {
    pub fn due(&self) -> Option<u64> {
        self.due
    }

    /// The caller owns the timer. On failure it retires the optional
    /// descriptor, leaving the independent mandatory timer running.
    pub fn plan(
        &mut self,
        when: Option<u64>,
        set: impl FnOnce(Absolute) -> io::Result<()>,
    ) -> io::Result<()> {
        if self.due == when {
            return Ok(());
        }
        let ns = when.unwrap_or(0);
        if ns > i64::MAX as u64 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        set(Absolute {
            seconds: ns / SECOND,
            nanos: (ns % SECOND) as u32,
        })?;
        self.due = when;
        Ok(())
    }

    /// Each successful timerfd read is exactly one complete counter. A
    /// short read cannot be completed by consuming a later notification.
    pub fn consume(
        &mut self,
        read: impl FnOnce(&mut [u8; 8]) -> io::Result<usize>,
    ) -> io::Result<()> {
        let mut bytes = [0; 8];
        if read(&mut bytes)? != 8 || u64::from_ne_bytes(bytes) != 1 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.due = None;
        Ok(())
    }
}

/// The optional alarm is independent of the mandatory scheduling timer.
/// Retire it once on fatal errors. WouldBlock is a benign readiness race.
pub trait AlarmTimer {
    fn set(&mut self, when: Option<u64>) -> io::Result<()>;
    fn consume(&mut self) -> io::Result<()>;
    /// Only a confirmed timer state can produce an observation. A timer
    /// without a readable arming state supplies no such evidence.
    fn due(&self) -> Option<u64> {
        None
    }
}

pub struct Alarm<T>(Option<T>);

impl<T: AlarmTimer> Alarm<T> {
    pub fn open(enabled: bool, create: impl FnOnce() -> io::Result<T>) -> Self {
        Self(enabled.then(create).and_then(Result::ok))
    }

    /// The optional wake source retains the original reader's descriptor
    /// bound. A rejected owned handle is dropped before announcing failure.
    #[cfg(target_os = "linux")]
    pub fn open_linux(
        enabled: bool,
        create: impl FnOnce(libc::clockid_t, libc::c_int) -> io::Result<T>,
    ) -> Self
    where
        T: std::os::fd::AsRawFd,
    {
        Self::open(enabled, || {
            let timer = create(libc::CLOCK_BOOTTIME_ALARM, TIMER_FLAGS)?;
            if !(0..1024).contains(&timer.as_raw_fd()) {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            Ok(timer)
        })
    }

    pub fn timer(&self) -> Option<&T> {
        self.0.as_ref()
    }

    pub fn due(&self) -> Option<u64> {
        self.timer().and_then(AlarmTimer::due)
    }

    /// The release is attempted first. Retire the timer even if release
    /// itself fails, and let the owner handle a broken action channel.
    pub fn close(&mut self, release: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        let retired = self.0.take();
        let result = release();
        drop(retired);
        result
    }

    /// Return true only when the owner must publish alarm-unavailable.
    pub fn plan(
        &mut self,
        when: Option<u64>,
        release: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<bool> {
        if self
            .0
            .as_mut()
            .is_some_and(|timer| timer.set(when).is_err())
        {
            self.close(release)?;
            return Ok(true);
        }
        Ok(false)
    }

    pub fn consume(&mut self, release: impl FnOnce() -> io::Result<()>) -> io::Result<bool> {
        if let Some(timer) = self.0.as_mut() {
            if let Err(e) = timer.consume() {
                if e.kind() != io::ErrorKind::WouldBlock {
                    self.close(release)?;
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}

/// The owner supplies a unique, opaque lease name. All requests are local,
/// bounded and represented as data. This library never connects to a broker.
pub const LEASE_SECONDS: u64 = 45;
pub const ACK_NS: u64 = 25_000_000;
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    Accepted,
    Refused,
    Unknown,
}

/// The channel owner reports refusal before submission and unknown delivery
/// after any ambiguous write. Its read callback is given the remaining budget.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SubmitError {
    Refused,
    Unknown,
}

pub trait PowerPort {
    fn now_ns(&self) -> u64;
    fn submit(&mut self, command: &[u8], timeout_ns: u64) -> Result<(), SubmitError>;
    fn receive(&mut self, bytes: &mut [u8], timeout_ns: u64) -> io::Result<usize>;
}

/// One complete request line and its three-byte receipt within ACK_NS.
/// Also used by the MM owner for its own short holds.
pub fn request(port: &mut impl PowerPort, line: &str) -> Outcome {
    power_request(port, line)
}

fn power_request(port: &mut impl PowerPort, request: &str) -> Outcome {
    match port.submit(request.as_bytes(), ACK_NS) {
        Ok(()) => {}
        Err(SubmitError::Refused) => return Outcome::Refused,
        Err(SubmitError::Unknown) => return Outcome::Unknown,
    }
    let started = port.now_ns();
    // A missing process clock is reported as u64::MAX. No full receipt
    // window can be established there, even if subsequent reads succeed.
    if started.checked_add(ACK_NS).is_none() {
        return Outcome::Unknown;
    }
    let mut reply = [0; 3];
    let mut length = 0;
    while length < reply.len() {
        let Some(elapsed) = port.now_ns().checked_sub(started) else {
            return Outcome::Unknown;
        };
        if elapsed >= ACK_NS {
            return Outcome::Unknown;
        }
        match port.receive(&mut reply[length..], ACK_NS - elapsed) {
            Ok(n) if (1..=reply.len() - length).contains(&n) => length += n,
            _ => return Outcome::Unknown,
        }
    }
    // A caller can finish the last read after its budget elapsed. Do
    // not turn a late receipt into permission to extend the same lease.
    if port
        .now_ns()
        .checked_sub(started)
        .is_none_or(|t| t >= ACK_NS)
    {
        return Outcome::Unknown;
    }
    match &reply {
        b"ok\n" => Outcome::Accepted,
        b"err" => Outcome::Refused,
        _ => Outcome::Unknown,
    }
}

/// Consumer of the worker's typed Lease actions. Each generation must have
/// its own owner. No ambiguous hold or release is ever replayed.
pub struct Power {
    owner: Binding,
    radio: bool,
    lease: Option<u64>,
    uncertain: bool,
    closed: bool,
}
impl Power {
    pub fn new(owner: Binding) -> Result<Self, Error> {
        if owner.generation == 0 {
            return Err(Error::InvalidArgs);
        }
        Ok(Self {
            owner,
            radio: false,
            lease: None,
            uncertain: false,
            closed: false,
        })
    }

    pub fn held(&self) -> bool {
        self.lease.is_some()
    }

    pub fn waiting_for_radio(&self) -> bool {
        self.radio
    }

    /// An exchange may extend a confirmed radio hold with the same name.
    /// The opaque name supplier is called only for a new hold.
    pub fn apply(
        &mut self,
        owner: Binding,
        action: Lease,
        name: impl FnOnce() -> u64,
        port: &mut impl PowerPort,
    ) -> Result<Option<Outcome>, Error> {
        self.try_apply(owner, action, || Some(name()), port)
    }

    /// The process has no fallback name on entropy failure. Only creation
    /// needs entropy. Extending or releasing a lease keeps its original name.
    pub fn try_apply(
        &mut self,
        owner: Binding,
        action: Lease,
        name: impl FnOnce() -> Option<u64>,
        port: &mut impl PowerPort,
    ) -> Result<Option<Outcome>, Error> {
        if self.owner != owner {
            return Err(Error::Stale);
        }
        if self.closed {
            return Err(Error::WrongState);
        }
        if action == Lease::Release {
            return Ok(self.release(port));
        }
        let radio = action == Lease::Radio;
        if self.uncertain || (radio == self.radio && (radio || self.held())) {
            return Ok(None);
        }
        self.radio = radio;
        let Some(id) = self.lease.or_else(name) else {
            return Ok(Some(Outcome::Refused));
        };
        let outcome = power_request(
            port,
            &format!("block a22x-ims-{id:016x} {LEASE_SECONDS} IMS\n"),
        );
        if outcome != Outcome::Refused {
            self.lease = Some(id);
            self.uncertain = outcome == Outcome::Unknown;
        }
        Ok(Some(outcome))
    }

    fn release(&mut self, port: &mut impl PowerPort) -> Option<Outcome> {
        self.radio = false;
        self.uncertain = false;
        let id = self.lease.take()?;
        Some(power_request(
            port,
            &format!("unblock a22x-ims-{id:016x}\n"),
        ))
    }

    pub fn close(
        &mut self,
        owner: Binding,
        port: &mut impl PowerPort,
    ) -> Result<Option<Outcome>, Error> {
        if self.owner != owner {
            return Err(Error::Stale);
        }
        self.closed = true;
        Ok(self.release(port))
    }
}
