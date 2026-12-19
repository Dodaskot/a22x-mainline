//! IMS USSI dialog policy. Keep one [Dialogs] per IMS registration owner.
//! Time uses integer CLOCK_BOOTTIME milliseconds, including time in suspend.
//! All packet I/O and entropy are supplied by the existing IMS worker.
//! Command lines, events, dialog state, and packets must never be logged.
#![forbid(unsafe_code)]

mod dialog;
mod reader;
mod sip;
pub mod wire;
pub mod xml;

pub use dialog::Dialogs;
pub use reader::{Ended, LateVoice};

/// Errors carry no identifiers, command contents, or network data.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    InvalidText,
    InvalidCommand,
    InvalidEvent,
    InvalidXml,
    InvalidSip,
    InvalidState,
    Unavailable,
}

impl std::fmt::Display for Error {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(match self {
            Self::InvalidText => "invalid USSI text",
            Self::InvalidCommand => "invalid USSI command",
            Self::InvalidEvent => "invalid USSI event",
            Self::InvalidXml => "invalid USSI XML",
            Self::InvalidSip => "invalid USSI SIP message",
            Self::InvalidState => "invalid USSI dialog state",
            Self::Unavailable => "USSI transport unavailable",
        })
    }
}

impl std::error::Error for Error {}

/// Borrowed snapshot from the worker. A registration change must call reset
/// before replacing this context. In-dialog requests use the current port and
/// Security-Verify value. CANCEL and negative ACK keep their initial values.
#[derive(Clone, Copy)]
pub struct Registration<'a> {
    pub identity: &'a str,
    pub me: &'a str,
    pub domain: &'a str,
    pub pcscf: &'a str,
    pub server: &'a str,
    pub contact: &'a str,
    pub port: u16,
    pub proxy_port: u16,
    pub routes: &'a [String],
}

/// The worker keeps sole ownership of reads. Failure to send may mean an
/// uncertain delivery. Do not retry a command after returning an error.
/// The default methods support a worker with no active registration.
pub trait Transport {
    /// Optional final deadline check after generating an INVITE.
    fn now_ms(&self) -> Option<u64> {
        None
    }
    /// A worker may recheck registration lifetime immediately before dispatch.
    fn usable(&self) -> bool {
        self.registration().is_some()
    }
    fn registration(&self) -> Option<Registration<'_>> {
        None
    }
    /// Fill the entire buffer using the worker's cryptographic random source.
    fn random(&mut self, _bytes: &mut [u8]) -> Result<(), Error> {
        Err(Error::Unavailable)
    }
    fn send(&mut self, _message: &str) -> Result<(), Error> {
        Err(Error::Unavailable)
    }
    fn answer(&mut self, _message: &str) -> Result<(), Error> {
        Err(Error::Unavailable)
    }
    fn event(&mut self, event: wire::Event);
}
