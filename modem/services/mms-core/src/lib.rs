//! Dedicated MMS bearer policy and WAP push parsing. Inputs come from one
//! runtime owner. This crate has no transport, clock, file or D-Bus access.
//!
//! ```
//! use a22x_mms_core::{State, Method, MMS_APN_TYPE};
//! let bridge = State::default();
//! assert!(bridge.reserved(Method::Connect { apn_type: MMS_APN_TYPE, apn: None }));
//! assert!(bridge.paths(true, "primary", "secondary").eq(["primary"]));
//! assert!(bridge.deadline_ns().is_none());
//! ```
#![forbid(unsafe_code)]

mod bridge;
mod profile;
mod push;

pub use a22x_telephony::subscription::{Binding, Slot};
pub use a22x_telephony::Error;
pub use bridge::*;
pub use profile::{select_profile, Database, Profile, Protocol, MAX_DATABASE_SIZE};
pub use push::*;

macro_rules! reasons {
    ($($kind:ident => $text:literal),+ $(,)?) => {
        /// Closed set of failure codes. No input string is ever an error.
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        pub enum Unavailable { $($kind,)+ }
        impl Unavailable {
            pub const fn code(self) -> &'static str {
                match self { $(Self::$kind => $text,)+ }
            }
        }
    };
}

reasons! {
    BadEndpoint => "bad_endpoint",
    BadProxy => "bad_proxy",
    BadMmsc => "bad_mmsc",
    BadApn => "bad_apn",
    UnknownProtocol => "unknown_protocol",
    AuthenticationRequired => "authentication_required",
    MissingMmsc => "missing_mmsc",
    AmbiguousSettings => "ambiguous_settings",
    UnknownAvailability => "unknown_availability",
    MixedRole => "mixed_role",
    UnresolvedQualifier => "unresolved_qualifier",
    UnreadableDatabase => "unreadable_database",
    DatabaseSize => "database_size",
    MalformedDatabase => "malformed_database",
    MissingHome => "missing_home",
    NoProfile => "no_profile",
    AmbiguousProfile => "ambiguous_profile",
    BadPrefix => "bad_prefix",
    BadDns => "bad_dns",
    BadAddress => "bad_address",
    StaleRequest => "stale_request",
    WrongRole => "wrong_role",
    NotReady => "not_ready",
    ExpiredContext => "expired_context",
    ReservedSession => "reserved_session",
    ReservedInterface => "reserved_interface",
    WrongApn => "wrong_apn",
    NoAddress => "no_address",
    WrongFamily => "wrong_family",
    InProgress => "in_progress",
    SimUnavailable => "sim_unavailable",
    AmbiguousBearer => "ambiguous_bearer",
    StaleConfirmation => "stale_confirmation",
    LinkChanged => "link_changed",
    PathInUse => "path_in_use",
    ExportFailed => "export_failed",
}

impl From<Unavailable> for Error {
    fn from(reason: Unavailable) -> Self {
        use Unavailable::*;
        match reason {
            InProgress | PathInUse => Self::InProgress,
            StaleRequest | StaleConfirmation => Self::Stale,
            NotReady | SimUnavailable | LinkChanged => Self::WrongState,
            ExpiredContext => Self::Timeout,
            NoProfile => Self::NotFound,
            UnknownProtocol
            | WrongRole
            | MixedRole
            | AuthenticationRequired
            | UnresolvedQualifier => Self::Unsupported,
            UnreadableDatabase | ExportFailed => Self::Rejected,
            _ => Self::InvalidArgs,
        }
    }
}
