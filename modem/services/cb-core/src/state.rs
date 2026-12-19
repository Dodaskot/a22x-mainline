use crate::{
    cb_head, cb_select,
    policy::MAX_RANGES,
    ring::{self, Kind, Row},
    ActiveContext, Alert, CBContext, CBOffer, Document, Reassembler,
};
use a22x_telephony::{
    backend::Outcome,
    subscription::{Binding, Slot},
    Error,
};

mod driver;
pub use driver::{ChannelSource, Notice, RingSource};

const WINDOW_NS: u64 = 5_000_000_000;
const PAYLOAD_LEN: usize = 3 + MAX_RANGES * 4;

/// One read of the policy and context. Use None for unavailable observations.
#[derive(Clone, Copy)]
pub struct Check<'a> {
    pub document: Option<Document<'a>>,
    pub context: Option<ActiveContext>,
    pub sampled_ns: u64,
}

/// Captured between the initial offer and its independent recheck.
pub enum Boundary<'a> {
    Dedicated(&'a str),
    Legacy(&'a str),
    Missing,
}

pub struct Request<'a> {
    pub mode: &'a str,
    pub invocation: &'a str,
    pub first: Check<'a>,
    pub boundary: Boundary<'a>,
    pub second: Check<'a>,
}

/// Only a newly admitted change has a payload. No transport is performed here.
pub enum Intent {
    Unchanged,
    Apply(Change),
}

pub struct Change {
    pub owner: Binding,
    pub serial: u64,
    data: [u8; PAYLOAD_LEN],
}

impl Change {
    fn new(owner: Binding, serial: u64, offer: &CBOffer) -> Self {
        let mut data = [0; PAYLOAD_LEN];
        data[..3].copy_from_slice(&[1, offer.ranges.len() as u8, 0]);
        for (pair, &(first, last)) in data[3..]
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(&offer.ranges)
        {
            pair[..2].copy_from_slice(&first.to_le_bytes());
            pair[2..].copy_from_slice(&last.to_le_bytes());
        }
        Self {
            owner,
            serial,
            data,
        }
    }

    pub fn payload(&self) -> &[u8] {
        &self.data[..3 + 4 * usize::from(self.data[1])]
    }
}

pub enum Event<'a> {
    /// Lower bound sampled after dispatch and its flushed log, in full
    /// CLOCK_MONOTONIC milliseconds. This does not confirm acceptance.
    Published {
        serial: u64,
        logged_ms: u64,
    },
    DispatchUnknown {
        serial: u64,
    },
    /// The upper bound must be sampled before processing any pages.
    Dedicated {
        head: &'a str,
        rows: Option<&'a str>,
        seen_ms: u64,
    },
    /// Complete legacy SEC snapshot, only while the dedicated source is absent.
    Legacy(&'a str),
    /// Recheck the context and deadline after handling this suffix's alerts.
    Finalize {
        serial: u64,
        context: Option<ActiveContext>,
    },
    /// Loss of a READY witness invalidates grants issued before this event.
    ContextLost,
    ReadFault,
    Tick,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reason {
    Dispatch,
    Deadline,
    SourceChanged,
    CounterReset,
    HeadChanged,
    Gap,
    Ambiguous,
    Timing,
    Context,
    Interrupted,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Verdict {
    Accepted,
    Refused(u16),
    Unknown(Reason),
}

impl Verdict {
    pub fn outcome(self) -> Outcome {
        match self {
            Self::Accepted => Outcome::Confirmed,
            Self::Refused(_) => Outcome::Rejected,
            Self::Unknown(_) => Outcome::Unknown,
        }
    }
}

/// Minimal deduplication witness. Keep only within one boot and card generation.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Receipt {
    pub owner: Binding,
    pub serial: u16,
    pub channel: u16,
    pub delivered_ns: u64,
}

pub struct Update {
    pub owner: Binding,
    pub alerts: Vec<Alert>,
    pub verdict: Option<(u64, Verdict)>,
    pub recheck: Option<u64>,
    pub read_fault: bool,
    pub missing: u64,
}

impl Update {
    fn new(owner: Binding) -> Self {
        Self {
            owner,
            alerts: Vec::new(),
            verdict: None,
            recheck: None,
            read_fault: false,
            missing: 0,
        }
    }
}

#[derive(Clone, Copy)]
enum Phase {
    Issued,
    Waiting(u64),
    Provisional(u16),
    Unknown(Reason),
}

#[derive(Clone, Copy)]
struct Flight {
    serial: u64,
    start_ns: u64,
    floor: u64,
    context: CBContext,
    phase: Phase,
}

impl Flight {
    fn active(&self) -> bool {
        !matches!(self.phase, Phase::Unknown(_))
    }

    fn expired(&self, now: u64) -> bool {
        now.checked_sub(self.start_ns)
            .is_none_or(|elapsed| elapsed > WINDOW_NS)
    }
}

/// One process-local owner. Only SIM1 has active D11 policy and alert delivery.
/// Never replace this state to clear an unknown result.
#[derive(Default)]
pub struct State {
    owner: Option<Binding>,
    retired_generation: u64,
    dedicated: bool,
    seq: Option<u64>,
    pages: Reassembler,
    after_ns: u64,
    last_serial: u64,
    last: Option<CBOffer>,
    flight: Option<Flight>,
}

impl State {
    /// Incomplete message keys in arrival order. Never expose a partial body.
    /// Each pair contains the wire serial and channel, scoped to this owner.
    pub fn receiving(&self, now_ns: u64) -> impl Iterator<Item = (u16, u16)> + '_ {
        self.pages.receiving(now_ns)
    }

    pub fn receipts(&self) -> impl Iterator<Item = Receipt> + '_ {
        self.pages
            .seen()
            .filter_map(|((serial, channel), delivered_ns)| {
                Some(Receipt {
                    owner: self.owner?,
                    serial,
                    channel,
                    delivered_ns,
                })
            })
    }

    /// Import a chronological, same-boot completion history once, before
    /// consuming any frames. No message content or partial pages are imported.
    pub fn restore(
        &mut self,
        binding: Binding,
        now_ns: u64,
        receipts: &[Receipt],
    ) -> Result<(), Error> {
        if self.owner.is_some() || self.retired_generation != 0 {
            return Err(Error::WrongState);
        }
        if receipts.len() > crate::page::MAX_SEEN {
            return Err(Error::TooMany);
        }
        let mut pages = Reassembler::default();
        let mut previous = 0;
        for r in receipts {
            if r.owner != binding
                || r.delivered_ns < previous
                || !pages.restore_seen(now_ns, (r.serial, r.channel), r.delivered_ns)
            {
                return Err(Error::Stale);
            }
            previous = r.delivered_ns;
        }
        self.bind(binding)?;
        self.pages = pages;
        Ok(())
    }

    /// Last consumed issue time or failed policy sample. Persist this
    /// timestamp exactly, including when a later caller receives the result.
    pub fn after_ns(&self) -> u64 {
        self.after_ns
    }

    pub fn cursor(&self) -> Option<u64> {
        self.seq
    }

    pub fn dedicated(&self) -> bool {
        self.dedicated
    }

    pub fn unknown(&self) -> Option<(u64, Reason)> {
        let f = self.flight?;
        if let Phase::Unknown(why) = f.phase {
            Some((f.serial, why))
        } else {
            None
        }
    }

    /// The 5 s window includes its last nanosecond.
    pub fn deadline_ns(&self) -> Option<u64> {
        self.flight
            .filter(Flight::active)
            .map(|f| f.start_ns.saturating_add(WINDOW_NS + 1))
    }

    fn bind(&mut self, binding: Binding) -> Result<(), Error> {
        if binding.slot != Slot::One {
            return Err(Error::Unsupported);
        }
        if binding.generation <= self.retired_generation || self.owner.is_some_and(|b| b != binding)
        {
            return Err(Error::Stale);
        }
        self.owner = Some(binding);
        Ok(())
    }

    fn uncertain(&mut self, why: Reason, out: &mut Update) {
        if let Some(f) = self.flight.as_mut().filter(|f| f.active()) {
            f.phase = Phase::Unknown(why);
            out.verdict = Some((f.serial, Verdict::Unknown(why)));
        }
    }

    /// Withdraw this card generation. An unresolved operation remains
    /// unresolved even if the next generation presents a new local profile.
    pub fn interrupt(&mut self, binding: Binding) -> Result<Update, Error> {
        if self.owner != Some(binding) {
            return Err(Error::Stale);
        }
        let mut out = Update::new(binding);
        self.uncertain(Reason::Interrupted, &mut out);
        self.owner = None;
        self.retired_generation = binding.generation;
        self.last = None;
        self.seq = None;
        self.pages = Reassembler::default();
        Ok(out)
    }

    fn select(&mut self, check: Check<'_>, invocation: &str) -> Result<CBOffer, Error> {
        let offer = check
            .document
            .zip(check.context)
            .and_then(|(doc, context)| cb_select(doc.0, context.0, invocation, check.sampled_ns));
        let Some(offer) = offer else {
            self.after_ns = self.after_ns.max(check.sampled_ns);
            return Err(Error::Rejected);
        };
        if offer.issued_ns <= self.after_ns {
            return Err(Error::Stale);
        }
        Ok(offer)
    }

    fn activate_dedicated(&mut self) {
        if !self.dedicated {
            self.dedicated = true;
            self.seq = None;
            self.pages.gap();
        }
    }

    pub fn prepare(
        &mut self,
        binding: Binding,
        serial: u64,
        now_ns: u64,
        req: Request<'_>,
    ) -> Result<Intent, Error> {
        self.admit(binding, serial, req.mode)?;
        if now_ns < req.first.sampled_ns {
            return Err(Error::Stale);
        }
        let offer = self.select(req.first, req.invocation)?;
        if self.unchanged(&offer) {
            return Ok(Intent::Unchanged);
        }
        let floor = self.capture(req.boundary)?;
        if req.second.sampled_ns < req.first.sampled_ns
            || req.second.sampled_ns > now_ns
            || self.select(req.second, req.invocation)? != offer
        {
            return Err(Error::Stale);
        }
        self.issue(binding, serial, now_ns, floor, offer)
    }

    fn admit(&mut self, binding: Binding, serial: u64, mode: &str) -> Result<(), Error> {
        self.bind(binding)?;
        if mode != "local-v1" {
            return Err(Error::Unsupported);
        }
        if let Some(f) = self.flight {
            return Err(if f.active() {
                Error::InProgress
            } else {
                Error::WrongState
            });
        }
        if serial <= self.last_serial {
            return Err(Error::Stale);
        }
        Ok(())
    }

    fn unchanged(&mut self, offer: &CBOffer) -> bool {
        if self.last.as_ref().is_some_and(|v| {
            v.context.first_ms == offer.context.first_ms
                && v.context.home == offer.context.home
                && v.ranges == offer.ranges
        }) {
            self.after_ns = offer.issued_ns;
            return true;
        }
        false
    }

    fn capture(&mut self, boundary: Boundary<'_>) -> Result<u64, Error> {
        let floor = match boundary {
            Boundary::Dedicated(head) => {
                self.activate_dedicated();
                cb_head(head)
            }
            Boundary::Legacy(text) if !self.dedicated => {
                ring::legacy_head(text).filter(|&n| n >= self.seq.unwrap_or(0))
            }
            _ => None,
        }
        .ok_or(Error::WrongState)?;
        self.seq.get_or_insert(floor);
        Ok(floor)
    }

    fn issue(
        &mut self,
        binding: Binding,
        serial: u64,
        now_ns: u64,
        floor: u64,
        offer: CBOffer,
    ) -> Result<Intent, Error> {
        if now_ns >= offer.expires_ns {
            self.after_ns = self.after_ns.max(now_ns);
            return Err(Error::Stale);
        }
        // Consume before releasing the payload. Unknown or absent dispatch
        // callbacks cannot open another attempt.
        let change = Change::new(binding, serial, &offer);
        self.flight = Some(Flight {
            serial,
            start_ns: now_ns,
            floor,
            context: offer.context,
            phase: Phase::Issued,
        });
        self.last_serial = serial;
        self.after_ns = offer.issued_ns;
        self.last = Some(offer);
        Ok(Intent::Apply(change))
    }

    fn expire(&mut self, now_ns: u64, out: &mut Update) {
        if self.flight.is_some_and(|f| f.active() && f.expired(now_ns)) {
            self.uncertain(Reason::Deadline, out);
        }
    }

    pub fn observe(
        &mut self,
        binding: Binding,
        now_ns: u64,
        event: Event<'_>,
    ) -> Result<Update, Error> {
        self.bind(binding)?;
        let mut out = Update::new(binding);
        match event {
            Event::Published { serial, .. }
            | Event::DispatchUnknown { serial }
            | Event::Finalize { serial, .. } => {
                let flight = self
                    .flight
                    .filter(|f| f.serial == serial && f.active())
                    .ok_or(Error::Stale)?;
                // A failed context check is already terminal. Only a
                // matching context allows the final deadline sample.
                if let (Event::Finalize { context, .. }, Phase::Provisional(_)) =
                    (&event, flight.phase)
                {
                    if context.map(|v| v.0) != Some(flight.context) {
                        self.uncertain(Reason::Context, &mut out);
                        return Ok(out);
                    }
                }
                self.expire(now_ns, &mut out);
                if out.verdict.is_some() {
                    return Ok(out);
                }
                match (event, flight.phase) {
                    (Event::Published { logged_ms, .. }, Phase::Issued) => {
                        self.flight = Some(Flight {
                            phase: Phase::Waiting(logged_ms),
                            ..flight
                        });
                    }
                    (Event::DispatchUnknown { .. }, Phase::Issued) => {
                        self.uncertain(Reason::Dispatch, &mut out)
                    }
                    (Event::Finalize { .. }, Phase::Provisional(code)) => {
                        self.after_ns = now_ns;
                        self.flight = None;
                        let verdict = if code == 0x8000 {
                            Verdict::Accepted
                        } else {
                            Verdict::Refused(code)
                        };
                        out.verdict = Some((serial, verdict));
                    }
                    _ => return Err(Error::WrongState),
                }
            }
            Event::Dedicated {
                head,
                rows,
                seen_ms,
            } => {
                if !self.dedicated {
                    self.activate_dedicated();
                    self.uncertain(Reason::SourceChanged, &mut out);
                }
                if self
                    .snapshot(head, rows, seen_ms, now_ns, &mut out)
                    .is_none()
                {
                    out.read_fault = true;
                    self.expire(now_ns, &mut out);
                }
            }
            Event::Legacy(text) => {
                self.expire(now_ns, &mut out);
                if self.dedicated {
                    out.read_fault = true;
                } else if self.seq.is_none() {
                    self.seq = Some(ring::legacy(text).last().map_or(0, |row| row.seq));
                } else {
                    for row in ring::legacy(text) {
                        self.consume(row, 0, || now_ns, &mut out);
                    }
                }
            }
            Event::ContextLost => {
                self.after_ns = self.after_ns.max(now_ns);
                self.expire(now_ns, &mut out);
            }
            Event::ReadFault | Event::Tick => {
                out.read_fault = matches!(event, Event::ReadFault);
                self.expire(now_ns, &mut out);
            }
        }
        if let Some(Flight {
            serial,
            phase: Phase::Provisional(_),
            ..
        }) = self.flight
        {
            out.recheck = Some(serial);
        }
        Ok(out)
    }

    fn reset_at(&self, high: u64) -> bool {
        self.seq.is_none_or(|s| high < s)
            || self.flight.is_some_and(|f| f.active() && high < f.floor)
    }

    fn snapshot(
        &mut self,
        head: &str,
        rows: Option<&str>,
        seen_ms: u64,
        now_ns: u64,
        out: &mut Update,
    ) -> Option<()> {
        let high = cb_head(head)?;
        if self.reset_at(high) {
            self.seq = Some(high);
            self.pages.gap();
            self.uncertain(Reason::CounterReset, out);
            return Some(());
        }
        if self.seq == Some(high) {
            self.expire(now_ns, out);
            return Some(());
        }
        let rows = ring::snapshot(rows?, high)?;
        if rows.last()?.seq != high {
            self.uncertain(Reason::HeadChanged, out);
        }
        self.expire(now_ns, out);
        for row in rows {
            self.consume(row, seen_ms, || now_ns, out);
        }
        Some(())
    }

    fn consume(
        &mut self,
        row: Row<'_>,
        seen_ms: u64,
        clock: impl FnOnce() -> u64,
        out: &mut Update,
    ) {
        if self.advance(row.seq, out) {
            self.consume_new(row, seen_ms, clock, out);
        }
    }

    fn advance(&mut self, seq: u64, out: &mut Update) -> bool {
        let old = self.seq.unwrap_or(0);
        if seq <= old {
            return false;
        }
        let missed = seq - old - 1;
        if missed > 0 {
            self.pages.gap();
            out.missing += missed;
            if self
                .flight
                .is_some_and(|f| seq > old.max(f.floor).saturating_add(1))
            {
                self.uncertain(Reason::Gap, out);
            }
        }
        self.seq = Some(seq);
        true
    }

    fn consume_new(
        &mut self,
        row: Row<'_>,
        seen_ms: u64,
        clock: impl FnOnce() -> u64,
        out: &mut Update,
    ) {
        match row.kind {
            Kind::Page(hex) => {
                let Some(frame) = ring::decode::<90>(hex) else {
                    self.pages.gap();
                    return;
                };
                if let Some(alert) = self.pages.push_with(clock, &frame) {
                    out.alerts.push(alert);
                }
            }
            Kind::Response(hex) => {
                let Some(f) = self.flight.filter(|f| f.active() && row.seq > f.floor) else {
                    return;
                };
                let (Phase::Waiting(logged), Some([4, 26, 3, lo, hi])) =
                    (f.phase, ring::decode(hex))
                else {
                    self.uncertain(Reason::Ambiguous, out);
                    return;
                };
                let delta = u64::from(row.ms.wrapping_sub(logged as u32));
                if delta == 0 || delta > 5_000 || delta > seen_ms.saturating_sub(logged) {
                    self.uncertain(Reason::Timing, out);
                    return;
                }
                let code = u16::from_le_bytes([lo, hi]);
                self.flight = Some(Flight {
                    phase: Phase::Provisional(code),
                    ..f
                });
            }
            Kind::Other => {}
        }
    }
}
