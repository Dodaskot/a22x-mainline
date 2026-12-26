//! SMS-STATUS-REPORT (3GPP TS 23.040 9.2.2.3) and the submission ledger.
//!
//! The D18 inbox decoder returns `Ok(None)` for every non-DELIVER TPDU and
//! the sms-service record path drops that `None`: before this module nothing
//! consumed a status report, so the MM child kept `DeliveryState=0x100`.
//! "Submitted" (modem accepted the part) and "delivered" (a matching report
//! with TP-ST 0x00) are separate facts here. No I/O, no bus.
use crate::decode::{number, timestamp};
use crate::{Binding, Error};

const MAX_FRAME: usize = 6 + u8::MAX as usize;
/// Reports older than this after submission/validity are not matched.
pub const RETAIN_NS: u64 = 3 * 86400 * 1_000_000_000;
const MAX_OPEN: usize = 256;

/// Deliberately no Debug: the recipient is private.
pub struct Report {
    pub reference: u8,
    pub recipient: String,
    pub sent_at: String,
    pub discharged_at: String,
    pub status: u8,
}

/// Parse one D18 frame. Other TPDU types return Ok(None).
pub fn decode_report(frame: &[u8]) -> Result<Option<Report>, Error> {
    let bad = Error::Protocol;
    if !(8..=MAX_FRAME).contains(&frame.len())
        || frame[0] != 2
        || frame.len() != 6 + frame[5] as usize
    {
        return Err(bad);
    }
    let p = frame.get(7 + frame[6] as usize..).ok_or(bad)?;
    let &[flags, reference, digits, toa, ..] = p else {
        return Err(bad);
    };
    if flags & 3 != 2 {
        return Ok(None);
    }
    let digits = usize::from(digits);
    let end = 4 + digits.div_ceil(2);
    let address = p.get(4..end).ok_or(bad)?;
    let sent = p.get(end..end + 7).ok_or(bad)?;
    let done = p.get(end + 7..end + 14).ok_or(bad)?;
    let status = *p.get(end + 14).ok_or(bad)?;
    Ok(Some(Report {
        reference,
        recipient: number(address, toa, digits)?,
        sent_at: timestamp(sent),
        discharged_at: timestamp(done),
        status,
    }))
}

/// What a TP-ST value proves (TS 23.040 9.2.3.15).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    /// 0x00: received by the SME. The only value that means delivered.
    Delivered,
    /// 0x01: forwarded, delivery not confirmed. 0x02: replaced by the SC.
    Unconfirmed,
    Replaced,
    /// 0x20..=0x3f: temporary error, the SC is still trying. Not final.
    Trying,
    /// 0x40..=0x5f permanent, 0x60..=0x7f temporary but the SC gave up.
    Failed,
    /// Reserved or unassigned. Never shown as delivered or failed.
    Unknown,
}

impl Outcome {
    pub fn of(status: u8) -> Self {
        match status {
            0x00 => Self::Delivered,
            0x01 => Self::Unconfirmed,
            0x02 => Self::Replaced,
            0x20..=0x3f => Self::Trying,
            0x40..=0x7f => Self::Failed,
            _ => Self::Unknown,
        }
    }

    pub fn is_final(self) -> bool {
        !matches!(self, Self::Trying | Self::Unknown)
    }
}

/// MM_SMS_DELIVERY_STATE. TP-ST values map one to one; 0x100 is unknown.
pub fn mm_delivery_state(status: u8) -> u32 {
    match Outcome::of(status) {
        Outcome::Unknown => 0x100,
        _ => u32::from(status),
    }
}

/// Aggregate for one message (all parts).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Summary {
    /// Accepted by the modem, no report yet. Never "delivered".
    Submitted,
    /// Some parts reported Trying/Unconfirmed, none failed.
    InProgress,
    Delivered,
    Failed,
    Replaced,
    /// Validity elapsed without a final report: neither delivered nor failed.
    Lapsed,
}

/// Same-recipient test without country tables: digits only; equal, or the
/// shorter (at least seven digits) is the longer without its leading zero /
/// country prefix, i.e. a suffix of it.
pub fn same_address(a: &str, b: &str) -> bool {
    let d = |s: &str| -> String { s.chars().filter(char::is_ascii_digit).collect() };
    let (a, b) = (d(a), d(b));
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b {
        return true;
    }
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let short = short.strip_prefix('0').unwrap_or(&short);
    short.len() >= 7 && long.ends_with(short)
}

struct Part {
    reference: Option<u8>,
    state: Option<u8>,
}

struct Entry {
    owner: Binding,
    id: u64,
    recipient: String,
    parts: Vec<Part>,
    submitted_ns: u64,
    expires_ns: Option<u64>,
    /// A newer open submission reused one of these references.
    superseded: bool,
    lapsed: bool,
}

impl Entry {
    fn summary(&self) -> Summary {
        let outcomes: Vec<_> = self
            .parts
            .iter()
            .map(|p| p.state.map(Outcome::of))
            .collect();
        if outcomes.contains(&Some(Outcome::Failed)) {
            Summary::Failed
        } else if outcomes.iter().all(|o| *o == Some(Outcome::Delivered)) {
            Summary::Delivered
        } else if outcomes.contains(&Some(Outcome::Replaced)) {
            Summary::Replaced
        } else if self.lapsed {
            Summary::Lapsed
        } else if outcomes
            .iter()
            .any(|o| matches!(o, Some(Outcome::Trying | Outcome::Unconfirmed)))
        {
            Summary::InProgress
        } else {
            Summary::Submitted
        }
    }

    /// MM DeliveryState of the whole message: Delivered only when every part
    /// is; the first failing part's code on failure; a temporary status while
    /// the SC is still trying; otherwise unknown (0x100).
    fn mm_state(&self) -> u32 {
        let of = |want: fn(Outcome) -> bool| {
            self.parts
                .iter()
                .filter_map(|p| p.state)
                .find(|s| want(Outcome::of(*s)))
        };
        let status = match self.summary() {
            Summary::Delivered => Some(0),
            Summary::Failed => of(|o| o == Outcome::Failed),
            Summary::Replaced => Some(2),
            _ => of(|o| matches!(o, Outcome::Trying | Outcome::Unconfirmed)),
        };
        status.map_or(0x100, mm_delivery_state)
    }

    fn open(&self) -> bool {
        !self.superseded
            && !self.lapsed
            && self.parts.iter().any(|p| {
                p.reference.is_some() && !p.state.is_some_and(|s| Outcome::of(s).is_final())
            })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Verdict {
    /// Update the existing SMS object. Never create an incoming message.
    Update {
        id: u64,
        summary: Summary,
        mm_state: u32,
    },
    /// Final report repeated for a part that already has a final state.
    Duplicate,
    /// Nothing proves which submission this is. Drop it, create nothing.
    Unmatched,
    /// Binding is not the current generation of its lane.
    Stale,
}

/// One owner. Submissions must be recorded only after the modem confirmed the
/// part and returned the reference actually used on air.
#[derive(Default)]
pub struct Ledger {
    generation: [u64; 2],
    active: [bool; 2],
    entries: Vec<Entry>,
}

impl Ledger {
    fn live(&self, owner: Binding) -> bool {
        self.active[owner.slot as usize] && self.generation[owner.slot as usize] == owner.generation
    }

    pub fn bind(&mut self, owner: Binding) -> Result<(), Error> {
        let g = &mut self.generation[owner.slot as usize];
        if owner.generation < *g
            || (owner.generation == *g && !self.active[owner.slot as usize] && *g != 0)
        {
            return Err(Error::Stale);
        }
        self.active[owner.slot as usize] = true;
        if owner.generation > *g {
            let slot = owner.slot;
            self.entries.retain(|e| e.owner.slot != slot);
        }
        *g = owner.generation;
        Ok(())
    }

    /// `references[i]` is the confirmed TP-MR of part i, None when the modem
    /// gave none (that part can never be matched, so it can never be
    /// Delivered). `validity_s` is the requested lifetime, not a promise.
    pub fn submitted(
        &mut self,
        owner: Binding,
        id: u64,
        recipient: &str,
        references: &[Option<u8>],
        now_ns: u64,
        validity_s: Option<u32>,
    ) -> Result<(), Error> {
        if owner.generation == 0 || !self.live(owner) {
            return Err(Error::Stale);
        }
        if references.is_empty() || references.len() > 255 || recipient.is_empty() {
            return Err(Error::InvalidArgs);
        }
        if self.entries.len() >= MAX_OPEN {
            self.entries
                .retain(|e| e.open() || now_ns < e.submitted_ns.saturating_add(RETAIN_NS));
            if self.entries.len() >= MAX_OPEN {
                return Err(Error::TooMany);
            }
        }
        // A reused reference on this lane makes every older holder ambiguous.
        for old in &mut self.entries {
            if old.owner == owner
                && old.parts.iter().any(|p| {
                    p.reference.is_some() && p.state.is_none() && references.contains(&p.reference)
                })
            {
                old.superseded = true;
            }
        }
        self.entries.push(Entry {
            owner,
            id,
            recipient: recipient.to_owned(),
            parts: references
                .iter()
                .map(|&reference| Part {
                    reference,
                    state: None,
                })
                .collect(),
            submitted_ns: now_ns,
            expires_ns: validity_s.map(|s| now_ns.saturating_add(u64::from(s) * 1_000_000_000)),
            superseded: false,
            lapsed: false,
        });
        Ok(())
    }

    pub fn knows(&self, id: u64) -> bool {
        self.entries.iter().any(|e| e.id == id)
    }

    pub fn summary(&self, owner: Binding, id: u64) -> Option<Summary> {
        self.entries
            .iter()
            .find(|e| e.owner == owner && e.id == id)
            .map(Entry::summary)
    }

    /// Apply a decoded report received on `owner`'s lane.
    pub fn report(&mut self, owner: Binding, now_ns: u64, r: &Report) -> Verdict {
        if !self.live(owner) {
            return Verdict::Stale;
        }
        let mut seen_final = false;
        let hit = self.entries.iter_mut().rev().find(|e| {
            e.owner == owner
                && !e.superseded
                && now_ns <= e.submitted_ns.saturating_add(RETAIN_NS)
                && same_address(&e.recipient, &r.recipient)
                && e.parts.iter().any(|p| p.reference == Some(r.reference))
        });
        let Some(e) = hit else {
            return Verdict::Unmatched;
        };
        // Several parts may hold the same reference only if they were
        // submitted that way. Update the first part not yet final.
        let part = e
            .parts
            .iter_mut()
            .filter(|p| p.reference == Some(r.reference))
            .find(|p| {
                let f = p.state.is_some_and(|s| Outcome::of(s).is_final());
                seen_final |= f;
                !f
            });
        let Some(part) = part else {
            return Verdict::Duplicate;
        };
        if Outcome::of(r.status) == Outcome::Unknown {
            // Reserved value: remember nothing, claim nothing.
            return Verdict::Unmatched;
        }
        part.state = Some(r.status);
        e.lapsed = false;
        Verdict::Update {
            id: e.id,
            summary: e.summary(),
            mm_state: e.mm_state(),
        }
    }

    /// Mark open submissions whose validity ended without a final report.
    /// They stay matchable: the SC may still send a late (e.g. 0x46) report.
    pub fn expire(&mut self, now_ns: u64) -> Vec<u64> {
        let mut ids = vec![];
        for e in &mut self.entries {
            if !e.lapsed && !e.superseded && e.expires_ns.is_some_and(|t| now_ns > t) && e.open() {
                e.lapsed = true;
                ids.push(e.id);
            }
        }
        ids
    }

    pub fn interrupt(&mut self, owner: Binding) {
        self.entries.retain(|e| e.owner != owner);
        if self.generation[owner.slot as usize] == owner.generation {
            self.active[owner.slot as usize] = false;
        }
    }
}

/// Message type indicator of a D18 frame (0 DELIVER, 1 SUBMIT/other, 2 STATUS
/// REPORT), None when the frame is malformed. Reads no content.
pub fn mti(frame: &[u8]) -> Option<u8> {
    if !(8..=MAX_FRAME).contains(&frame.len())
        || frame[0] != 2
        || frame.len() != 6 + frame[5] as usize
    {
        return None;
    }
    frame.get(7 + frame[6] as usize).map(|f| f & 3)
}

/// Passive per-lane counters of admitted PDUs by type. No content, no
/// numbers, no timestamps: only totals since the process started.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct PduCounts {
    pub deliver: u32,
    pub status_report: u32,
    /// MTI 1 or 3, or a frame too short to classify.
    pub other: u32,
    /// Status reports that updated a message / were dropped as unmatched.
    pub matched: u32,
    pub unmatched: u32,
}

impl PduCounts {
    pub fn note(&mut self, frame: &[u8]) {
        let slot = match mti(frame) {
            Some(0) => &mut self.deliver,
            Some(2) => &mut self.status_report,
            _ => &mut self.other,
        };
        *slot = slot.saturating_add(1);
    }
}

/// Rate limit for the passive PDU counter line: a line per lane only when a
/// number changed since the last line, and at most once a minute.
pub const COUNT_LOG_INTERVAL_NS: u64 = 60_000_000_000;

#[derive(Default)]
pub struct CountLog {
    last: [PduCounts; 2],
    at: [Option<u64>; 2],
}

impl CountLog {
    /// The journal line for `slot` (0 or 1) when one is due. Only totals:
    /// no numbers, text, references or timestamps.
    pub fn due(&mut self, slot: usize, now_ns: u64, counts: PduCounts) -> Option<String> {
        if counts == self.last[slot]
            || self.at[slot].is_some_and(|t| now_ns.saturating_sub(t) < COUNT_LOG_INTERVAL_NS)
        {
            return None;
        }
        self.last[slot] = counts;
        self.at[slot] = Some(now_ns);
        Some(format!(
            "a22x-modemd: sms pdus sim{} deliver={} status_report={} other={} matched={} unmatched={}",
            slot + 1,
            counts.deliver,
            counts.status_report,
            counts.other,
            counts.matched,
            counts.unmatched
        ))
    }
}
