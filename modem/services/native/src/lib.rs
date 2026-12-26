//! Offline contract. No reader, writer or retry loop for the modem transport.
#![forbid(unsafe_code)]
pub mod backend;
pub mod gsm;
pub mod passive;
pub mod registration;
pub mod sms_status;
#[cfg(feature = "sms-store")]
pub mod sms_store;
pub mod sms_submit;
pub mod subscription;
pub mod unheard;

pub const CONTRACT_VERSION: u16 = 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    InvalidArgs,
    Unsupported,
    WrongState,
    InProgress,
    NotFound,
    TooMany,
    Timeout,
    Aborted,
    Rejected,
    Stale,
    Protocol,
}

impl Error {
    /// Suffix following org.freedesktop.ModemManager1.Error.Core.
    pub fn mm(self) -> &'static str {
        match self {
            Self::InvalidArgs => "InvalidArgs",
            Self::Unsupported => "Unsupported",
            Self::WrongState | Self::Stale => "WrongState",
            Self::InProgress => "InProgress",
            Self::NotFound => "NotFound",
            Self::TooMany => "TooMany",
            Self::Timeout => "Timeout",
            Self::Aborted => "Aborted",
            Self::Rejected => "Failed",
            Self::Protocol => "Protocol",
        }
    }

    /// Suffix following org.ofono.Error.
    pub fn ofono(self) -> &'static str {
        match self {
            Self::InvalidArgs => "InvalidArguments",
            Self::Unsupported => "NotImplemented",
            Self::WrongState | Self::Stale => "NotAvailable",
            Self::InProgress => "InProgress",
            Self::NotFound => "NotFound",
            Self::TooMany => "Busy",
            Self::Timeout => "Timedout",
            Self::Rejected | Self::Aborted | Self::Protocol => "Failed",
        }
    }
}
