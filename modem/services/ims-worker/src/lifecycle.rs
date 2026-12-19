//! The supervisor owns the log destination. Only closed, non-identifying
//! event types can reach it. Control lines travel over a separate pipe.
pub use crate::service::Failure as Fault;
use crate::{wire, Binding, Slot};
use std::io::{self, Write};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Notice {
    Started,
    ServiceError(Fault),
    WakeUnavailable,
    WakeArmed,
    WakeElapsed,
    WakeLeaseUnavailable,
    WakeExpiryPending,
    PriorPending,
    VoicePolicy { from_profile: bool },
    Registered { lifetime_secs: u32 },
}

impl Notice {
    /// The caller supplies local seconds since midnight. Never turn a
    /// command, transport error or a path into part of a diagnostic.
    pub fn write(self, local_seconds: u32, sink: &mut impl Write) -> io::Result<()> {
        if local_seconds >= 86_400 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let body = match self {
            Self::Started => "a22x-ims started".into(),
            Self::ServiceError(fault) => {
                let class = match fault {
                    Fault::Invalid => "ValueError",
                    Fault::Io => "OSError",
                    Fault::Timeout => "TimeoutError",
                    Fault::Runtime => "RuntimeError",
                    Fault::SessionLost => "SessionLost",
                };
                format!("service error: {class}")
            }
            Self::WakeUnavailable => "IMS wake timer unavailable".into(),
            Self::WakeArmed => "IMS wake timer set".into(),
            Self::WakeElapsed => "IMS wake timer elapsed".into(),
            Self::WakeLeaseUnavailable => "IMS wake lease unavailable".into(),
            Self::WakeExpiryPending => "IMS wake lease expiry pending".into(),
            Self::PriorPending => "previous registration cleanup pending".into(),
            Self::VoicePolicy { from_profile } => {
                let origin = if from_profile { "profile" } else { "default" };
                format!("registration voice policy {origin}")
            }
            Self::Registered { lifetime_secs } => {
                format!("1608 accepted; registered for {lifetime_secs} s")
            }
        };
        let line = format!(
            "{:02}:{:02}:{:02} {body}\n",
            local_seconds / 3600,
            local_seconds / 60 % 60,
            local_seconds % 60
        );
        if sink.write(line.as_bytes())? != line.len() {
            return Err(io::ErrorKind::WriteZero.into());
        }
        sink.flush()
    }
}

pub trait Observer {
    fn observe(&mut self, owner: Binding, notice: Notice) -> Result<(), Fault>;

    /// Only the idle observation boundary tolerates a broken sink or
    /// invalid local time. TimeoutError is a subclass of OSError.
    fn idle(&mut self, owner: Binding, notice: Notice) -> Result<(), Fault> {
        match self.observe(owner, notice) {
            Err(Fault::Io | Fault::Timeout | Fault::Invalid) => Ok(()),
            other => other,
        }
    }
}

/// One diagnostic target per slot. The supervisor owns naming, permissions
/// and eventual closure. Neither commands nor transport frames enter it.
pub trait LogPort {
    type Sink: Write;
    fn size(&mut self, slot: Slot) -> io::Result<u64>;
    fn rotate(&mut self, slot: Slot) -> io::Result<()>;
    fn open_append(&mut self, slot: Slot, mode: u32) -> io::Result<Self::Sink>;
}

pub struct Journal<W, C> {
    owner: Binding,
    sink: W,
    local_seconds: C,
}

pub fn fault(error: io::Error) -> Fault {
    match error.kind() {
        io::ErrorKind::InvalidInput | io::ErrorKind::InvalidData => Fault::Invalid,
        io::ErrorKind::TimedOut => Fault::Timeout,
        _ => Fault::Io,
    }
}

impl<W: Write, C: FnMut() -> io::Result<u32>> Journal<W, C> {
    pub fn open(
        owner: Binding,
        port: &mut impl LogPort<Sink = W>,
        local_seconds: C,
    ) -> io::Result<Self> {
        if owner.generation == 0 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        if port.size(owner.slot).is_ok_and(|n| n > 1 << 20) {
            // A missing log or failed rotation does not prevent opening
            // the append destination. Opening it is authoritative.
            let _ = port.rotate(owner.slot);
        }
        Ok(Self {
            owner,
            sink: port.open_append(owner.slot, 0o600)?,
            local_seconds,
        })
    }
}

impl<W: Write, C: FnMut() -> io::Result<u32>> Observer for Journal<W, C> {
    fn observe(&mut self, owner: Binding, notice: Notice) -> Result<(), Fault> {
        if owner != self.owner {
            return Err(Fault::Runtime);
        }
        let local = (self.local_seconds)().map_err(fault)?;
        notice.write(local, &mut self.sink).map_err(fault)
    }
}

/// The control pipe and optional observer have distinct ownership. If a
/// control write was ambiguous, even the final crash line is suppressed.
pub struct Output<'a, W> {
    owner: Binding,
    control: W,
    open: bool,
    observer: Option<&'a mut dyn Observer>,
}

impl<W: Write> Output<'_, W> {
    pub fn open(&self) -> bool {
        self.open
    }

    pub fn say(&mut self, text: &str) {
        if self.open {
            self.open = wire::send(&mut self.control, text).is_ok();
        }
    }

    pub fn idle(&mut self, notice: Notice) -> Result<(), Fault> {
        if let Some(observer) = &mut self.observer {
            observer.idle(self.owner, notice)?;
        }
        Ok(())
    }
}

/// A supervisor can attach a Journal. The four-pipe binary has no log
/// descriptor and must leave stderr empty for the supervisor protocol.
pub fn supervise<W: Write>(
    owner: Binding,
    open_control: impl FnOnce() -> io::Result<W>,
    observer: Option<&mut dyn Observer>,
    run: impl FnOnce(&mut Output<'_, W>) -> Result<(), Fault>,
) -> Result<(), Fault> {
    if owner.generation == 0 {
        return Err(Fault::Invalid);
    }
    let mut output = Output {
        owner,
        control: open_control().map_err(fault)?,
        open: true,
        observer,
    };
    if let Some(observer) = &mut output.observer {
        observer.observe(owner, Notice::Started)?;
    }
    if let Err(failure) = run(&mut output) {
        if let Some(observer) = &mut output.observer {
            let _ = observer.observe(owner, Notice::ServiceError(failure));
        }
        output.say("unregistered crashed");
        return Err(failure);
    }
    Ok(())
}
