//! Single-writer, transport-independent USSD state for the two MM modems.
//!
//! Bind each admitted generation. Keep one State across slots. Before a CS
//! request, give it the validated SEC boundary. A prepared intent is for one
//! dispatch only. A matching Dispatch event records transport acceptance,
//! never network success. Only a later indication can provide the answer.
//! The caller owns invocation handles, the clocks, the SEC reader and IMS I/O.
#![forbid(unsafe_code)]
pub mod codec;
mod ims;
mod state;

pub use a22x_telephony::{
    backend::Outcome,
    subscription::{Binding, Slot},
    Error,
};
pub use ims::{Availability, Mode, Reason, UssiCommand, UssiEvent};
pub use state::State;
use std::borrow::Cow;

pub const WAIT_NS: u64 = 30_000_000_000;

/// Use both clocks on a system that can suspend. The convenience methods
/// taking now_ns assume the clocks have the same origin and rate.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Clock {
    pub boot_ns: u64,
    pub monotonic_ns: u64,
}

impl From<u64> for Clock {
    fn from(now_ns: u64) -> Self {
        Self {
            boot_ns: now_ns,
            monotonic_ns: now_ns,
        }
    }
}

impl Clock {
    /// USSI worker deadlines use whole CLOCK_BOOTTIME milliseconds,
    /// including time spent suspended.
    pub const fn boot_ms(self) -> u64 {
        self.boot_ns / ims::MS
    }

    /// SEC indications carry the low 32 bits of monotonic milliseconds.
    /// Truncate to milliseconds before narrowing to the rolling counter.
    pub const fn mono_ms(self) -> u32 {
        (self.monotonic_ns / ims::MS) as u32
    }

    fn ussi_base_ns(self) -> u64 {
        self.boot_ms() * ims::MS
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum Phase {
    #[default]
    Idle = 1,
    Active = 2,
    UserResponse = 3,
}

impl Phase {
    pub fn mm(self) -> u32 {
        self as u32
    }
}

#[derive(Default)]
pub struct Properties {
    pub state: Phase,
    pub network_request: String,
    pub network_notification: String,
}

pub enum Request<'a> {
    Initiate(&'a str),
    Respond(&'a str),
    Cancel,
}

pub enum Action<'a> {
    /// An idle Cancel is a successful local reply. Do not send Dispatch.
    Noop,
    Cs(codec::Frame),
    Ussi(UssiCommand<'a>),
}

#[must_use]
pub struct Intent<'a> {
    pub owner: Binding,
    pub serial: u64,
    /// CLOCK_BOOTTIME dispatch deadline.
    pub deadline_ns: u64,
    pub action: Action<'a>,
}

/// Only complete decoded rows from the shared SEC parser. The owner selects
/// the binding by the row's IPC port. Padding after the body is legal.
pub enum Sec<'a> {
    /// 0c08/3 with status, DCS, byte count and packed text.
    Indication(&'a [u8]),
    /// 8001/2 with command prefix and little-endian result.
    Verdict(&'a [u8]),
    /// Other commands still contribute to sequence continuity.
    Other,
}

pub enum Event<'a> {
    Dispatch {
        serial: u64,
        outcome: Outcome,
    },
    Sec {
        sequence: u32,
        stamp_ms: u32,
        kind: Sec<'a>,
    },
    /// A registration loss must be reported even if there is no request.
    RegistrationEnded,
    Ussi(UssiEvent),
    Tick,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Failure {
    OwnerChanged,
    Cancelled,
    Timeout,
    Rejected,
    Unknown,
    InvalidResponse,
    InvalidImsResponse,
    LateResponse,
    Network(u8),
    Refused(u16),
    Inconclusive,
    Unsupported,
    Ims(Reason),
    ControlUnavailable,
}

impl Failure {
    pub fn error(self) -> Error {
        match self {
            Self::OwnerChanged => Error::WrongState,
            _ => Error::Rejected,
        }
    }

    /// Safe reason without a user-supplied payload. MM prepends "USSD: "
    /// for network errors on the original invocation.
    pub fn message(self) -> Cow<'static, str> {
        Cow::Borrowed(match self {
            Self::OwnerChanged => "USSD owner changed",
            Self::Cancelled => "cancelled",
            Self::Timeout => "no answer from the network",
            Self::Rejected => "The modem did not take the USSD command",
            Self::Unknown => "USSD transport outcome unknown",
            Self::InvalidResponse => "invalid network response",
            Self::InvalidImsResponse => "invalid IMS response",
            Self::LateResponse => "response too late",
            Self::Network(3) => "ended by the network",
            Self::Network(4) => "answered elsewhere",
            Self::Network(5) => "not supported",
            Self::Network(6) => "network timeout",
            Self::Network(status) => return Cow::Owned(format!("status {status}")),
            Self::Refused(code) => return Cow::Owned(format!("refused by the modem ({code:04x})")),
            Self::Inconclusive => "inconclusive modem refusal",
            Self::Unsupported => "not supported by the modem (8124)",
            Self::Ims(reason) => reason.message(),
            Self::ControlUnavailable => "IMS control unavailable",
        })
    }
}

pub struct Completion<T = String> {
    pub owner: Binding,
    pub serial: u64,
    pub result: Result<T, Failure>,
}

pub struct Cleanup {
    pub owner: Binding,
    pub serial: u64,
    pub command: UssiCommand<'static>,
}

#[derive(Default, Debug, PartialEq, Eq)]
pub struct Changed {
    pub state: bool,
    pub network_request: bool,
    pub network_notification: bool,
}

impl Properties {
    fn set(
        &mut self,
        state: Phase,
        request: Option<String>,
        notification: Option<String>,
    ) -> Changed {
        fn replace(field: &mut String, value: Option<String>) -> bool {
            if let Some(value) = value {
                if *field != value {
                    *field = value;
                    return true;
                }
            }
            false
        }
        let changed = Changed {
            state: self.state != state,
            network_request: replace(&mut self.network_request, request),
            network_notification: replace(&mut self.network_notification, notification),
        };
        self.state = state;
        changed
    }
}

#[derive(Default)]
#[must_use]
pub struct Update {
    /// This SEC row was consumed as part of the modem refusal probe,
    /// including an inconclusive or final response. A first match may
    /// return true without changing properties or completing an invocation.
    /// This flag never authorizes a retry. Use State::ussi_selected to
    /// decide how to route a future explicit request.
    pub ussi_evidence: bool,
    /// Read changed fields from State::properties(binding.slot).
    pub changed: Changed,
    /// Deferred Initiate or Respond. A menu completes the invocation but
    /// keeps the dialog bound for Respond or Cancel.
    pub completed: Option<Completion>,
    /// A Cancel request has its own independent void reply.
    pub cancel_reply: Option<Completion<()>>,
    /// Best-effort terminal IMS cleanup. Deliver once, only to the same
    /// owner and worker. Never send this after a generation change.
    pub cleanup: Option<Cleanup>,
}

/// One indeterminate transport action blocks new work until independent
/// reconciliation. The original intent and text are never retained.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Uncertain {
    pub owner: Binding,
    pub serial: u64,
}
