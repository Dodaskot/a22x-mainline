//! The n084 SIM2 observation contract. A valid snapshot is evidence only.
//! The caller still owns driver health, generation and device cross-checks.
use std::str;

pub const MAX_RECORD: usize = 512;
/// Network registration ACT decoded as NR by the device RIL. This value
/// belongs to the access field, not to the user-selected network mode.
pub const ACT_NR: u8 = 36;
/// How long a circuit registration has to last before the LTE profile may be
/// sent without a packet one. D18 waited 20 s. In roaming the packet domain
/// searches for minutes on 2G, and only that profile takes the card to LTE.
pub const CS_GRACE_NS: u64 = 2_000_000_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status {
    NoReport,
    Unknown,
    Ready,
    Absent,
    Error,
    Pin,
    Puk,
    Blocked,
    Locked,
}

impl Status {
    fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "NO_REPORT" => Self::NoReport,
            "UNKNOWN" => Self::Unknown,
            "READY" => Self::Ready,
            "CARD_NOT_PRESENT" => Self::Absent,
            "CARD_ERROR" => Self::Error,
            "PIN_REQUIRED" => Self::Pin,
            "PUK_REQUIRED" => Self::Puk,
            "CARD_BLOCKED" => Self::Blocked,
            "LOCKED" => Self::Locked,
            _ => return None,
        })
    }
}

/// A report belongs to its own event. Missing reports have no code or RAT.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Domain {
    pub event: u64,
    pub code: u8,
    pub act: u8,
}

impl Domain {
    fn decode(event: u64, code: &str, act: &str) -> Result<Option<Self>, BadRecord> {
        if event == 0 && code == "-1" && act == "-1" {
            return Ok(None);
        }
        let byte = |s| u8::try_from(decimal(s)?).map_err(|_| BadRecord::Range);
        if event == 0 {
            return Err(BadRecord::Evidence);
        }
        Ok(Some(Self {
            event,
            code: byte(code)?,
            act: byte(act)?,
        }))
    }

    pub fn registered(self) -> bool {
        matches!(self.code, 2 | 6)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CardKey {
    pub run_ns: u64,
    pub epoch: u64,
    pub card_event: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BadRecord {
    Format,
    Range,
    Evidence,
    Regression,
    Clock,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Snapshot {
    key: CardKey,
    boundary: u64,
    events: u64,
    status: Status,
    cs: Option<Domain>,
    ps: Option<Domain>,
}

fn decimal(s: &str) -> Result<u64, BadRecord> {
    if s.is_empty()
        || s.len() > 20
        || (s.len() > 1 && s.starts_with('0'))
        || !s.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(BadRecord::Format);
    }
    s.parse().map_err(|_| BadRecord::Range)
}

impl Snapshot {
    pub fn key(self) -> CardKey {
        self.key
    }
    pub fn events(self) -> u64 {
        self.events
    }
    pub fn status(self) -> Status {
        self.status
    }
    pub fn cs(self) -> Option<Domain> {
        self.cs
    }
    pub fn ps(self) -> Option<Domain> {
        self.ps
    }

    /// SIPC registration RAT 36 maps to RIL NR. Only the packet domain
    /// newer than this card can establish standalone access.
    pub fn standalone_nr(self) -> bool {
        self.status == Status::Ready
            && self.ps.is_some_and(|ps| {
                ps.act == ACT_NR && ps.registered() && ps.event > self.key.card_event
            })
    }

    /// Parse one complete ASCII v2 line, including its single terminating LF.
    /// No trimming, reordering, defaults, v1 fallback or partial frame reuse.
    pub fn parse(line: &[u8]) -> Result<Self, BadRecord> {
        if line.len() > MAX_RECORD || !line.is_ascii() {
            return Err(BadRecord::Format);
        }
        let text = str::from_utf8(line).map_err(|_| BadRecord::Format)?;
        let mut fields = text.strip_suffix('\n').ok_or(BadRecord::Format)?.split(' ');
        let mut field = |key: &str| {
            fields
                .next()
                .and_then(|s| s.strip_prefix(key))
                .ok_or(BadRecord::Format)
        };
        if field("version=")? != "2" {
            return Err(BadRecord::Format);
        }
        let run_ns = decimal(field("run_ns=")?)?;
        if field("channel=")? != "195" {
            return Err(BadRecord::Format);
        }
        let boundary = decimal(field("boundary=")?)?;
        let card_event = decimal(field("card_event=")?)?;
        let cs_event = decimal(field("cs_event=")?)?;
        let ps_event = decimal(field("ps_event=")?)?;
        let epoch = decimal(field("epoch=")?)?;
        let events = decimal(field("events=")?)?;
        let status = Status::parse(field("status=")?).ok_or(BadRecord::Format)?;
        let cs_code = field("cs=")?;
        let ps_code = field("ps=")?;
        let cs = Domain::decode(cs_event, cs_code, field("cs_act=")?)?;
        let ps = Domain::decode(ps_event, ps_code, field("ps_act=")?)?;
        if fields.next().is_some() {
            return Err(BadRecord::Format);
        }

        if matches!(run_ns, 0 | u64::MAX)
            || epoch > boundary
            || boundary > events
            || events == u64::MAX
            || (epoch == 0 && (events != 0 || status != Status::NoReport))
        {
            return Err(BadRecord::Range);
        }
        let no_witness = matches!(status, Status::NoReport | Status::Unknown);
        if no_witness != (card_event == 0)
            || (card_event != 0
                && (!(boundary..=events).contains(&card_event)
                    || (status != Status::Ready && card_event != boundary)))
        {
            return Err(BadRecord::Evidence);
        }
        if cs_event != 0 && cs_event == ps_event {
            return Err(BadRecord::Evidence);
        }
        for d in [cs, ps].into_iter().flatten() {
            if status != Status::Ready
                || d.event <= boundary
                || d.event > events
                || d.event == card_event
            {
                return Err(BadRecord::Evidence);
            }
        }
        Ok(Self {
            key: CardKey {
                run_ns,
                epoch,
                card_event,
            },
            boundary,
            events,
            status,
            cs,
            ps,
        })
    }

    /// Enforce same-run progression, domain witness immutability, and an event
    /// for the driver clearing both domains before any surviving new report.
    pub fn follows(self, old: Self) -> bool {
        if self.key.run_ns != old.key.run_ns
            || self.key.epoch < old.key.epoch
            || self.events < old.events
        {
            return false;
        }
        let epochs = self.key.epoch - old.key.epoch;
        if epochs > self.events - old.events {
            return false;
        }
        if epochs > 0 {
            return self.boundary >= old.events + epochs;
        }
        if self.boundary != old.boundary
            || self.status != old.status
            || (self.key.card_event != old.key.card_event && self.key.card_event <= old.events)
        {
            return false;
        }

        let mut cleared = false;
        for (next, prev) in [(self.cs, old.cs), (self.ps, old.ps)] {
            if next.map(|d| d.event) == prev.map(|d| d.event) {
                if next != prev {
                    return false;
                }
            } else if let Some(domain) = next {
                if domain.event <= old.events {
                    return false;
                }
            } else {
                cleared = true;
            }
        }
        if cleared {
            // events < u64::MAX. An extra step is possible only for a valid
            // witnessed card event, itself bounded by self.events.
            let first = old.events + 1;
            let clear = first + u64::from(self.key.card_event == first);
            if clear > self.events
                || [self.cs, self.ps]
                    .into_iter()
                    .flatten()
                    .any(|d| d.event <= clear)
            {
                return false;
            }
        }
        true
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Registration {
    Wait,
    Packet,
    Circuit,
}

/// Registration prerequisite only. This never authorizes modem writes.
/// Start a fresh observer only on an independently verified new run.
#[derive(Default)]
pub struct Observer {
    previous: Option<Snapshot>,
    last_clock_ns: Option<u64>,
    circuit_since: Option<(CardKey, u8, u64)>,
}

impl Observer {
    /// Preserve the verified high water mark across lost or bad samples.
    pub fn interrupt(&mut self) {
        self.circuit_since = None;
    }

    pub fn observe(&mut self, time_ns: u64, line: &[u8]) -> Result<Registration, BadRecord> {
        self.advance(time_ns, || Snapshot::parse(line))
    }

    /// Accept an already parsed record without reparsing its bytes. The
    /// immutable Snapshot has private fields and can only be decoded here.
    pub fn observe_snapshot(
        &mut self,
        time_ns: u64,
        sample: Snapshot,
    ) -> Result<Registration, BadRecord> {
        self.advance(time_ns, || Ok(sample))
    }

    /// Evaluate a diagnostic observation against the same history and clock
    /// rules. Neither success nor failure may start, advance or interrupt the
    /// real grace period or change the verified record and time high water.
    pub fn preview(&self, time_ns: u64, sample: Snapshot) -> Result<Registration, BadRecord> {
        Self {
            previous: self.previous,
            last_clock_ns: self.last_clock_ns,
            circuit_since: self.circuit_since,
        }
        .observe_snapshot(time_ns, sample)
    }

    /// A comparison boundary only. An error never re-admits an older record.
    pub(crate) fn high_water(&self) -> Option<Snapshot> {
        self.previous
    }

    fn advance(
        &mut self,
        time_ns: u64,
        parse: impl FnOnce() -> Result<Snapshot, BadRecord>,
    ) -> Result<Registration, BadRecord> {
        let result = self.check(time_ns, parse);
        if result.is_err() {
            self.interrupt();
        }
        result
    }

    fn check(
        &mut self,
        time_ns: u64,
        parse: impl FnOnce() -> Result<Snapshot, BadRecord>,
    ) -> Result<Registration, BadRecord> {
        if self.last_clock_ns.is_some_and(|last| time_ns < last) {
            return Err(BadRecord::Clock);
        }
        self.last_clock_ns = Some(time_ns);
        let sample = parse()?;
        if self.previous.is_some_and(|old| !sample.follows(old)) {
            return Err(BadRecord::Regression);
        }
        self.previous = Some(sample);
        let key = sample.key;
        if let Some(ps) = sample.ps.filter(|ps| ps.registered()) {
            self.interrupt();
            return Ok(
                if ps.event > key.card_event && matches!(ps.act, 1..=3 | 33) {
                    Registration::Packet
                } else {
                    Registration::Wait
                },
            );
        }
        let Some(cs) = sample
            .cs
            .filter(|cs| cs.registered() && cs.event > key.card_event && matches!(cs.act, 1..=3))
        else {
            self.interrupt();
            return Ok(Registration::Wait);
        };
        // Require continuous evidence for the same home/roaming policy.
        // Repeated reports from the same registration do not restart grace.
        match self.circuit_since {
            Some((prior, code, since)) if prior == key && code == cs.code => {
                if time_ns - since >= CS_GRACE_NS {
                    return Ok(Registration::Circuit);
                }
            }
            _ => self.circuit_since = Some((key, cs.code, time_ns)),
        }
        Ok(Registration::Wait)
    }
}
