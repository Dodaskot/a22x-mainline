//! Decode the n084 passive ABI. No command path, modem queue or identities.
//! A card witness is private and is never used as a public generation.
mod packet;
#[allow(dead_code)] // The two-slot admission tracker remains independent.
pub(crate) mod presence;
#[cfg(not(feature = "guest"))]
mod restart;

#[cfg(all(feature = "service", not(feature = "guest")))]
mod ims;
#[cfg(all(feature = "service", not(feature = "guest")))]
pub(crate) use ims::ImsSample;
#[cfg(not(feature = "guest"))]
#[path = "source_operator.rs"]
pub(crate) mod operator;

use crate::nodes::{Node, Nodes};
use a22x_n084_io::{clock, Clock};
use a22x_profile_native::{Generation, Input, Profile, Services, Snapshot, Status, View};
use a22x_signal_core::{self as signal, Evidence, LaneMetric, Quality};
use a22x_telephony::{
    passive::healthy_run,
    subscription::{LineState, Slot},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    Source,
    /// Left out on purpose, see `renew`.
    Renewed,
    /// Still being written after the whole reading window.
    Unsettled,
    Epoch,
    Malformed,
    Incoherent,
}
type Result<T> = std::result::Result<T, Fault>;

// Only the driver's explicit "record not ready" is transient. A failed
// open, a rejected descriptor and a malformed record cannot authorize a wait.
#[cfg(not(feature = "guest"))]
fn witness_fault(error: a22x_telephony::Error) -> Fault {
    match error {
        a22x_telephony::Error::InProgress => Fault::Unsettled,
        _ => Fault::Source,
    }
}

/// While the modem reports several changes at once, the kernel refuses to
/// show a half updated record of the second SIM. The last D18 builds waited
/// for the complete one. Without that wait each such moment looked like a
/// removed card, and its device and connection were taken away.
#[derive(Default)]
struct Patience {
    until: Option<u64>,
    tries: usize,
}

impl Patience {
    const PAUSES_MS: [u64; 4] = [4, 12, 24, 48];
    const WINDOW_NS: u64 = 100_000_000;

    /// One window for the whole sample. Only a record still being written is
    /// read again, never a malformed, missing or contradicting one.
    fn read<T>(
        &mut self,
        mut attempt: impl FnMut() -> std::result::Result<T, a22x_telephony::Error>,
        now: impl Fn() -> Option<u64>,
        sleep: impl Fn(std::time::Duration),
    ) -> Result<T> {
        loop {
            match attempt() {
                Err(a22x_telephony::Error::InProgress) => {}
                result => return result.map_err(|_| Fault::Source),
            }
            let pause = *Self::PAUSES_MS.get(self.tries).ok_or(Fault::Unsettled)?;
            self.tries += 1;
            let at = now().ok_or(Fault::Epoch)?;
            let until = *self.until.get_or_insert(at.saturating_add(Self::WINDOW_NS));
            if at.saturating_add(pause * 1_000_000) >= until {
                return Err(Fault::Unsettled);
            }
            sleep(std::time::Duration::from_millis(pause));
        }
    }
}

#[cfg(all(feature = "service", not(feature = "guest")))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Mark(String);

#[cfg(all(feature = "service", not(feature = "guest")))]
impl Mark {
    const KEYS: [&'static str; 25] = [
        "stop",
        "finished",
        "error",
        "blocked",
        "calls",
        "call",
        "calls2",
        "secs",
        "registered",
        "domain",
        "state",
        "act",
        "scg",
        "pdn",
        "dpm_ready",
        "sms_seen",
        "sms_acked",
        "sms_in",
        "d17q_card0",
        "d17q_card1",
        "d17q_reg0",
        "d17q_reg1",
        "d17d_n",
        "d17e_n",
        "t_up",
    ];

    #[cfg(test)]
    pub(crate) fn fixture(calls: u32) -> Self {
        Self(format!("calls={calls} "))
    }

    fn parse(state: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(state).ok()?;
        let mut mark = String::with_capacity(256);
        let mut found = 0u32;
        for word in text.split_ascii_whitespace() {
            let (key, value) = word.split_once('=')?;
            if let Some(i) = Self::KEYS.iter().position(|k| *k == key) {
                let bit = 1u32 << i;
                if found & bit != 0 || !Self::valid(key, value) {
                    return None;
                }
                found |= bit;
                mark.push_str(word);
                mark.push(' ');
            }
        }
        // An older module without these counters gets no quiet periods.
        (found.count_ones() as usize == Self::KEYS.len()).then_some(Self(mark))
    }

    fn valid(key: &str, value: &str) -> bool {
        if key == "call" {
            return value.strip_prefix("0x").is_some_and(|s| {
                (1..=8).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
            });
        }
        let digits = if key == "error" {
            value.strip_prefix('-').unwrap_or(value)
        } else {
            value
        };
        !digits.is_empty()
            && (digits.len() == 1 || !digits.starts_with('0'))
            && digits.bytes().all(|b| b.is_ascii_digit())
            && match key {
                "error" => value.parse::<i32>().is_ok(),
                "d17d_n" | "d17e_n" => value.parse::<u64>().is_ok(),
                _ => value.parse::<u32>().is_ok(),
            }
    }

    /// The two counters are sampled independently. This is only a
    /// candidate, never sufficient to skip work without the matching row.
    pub(crate) fn secondary_after(&self, before: &Self) -> Option<u32> {
        let mut next = None;
        let mut registration = false;
        for (old, new) in before
            .0
            .split_ascii_whitespace()
            .zip(self.0.split_ascii_whitespace())
        {
            let (key, value) = new.split_once('=')?;
            match key {
                "calls2" | "d17q_reg1" => {
                    let (prior, previous) = old.split_once('=')?;
                    let from = previous.parse::<u32>().ok()?;
                    let to = value.parse::<u32>().ok()?;
                    if key != prior
                        || from == 0
                        || to == u32::MAX
                        || from.checked_add(1) != Some(to)
                    {
                        return None;
                    }
                    if key == "calls2" {
                        next = Some(to);
                    } else {
                        registration = true;
                    }
                }
                _ if old != new => return None,
                "stop" | "finished" | "blocked" | "error" if value != "0" => return None,
                "d17q_card1" if value == "0" => return None,
                "d17d_n" | "d17e_n" if value.parse::<u64>().ok()? == u64::MAX => return None,
                _ if value.parse::<u32>() == Ok(u32::MAX) => return None,
                _ => {}
            }
        }
        next.filter(|_| registration)
    }

    #[cfg(test)]
    pub(crate) fn report(sequence: u32) -> Self {
        let mut row = String::new();
        for key in Self::KEYS {
            let value = match key {
                "stop" | "finished" | "blocked" | "error" => "0".into(),
                "call" => "0x0".into(),
                "calls2" | "d17q_reg1" => sequence.to_string(),
                _ => "1".into(),
            };
            row.push_str(&format!("{key}={value} "));
        }
        Self::parse(row.as_bytes()).unwrap()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Witness {
    Primary(u32),
    Secondary(Generation),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Radio {
    pub owner: Witness,
    pub card: Status,
    pub status: LineState,
    pub unlock: u32,
    pub registration: u32,
    pub access: u32,
    pub packet: u32,
    pub packet_code: Option<i32>,
    // Only the two matching SIM2 packet reports supply the data dwell.
    pub packet_act: Option<u8>,
    pub circuit: bool,
    pub quality: (u32, bool),
    pub modem_state: Option<i32>,
}

/// MM_MODEM_STATE_REGISTERED.
const REGISTERED: i32 = 8;

impl Radio {
    /// The registration of this line goes over Wi-Fi, and there is no mobile
    /// network. For calls and messages it is in service, as in Android. What
    /// the radio itself says stays as it is, and so does its circuit domain.
    #[cfg(feature = "swu")]
    pub(crate) fn in_air(&mut self) {
        if self.status == LineState::Searching && self.unlock == 1 {
            self.modem_state = Some(REGISTERED);
        }
    }

    pub(crate) fn over_air(self) -> bool {
        self.status == LineState::Searching && self.modem_state == Some(REGISTERED)
    }

    fn new(owner: Witness, status: LineState, unlock: u32, card: Status) -> Self {
        Self {
            owner,
            card,
            status,
            unlock,
            registration: 4,
            access: 0,
            packet: 0,
            packet_code: None,
            packet_act: None,
            circuit: false,
            quality: (0, false),
            modem_state: None,
        }
    }
    pub fn state(self) -> i32 {
        if let Some(state) = self.modem_state {
            state
        } else if self.unlock != 1 {
            2
        } else if self.status.registered() {
            8
        } else if self.registration == 2 {
            7
        } else {
            6
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Primary {
    event: u32,
    card: Status,
}

impl Primary {
    fn observe(last: &mut Option<Self>, raw: &[u8]) -> Result<Self> {
        let current = primary_card(raw)?;
        if last
            .is_some_and(|p| current.event < p.event || (current.event == p.event && current != p))
        {
            return Err(Fault::Incoherent);
        }
        *last = Some(current);
        Ok(current)
    }

    fn publish(data: &[u8], first: Result<Self>, second: Result<Self>) -> Option<Radio> {
        let card = second.ok()?;
        if first.ok()? != card {
            return None;
        }
        primary(data, card).ok().flatten()
    }

    // Keep MM UnlockRequired and the line state tied to one observation.
    // An unspecified lock is UNKNOWN (0). Only READY can report NONE (1).
    fn line(self) -> Option<(LineState, u32)> {
        match self.card {
            Status::Ready => Some((LineState::Searching, 1)),
            Status::Pin => Some((LineState::Pin, 2)),
            Status::Puk => Some((LineState::Puk, 4)),
            Status::Locked | Status::Blocked => Some((LineState::Pin, 0)),
            Status::Absent | Status::Error | Status::NoReport | Status::Unknown => None,
        }
    }
}

fn primary_card(raw: &[u8]) -> Result<Primary> {
    let bad = Fault::Malformed;
    let text = std::str::from_utf8(raw)
        .map_err(|_| bad)?
        .strip_suffix('\n')
        .ok_or(bad)?;
    let (a, b) = text.split_once('\n').ok_or(bad)?;
    let row = |line: &str, slot: &str| -> Result<Primary> {
        let mut fields = line.split(' ');
        if fields.next() != Some(slot) {
            return Err(bad);
        }
        let status = fields.next().ok_or(bad)?;
        let number = fields
            .next()
            .and_then(|x| x.strip_prefix("events="))
            .ok_or(bad)?;
        let event = number.parse::<u32>().map_err(|_| bad)?;
        if number.starts_with('+') || (number.len() > 1 && number.starts_with('0')) {
            return Err(bad);
        }
        let latest = fields
            .next()
            .and_then(|x| x.strip_prefix("latest="))
            .ok_or(bad)?;
        if (event == 0) != (latest == "NO_REPORT")
            || (latest != status && !matches!(latest, "INIT_COMPLETE" | "PB_INIT_COMPLETE"))
        {
            return Err(bad);
        }
        if let Some(q) = fields.next() {
            let query = q.strip_prefix("query=").ok_or(bad)?;
            if query.is_empty()
                || query.len() > 32
                || !query.bytes().all(|c| c.is_ascii_uppercase() || c == b'_')
                || fields.next().is_some()
            {
                return Err(bad);
            }
        }
        Ok(Primary {
            event,
            card: a22x_mm_sim_state::primary_report(status).ok_or(bad)?,
        })
    };
    row(b, "SIM2")?;
    row(a, "SIM1")
}

/// Why a SIM1 which was shown is missing from one sample. Only fixed words
/// and the SCG value, for the journal of a phone.
#[cfg(all(feature = "service", not(feature = "guest")))]
fn primary_loss(rows: [&[u8]; 2], first: Result<Primary>, second: Result<Primary>) -> String {
    let (Ok(a), Ok(b)) = (first, second) else {
        return "card unreadable".into();
    };
    if a != b {
        return "card changed".into();
    }
    if b.line().is_none() {
        return "card not usable".into();
    }
    let scg = rows.map(|row| {
        std::str::from_utf8(row)
            .ok()
            .and_then(|text| state_field(text, "scg")?.parse::<u8>().ok())
    });
    format!("registration record, scg {scg:?}")
}

/// Which domain of SIM1 has reported last, and what its packet registration
/// is, for the journal of a phone. Once per change, and a few in all until
/// SIM1 is without a network again. The witness of the line is no part of it:
/// that one changes with every report, four times a second.
#[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
#[derive(Default)]
struct Order {
    said: Option<(&'static str, &'static str)>,
    lines: u8,
}

#[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
impl Order {
    const LINES: u8 = 6;

    fn note(&mut self, line: Option<Radio>, row: &[u8]) -> Option<String> {
        let Some(line) = line.filter(|l| l.status.registered()) else {
            *self = Self::default();
            return None;
        };
        let last = match state_field(std::str::from_utf8(row).ok()?, "domain")? {
            "2" => "voice",
            "3" => "packet",
            _ => "another",
        };
        let packet = match line.packet_code {
            Some(2) => "home",
            Some(_) => "roaming",
            None => "not known",
        };
        let new = (last, packet);
        if self.said == Some(new) {
            return None;
        }
        self.said = Some(new);
        self.lines = self.lines.saturating_add(1);
        (self.lines <= Self::LINES)
            .then(|| format!("SIM1 the {last} domain reported last, packet registration {packet}"))
    }
}

// Call only on a complete state record checked by healthy_run.
fn state_field<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    text.split_ascii_whitespace().find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        (key == name).then_some(value)
    })
}

fn primary(data: &[u8], card: Primary) -> Result<Option<Radio>> {
    // Keep the saturated event as the high-water mark in Source::card,
    // but never promote it to a new owner or accept a lower event later.
    if card.event == u32::MAX {
        return Err(Fault::Incoherent);
    }
    let Some((status, unlock)) = card.line() else {
        return Ok(None);
    };
    let mut radio = Radio::new(Witness::Primary(card.event), status, unlock, card.card);
    if unlock != 1 {
        return Ok(Some(radio));
    }
    // healthy_run has checked duplicates and the integer encodings already.
    let text = std::str::from_utf8(data).map_err(|_| Fault::Malformed)?;
    let field = |name: &str| state_field(text, name);
    let number = |name: &str| {
        field(name)
            .and_then(|f| f.parse::<u8>().ok())
            .ok_or(Fault::Malformed)
    };
    let registered = number("registered")?;
    let domain = number("domain")?;
    let code = number("state")?;
    let act = number("act")?;
    let scg = number("scg")?;
    if registered & !12 != 0 {
        return Err(Fault::Malformed);
    }
    radio.circuit = registered & 4 != 0;
    let evidence = packet::Evidence::read(text);
    let packet = registered & 8 != 0;
    radio.packet = if packet { 2 } else { 1 };
    if packet && evidence == packet::Evidence::Unavailable {
        // The aggregate bit alone cannot restore an invalid packet witness.
        radio.packet = 0;
        if domain != 2 {
            return Ok(Some(radio));
        }
    }
    let current = match evidence {
        packet::Evidence::Known(ps) if packet && matches!(ps.act, 33 | 36) => Some(ps),
        _ => None,
    };
    // The packet report itself, checked against its card, its run and the
    // latest event, whichever domain has reported after it. The voice domain
    // often comes last, and on 25.12.2026 a phone at home then stayed without
    // data until the next packet report. SIM2 always worked like this. A
    // module without that record still has to have the packet domain last.
    radio.packet_code = match evidence {
        packet::Evidence::Known(ps) => (packet && matches!(ps.code, 2 | 6)).then_some(ps.code),
        _ => (packet && domain == 3 && matches!(code, 2 | 6)).then_some(code),
    }
    .map(i32::from);
    let active = current.is_some()
        || (matches!(domain, 2 | 3) && registered & (1 << domain) != 0 && matches!(code, 2 | 6));
    let (code, act) = current.map_or((code, act), |ps| (ps.code, ps.act));
    // The aggregate SCG has no event number to correlate across CS.
    let scg = match scg {
        1 if domain == 2 && current.is_some() => 0,
        // No SCG report yet: it is a message of its own and can follow the
        // registration by a sample, on LTE as well as after SA. Without it
        // there is no 5G to show. It is no reason to withdraw the SIM: the
        // service then gave it a new generation in the middle of a start.
        255 if evidence != packet::Evidence::Legacy => 0,
        _ => scg,
    };
    let access = a22x_radio_core::access::current_technologies(
        active,
        current.is_some() || radio.packet_code.is_some(),
        act,
        scg,
    )
    .map_err(|_| Fault::Malformed)?;
    if registered == 0 {
        radio.registration = 2;
    } else if active {
        (radio.status, radio.registration) = if code == 2 {
            (LineState::Home, 1)
        } else {
            (LineState::Roaming, 5)
        };
        radio.access = access;
        let signal = |key: &str| {
            field(key)
                .map(|s| s.parse::<i32>().map_err(|_| Fault::Malformed))
                .transpose()
        };
        let lte = signal("rsrp")?;
        let nr = signal("nr_rsrp")?;
        radio.quality = if access == a22x_radio_core::access::NR {
            a22x_signal_core::primary(Slot::One, radio.status, nr, None)
        } else {
            a22x_signal_core::primary(Slot::One, radio.status, lte, nr)
        }
        .as_tuple();
    }
    // A surviving registration bit with a later report for another
    // unregistered domain does not establish home versus roaming.
    Ok(Some(radio))
}

fn secondary(sample: Snapshot, view: View) -> Option<Radio> {
    let owner = Witness::Secondary(view.generation?);
    let status = match (view.status, view.registration) {
        (Status::Ready, 1) => LineState::Home,
        (Status::Ready, 5) => LineState::Roaming,
        (Status::Ready, _) => LineState::Searching,
        (Status::Puk, _) => LineState::Puk,
        (Status::Pin | Status::Blocked | Status::Locked, _) => LineState::Pin,
        _ => return None,
    };
    let mut radio = Radio::new(owner, status, view.unlock_required, view.status);
    radio.registration = view.registration;
    radio.modem_state = Some(view.modem_state);
    radio.access = view.access_technologies;
    radio.circuit = sample
        .cs()
        .is_some_and(|c| c.event > sample.key().card_event && c.registered());
    radio.packet_code = sample
        .ps()
        .filter(|d| d.event > sample.key().card_event && d.registered())
        .map(|d| i32::from(d.code));
    radio.packet = sample
        .ps()
        .filter(|d| d.event > sample.key().card_event)
        .map_or(0, |ps| if ps.registered() { 2 } else { 1 });
    Some(radio)
}

// n086 has a second source for display only. Its age uses BOOTTIME and its
// counter has no card identifier. A valid SIM2 dual_v1 row on both sides
// of the read and a newer report inside this registration are mandatory.
enum Metric {
    Direct(Vec<u8>),
    Lane(LaneRead),
}
struct LaneRead {
    raw: Vec<u8>,
    start: Clock,
    stamps: [u64; 3],
    expired: Option<Vec<u8>>,
}

fn dual_stamps(raw: &[u8], v2: &[u8], now: u64) -> Option<[u64; 3]> {
    fn stamp(value: &str) -> Option<u64> {
        if value.len() > 20
            || (value.len() > 1 && value.starts_with('0'))
            || !value.bytes().all(|c| c.is_ascii_digit())
        {
            return None;
        }
        value.parse().ok().filter(|n| *n != u64::MAX)
    }
    let s = Snapshot::parse(v2).ok()?;
    let run = s.key().run_ns;
    if s.status() != Status::Ready || !raw.is_ascii() || raw.len() > 1600 {
        return None;
    }
    let (one, two) = std::str::from_utf8(raw)
        .ok()?
        .strip_suffix('\n')?
        .split_once('\n')?;
    // The primary card need not be present or registered.
    if !one.starts_with(&format!("version=1 run_ns={run} channel=193 "))
        || one.matches(" channel=").count() != 1
    {
        return None;
    }
    let prefix = std::str::from_utf8(v2)
        .ok()?
        .strip_prefix("version=2 ")?
        .strip_suffix('\n')?;
    let tail = two
        .strip_prefix("version=1 ")?
        .strip_prefix(prefix)?
        .strip_prefix(" gaps=0 card_ns=")?;
    let (card, rest) = tail.split_once(" cs_ns=")?;
    let (cs, ps) = rest.split_once(" ps_ns=")?;
    let (card, cs, ps) = (stamp(card)?, stamp(cs)?, stamp(ps)?);
    if !(run..=now).contains(&card) {
        return None;
    }
    for (domain, ns) in [(s.cs(), cs), (s.ps(), ps)] {
        match domain {
            None if ns == 0 => (),
            Some(d) if d.event > s.key().card_event && (card..=now).contains(&ns) => (),
            _ => return None,
        }
    }
    if let (Some(a), Some(b)) = (s.cs(), s.ps()) {
        if (a.event < b.event && cs > ps) || (a.event > b.event && cs < ps) {
            return None;
        }
    }
    Some([card, cs, ps])
}

impl Metric {
    fn read(
        before: &[u8],
        direct: std::result::Result<Vec<u8>, a22x_telephony::Error>,
        mut read: impl FnMut(Node) -> Option<Vec<u8>>,
        clock: impl FnOnce() -> Option<Clock>,
    ) -> Option<Self> {
        let start = clock()?;
        let expired = match direct {
            Ok(row) => {
                // This hint avoids optional I/O on the ordinary fast path.
                // Only the two actual bracketing observations can validate it.
                let observed = std::str::from_utf8(&row)
                    .ok()?
                    .split_once(" observed_boot_ns=")?
                    .1
                    .split_once(' ')?
                    .0
                    .parse::<u64>()
                    .ok()?;
                if start.boot_ns.checked_sub(observed)? < signal::TTL_NS {
                    return Some(Self::Direct(row));
                }
                Some(row)
            }
            // Nodes reserves this result for ENODATA on a pinned signal file.
            Err(a22x_telephony::Error::NotFound) => None,
            Err(_) => return None,
        };
        let dual = read(Node::Dual)?;
        let stamps = dual_stamps(&dual, before, start.monotonic_ns)?;
        let raw = read(Node::SignalLane)?;
        if read(Node::Dual)? != dual || !raw.ends_with(b"\n") {
            return None;
        }
        Some(Self::Lane(LaneRead {
            raw,
            start,
            stamps,
            expired,
        }))
    }
}

struct LaneHistory {
    owner: Generation,
    sample: Snapshot,
    stamps: [u64; 3],
    current: LaneMetric,
    since: u64,
    last: Clock,
    expires: Option<u64>,
}

impl LaneHistory {
    fn measure(
        old: &mut Option<Self>,
        owner: Generation,
        e: &Evidence,
        read: LaneRead,
        now: Clock,
    ) -> Option<Quality> {
        const MS: u64 = 1_000_000;
        let previous = old.take();
        let start = read.start;
        let consistent = |a: Clock, b: Clock| {
            a.boot_ns <= b.boot_ns
                && a.monotonic_ns <= b.monotonic_ns
                && (b.boot_ns - a.boot_ns).abs_diff(b.monotonic_ns - a.monotonic_ns) < 100 * MS
        };
        if !consistent(start, now) || e.before != e.after || !e.state.registered() {
            return None;
        }
        if read.expired.as_ref().is_some_and(|row| {
            signal::checked_secondary(e, row, start.boot_ns) != Some(Quality::UNKNOWN)
        }) {
            return None;
        }
        let metric = signal::lane_metric(&read.raw)?;
        if metric.count == u32::MAX || metric.length == 0 {
            return None;
        }
        let mut next = Self {
            owner,
            sample: e.before,
            stamps: read.stamps,
            current: metric,
            since: now.boot_ns,
            last: now,
            expires: None,
        };
        let quality = signal::from_lane(e, &read.raw, start.boot_ns / MS, now.boot_ns / MS);
        if let Some(p) = previous.filter(|p| {
            p.owner == owner
                && p.sample == e.before
                && p.stamps == read.stamps
                && consistent(p.last, start)
        }) {
            // A whole millisecond of uncertainty is included in the age
            // bound. Never promote the baseline count or extend a deadline
            // by reading the same report again.
            if metric.count > p.current.count {
                next.since = p.since;
                if quality.recent && (metric.age_ms + 1) * MS <= start.boot_ns - p.since {
                    next.expires = start
                        .boot_ns
                        .checked_add((signal::TTL_MS - metric.age_ms) * MS);
                }
            } else if metric.count == p.current.count
                && metric.age_ms >= p.current.age_ms
                && metric
                    == (LaneMetric {
                        age_ms: metric.age_ms,
                        ..p.current
                    })
            {
                next.since = p.since;
                next.expires = p.expires;
            }
        }
        let current = quality.recent && next.expires.is_some_and(|until| now.boot_ns < until);
        *old = Some(next);
        current.then_some(quality)
    }
}

/// A source can suppress individual slots. Malformed whole-run evidence
/// invalidates the process, including any previous generation.
pub type Lines = [Option<Radio>; 2];

/// Keep display evidence out of all operations that accept live Lines.
/// A bare pair of Lines (including fixtures) cannot assert SIM absence.
pub(crate) struct Publication {
    lines: Lines,
    tray: Option<presence::Tray>,
    pub(crate) continuing_ps: Option<u8>,
    /// The registration of an existing grant while the module is not sure.
    pub(crate) doubtful_ps: Option<u8>,
    // Diagnostic only. No raw fields escape this cut.
    #[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
    pub(crate) ps_gap: Option<([&'static str; 3], bool, bool)>,
}

impl From<Lines> for Publication {
    fn from(lines: Lines) -> Self {
        Self {
            lines,
            tray: None,
            continuing_ps: None,
            doubtful_ps: None,
            #[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
            ps_gap: None,
        }
    }
}

impl Publication {
    /// No card in the phone, as the driver reports it for the first slot.
    #[cfg(test)]
    pub(crate) fn empty(run_ns: u64) -> Self {
        let row = b"SIM1 CARD_NOT_PRESENT events=3 latest=CARD_NOT_PRESENT query=NOT_SENT\nSIM2 NO_REPORT events=0 latest=NO_REPORT query=NOT_SENT\n";
        let mut out = Self::from([None, None]);
        out.tray = presence::report(run_ns, [Some(row); 2]);
        assert!(out.tray.is_some());
        out
    }

    /// The modem has answered plainly for the packet registration of SIM1.
    pub(crate) fn packet_known(&self) -> bool {
        self.lines[0].is_some_and(|line| line.packet_code.is_some())
    }

    pub(crate) fn split(self) -> (Lines, Option<presence::Tray>) {
        (self.lines, self.tray)
    }
}

/// The last measurement of SIM2 and when it was seen.
#[derive(Clone, Copy)]
struct Measured {
    card: a22x_profile_native::CardKey,
    quality: (u32, bool),
    boot_ns: u64,
}

impl Measured {
    const HOLD_NS: u64 = 10_000_000_000;

    /// Each registration event, as at every change between LTE and 5G, makes
    /// the record of the kernel void until the next measurement a second
    /// later. A registered line did not lose its signal in between.
    fn bridge(
        last: &mut Option<Self>,
        registered: bool,
        card: a22x_profile_native::CardKey,
        quality: (u32, bool),
        boot_ns: u64,
    ) -> (u32, bool) {
        if quality.1 {
            *last = Some(Self {
                card,
                quality,
                boot_ns,
            });
        }
        *last = last.filter(|m| {
            registered
                && m.card == card
                && boot_ns
                    .checked_sub(m.boot_ns)
                    .is_some_and(|age| age < Self::HOLD_NS)
        });
        last.map_or(quality, |m| m.quality)
    }
}

pub struct Source {
    pub nodes: Nodes,
    first: u32,
    run: Option<u64>,
    last_primary: Option<Primary>,
    packet_history: packet::History,
    #[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
    order: Order,
    #[cfg(not(feature = "guest"))]
    recovery_row: Option<String>,
    #[cfg(not(feature = "guest"))]
    operator: Option<operator::Window>,
    #[cfg(not(feature = "guest"))]
    pub profile_sample: Option<a22x_profile_service::Observation>,
    profile: Profile,
    lane_history: Option<LaneHistory>,
    measured: Option<Measured>,
    /// Whether the last sample had a line of the second SIM.
    shown: bool,
    #[cfg(all(feature = "service", not(feature = "guest")))]
    shown_first: bool,
    withhold: [bool; 2],
    bars: [Bars; 2],
}

/// Signal quality as published, per line. A reading moves by a few points
/// between samples; each move was a PropertiesChanged, and each of those a
/// complete reread by the oFono adapter. Display only: nothing decides on it.
#[derive(Default, Clone, Copy)]
struct Bars(Option<(Witness, bool, (u32, bool))>);

impl Bars {
    /// Below this many points a new reading keeps the published one.
    const STEP: u32 = 10;

    fn hold(&mut self, line: &mut Option<Radio>) {
        let Some(radio) = line else {
            self.0 = None;
            return;
        };
        let new = radio.quality;
        // LTE and NSA can share the anchor reading. SA cannot.
        let standalone = radio.access == a22x_radio_core::access::NR;
        if let Some((owner, old_standalone, old)) = self.0 {
            if owner == radio.owner
                && standalone == old_standalone
                && old.1 == new.1
                && old.0 != 0
                && new.0 != 0
                && old.0.abs_diff(new.0) < Self::STEP
            {
                radio.quality = old;
                return;
            }
        }
        self.0 = Some((radio.owner, standalone, new));
    }
}

impl Source {
    pub fn epoch(&self) -> Option<u64> {
        self.run
    }
    pub fn new(nodes: Nodes, first: u32, run: Option<u64>) -> Result<Self> {
        if first == 0 || run.is_some_and(|n| (n / 1_000_000) as u32 != first) {
            return Err(Fault::Epoch);
        }
        Ok(Self {
            nodes,
            first,
            run,
            last_primary: None,
            packet_history: packet::History::default(),
            #[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
            order: Order::default(),
            #[cfg(not(feature = "guest"))]
            recovery_row: None,
            #[cfg(not(feature = "guest"))]
            operator: None,
            #[cfg(not(feature = "guest"))]
            profile_sample: None,
            profile: Profile::default(),
            lane_history: None,
            measured: None,
            shown: false,
            #[cfg(all(feature = "service", not(feature = "guest")))]
            shown_first: false,
            withhold: [false; 2],
            bars: Default::default(),
        })
    }
    fn read(&self, node: Node) -> Result<Vec<u8>> {
        self.nodes.read(node).map_err(|_| Fault::Source)
    }
    fn settled(&self, node: Node, window: &mut Patience) -> Result<Vec<u8>> {
        window.read(
            || self.nodes.read(node),
            || clock().ok().map(|c| c.boot_ns),
            std::thread::sleep,
        )
    }
    fn state(&mut self) -> Result<Vec<u8>> {
        let state = self.read(Node::State)?;
        let run = healthy_run(&state, self.first).map_err(|_| Fault::Epoch)?;
        if self.run.is_some_and(|p| p != run) {
            return Err(Fault::Epoch);
        }
        self.run = Some(run);
        Ok(state)
    }
    /// Counters that move with every call, message, card and registration
    /// event of either SIM. Signal reports, file requests and interrupts are
    /// left out: they come all the time and the regular turn shows them.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn mark(&mut self) -> Result<Mark> {
        let state = self.state()?;
        Mark::parse(&state).ok_or(Fault::Malformed)
    }

    fn card(&mut self) -> Result<Primary> {
        let bytes = self.read(Node::Card)?;
        let current = Primary::observe(&mut self.last_primary, &bytes)?;
        #[cfg(not(feature = "guest"))]
        {
            self.recovery_row = std::str::from_utf8(&bytes)
                .ok()
                .and_then(|v| v.split_inclusive('\n').next())
                .map(str::to_owned);
        }
        Ok(current)
    }
    fn pair(
        &mut self,
        a: &[u8],
        b: &[u8],
        metric: Option<Metric>,
        nr: Option<&[u8]>,
    ) -> Result<Option<Radio>> {
        self.pair_with_clock(a, b, metric, nr, || clock().map_err(|_| Fault::Epoch))
    }

    fn pair_with_clock(
        &mut self,
        a: &[u8],
        b: &[u8],
        metric: Option<Metric>,
        nr: Option<&[u8]>,
        sample_clock: impl FnOnce() -> Result<Clock>,
    ) -> Result<Option<Radio>> {
        let first = Snapshot::parse(a).map_err(|_| Fault::Malformed)?;
        #[cfg(not(feature = "guest"))]
        let current = a22x_profile_service::Observation::parse(b).map_err(|_| Fault::Malformed)?;
        #[cfg(not(feature = "guest"))]
        let second = current.sample();
        #[cfg(feature = "guest")]
        let second = Snapshot::parse(b).map_err(|_| Fault::Malformed)?;
        if first.key() != second.key() {
            return Err(Fault::Incoherent);
        }
        let expected_run_ns = self.run.ok_or(Fault::Epoch)?;
        let time = sample_clock()?;
        let now = time.monotonic_ns;
        let mut observe = |record, confirmed| {
            self.profile
                .observe_snapshot(Input {
                    monotonic_ns: now,
                    record,
                    expected_run_ns,
                    confirmed: Some(confirmed),
                    services: Services {
                        owns_line: true,
                        radio_on: true,
                        ..Services::default()
                    },
                })
                .map_err(|_| Fault::Incoherent)
        };
        // Either sample may interrupt a continuous registration interval.
        observe(first, second.key())?;
        let view = observe(second, first.key())?;
        #[cfg(not(feature = "guest"))]
        {
            self.profile_sample = Some(current);
        }
        let mut radio = secondary(second, view);
        if let Some(r) = &mut radio {
            r.packet_act = second
                .ps()
                .filter(|ps| {
                    a == b
                        && second.status() == Status::Ready
                        && ps.registered()
                        && ps.event > second.key().card_event
                })
                .map(|ps| ps.act);
            // Recompute on every poll, even when the optional record or
            // signal is missing. SIM1's SCG never contributes to this mask.
            r.access =
                a22x_radio_core::access::secondary_technologies(r.access, a, nr, b, time.boot_ns);
        }
        // A SIM2 LTE metric has no meaning across an SA observation,
        // even when a mixed pair has already withdrawn the access mask.
        if first.standalone_nr()
            || second.standalone_nr()
            || radio.is_none_or(|r| !r.status.registered())
        {
            self.measured = None;
        }
        let mut history = self.lane_history.take();
        if let (Some(r), Some(generation), Some(metric)) = (&mut radio, view.generation, metric) {
            let evidence = Evidence {
                slot: Slot::Two,
                state: r.status,
                confirmed: generation.card,
                before: first,
                after: second,
            };
            r.quality = match metric {
                Metric::Direct(row) => signal::secondary(&evidence, &row, time.boot_ns),
                Metric::Lane(read) => {
                    let q = LaneHistory::measure(&mut history, generation, &evidence, read, time);
                    self.lane_history = history;
                    q.unwrap_or(Quality::UNKNOWN)
                }
            }
            .as_tuple();
            r.quality = Measured::bridge(
                &mut self.measured,
                r.status.registered(),
                generation.card,
                r.quality,
                time.boot_ns,
            );
        }
        Ok(radio)
    }
    /// Verify the separate primary event counter and complete SIM2 card
    /// witness on each side of a paired mode sample. A registration number
    /// or the other slot's card counter cannot identify this SIM.
    #[cfg(not(feature = "guest"))]
    pub(crate) fn mode_witnesses(
        &self,
        lines: Lines,
    ) -> Option<(u32, a22x_profile_native::CardKey)> {
        self.mode_cards(lines).ok()
    }

    #[cfg(not(feature = "guest"))]
    pub(crate) fn mode_cards(&self, lines: Lines) -> Result<(u32, a22x_profile_native::CardKey)> {
        let run = self.run.ok_or(Fault::Epoch)?;
        let read = |node| self.nodes.read(node).map_err(witness_fault);
        let state = read(Node::State)?;
        if healthy_run(&state, self.first).map_err(|_| Fault::Epoch)? != run {
            return Err(Fault::Epoch);
        }
        let first = primary_card(&read(Node::Card)?)?;
        if self.last_primary != Some(first)
            || first.card != Status::Ready
            || lines[0].ok_or(Fault::Incoherent)?.owner != Witness::Primary(first.event)
        {
            return Err(Fault::Incoherent);
        }
        let second = Snapshot::parse(&read(Node::Secondary)?).map_err(|_| Fault::Malformed)?;
        let Witness::Secondary(live) = lines[1].ok_or(Fault::Incoherent)?.owner else {
            return Err(Fault::Incoherent);
        };
        (second.status() == Status::Ready
            && second.key() == live.card
            && second.key().run_ns == run
            && self.profile_sample.ok_or(Fault::Incoherent)?.sample().key() == live.card)
            .then_some((first.event, live.card))
            .ok_or(Fault::Incoherent)
    }
    /// The same for a card without a usable neighbour. The record of the
    /// other slot has to name its state, silence is not enough: a second
    /// card may still be on its way.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn only_witness(&self, slot: Slot, lines: Lines) -> Option<()> {
        let run = self.run?;
        let state = self.nodes.read(Node::State).ok()?;
        if healthy_run(&state, self.first).ok()? != run {
            return None;
        }
        let first = primary_card(&self.nodes.read(Node::Card).ok()?).ok()?;
        let second = Snapshot::parse(&self.nodes.read(Node::Secondary).ok()?).ok()?;
        if self.last_primary != Some(first)
            || second.key().run_ns != run
            || self.profile_sample?.sample().key() != second.key()
        {
            return None;
        }
        let (own, other) = match slot {
            Slot::One => (first.card, second.status()),
            Slot::Two => (second.status(), first.card),
        };
        let witness = match lines[slot as usize]?.owner {
            Witness::Primary(event) => slot == Slot::One && event == first.event,
            Witness::Secondary(live) => slot == Slot::Two && live.card == second.key(),
            #[allow(unreachable_patterns)]
            _ => false,
        };
        (own == Status::Ready
            && !matches!(other, Status::Ready | Status::NoReport | Status::Unknown)
            && witness)
            .then_some(())
    }
    // A validated, unchanged pair from this Source. No reconstruction
    // of latest/query and no fall back to an older generation.
    #[cfg(not(feature = "guest"))]
    pub(crate) fn recovery_cards(&self) -> Option<&str> {
        let row = self.recovery_row.as_deref()?;
        let current = self.read(Node::Card).ok()?;
        (self.last_primary == Some(primary_card(&current).ok()?)
            && current.starts_with(row.as_bytes()))
        .then_some(row)
    }

    /// What each slot holds by the last complete reading. None: not known.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn cards(&self) -> [Option<Status>; 2] {
        [
            self.last_primary.map(|p| p.card),
            self.profile_sample.map(|s| s.sample().status()),
        ]
    }

    pub fn sample(&mut self) -> Result<Lines> {
        self.publication().map(|sample| sample.lines)
    }

    // The last run check already carries the current registration. It
    // can withdraw evidence from the card-bracketed sample, never grant
    // a new technology or a different registration outside that bracket.
    fn primary_at_publish(
        state: &[u8],
        last: &[u8],
        previous: Option<Primary>,
        first: Result<Primary>,
        second: Result<Primary>,
    ) -> Option<Radio> {
        let mut line = Primary::publish(state, first, second)?;
        let current = second.ok()?;
        let end = primary(last, current).ok()??;
        let proof = packet::Evidence::from_bytes(state);
        if proof != packet::Evidence::from_bytes(last)
            || !proof.timely()
            || line.status != end.status
            || line.registration != end.registration
            || line.packet_code != end.packet_code
            || line.packet != end.packet
            || line.circuit != end.circuit
        {
            // Both card reads agreed. Withdraw registration without
            // suggesting removal of the SIM or retiring its MM owner.
            return Some(Radio::new(
                line.owner,
                LineState::Searching,
                line.unlock,
                line.card,
            ));
        }
        // The intersection of NR-SA and LTE+NR-NSA is the NR bit, but
        // neither read would confirm standalone service across the poll.
        if (line.access == a22x_radio_core::access::NR)
            != (end.access == a22x_radio_core::access::NR)
        {
            line.access = 0;
        } else {
            line.access &= end.access;
        }
        if previous.is_some_and(|prior| prior != current) {
            // state has no SCG generation. Keep the confirmed base RAT
            // until the next complete poll of this replacement card.
            line.access &= !a22x_radio_core::access::NR;
        }
        Some(line)
    }

    /// Leave a line out of the next sample. The one after it has a new
    /// serial, and only that can be published again under the same card.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn renew(&mut self, slots: [bool; 2]) {
        for (held, renew) in self.withhold.iter_mut().zip(slots) {
            *held |= renew;
        }
    }

    pub(crate) fn publication(&mut self) -> Result<Publication> {
        #[cfg(not(feature = "guest"))]
        let previous = self.operator.take();
        let start = self.state()?;
        let prior_card = self.last_primary;
        let first_a = self.card();
        #[cfg(not(feature = "guest"))]
        let row = self.recovery_row.take();
        let mut window = Patience::default();
        let other_a = self.settled(Node::Secondary, &mut window);
        #[cfg(not(feature = "guest"))]
        let restart = restart::Restart::begin(
            self,
            &window,
            &start,
            prior_card.filter(|p| first_a == Ok(*p)),
            other_a.as_deref().ok(),
        );
        let state = self.state()?;
        let metric = other_a.as_ref().ok().and_then(|a| {
            Metric::read(
                a,
                self.nodes.read(Node::Signal),
                |node| self.read(node).ok(),
                || clock().ok(),
            )
        });
        let nr = self.read(Node::SecondaryNr).ok();
        let first_b = self.card();
        let other_b = self.settled(Node::Secondary, &mut window);
        let last = self.state()?;
        #[cfg(not(feature = "guest"))]
        let tray = presence::Tray::from_pair(
            self.run.ok_or(Fault::Epoch)?,
            first_a.ok(),
            first_b.ok(),
            row.as_deref(),
            self.recovery_row.as_deref(),
        );
        #[cfg(feature = "guest")]
        let tray = None;
        let mut one = Self::primary_at_publish(&state, &last, prior_card, first_a, first_b);
        if std::mem::take(&mut self.withhold[0]) {
            one = None;
            #[cfg(all(feature = "service", not(feature = "guest")))]
            {
                self.shown_first = false;
            }
        }
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if one.is_none() && std::mem::take(&mut self.shown_first) {
            let why = primary_loss([&state, &last], first_a, first_b);
            #[cfg(not(test))]
            eprintln!("a22x-modemd: SIM1 record lost ({why})");
            #[cfg(test)]
            let _ = why;
        }
        #[cfg(all(feature = "service", not(feature = "guest")))]
        {
            self.shown_first = one.is_some();
        }
        let proof = packet::Evidence::from_bytes(&start);
        let middle = packet::Evidence::from_bytes(&state);
        let stable = proof == middle;
        let prior_history = self.packet_history;
        // Only a positively published registration may advance the history.
        let card = first_b
            .ok()
            .filter(|_| one.is_some_and(|line| line.packet != 0));
        if !self.packet_history.observe(proof, card.filter(|_| stable)) || !stable {
            if let Some(line) = one.as_mut().filter(|r| r.unlock == 1) {
                *line = Radio::new(line.owner, LineState::Searching, line.unlock, line.card);
            }
        }
        // A restart is a private witness only. The original, interrupted
        // publication above stays unknown for the UI and all new actions.
        #[cfg(not(feature = "guest"))]
        let proof = restart
            .filter(|_| other_a == other_b)
            .and_then(|r| r.finish(&window, &state, &last))
            .unwrap_or(proof);
        // A later CS indication or a forward step inside this read can
        // hide the ordinary packet code. Keep the public RAT and all new
        // actions strict, and retain the high-water mark of the last PS.
        #[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
        let mut ps_gap = None;
        let mut doubtful_ps = None;
        let continuing_ps = one
            .filter(|r| r.unlock == 1 && r.packet_code.is_none())
            .and_then(|_| {
                let same = prior_card.filter(|p| first_a == Ok(*p) && first_b == Ok(*p));
                let end = packet::Evidence::from_bytes(&last);
                let code = prior_history
                    .continuing([proof, middle, end], same)
                    .or_else(|| {
                        packet::withheld(&start)
                            .then(|| prior_history.unmoved([middle, end], same))
                            .flatten()
                    })
                    .filter(|_| self.packet_history.observe(end, same));
                if code.is_none() {
                    doubtful_ps = prior_history.doubtful([&start, &state, &last], same);
                }
                #[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
                if code.is_none() {
                    let classes = [(proof, &start), (middle, &state), (end, &last)]
                        .map(|(p, bytes)| p.label(bytes));
                    ps_gap = Some((classes, same.is_some(), window.tries != 0));
                }
                code
            });
        #[cfg(not(feature = "guest"))]
        if one.is_none() || row != self.recovery_row {
            self.recovery_row = None;
        }
        #[cfg(not(feature = "guest"))]
        if self.recovery_row.is_some() {
            self.operator = previous.filter(|window| window.matches(one));
        }
        #[cfg(not(feature = "guest"))]
        {
            self.profile_sample = None;
        }
        let two = match (other_a, other_b) {
            _ if std::mem::take(&mut self.withhold[1]) => Err(Fault::Renewed),
            (Ok(a), Ok(b)) => self.pair(&a, &b, metric, nr.as_deref()),
            (Err(fault), _) | (_, Err(fault)) => Err(fault),
        }
        .inspect(|line| self.shown = line.is_some())
        .unwrap_or_else(|_fault| {
            #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
            if self.shown {
                eprintln!("a22x-modemd: SIM2 record lost ({_fault:?})");
            }
            self.shown = false;
            self.profile.interrupt();
            self.lane_history = None;
            None
        });
        #[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
        if let Some(note) = self.order.note(one, &last) {
            #[cfg(not(test))]
            eprintln!("a22x-modemd: {note}");
            #[cfg(test)]
            let _ = note;
        }
        let mut lines = [one, two];
        for (bars, line) in self.bars.iter_mut().zip(&mut lines) {
            bars.hold(line);
        }
        Ok(Publication {
            lines,
            tray,
            continuing_ps,
            doubtful_ps,
            #[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
            ps_gap,
        })
    }
}

#[cfg(test)]
#[path = "primary_status_tests.rs"]
mod primary_status_tests;

#[cfg(all(test, not(feature = "service")))]
#[path = "sim2_nr_tests.rs"]
mod sim2_nr_tests;

#[cfg(all(test, not(feature = "service")))]
#[path = "sim2_signal_tests.rs"]
mod sim2_signal_tests;

#[cfg(test)]
mod patience_tests {
    use super::*;
    use a22x_telephony::Error;
    use std::cell::{Cell, RefCell};

    fn run(failures: usize, error: Error, cost_ms: u64) -> (Result<u8>, Vec<u64>, usize) {
        let (time, reads) = (Cell::new(1_u64), Cell::new(0));
        let pauses = RefCell::new(Vec::new());
        let mut window = Patience::default();
        let mut result = Ok(0);
        // Both records of one sample share the window.
        for _ in 0..2 {
            result = window.read(
                || {
                    reads.set(reads.get() + 1);
                    time.set(time.get() + cost_ms * 1_000_000);
                    if reads.get() <= failures {
                        Err(error)
                    } else {
                        Ok(7)
                    }
                },
                || Some(time.get()),
                |pause| {
                    pauses.borrow_mut().push(pause.as_millis() as u64);
                    time.set(time.get() + pause.as_nanos() as u64);
                },
            );
            if result.is_err() {
                break;
            }
        }
        (result, pauses.into_inner(), reads.get())
    }

    #[test]
    #[cfg(not(feature = "guest"))]
    fn a_busy_card_read_is_distinct_from_a_missing_or_malformed_record() {
        assert_eq!(witness_fault(Error::InProgress), Fault::Unsettled);
        for error in [
            Error::Stale,
            Error::Aborted,
            Error::TooMany,
            Error::Unsupported,
        ] {
            assert_eq!(witness_fault(error), Fault::Source);
        }
    }

    #[test]
    fn an_unfinished_record_is_read_again_within_one_window() {
        assert_eq!(run(0, Error::InProgress, 0), (Ok(7), vec![], 2));
        assert_eq!(run(3, Error::InProgress, 0), (Ok(7), vec![4, 12, 24], 5));
        let (result, pauses, reads) = run(9, Error::InProgress, 0);
        assert_eq!(result, Err(Fault::Unsettled));
        assert_eq!((pauses, reads), (vec![4, 12, 24, 48], 5));
        // Slow reads count towards the window as well.
        let (result, pauses, _) = run(9, Error::InProgress, 40);
        assert_eq!((result, pauses), (Err(Fault::Unsettled), vec![4, 12]));
    }

    #[test]
    fn any_other_failure_is_final() {
        for error in [
            Error::Aborted,
            Error::Stale,
            Error::Protocol,
            Error::NotFound,
        ] {
            assert_eq!(run(1, error, 0), (Err(Fault::Source), vec![], 1));
        }
    }
}

#[cfg(test)]
mod bars_tests {
    use super::*;

    #[test]
    fn standalone_nr_never_inherits_a_nearby_lte_reading() {
        use a22x_radio_core::access::{LTE, NR};
        let mut bars = Bars::default();
        let mut shown = |access: u32, quality: u32| {
            let mut r = Radio::new(Witness::Primary(1), LineState::Home, 1, Status::Ready);
            r.access = access;
            r.quality = (quality, true);
            let mut line = Some(r);
            bars.hold(&mut line);
            line.unwrap().quality
        };
        assert_eq!(shown(LTE, 60), (60, true));
        assert_eq!(shown(LTE | NR, 62), (60, true));
        assert_eq!(shown(NR, 65), (65, true));
        assert_eq!(shown(NR, 68), (65, true));
        assert_eq!(shown(LTE | NR, 62), (62, true));
    }

    #[test]
    fn small_moves_of_the_signal_keep_the_published_bars() {
        let mut bars = Bars::default();
        let mut shown = |owner, q: u32, recent| {
            let mut r = Radio::new(Witness::Primary(owner), LineState::Home, 0, Status::Ready);
            r.quality = (q, recent);
            let mut line = Some(r);
            bars.hold(&mut line);
            line.unwrap().quality
        };
        assert_eq!(shown(1, 60, true), (60, true));
        assert_eq!(shown(1, 64, true), (60, true));
        assert_eq!(shown(1, 51, true), (60, true));
        assert_eq!(shown(1, 50, true), (50, true));
        assert_eq!(shown(1, 55, true), (50, true));
        // No signal, a stale reading and a new card always show at once.
        assert_eq!(shown(1, 0, true), (0, true));
        assert_eq!(shown(1, 3, true), (3, true));
        assert_eq!(shown(1, 5, false), (5, false));
        assert_eq!(shown(2, 7, false), (7, false));
        let mut none = None;
        bars.hold(&mut none);
        assert_eq!(bars.0, None);
    }
}

#[cfg(all(test, feature = "service", not(feature = "guest")))]
mod mark_tests {
    use super::{Mark, Primary, Source, Status};
    use a22x_radio_core::access::{LTE, NR};

    #[test]
    fn primary_nr_uses_only_nr_signal_and_accepts_absent_scg() {
        let card = Primary {
            event: 1,
            card: Status::Ready,
        };
        let sample = |state: &str| super::primary(state.as_bytes(), card);
        let sa = STATE.replace("act=33", "act=36");
        let line = sample(&sa).unwrap().unwrap();
        assert_eq!(line.quality, (0, false));
        let measured = sa
            .replace("nr_rsrp=0", "nr_rsrp=-116")
            .replace("scg=0", "scg=255");
        let line = sample(&measured).unwrap().unwrap();
        assert_eq!((line.access, line.quality), (NR, (10, true)));
        assert!(sample(&measured.replace("scg=255", "scg=2")).is_err());
        assert!(sample(&STATE.replace("scg=0", "scg=255")).is_err());
    }

    #[test]
    fn primary_nr_requires_two_consistent_packet_reports_for_the_same_card() {
        let card = Primary {
            event: 1,
            card: Status::Ready,
        };
        let report = |first: &str, last: &str, previous: Primary| {
            Source::primary_at_publish(
                first.as_bytes(),
                last.as_bytes(),
                Some(previous),
                Ok(card),
                Ok(card),
            )
            .unwrap()
            .access
        };
        let sa = STATE.replace("act=33", "act=36");
        let nsa = STATE.replace("scg=0", "scg=1");
        assert_eq!(report(STATE, STATE, card), LTE);
        assert_eq!(report(&nsa, &nsa, card), LTE | NR);
        assert_eq!(report(&sa, &sa, card), NR);
        let roaming = sa.replace("state=2", "state=6");
        assert_eq!(report(&roaming, &roaming, card), NR);
        let cs = sa.replace("domain=3", "domain=2");
        assert_eq!(report(&cs, &cs, card), 0);
        let old = Primary { event: 0, ..card };
        assert_eq!(report(&sa, &sa, old), 0);
        assert_eq!(report(&nsa, &sa, card), 0);
        assert_eq!(report(&sa, &nsa, card), 0);
        assert_eq!(report(&nsa, STATE, card), LTE);
        assert_eq!(report(STATE, &nsa, card), LTE);
    }

    const STATE: &str = "fs=1895 stop=0 frames=2512 seq=5433 fs_total=1895 finished=0 error=0\nq1=121 blocked=0 sunk=746 rx=20808 tx=7488 recycled=16 moved=0 calls2=0 secs=31\nregistered=12 domain=3 state=2 act=33 scg=0 rsrp=-108 nr_rsrp=0\ncalls=0 call=0x0 irq=2714 irq_rc=0\npdn=5 dpm_ready=1 dpm_rc=0 sms_seen=0 sms_acked=0 sms_in=0 sms_bad=0\nd17q_card0=1\nd17q_card1=2 d17q_reg0=18 d17q_reg1=34\nt_up=65387\nd17e_n=46 d17d_n=46\n";

    #[test]
    fn registration_candidate_requires_exact_unique_and_valid_counters() {
        let old = Mark::report(41);
        let fresh = Mark::report(42);
        assert_eq!(fresh.secondary_after(&old), Some(42));
        for key in Mark::KEYS {
            let prefix = format!("{key}=");
            let word = fresh
                .0
                .split_ascii_whitespace()
                .find(|w| w.starts_with(&prefix))
                .unwrap();
            let missing = fresh.0.replace(word, "");
            assert!(Mark::parse(missing.as_bytes()).is_none(), "{key}");
            assert!(
                Mark::parse(format!("{} {word}", fresh.0).as_bytes()).is_none(),
                "{key}"
            );
            // An extra key cannot disguise a missing one.
            let extra = if key == "calls2" {
                "secs=1"
            } else {
                "calls2=42"
            };
            assert!(
                Mark::parse(format!("{missing} {extra}").as_bytes()).is_none(),
                "{key}"
            );
            for bad in ["", "+1", "1a", "01", "1=2", "18446744073709551616"] {
                let text = fresh.0.replace(word, &format!("{prefix}{bad}"));
                assert!(Mark::parse(text.as_bytes()).is_none(), "{key}");
            }
            // Any additional moving key, including either card, SEC, SMS
            // and the data-path ordinals, forces the full follow-up.
            let changed = if key == "call" { "0x1" } else { "9" };
            let text = fresh.0.replace(word, &format!("{prefix}{changed}"));
            assert!(
                Mark::parse(text.as_bytes())
                    .unwrap()
                    .secondary_after(&old)
                    .is_none(),
                "{key}"
            );
        }
        let text = fresh.0.replace("calls2=42", "calls2=4294967296");
        assert!(Mark::parse(text.as_bytes()).is_none());
        for (start, end) in [
            (0, 1),
            (41, 41),
            (41, 43),
            (42, 41),
            (u32::MAX - 1, u32::MAX),
            (u32::MAX, 0),
        ] {
            assert!(Mark::report(end)
                .secondary_after(&Mark::report(start))
                .is_none());
        }
        for (from, to) in [
            ("error=0", "error=-1"),
            ("blocked=0", "blocked=1"),
            ("d17q_card1=1", "d17q_card1=0"),
            ("secs=1", "secs=4294967295"),
        ] {
            let change = |m: &Mark| Mark::parse(m.0.replace(from, to).as_bytes()).unwrap();
            assert!(change(&fresh).secondary_after(&change(&old)).is_none());
        }
    }

    #[test]
    fn events_change_the_mark_and_signal_reports_do_not() {
        let mark = |s: &str| Mark::parse(s.as_bytes());
        let first = mark(STATE).unwrap();
        for (old, new) in [
            ("sunk=746 rx=20808", "sunk=748 rx=20984"),
            ("rsrp=-108", "rsrp=-101"),
            ("irq=2714", "irq=2800"),
            ("frames=2512 seq=5433", "frames=2513 seq=5440"),
        ] {
            assert_eq!(mark(&STATE.replace(old, new)).unwrap(), first);
        }
        for (old, new) in [
            ("calls=0 call=0x0", "calls=1 call=0x20102"),
            ("calls2=0", "calls2=1"),
            ("secs=31", "secs=32"),
            ("registered=12", "registered=4"),
            ("scg=0", "scg=1"),
            ("sms_seen=0", "sms_seen=1"),
            ("d17q_reg1=34", "d17q_reg1=35"),
            ("d17q_card1=2", "d17q_card1=3"),
            ("finished=0", "finished=1"),
        ] {
            assert_ne!(mark(&STATE.replace(old, new)).unwrap(), first, "{new}");
        }
        assert!(mark(&STATE.replace(" calls2=0 secs=31", "")).is_none());
        assert!(mark("stop").is_none());
    }
}

#[cfg(test)]
mod measured_tests {
    use super::Measured;
    use a22x_profile_native::CardKey;

    const KEY: CardKey = CardKey {
        run_ns: 9,
        epoch: 1,
        card_event: 1,
    };
    const NONE: (u32, bool) = (0, false);

    #[test]
    fn a_change_of_the_radio_technology_does_not_show_a_lost_signal() {
        let sec = 1_000_000_000;
        let mut last = None;
        let mut see = |registered, card, quality, at: u64| {
            Measured::bridge(&mut last, registered, card, quality, at * sec)
        };
        assert_eq!(see(true, KEY, NONE, 1), NONE);
        assert_eq!(see(true, KEY, (57, true), 2), (57, true));
        assert_eq!(see(true, KEY, NONE, 3), (57, true));
        assert_eq!(see(true, KEY, (42, true), 4), (42, true));
        // A signal that stays away is reported after all.
        assert_eq!(see(true, KEY, NONE, 13), (42, true));
        assert_eq!(see(true, KEY, NONE, 14), NONE);
        // Neither another card nor a lost registration inherits it.
        assert_eq!(see(true, KEY, (42, true), 20), (42, true));
        let other = CardKey {
            epoch: KEY.epoch + 1,
            ..KEY
        };
        assert_eq!(see(true, other, NONE, 21), NONE);
        assert_eq!(see(true, KEY, (42, true), 22), (42, true));
        assert_eq!(see(false, KEY, NONE, 23), NONE);
        assert_eq!(see(true, KEY, NONE, 24), NONE);
    }
}
