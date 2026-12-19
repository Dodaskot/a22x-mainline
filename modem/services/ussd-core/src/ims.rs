//! Typed MM side of USSI. The IMS worker owns the wire codec, SIP and XML.
//! Tokens are opaque. The caller supplies one fresh random token per start.
use crate::{Clock, Error, WAIT_NS};
use a22x_telephony::subscription::Binding;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Online,
    Exempt,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reason {
    Busy,
    Cancelled,
    Expired,
    Protocol,
    Failed,
    Unsupported,
    Lost,
    Network(u8),
}

impl Reason {
    pub fn message(self) -> &'static str {
        match self {
            Self::Busy => "IMS busy",
            Self::Cancelled => "cancelled",
            Self::Expired => "no answer from the network",
            Self::Protocol => "invalid network response",
            Self::Unsupported => "USSD over IMS not supported",
            Self::Lost => "IMS registration ended",
            Self::Network(1) => "network error",
            Self::Network(2) => "unsupported language or alphabet",
            Self::Network(3) => "unexpected data",
            Self::Network(4) => "network busy",
            Self::Failed | Self::Network(_) => "IMS operation failed",
        }
    }
}

pub enum UssiCommand<'a> {
    Start {
        cookie: u64,
        token: u64,
        deadline_ms: u64,
        text: &'a str,
    },
    Reply {
        cookie: u64,
        token: u64,
        deadline_ms: u64,
        text: &'a str,
    },
    Cancel {
        cookie: u64,
        token: u64,
    },
}

pub enum UssiEvent {
    Ready {
        cookie: u64,
        mode: Mode,
    },
    Need {
        token: u64,
        text: String,
    },
    Result {
        token: u64,
        text: String,
    },
    Error {
        token: u64,
        reason: Reason,
    },
    /// A valid token with malformed response data from the worker.
    Invalid {
        token: u64,
    },
}

/// Current external evidence. Missing observations must fail closed.
/// Worker availability means the process is alive, enabled and not
/// stopping or pending termination. Registration belongs to this binding.
#[derive(Default, Clone, Copy)]
pub struct Availability {
    pub registered: bool,
    pub worker_available: bool,
    pub in_call: bool,
    pub connected: bool,
    pub switching: bool,
    pub act: Option<u32>,
}

impl Availability {
    /// Eligibility of an already accepted Ready cookie. The owner checks
    /// the binding and both epochs before supplying this snapshot.
    pub fn usable(self, mode: Mode) -> bool {
        self.registered
            && self.worker_available
            && !self.in_call
            && self.act == Some(33)
            && (mode == Mode::Exempt || (self.connected && !self.switching))
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Dialog {
    pub cookie: u64,
    pub token: u64,
}

impl Dialog {
    pub fn cancel(self) -> UssiCommand<'static> {
        UssiCommand::Cancel {
            cookie: self.cookie,
            token: self.token,
        }
    }
}

#[derive(Default)]
pub(crate) struct Ims {
    pub available: Availability,
    pub ready: Option<(u64, Mode)>,
    pub selected: bool,
    pub next_token: Option<u64>,
    pub last_token: Option<u64>,
}

impl Ims {
    pub fn cookie(&self) -> Option<u64> {
        let (cookie, mode) = self.ready?;
        self.available.usable(mode).then_some(cookie)
    }

    pub fn start(&mut self, text: &str) -> Result<Dialog, Error> {
        let cookie = self.cookie().ok_or(Error::WrongState)?;
        if !(3..=182).contains(&text.len())
            || !text.starts_with(['*', '#'])
            || !text.ends_with('#')
            || !text.bytes().all(|c| matches!(c, b'0'..=b'9' | b'*' | b'#'))
        {
            return Err(Error::InvalidArgs);
        }
        let token = self.next_token.take().ok_or(Error::WrongState)?;
        self.last_token = Some(token);
        Ok(Dialog { cookie, token })
    }
}

pub(crate) fn valid_text(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4 * 182
        && value.chars().count() <= 182
        && !value.chars().any(
            |c| matches!(c, '\0'..='\x08' | '\x0b'..='\x1f' | '\x7f' | '\u{fffe}' | '\u{ffff}'),
        )
}

pub(crate) const MS: u64 = 1_000_000;
pub(crate) const MENU_NS: u64 = 120_000 * MS;
const PAIR_NS: u64 = 1_500 * MS;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Proof {
    Refused,
    Unsupported,
}

/// A candidate only on the first SIM. It never submits the rejected
/// operation to IMS. A successful pair authorizes a future, new start.
pub(crate) struct Probe {
    pub owner: Binding,
    pub cookie: u64,
    pub deadline_ns: u64,
    pub first: Option<(Proof, u32)>,
    pub next: Option<u32>,
    pub sent_ns: u64,
    pub mono_ms: u32,
}

impl Probe {
    pub fn record(&mut self, now: Clock, stamp_ms: u32, proof: Proof) -> Result<bool, Error> {
        let delta = stamp_ms.wrapping_sub(self.mono_ms);
        let elapsed = now.mono_ms().wrapping_sub(self.mono_ms);
        if now.boot_ns >= self.deadline_ns
            || now.boot_ns - self.sent_ns >= WAIT_NS
            || delta > elapsed.min((WAIT_NS / MS) as u32)
        {
            return Err(Error::Protocol);
        }
        if let Some((prior, first)) = self.first {
            if prior == proof || delta < first || delta - first >= (PAIR_NS / MS) as u32 {
                return Err(Error::Protocol);
            }
            return Ok(true);
        }
        self.first = Some((proof, delta));
        self.deadline_ns = now
            .ussi_base_ns()
            .checked_add(PAIR_NS)
            .ok_or(Error::Protocol)?;
        Ok(false)
    }
}
