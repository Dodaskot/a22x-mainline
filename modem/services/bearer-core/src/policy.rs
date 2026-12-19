use crate::{Binding, Error, Slot};

pub const BEARER1: &str = "/org/freedesktop/ModemManager1/Bearer/0";
pub const MMS_BEARER: &str = "/org/freedesktop/ModemManager1/Bearer/1";
pub const BEARER2: &str = "/org/freedesktop/ModemManager1/Bearer/2";
pub const INTERFACE: &str = "a22x0";
pub const SUPPORTED_IP_FAMILIES: u32 = 1 | 2 | 4;
pub const IP_TIMEOUT_S: u32 = 20;
pub const BEARER_TYPE: u32 = 1;
pub const PROFILE_ID: i32 = -1;
/// MM Stats (a{sv}) is empty on this PDN. Do not invent traffic counters.
pub const STATS: &[(&str, u64)] = &[];
pub const RELOAD_STATS_SUPPORTED: bool = false;
/// No user-selected authentication on a modem-owned, already attached PDN.
pub const ALLOWED_AUTH: u32 = 0;
pub const CONNECTION_ERROR: (&str, &str) = ("", "");

pub const fn path(slot: Slot) -> &'static str {
    match slot {
        Slot::One => BEARER1,
        Slot::Two => BEARER2,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Target {
    All,
    Internet(Slot),
    Mms,
    Unknown,
}

pub fn target(object: &str) -> Target {
    match object {
        "/" => Target::All,
        BEARER1 => Target::Internet(Slot::One),
        BEARER2 => Target::Internet(Slot::Two),
        MMS_BEARER => Target::Mms,
        _ => Target::Unknown,
    }
}

impl Target {
    pub(crate) fn check(self, slot: Slot, disconnect: bool, mms: bool) -> Result<(), Error> {
        match self {
            Self::All if disconnect => Ok(()),
            Self::Internet(owner) if owner == slot => Ok(()),
            Self::Mms if slot == Slot::One && mms => Err(Error::Unsupported),
            _ => Err(Error::InvalidArgs),
        }
    }
}

/// MM dual stack is a distinct value. A mask of v4 | v6 is not a request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum Family {
    Ipv4 = 1,
    Ipv6 = 2,
    Dual = 4,
}

impl Family {
    pub fn requested(value: u32) -> Result<Option<Self>, Error> {
        match value {
            0 | u32::MAX => Ok(None),
            1 => Ok(Some(Self::Ipv4)),
            2 => Ok(Some(Self::Ipv6)),
            4 => Ok(Some(Self::Dual)),
            8 => Err(Error::Unsupported),
            _ => Err(Error::InvalidArgs),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u32)]
pub enum Roaming {
    Home = 1,
    Away = 6,
    #[default]
    Any = 7,
}

impl TryFrom<u32> for Roaming {
    type Error = Error;

    fn try_from(mask: u32) -> Result<Self, Error> {
        match mask {
            0 | 7 => Ok(Self::Any),
            1 => Ok(Self::Home),
            6 => Ok(Self::Away),
            // There is no separate partner indicator in the carrier sample.
            2..=5 => Err(Error::Unsupported),
            _ => Err(Error::InvalidArgs),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Options {
    pub roaming: Roaming,
    pub family: Option<Family>,
}

/// The original variant type is required even if its integer value would fit.
/// Unused values need not be materialized or copied by the adapter.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Value {
    Bool(bool),
    U32(u32),
    Other,
}

/// Validate entries in wire order, before a dictionary can collapse duplicates.
/// The MMS adapter must check its dedicated APN separately, before this call.
pub fn connection_options(fields: &[(&str, Value)]) -> Result<Options, Error> {
    if fields.len() > 64 {
        return Err(Error::TooMany);
    }
    let mut family = None;
    let mut roaming = None;
    for (i, &(key, value)) in fields.iter().enumerate() {
        if fields[..i].iter().any(|(old, _)| *old == key) {
            return Err(Error::InvalidArgs);
        }
        match (key, value) {
            ("ip-type", Value::U32(v)) => family = Family::requested(v)?,
            ("allow-roaming", Value::Bool(v)) if roaming.is_none() => {
                roaming = Some(if v { Roaming::Any } else { Roaming::Home });
            }
            ("roaming-allowance", Value::U32(v)) if roaming.is_none() => {
                roaming = Some(v.try_into()?);
            }
            ("ip-type" | "allow-roaming" | "roaming-allowance", _) => {
                return Err(Error::InvalidArgs)
            }
            ("apn-type", Value::U32(v)) if v & (1 << 3) != 0 => return Err(Error::Unsupported),
            // A fixed PDN never reconfigures its APN from a Simple request.
            _ => {}
        }
    }
    Ok(Options {
        roaming: roaming.unwrap_or_default(),
        family,
    })
}

/// Only construct a witness for an accepted, current card and packet sample.
/// For SIM1 use `Registration::primary` to validate the carrier fields.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Registration {
    pub binding: Binding,
    pub packet: i32,
    pub advertised: u32,
}

impl Registration {
    pub fn primary(binding: Binding, advertised: u32, row: &str) -> Option<Self> {
        if binding.slot != Slot::One {
            return None;
        }
        let mut values = [None; 6];
        let keys = [
            "registered",
            "state",
            "finished",
            "stop",
            "blocked",
            "error",
        ];
        for word in row.split_ascii_whitespace() {
            let (key, value) = word.split_once('=').unwrap_or((word, ""));
            let Some(i) = keys.iter().position(|k| *k == key) else {
                continue;
            };
            // Same auto-base semantics as the carrier counters. In particular
            // "02" is ambiguous and must not become a positive home witness.
            let value = value.strip_prefix('+').unwrap_or(value);
            let (base, digits) = match value.as_bytes() {
                [b'0', b'x' | b'X', ..] => (16, &value[2..]),
                [b'0', b'o' | b'O', ..] => (8, &value[2..]),
                [b'0', b'b' | b'B', ..] => (2, &value[2..]),
                [b'0', ..] if value.bytes().any(|d| d != b'0') => return None,
                _ => (10, value),
            };
            if digits.starts_with('+') {
                return None;
            }
            let n = u64::from_str_radix(digits, base).ok()?;
            if values[i].replace(n).is_some() {
                return None;
            }
        }
        let [Some(count), Some(state), Some(0), Some(0), Some(0), Some(0)] = values else {
            return None;
        };
        (count > 0).then_some(Self {
            binding,
            advertised,
            packet: state.try_into().ok()?,
        })
    }
}

/// An existing grant can only become more restrictive within an activation.
/// An unrestricted session need not have packet registration (e.g. CS fallback).
pub fn data_grant(
    binding: Binding,
    requested: Roaming,
    previous: Roaming,
    witness: Option<Registration>,
) -> Result<Roaming, Error> {
    if binding.generation == 0 {
        return Err(Error::Stale);
    }
    let mask = requested as u32 & previous as u32;
    if mask == Roaming::Any as u32 {
        return Ok(Roaming::Any);
    }
    let sample = witness
        .filter(|r| r.binding == binding)
        .ok_or(Error::WrongState)?;
    match (mask, sample.packet, sample.advertised) {
        (1, 2, 1 | 9) => Ok(Roaming::Home),
        (6, 6, 5 | 10) => Ok(Roaming::Away),
        _ => Err(Error::WrongState),
    }
}

/// Overlay the SIM2 data capability on the unmodified observer state.
pub fn secondary_state(base: i32, unlock_required: u32, connected: bool) -> i32 {
    match base {
        2 => 2, // locked
        _ if connected => 11,
        0 if unlock_required == 1 => 6, // READY, registration still unknown
        _ => base,
    }
}

/// Borrowed properties of *one* logical modem. Never mix peer observations.
#[derive(Clone, Copy, Default)]
pub struct StatusInput<'a> {
    pub state: i32,
    pub signal_quality: (u32, bool),
    pub access_technologies: u32,
    pub current_bands: &'a [u32],
    pub registration: Option<u32>,
    pub operator_code: &'a str,
    pub operator_name: &'a str,
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub struct SimpleStatus<'a> {
    pub state: u32,
    pub signal_quality: Option<(u32, bool)>,
    pub access_technologies: Option<u32>,
    pub current_bands: Option<&'a [u32]>,
    pub registration: Option<u32>,
    pub operator_code: Option<&'a str>,
    pub operator_name: Option<&'a str>,
}

pub fn simple_status(input: StatusInput<'_>) -> SimpleStatus<'_> {
    let mut output = SimpleStatus {
        state: input.state as u32,
        ..SimpleStatus::default()
    };
    if input.state >= 8 {
        output.signal_quality = Some(input.signal_quality);
        output.access_technologies = Some(input.access_technologies);
        output.current_bands = (!input.current_bands.is_empty()).then_some(input.current_bands);
        output.registration = input.registration;
        output.operator_code = (!input.operator_code.is_empty()).then_some(input.operator_code);
        output.operator_name = (!input.operator_name.is_empty()).then_some(input.operator_name);
    }
    output
}
