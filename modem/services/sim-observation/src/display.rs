// SPDX-License-Identifier: MIT
use super::{Domain, Error, Snapshot, Status};
use a22x_telephony::registration::MAX_RECORD;

/// A display field has no witness and must never be treated as a native Domain.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Reading {
    pub reg: u8,
    pub act: u8,
}
impl From<Domain> for Reading {
    fn from(d: Domain) -> Self {
        Self {
            reg: d.code,
            act: d.act,
        }
    }
}

/// Also represents the card-only and v1 observer formats. Those sources do
/// not establish any driver or card identity suitable for service use.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Sample {
    pub epoch: u64,
    pub events: u64,
    pub status: Status,
    pub cs: Option<Reading>,
    pub ps: Option<Reading>,
}
impl Sample {
    pub fn after(row: Snapshot, floor: u64) -> Self {
        let shown = |d: Domain| d.event > floor;
        Self {
            epoch: row.key().epoch,
            events: row.events(),
            status: row.status(),
            cs: row.cs().filter(|d| shown(*d)).map(Into::into),
            ps: row.ps().filter(|d| shown(*d)).map(Into::into),
        }
    }
}

/// Changing fields only. Other observer properties are fixed by the MM
/// adapter. No operator, subscriber identifier, selectable port or bearer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Display {
    pub modem_state: i32,
    pub registration: u32,
    pub access_technologies: u32,
    pub unlock_required: u32,
    pub active: bool,
    /// GSM/UMTS capability for a local settings surface, never a live RAT.
    pub capabilities: u32,
}
pub fn slot2_objects(sample: Sample) -> Option<Display> {
    let unlock_required = match sample.status {
        Status::Ready => 1,
        Status::Pin => 2,
        Status::Puk => 4,
        Status::Locked | Status::Blocked => 0,
        _ => return None,
    };
    let mut networks = 0;
    let mut access = 0;
    if sample.status == Status::Ready {
        for d in [sample.cs, sample.ps].into_iter().flatten() {
            networks |= match d.reg {
                2 => 1,
                6 => 2,
                _ => continue,
            };
            access |= match d.act {
                1 => 2,
                2 => 8,
                3 => 16,
                33 => 1 << 14,
                _ => 0,
            };
        }
    }
    Some(Display {
        modem_state: if unlock_required != 1 {
            2
        } else if networks != 0 {
            8
        } else {
            0
        },
        registration: match networks {
            1 => 1,
            2 => 5,
            _ => 4,
        },
        access_technologies: access,
        unlock_required,
        active: networks != 0,
        capabilities: 0,
    })
}

pub(crate) fn decimal(text: &str) -> Option<u64> {
    if text.is_empty()
        || text.len() > 20
        || (text.len() > 1 && text.starts_with('0'))
        || !text.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    text.parse().ok()
}
fn line(raw: &[u8]) -> Option<&str> {
    if raw.len() > MAX_RECORD || !raw.is_ascii() {
        return None;
    }
    std::str::from_utf8(raw).ok()?.strip_suffix('\n')
}
fn common_status(label: &str) -> Option<Status> {
    Some(match label {
        "READY" => Status::Ready,
        "PIN_REQUIRED" => Status::Pin,
        "PUK_REQUIRED" => Status::Puk,
        "CARD_NOT_PRESENT" => Status::Absent,
        "CARD_BLOCKED" => Status::Blocked,
        "CARD_ERROR" => Status::Error,
        "NO_REPORT" => Status::NoReport,
        _ => return None,
    })
}

fn v1(text: &str) -> Option<Sample> {
    let mut words = text.split(' ');
    let mut get = |prefix: &str| words.next()?.strip_prefix(prefix);
    if get("version=")? != "1" {
        return None;
    }
    let epoch = decimal(get("epoch=")?)?;
    let events = decimal(get("events=")?)?;
    let status = match get("status=")? {
        "LOCKED" => Status::Locked,
        "UNKNOWN" => Status::Unknown,
        s => common_status(s)?,
    };
    if epoch > events || epoch == 0 && (events != 0 || status != Status::NoReport) {
        return None;
    }
    let pair = |reg: &str, act: &str| {
        if (reg, act) == ("-1", "-1") {
            return Some(None);
        }
        if status != Status::Ready {
            return None;
        }
        Some(Some(Reading {
            reg: u8::try_from(decimal(reg)?).ok()?,
            act: u8::try_from(decimal(act)?).ok()?,
        }))
    };
    let cs = get("cs=")?;
    let ps = get("ps=")?;
    let cs = pair(cs, get("cs_act=")?)?;
    let ps = pair(ps, get("ps_act=")?)?;
    if words.next().is_some() {
        return None;
    }
    Some(Sample {
        epoch,
        events,
        status,
        cs,
        ps,
    })
}

pub fn slot2_v1(raw: &[u8]) -> Result<Sample, Error> {
    line(raw).and_then(v1).ok_or(Error::Protocol)
}

fn label_ok(label: &str) -> bool {
    (1..=24).contains(&label.len()) && label.bytes().all(|b| b.is_ascii_uppercase() || b == b'_')
}
/// Only the two-row interface can report INSIDE_PF_ERROR. Keep the
/// distinction even though both failures revoke service in native Status.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CardSnapshot {
    sample: Sample,
    inside_pf_error: bool,
}
impl CardSnapshot {
    pub fn sample(self) -> Sample {
        self.sample
    }
    pub fn label(self) -> &'static str {
        if self.inside_pf_error {
            "INSIDE_PF_ERROR"
        } else {
            status_label(self.sample.status)
        }
    }
}

pub fn status_label(status: Status) -> &'static str {
    match status {
        Status::Ready => "READY",
        Status::NoReport => "NO_REPORT",
        Status::Absent => "CARD_NOT_PRESENT",
        Status::Error => "CARD_ERROR",
        Status::Pin => "PIN_REQUIRED",
        Status::Puk => "PUK_REQUIRED",
        Status::Blocked => "CARD_BLOCKED",
        Status::Locked => "LOCKED",
        Status::Unknown => "UNKNOWN",
    }
}

fn card_row(text: &str, slot: &str) -> Option<CardSnapshot> {
    let mut fields = text.split(' ');
    if fields.next()? != slot {
        return None;
    }
    let name = fields.next()?;
    let status = match name {
        "LOCK_SC" | "LOCK_FD" | "LOCK_PN" | "LOCK_PU" | "LOCK_PP" | "LOCK_PC"
        | "SIM_LOCK_REQUIRED" => Status::Locked,
        "INSIDE_PF_ERROR" => Status::Error,
        n => common_status(n)?,
    };
    let events = decimal(fields.next()?.strip_prefix("events=")?)?;
    let latest = fields.next()?.strip_prefix("latest=")?;
    let query = fields.next()?.strip_prefix("query=")?;
    let init = matches!(latest, "INIT_COMPLETE" | "PB_INIT_COMPLETE");
    if fields.next().is_some()
        || !label_ok(query)
        || events > u32::MAX.into()
        || slot == "SIM2" && query != "NOT_SENT"
        || events == 0 && (name != "NO_REPORT" || latest != "NO_REPORT")
        || events > 0 && (latest == "NO_REPORT" || latest != name && !init)
        || events == 1 && init && name != "NO_REPORT"
    {
        return None;
    }
    Some(CardSnapshot {
        inside_pf_error: name == "INSIDE_PF_ERROR",
        sample: Sample {
            epoch: 0,
            events,
            status,
            cs: None,
            ps: None,
        },
    })
}

/// Validate both rows of the single coherent record. Only the second card
/// can contribute to the returned sample.
pub fn slot2_card_exact(raw: &[u8]) -> Result<CardSnapshot, Error> {
    let (a, b) = line(raw)
        .and_then(|v| v.split_once('\n'))
        .ok_or(Error::Protocol)?;
    card_row(a, "SIM1").ok_or(Error::Protocol)?;
    card_row(b, "SIM2").ok_or(Error::Protocol)
}

/// Service-neutral projection retained for existing readers. Use
/// slot2_card_exact for a lossless observation of display labels.
pub fn slot2_card(raw: &[u8]) -> Result<Sample, Error> {
    slot2_card_exact(raw).map(CardSnapshot::sample)
}
