//! Convert one poll's independently confirmed signal observations.
//!
//! The MM owner admits each physical card, brackets its measurements, and
//! clears quality on any interruption. This crate has no I/O or stored state.
#![forbid(unsafe_code)]

use a22x_telephony::{
    passive::MAX_STATE,
    registration::{CardKey, Snapshot, Status, MAX_RECORD},
    subscription::{LineState, Slot},
};

pub const MAX_LANE: usize = MAX_STATE;
pub const TTL_MS: u64 = 15_000;
pub const TTL_NS: u64 = TTL_MS * 1_000_000;

/// The MM SignalQuality property. A measured zero is distinct from unknown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Quality {
    pub percent: u32,
    pub recent: bool,
}

impl Quality {
    pub const UNKNOWN: Self = Self {
        percent: 0,
        recent: false,
    };

    pub const fn as_tuple(self) -> (u32, bool) {
        (self.percent, self.recent)
    }

    fn measured(percent: u32) -> Self {
        Self {
            percent,
            recent: true,
        }
    }

    fn rsrp(dbm: i32) -> Self {
        Self::measured((dbm.clamp(-120, -80) + 120) as u32 * 100 / 40)
    }
}

/// Use the strongest negative LTE or NR RSRP in this confirmed SIM1 sample.
/// The caller checks primary card continuity and driver health. Missing RSRP
/// support, absent measurements and lack of registration all yield unknown.
pub fn primary(slot: Slot, state: LineState, rsrp: Option<i32>, nr_rsrp: Option<i32>) -> Quality {
    if slot != Slot::One || !state.registered() || rsrp.is_none() {
        return Quality::UNKNOWN;
    }
    [rsrp, nr_rsrp]
        .into_iter()
        .flatten()
        .filter(|v| *v < 0)
        .max()
        .map_or(Quality::UNKNOWN, Quality::rsrp)
}

/// Two SIM2 v2 observations surrounding this independent measurement. Supply
/// the card key and line state admitted by the current MM owner. The caller
/// must invalidate these values across driver, card or ownership changes.
#[derive(Clone, Copy)]
pub struct Evidence {
    pub slot: Slot,
    pub state: LineState,
    pub confirmed: CardKey,
    pub before: Snapshot,
    pub after: Snapshot,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Family {
    Gsm,
    Lte,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Signal,
    Lane,
}

impl Evidence {
    fn family(&self, source: Source) -> Option<Family> {
        let sample = self.before;
        if self.slot != Slot::Two
            || sample != self.after
            || sample.key() != self.confirmed
            || sample.status() != Status::Ready
        {
            return None;
        }
        let code = match self.state {
            LineState::Home => 2,
            LineState::Roaming => 6,
            _ => return None,
        };
        let mut selected = None;
        let mut last_event = 0;
        for domain in [sample.cs(), sample.ps()].into_iter().flatten() {
            // The lane describes the registered RAT. The dedicated record
            // requires every reported domain to be registered and coherent.
            if source == Source::Lane && !domain.registered() {
                continue;
            }
            if domain.event <= self.confirmed.card_event || domain.code != code {
                return None;
            }
            let family = match domain.act {
                1..=3 => Family::Gsm,
                33 => Family::Lte,
                _ => return None,
            };
            // The dedicated signal names a metric family. The older lane
            // provides only bytes and requires a single exact access code.
            if selected.is_some_and(|(previous, act)| {
                family != previous || (source == Source::Lane && domain.act != act)
            }) {
                return None;
            }
            selected = Some((family, domain.act));
            last_event = last_event.max(domain.event);
        }
        if source == Source::Signal && last_event != sample.events() {
            return None;
        }
        selected.map(|(family, _)| family)
    }
}

fn digits(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

fn canonical(text: &str) -> Option<u64> {
    if text.len() > 20 || (text.len() > 1 && text.starts_with('0')) {
        return None;
    }
    digits(text)
}

/// Validate a complete SIM2 signal v1 record against both bracketing v2
/// snapshots. Use a fresh CLOCK_BOOTTIME reading in nanoseconds.
pub fn secondary(e: &Evidence, text: &[u8], boottime_ns: u64) -> Quality {
    checked_secondary(e, text, boottime_ns).unwrap_or(Quality::UNKNOWN)
}

/// A well-formed expired report returns Some(UNKNOWN). A failed integrity
/// check returns None, even if the invalid report also appears to be old.
pub fn checked_secondary(e: &Evidence, text: &[u8], now_ns: u64) -> Option<Quality> {
    if text.len() > MAX_RECORD || !text.is_ascii() || matches!(now_ns, 0 | u64::MAX) {
        return None;
    }
    let family = e.family(Source::Signal)?;
    let line = std::str::from_utf8(text).ok()?.strip_suffix('\n')?;
    let (head, tail) = line.split_once(" observed_boot_ns=")?;
    if !head.starts_with("version=1 ") {
        return None;
    }
    // The V1 signal prefix is a complete V2 snapshot with only the version
    // byte changed. Reuse its strict decoder and compare even private fields
    // such as the event boundary. The mandatory tail leaves room for LF.
    let mut frame = [0; MAX_RECORD];
    frame[..head.len()].copy_from_slice(head.as_bytes());
    frame[b"version=".len()] = b'2';
    frame[head.len()] = b'\n';
    if Snapshot::parse(&frame[..=head.len()]).ok()? != e.before {
        return None;
    }
    let (observed, rest) = tail.split_once(" metric=")?;
    let (metric, value) = rest.split_once(" quality=")?;
    let observed = canonical(observed)?;
    if observed < e.confirmed.run_ns || observed > now_ns {
        return None;
    }
    let scale = match (family, metric) {
        (Family::Lte, "lte_rsrp") => 40,
        (Family::Gsm, "gsm_asu") => 31,
        _ => return None,
    };
    let value = canonical(value)?;
    // Only floor(n * 100 / scale) values are produced by the driver.
    if value > 100 || (value * scale).div_ceil(100) * 100 / scale != value {
        return None;
    }
    Some(if now_ns - observed < TTL_NS {
        Quality::measured(value as u32)
    } else {
        Quality::UNKNOWN
    })
}

/// n086 sig2 reports carry no card identifier. MM must verify the card
/// window and a new count before treating this as a current measurement.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct LaneMetric {
    pub count: u32,
    pub length: u32,
    pub gsm: u32,
    pub lte: u32,
    pub age_ms: u64,
}

/// Exact unsigned widths and decimal encoding of the n086 producer.
/// A missing or future timestamp has no admissible measurement.
pub fn lane_metric(text: &[u8]) -> Option<LaneMetric> {
    let [count, length, gsm, lte, age] = lane_fields(text)?;
    let age_ms = canonical(age)?;
    (age_ms != u64::MAX).then_some(LaneMetric {
        count: canonical(count)?.try_into().ok()?,
        length: canonical(length)?.try_into().ok()?,
        gsm: canonical(gsm)?.try_into().ok()?,
        lte: canonical(lte)?.try_into().ok()?,
        age_ms,
    })
}

/// Decode only the sig2 field in the current data lane. The driver reports age
/// in milliseconds. Use CLOCK_MONOTONIC milliseconds for both arguments and
/// include any delay between reading this record and publishing the result.
pub fn from_lane(
    e: &Evidence,
    text: &[u8],
    read_monotonic_ms: u64,
    now_monotonic_ms: u64,
) -> Quality {
    lane(e, text, read_monotonic_ms, now_monotonic_ms).unwrap_or(Quality::UNKNOWN)
}

fn lane(e: &Evidence, text: &[u8], read_ms: u64, now_ms: u64) -> Option<Quality> {
    if now_ms == u64::MAX {
        return None;
    }
    let elapsed = now_ms.checked_sub(read_ms)?;
    let family = e.family(Source::Lane)?;
    let [count, length, gsm, lte, age] = lane_fields(text)?;
    let count = digits(count)?;
    let _length = digits(length)?;
    let gsm = digits(gsm)?;
    let lte = digits(lte)?;
    let age = digits(age)?;
    if count == 0 || age.checked_add(elapsed)? >= TTL_MS {
        return None;
    }
    match family {
        Family::Lte if (44..=140).contains(&lte) => Some(Quality::rsrp(-(lte as i32))),
        Family::Gsm if (1..=126).contains(&gsm) => {
            let asu = (113u32.saturating_sub(gsm as u32) / 2).min(31);
            Some(Quality::measured(asu * 100 / 31))
        }
        _ => None,
    }
}

fn lane_fields(text: &[u8]) -> Option<[&str; 5]> {
    if text.len() > MAX_LANE || !text.is_ascii() {
        return None;
    }
    let line = std::str::from_utf8(text).ok()?;
    let line = line.strip_suffix('\n').unwrap_or(line);
    if line.bytes().any(|b| b.is_ascii_control()) {
        return None;
    }
    // The ABI emits a space-delimited sig2 after the lane's own fields.
    // Reject duplicate or malformed samples instead of picking one.
    let mut words = line.split(' ');
    if words.next()?.starts_with("sig2=") {
        return None;
    }
    let mut signals = words.filter_map(|word| word.strip_prefix("sig2="));
    let token = signals.next()?;
    if signals.next().is_some() {
        return None;
    }
    let mut fields = token.split('/');
    let raw = [
        fields.next()?,
        fields.next()?,
        fields.next()?,
        fields.next()?,
        fields.next()?,
    ];
    fields.next().is_none().then_some(raw)
}
