//! IMS registration observations for one authenticated SIP dialog.
//!
//! The caller checks the NOTIFY's dialog, origin and media type. This library
//! never performs I/O, initiates registration or retries an action.
//! Each SIM and dialog needs independent state. Never log the XML or identities.
#![forbid(unsafe_code)]

mod document;
mod uri;
pub mod xml;

use std::fmt;
pub use uri::{uri_key, UriKey};

pub const MAX_BYTES: usize = 65_536;
pub const MAX_ROWS: usize = 256;

// All externally visible diagnostic values come from this closed vocabulary.
macro_rules! labels {
    ($name:ident { $($item:ident => $text:literal),+ $(,)? }) => {
        #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
        pub enum $name { $($item),+ }
        impl $name {
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$item => $text),+ }
            }
        }
        impl fmt::Display for $name {
            fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
                out.write_str(self.as_str())
            }
        }
    };
}

labels!(Verdict {
    Active => "active",
    Lost => "lost",
    Unknown => "unknown",
    Resync => "resync",
    Unchanged => "unchanged",
});

labels!(BindingEvent {
    Active => "active",
    Deactivated => "deactivated",
    Rejected => "rejected",
    Unregistered => "unregistered",
});

labels!(BindingDetail {
    ContentType => "content-type",
    Empty => "empty",
    Document => "document",
    InvalidRow => "invalid-row",
    Partial => "partial",
    NoRows => "full-no-rows",
    AorFormat => "full-aor-format",
    AorParams => "full-aor-params",
    AorOther => "full-aor-other",
    AorMixed => "full-aor-mixed",
    NoContact => "full-no-contact",
    UriFormat => "full-uri-format",
    UriParams => "full-uri-params",
    UriPort => "full-uri-port",
    UriOther => "full-uri-other",
    UriMixed => "full-uri-mixed",
});

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidUri;

impl fmt::Display for InvalidUri {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("unsupported registration URI")
    }
}

impl std::error::Error for InvalidUri {}

/// The latest synchronized inventory and this message's diagnostic observations.
/// A Lost verdict alone is not proof of network deregistration. Use the more
/// restrictive binding_event for that decision.
#[derive(Clone)]
pub struct RegInfo {
    aor: UriKey,
    contact: UriKey,
    version: Option<u32>,
    synced: bool,
    rows: document::Rows,
    binding_event: Option<BindingEvent>,
    detail: Option<BindingDetail>,
    profile: Option<String>,
}

impl fmt::Debug for RegInfo {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("RegInfo")
            .field("synced", &self.synced)
            .field("active_count", &self.active_count())
            .field("binding_event", &self.binding_event)
            .field("detail", &self.detail)
            .finish_non_exhaustive()
    }
}

impl RegInfo {
    pub fn new(aor: &str, contact_uri: &str) -> Result<Self, InvalidUri> {
        Ok(Self {
            aor: uri_key(aor).ok_or(InvalidUri)?,
            contact: uri_key(contact_uri).ok_or(InvalidUri)?,
            version: None,
            synced: false,
            rows: document::Rows::new(),
            binding_event: None,
            detail: None,
            profile: None,
        })
    }

    /// Start another dialog with the same validated identities.
    pub fn reset(&mut self) {
        self.version = None;
        self.synced = false;
        self.rows.clear();
        self.clear_observation();
    }

    fn clear_observation(&mut self) {
        self.binding_event = None;
        self.detail = None;
        self.profile = None;
    }

    pub fn aor(&self) -> &UriKey {
        &self.aor
    }
    pub fn matches_aor(&self, value: &str) -> bool {
        self.aor.matches(value)
    }
    pub fn version(&self) -> Option<u32> {
        self.version
    }
    pub fn synced(&self) -> bool {
        self.synced
    }
    pub fn active_count(&self) -> usize {
        self.rows.len()
    }
    pub fn binding_event(&self) -> Option<BindingEvent> {
        self.binding_event
    }
    pub fn detail(&self) -> Option<BindingDetail> {
        self.detail
    }
    pub fn profile(&self) -> Option<&str> {
        self.profile.as_deref()
    }

    /// Apply one complete document, retaining the previous inventory on error.
    /// A valid but discontinuous partial update forces a new full inventory.
    pub fn apply(&mut self, body: impl AsRef<[u8]>) -> Verdict {
        self.clear_observation();
        let update = match document::parse(body.as_ref(), self) {
            Err(reason) => {
                self.detail = Some(reason);
                return Verdict::Unknown;
            }
            Ok(None) => return Verdict::Unchanged,
            Ok(Some(update)) => update,
        };
        let contiguous =
            self.synced && self.version.and_then(|v| v.checked_add(1)) == Some(update.version);
        self.version = Some(update.version);
        if update.partial && !contiguous {
            self.detail = Some(BindingDetail::Partial);
            self.synced = false;
            self.rows.clear();
            return Verdict::Resync;
        }
        self.synced = true;
        self.rows = update.rows;
        if !update.matched {
            self.profile = update.profile;
            if update.partial {
                return Verdict::Unchanged;
            }
            self.detail = Some(update.missing);
            return Verdict::Unknown;
        }
        let active = !self.rows.is_empty();
        self.binding_event = update
            .unanimous
            .filter(|e| (*e == BindingEvent::Active) == active);
        if active {
            Verdict::Active
        } else {
            Verdict::Lost
        }
    }
}
