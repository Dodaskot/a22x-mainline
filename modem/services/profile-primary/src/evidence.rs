use super::Error;
use std::collections::BTreeMap;

const MAX_READ: usize = 8192;

// n084-io accepts only the lower-case subset of the public policy syntax.
// Never rewrite an explicit name to make it eligible for a Set.
pub(crate) fn set_name(name: &str) -> bool {
    apn_core::valid_apn(name) && !name.bytes().any(|b| b.is_ascii_uppercase())
}

fn fields(raw: &[u8]) -> Result<BTreeMap<&str, &str>, Error> {
    if raw.is_empty() || raw.len() > MAX_READ || !raw.is_ascii() || raw.contains(&0) {
        return Err(Error::Protocol);
    }
    let mut map = BTreeMap::new();
    for word in std::str::from_utf8(raw)
        .map_err(|_| Error::Protocol)?
        .split_ascii_whitespace()
    {
        let (key, value) = word.split_once('=').ok_or(Error::Protocol)?;
        if key.is_empty() || map.insert(key, value).is_some() {
            return Err(Error::Protocol);
        }
    }
    Ok(map)
}

/// Bounded APN_CTL summary only. Unknown fields also participate in equality
/// because a later read must match the complete original dictionary.
#[derive(Eq, PartialEq)]
pub struct Control {
    data: Box<str>,
    kind: u8,
    no_auth: bool,
    pending: bool,
    clean: bool,
    anonymous: bool,
    empty: bool,
    next: Option<u32>,
    revision: Option<u32>,
    canonical: Box<str>,
}

impl Control {
    pub fn parse(raw: &[u8]) -> Result<Self, Error> {
        let row = fields(raw)?;
        let get = |key| row.get(key).copied().ok_or(Error::Protocol);
        let protocol = get("type")?;
        let kind = u8::from_str_radix(
            protocol
                .strip_prefix("0x")
                .or_else(|| protocol.strip_prefix("0X"))
                .unwrap_or(protocol),
            16,
        )
        .map_err(|_| Error::Protocol)?;
        let pending = match get("pending")? {
            "0" => false,
            "1" => true,
            _ => return Err(Error::Protocol),
        };
        let length = |key| get(key)?.parse::<u32>().map_err(|_| Error::Protocol);
        let no_auth = (length("user_len")?, length("pass_len")?) == (0, 0);
        let idle = [
            ("pending", "0"),
            ("reopen", "0"),
            ("auth", "0x00"),
            ("user_len", "0"),
            ("pass_len", "0"),
        ]
        .iter()
        .all(|(key, value)| row.get(key) == Some(value));
        let clean = idle && protocol == "0x06";
        let anonymous = idle && matches!(protocol, "0x02" | "0x05" | "0x06") && row.len() == 8;
        let count = row.get("set").copied().unwrap_or_default();
        let empty =
            idle && row.len() == 8 && protocol == "0x00" && count == "0" && get("apn")?.is_empty();
        let parsed = count
            .parse::<u32>()
            .ok()
            .filter(|_| count.len() <= 10 && count.bytes().all(|b| b.is_ascii_digit()));
        let next = if row.contains_key("epoch") {
            None
        } else {
            parsed.and_then(|n| n.checked_add(1))
        };
        let revision = parsed.filter(|_| count.len() == 1 || !count.starts_with('0'));
        let data = get("apn")?.into();
        let mut canonical = String::with_capacity(raw.len());
        for (k, v) in row {
            canonical.push_str(k);
            canonical.push('=');
            canonical.push_str(v);
            canonical.push('\n');
        }
        Ok(Self {
            data,
            kind,
            no_auth,
            pending,
            clean,
            anonymous,
            empty,
            next,
            revision,
            canonical: canonical.into_boxed_str(),
        })
    }
    /// Compare a previously validated control record with the exact selected
    /// APN. This checks only the local template. A session, a revision change
    /// and permission to replace it all need separate evidence from MM.
    /// No access point is named, so the network gives the card's default.
    pub fn network_default(&self) -> bool {
        self.data.is_empty() && self.no_auth && !self.pending && self.revision.is_some()
    }

    pub fn matches_apn(&self, selected: &super::Apn<'_>) -> bool {
        self.anonymous
            && self.revision.is_some()
            && super::Apn::new(self.kind, &self.data, "", "")
                .is_ok_and(|current| current.fields() == selected.fields())
    }

    pub(crate) fn same(&self, kind: u8, name: &str) -> bool {
        self.kind == kind && self.data.as_ref() == name && self.no_auth
    }
    /// The owner has independently parsed an idle n086 template. Require
    /// that exact, incrementable revision here too, including a blank boot
    /// template only at set=0.
    pub(crate) fn explicit_set(&self, revision: u32) -> bool {
        self.revision == Some(revision)
            && self.next.is_some()
            && (self.empty
                || self.anonymous
                    && (set_name(&self.data) || revision == 0 && self.data.is_empty()))
    }
    pub(crate) fn pending(&self) -> bool {
        self.pending
    }
    pub(crate) fn next(&self) -> Option<u32> {
        self.next
    }
    pub(crate) fn confirms(&self, revision: u32) -> bool {
        self.clean && self.revision == Some(revision)
    }
}

/// Each affirmative field requires independent evidence from the owner.
#[derive(Clone, Copy, Default)]
pub struct Idle {
    pub owns_bus_name: bool,
    pub radio_on: bool,
    pub data_enabled: bool,
    pub no_call: bool,
    pub ims_voice_free: bool,
    pub ims_unregistered: bool,
    pub ims_not_stopping: bool,
    pub voice_idle: bool,
    pub outbox_empty: bool,
    pub mms_idle: bool,
    pub no_ussd: bool,
    pub no_ussi: bool,
    pub ussd_state: u32,
    pub allowed_modes: u32,
}
impl Idle {
    pub(crate) fn allows(self) -> bool {
        self.owns_bus_name
            && self.radio_on
            && self.data_enabled
            && self.no_call
            && self.ims_voice_free
            && self.ims_unregistered
            && self.ims_not_stopping
            && self.voice_idle
            && self.outbox_empty
            && self.mms_idle
            && self.no_ussd
            && self.no_ussi
            && self.ussd_state == 1
            && self.allowed_modes & 8 != 0
    }
}

/// A missing or malformed state cannot prove the legacy registration gate.
#[derive(Clone, Copy)]
pub struct Legacy {
    first_ms: u64,
    lte: bool,
    eligible: bool,
}
impl Legacy {
    pub fn parse(raw: &[u8]) -> Result<Self, Error> {
        let row = fields(raw)?;
        let get = |key| row.get(key).copied().ok_or(Error::Protocol);
        let first_ms = get("t_first")?
            .parse::<u64>()
            .map_err(|_| Error::Protocol)?;
        let registered = matches!(get("state")?, "2" | "6");
        let act = get("act")?;
        let mask = get("registered")?;
        let lte =
            registered && act == "33" && mask.parse::<u32>().map_err(|_| Error::Protocol)? & 8 != 0;
        let eligible = registered
            && matches!(act.parse::<u8>(), Ok(1..=3))
            && mask == "12"
            && get("pdn")? == "5"
            && ["blocked", "stop", "finished", "error", "sms_bad"]
                .iter()
                .all(|key| row.get(key) == Some(&"0"))
            && get("sms_seen")? == get("sms_acked")?;
        Ok(Self {
            first_ms,
            lte,
            eligible,
        })
    }
    pub(crate) fn gate(self, monotonic_ns: u64) -> Gate {
        if self.first_ms == 0 {
            return Gate::Wait;
        }
        let Some(start) = self
            .first_ms
            .checked_add(16_000)
            .and_then(|ms| ms.checked_mul(1_000_000))
        else {
            return Gate::Wait;
        };
        if monotonic_ns < start {
            Gate::Until(start)
        } else if self.lte {
            Gate::Done
        } else if self.eligible {
            Gate::Open
        } else {
            Gate::Wait
        }
    }
}
pub(crate) enum Gate {
    Wait,
    Until(u64),
    Done,
    Open,
}
