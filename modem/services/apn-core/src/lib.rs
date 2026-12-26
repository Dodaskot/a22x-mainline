//! Stateless home-network APN selection for both SIMs.
//!
//! The owner supplies public catalogue bytes, the override presence bit, and
//! one lookup per fully validated profile index, all for the same home network.
//! No file, device, or network operations are performed here.

#![forbid(unsafe_code)]

mod catalogue;
mod common;

pub use common::CommonInternet;

pub use catalogue::{initial_from_catalogue, local_apn, MAX_CATALOGUE_BYTES};

use std::borrow::Cow;

pub const IP: u8 = 0x02;
pub const IPV6: u8 = 0x05;
pub const IPV4V6: u8 = 0x06;
pub const INITIAL_PROFILE_LEN: usize = 320;

/// Lookup in data_profiles_v1. Only a genuinely absent key (including a
/// missing legacy file) permits fallback to the local public catalogue.
#[derive(Clone, Copy)]
pub enum Indexed<'a> {
    Invalid,
    Absent,
    Blocked,
    Profile { kind: u8, name: &'a str },
}

/// Lookup in the optional initial_profiles_v1 policy. The owner maps failed
/// no-follow or regular-file checks, read errors and malformed data to Invalid.
/// Absent means no policy file, or no matching key in a valid policy.
#[derive(Clone, Copy)]
pub enum Initial<'a> {
    Invalid,
    Absent,
    Pair { source: &'a str, target: &'a str },
}

/// Protocol byte, APN, user and password. Borrowed only for immediate handoff.
pub type Fields<'a> = (u8, &'a str, &'a str, &'a str);

/// Owned, single selection. Deliberately has no Debug, Display, or Clone.
pub struct Apn {
    kind: u8,
    name: String,
    user: String,
    password: String,
}

impl Apn {
    pub fn fields(&self) -> Fields<'_> {
        (self.kind, &self.name, &self.user, &self.password)
    }
}

fn valid_home(home: &str) -> bool {
    matches!(home.len(), 5 | 6) && home.bytes().all(|b| b.is_ascii_digit())
}

/// Internet APN syntax from the profile index. A label uses at most 63
/// ASCII bytes, with hyphens permitted only in the interior.
pub fn valid_apn(name: &str) -> bool {
    (1..=99).contains(&name.len())
        && name.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

/// Select a unique automatic APN. The supplied lookup must be for `home`.
pub fn apn_auto(home: &str, indexed: Indexed<'_>, catalogue: Option<&[u8]>) -> Option<Apn> {
    if !valid_home(home) {
        return None;
    }
    match indexed {
        Indexed::Absent => local_apn(home, catalogue?),
        Indexed::Profile { kind, name }
            if matches!(kind, IP | IPV6 | IPV4V6) && valid_apn(name) =>
        {
            Some(Apn {
                kind,
                name: name.to_ascii_lowercase(),
                user: String::new(),
                password: String::new(),
            })
        }
        Indexed::Invalid | Indexed::Blocked | Indexed::Profile { .. } => None,
    }
}

fn lower_match(source: &str, lower: &str) -> bool {
    source.eq_ignore_ascii_case(lower) && !lower.bytes().any(|b| b.is_ascii_uppercase())
}

/// Resolve the optional owner-selected attach APN. The normal data APN is
/// reused only when the policy is absent for this home network.
pub fn initial_name<'a>(
    home: &str,
    data_name: &'a str,
    initial: Initial<'_>,
    catalogue: Option<&[u8]>,
) -> Option<Cow<'a, str>> {
    match initial {
        Initial::Invalid => None,
        Initial::Absent => Some(Cow::Borrowed(data_name)),
        Initial::Pair { source, target } => {
            if !valid_home(home)
                || !valid_apn(source)
                || !valid_apn(target)
                || source.eq_ignore_ascii_case(target)
                || !lower_match(source, data_name)
            {
                return None;
            }
            let target = target.to_ascii_lowercase();
            initial_from_catalogue(home, &target, catalogue?)?;
            Some(Cow::Owned(target))
        }
    }
}

/// Encode only the unambiguous anonymous dual-stack initial profile. The
/// owner passes lexists semantics for the override, including a broken link.
/// The returned bytes contain no state from a previous card or invocation.
pub fn initial_profile(
    home: &str,
    indexed: Indexed<'_>,
    wanted: Option<Fields<'_>>,
    override_exists: bool,
    initial: Initial<'_>,
    catalogue: Option<&[u8]>,
) -> Option<[u8; INITIAL_PROFILE_LEN]> {
    let Indexed::Profile { kind: IPV4V6, name } = indexed else {
        return None;
    };
    if override_exists || !valid_home(home) || !valid_apn(name) {
        return None;
    }
    let (IPV4V6, data_name, "", "") = wanted? else {
        return None;
    };
    if !lower_match(name, data_name) {
        return None;
    }
    let name = initial_name(home, data_name, initial, catalogue)?;
    let mut profile = [0; INITIAL_PROFILE_LEN];
    profile[..2].copy_from_slice(&[1, 1]);
    profile[4..4 + name.len()].copy_from_slice(name.as_bytes());
    profile[105..109].copy_from_slice(&(17_u32 | 4).to_le_bytes());
    profile[109..111].copy_from_slice(&[IPV4V6, IP]);
    Some(profile)
}

/// Resolve the requested APN from an already supplied override or an
/// automatic lookup. An explicit but malformed override suppresses lookup.
/// The caller controls absence, file admission and any later handoff.
/// A selection alone never authorizes an attach or a modem operation.
pub fn apn_wanted(
    override_text: Option<&str>,
    automatic: impl FnOnce() -> Option<Apn>,
) -> Option<Apn> {
    let Some(text) = override_text else {
        return automatic();
    };
    // Python str.split also treats the four ASCII separators as whitespace.
    let mut fields = text
        .split(|c: char| c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}'))
        .filter(|s| !s.is_empty());
    let kind = match fields.next()? {
        "ip" => IP,
        "ipv6" => IPV6,
        "ipv4v6" => IPV4V6,
        _ => return None,
    };
    // A manual name is case-sensitive. Catalogue normalization applies only
    // to the automatic branch.
    let name = fields.next()?;
    let (user, password) = match (fields.next(), fields.next(), fields.next()) {
        (None, None, None) => ("", ""),
        (Some(user), Some(password), None) => (user, password),
        _ => return None,
    };
    let optional = |value: &str| match value {
        "-" => String::new(),
        value => value.to_owned(),
    };
    Some(Apn {
        kind,
        name: name.to_owned(),
        user: optional(user),
        password: optional(password),
    })
}
