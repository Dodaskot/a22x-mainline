use std::collections::BTreeSet;
use std::sync::{Arc, Weak};

use a22x_profile_index as index;

use super::Error;

/// Public, two-field override only. Reject any other shape before invoking
/// the general parser. Explicit names retain their original case.
pub fn explicit_apn(text: &str) -> Option<(u8, String)> {
    let text = text.trim_ascii();
    let (kind, rest) = text.split_once(|c: char| c.is_ascii_whitespace())?;
    // Restrict both tokens to ASCII. In particular, a non-ASCII separator
    // must not introduce another field when the D18 parser splits the row.
    if !kind.bytes().all(|b| b.is_ascii_alphanumeric())
        || !apn_core::valid_apn(rest.trim_ascii_start())
    {
        return None;
    }
    let selected = apn_core::apn_wanted(Some(text), || None)?;
    let (kind, name, ..) = selected.fields();
    Some((kind, name.to_owned()))
}

#[derive(Clone, Copy)]
pub enum File<'a> {
    Missing,
    Invalid,
    Bytes(&'a [u8]),
    /// Only the live initial policy carries this identity. A verified
    /// absence also has an identity, so adding and removing a policy cannot
    /// revive a previously prepared attach.
    ObservedInitial {
        bytes: Option<&'a [u8]>,
        revision: &'a Arc<()>,
    },
}

/// One consistent read of the owner's public profile configuration. Missing
/// and invalid files have different policy. Never truncate an oversized read.
#[derive(Clone, Copy)]
pub struct Inputs<'a> {
    pub data: File<'a>,
    pub initial: File<'a>,
    pub mbpi: &'a [u8],
    pub android: &'a [u8],
    pub override_exists: bool,
}

/// Union of the XML prefix set and the validated profile index, including
/// blocked rows. The latter are known networks but cannot select an APN.
pub struct Networks<'a> {
    xml: BTreeSet<Box<str>>,
    data: File<'a>,
}

impl Networks<'_> {
    /// Resolve a restored ordinal with the same bounded decoder and network
    /// predicate used by profile-home during a new lookup. No input is kept.
    pub fn resolve(
        &self,
        raw: &[u8],
        slot: super::Slot,
        lower: u32,
        upper: u32,
        index: u32,
    ) -> Result<super::Home, a22x_profile_home::Error> {
        a22x_profile_home::resolve(raw, slot, lower, upper, index, |key| self.known(key))
    }

    pub fn known(&self, home: &str) -> bool {
        self.xml.contains(home)
            || matches!(
                self.data.lookup(home),
                index::Indexed::Blocked | index::Indexed::Profile { .. }
            )
    }
}

impl<'a> File<'a> {
    fn lookup(self, home: &str) -> index::Indexed<'a> {
        match self {
            Self::Missing => index::Indexed::Absent,
            Self::Invalid | Self::ObservedInitial { .. } => index::Indexed::Invalid,
            Self::Bytes(raw) => index::data(raw, home),
        }
    }

    /// Retain only the identity, never the source or a subscriber value.
    pub fn revision(self) -> Option<Weak<()>> {
        match self {
            Self::ObservedInitial { revision, .. } => Some(Arc::downgrade(revision)),
            _ => None,
        }
    }

    pub fn confirms(self, prepared: Option<&Weak<()>>) -> bool {
        match (self.revision(), prepared) {
            (Some(current), Some(old)) => Weak::ptr_eq(&current, old),
            (None, None) => true,
            _ => false,
        }
    }
}

impl<'a> Inputs<'a> {
    /// Validate the complete index even before a home prefix is known.
    /// No row value is used from this validation-only lookup.
    pub fn networks(&self) -> Result<Networks<'a>, Error> {
        if matches!(self.data.lookup("00000"), index::Indexed::Invalid) {
            return Err(Error::Protocol);
        }
        let xml = a22x_profile_policy::networks(&providers(self.mbpi)?, self.android, Some(&[]))?;
        Ok(Networks {
            xml,
            data: self.data,
        })
    }
}

impl Inputs<'_> {
    /// Resolve one automatic profile from the pinned data index. A manual
    /// override closes this route even when the index also has a valid row.
    /// This does not read the override or consult either XML catalogue.
    pub fn indexed(&self, home: &str) -> Option<apn_core::Apn> {
        if self.override_exists {
            return None;
        }
        let index::Indexed::Profile { kind, name } = self.data.lookup(home) else {
            return None;
        };
        apn_core::apn_auto(
            home,
            apn_core::Indexed::Profile {
                kind,
                name: name.as_ref(),
            },
            None,
        )
    }

    /// Resolve only the requested network. Owned names from JSON escaping
    /// stay alive while apn-core borrows them, then drop with this call.
    pub fn select(&self, home: &str, build: bool) -> Selection {
        let data = self.data.lookup(home);
        let indexed = match &data {
            index::Indexed::Invalid => apn_core::Indexed::Invalid,
            index::Indexed::Absent => apn_core::Indexed::Absent,
            index::Indexed::Blocked => apn_core::Indexed::Blocked,
            index::Indexed::Profile { kind, name } => apn_core::Indexed::Profile {
                kind: *kind,
                name: name.as_ref(),
            },
        };
        let apn = apn_core::apn_auto(home, indexed, Some(self.android));
        let body = if build && !self.override_exists && apn.is_some() {
            let policy = match self.initial {
                File::Missing | File::ObservedInitial { bytes: None, .. } => index::Initial::Absent,
                File::Invalid => index::Initial::Invalid,
                File::Bytes(raw)
                | File::ObservedInitial {
                    bytes: Some(raw), ..
                } => index::initial(raw, home),
            };
            let initial = match &policy {
                index::Initial::Absent => apn_core::Initial::Absent,
                index::Initial::Invalid => apn_core::Initial::Invalid,
                index::Initial::Pair { source, target } => apn_core::Initial::Pair {
                    source: source.as_ref(),
                    target: target.as_ref(),
                },
            };
            apn_core::initial_profile(
                home,
                indexed,
                apn.as_ref().map(apn_core::Apn::fields),
                self.override_exists,
                initial,
                Some(self.android),
            )
        } else {
            None
        };
        Selection { apn, body }
    }
}

pub struct Selection {
    pub apn: Option<apn_core::Apn>,
    pub body: Option<[u8; apn_core::INITIAL_PROFILE_LEN]>,
}

// MBPI can carry this package-local prologue. The shared XML parser rejects
// DTDs. Omit only the known external declaration, without opening the DTD,
// and leave all other markup in place for ordinary validation.
fn providers(raw: &[u8]) -> Result<std::borrow::Cow<'_, [u8]>, Error> {
    use std::borrow::Cow;
    if raw.len() > a22x_profile_policy::MAX_CATALOGUE_BYTES {
        return Err(Error::TooMany);
    }
    let xml = std::str::from_utf8(raw).map_err(|_| Error::Protocol)?;
    let mut tail = xml.strip_prefix('\u{feff}').unwrap_or(xml);
    loop {
        tail = tail.trim_start_matches([' ', '\r', '\t', '\n']);
        if let Some(pi) = tail.strip_prefix("<?") {
            tail = pi.split_once("?>").ok_or(Error::Protocol)?.1;
        } else if let Some(comment) = tail.strip_prefix("<!--") {
            tail = comment.split_once("-->").ok_or(Error::Protocol)?.1;
        } else {
            break;
        }
    }
    let Some(decl) = tail.strip_prefix("<!DOCTYPE") else {
        return Ok(Cow::Borrowed(raw));
    };
    let (body, rest) = decl.split_once('>').ok_or(Error::Protocol)?;
    let mut fields = body
        .split([' ', '\r', '\t', '\n'])
        .filter(|s| !s.is_empty());
    if !body.starts_with([' ', '\r', '\t', '\n'])
        || fields.next() != Some("serviceproviders")
        || fields.next() != Some("SYSTEM")
        || !matches!(
            fields.next(),
            Some(
                "\"serviceproviders.2.dtd\""
                    | "'serviceproviders.2.dtd'"
                    | "\"serviceproviders.dtd\""
                    | "'serviceproviders.dtd'"
            )
        )
        || fields.next().is_some()
    {
        return Err(Error::Protocol);
    }
    let mut result = Vec::with_capacity(raw.len());
    result.extend_from_slice(&raw[..raw.len() - tail.len()]);
    result.extend_from_slice(b"<!---->");
    result.extend_from_slice(rest.as_bytes());
    Ok(Cow::Owned(result))
}
