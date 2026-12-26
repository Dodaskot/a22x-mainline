//! Passive n084 observation. This code cannot admit any transport action.
//! Source ordering is state, sim2_v2, state, sim2_v2, state. Each state
//! protects both the full startup clock and its truncated millisecond ABI.
use crate::registration::{Observer, Registration, Snapshot, Status};
use std::collections::BTreeMap;

pub const MAX_STATE: usize = 8192;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Failure {
    State,
    Unhealthy,
    Generation,
    Record,
    Regression,
    CardChanged,
    Clock,
}

fn decimal(input: &str) -> Option<u64> {
    if input.is_empty()
        || (input.starts_with('0') && input.len() > 1)
        || input.len() > 20
        || !input.bytes().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    input.parse().ok()
}

fn numeric(input: &str) -> bool {
    if let Some(hex) = input.strip_prefix("0x") {
        return (1..=8).contains(&hex.len())
            && hex
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c));
    }
    if let Some(s) = input.strip_prefix('-') {
        return matches!(decimal(s), Some(1..=2_147_483_648));
    }
    decimal(input).is_some()
}

/// Return only the full run identifier. No other state fields leave the parser.
pub fn healthy_run(raw: &[u8], expected_ms: u32) -> Result<u64, Failure> {
    if raw.is_empty() || raw.len() > MAX_STATE || !raw.is_ascii() {
        return Err(Failure::State);
    }
    let text = std::str::from_utf8(raw)
        .map_err(|_| Failure::State)?
        .strip_suffix('\n')
        .ok_or(Failure::State)?;
    let mut fields = BTreeMap::new();
    for token in text.split([' ', '\n']) {
        let (key, value) = token.split_once('=').ok_or(Failure::State)?;
        if key.is_empty()
            || key.len() > 63
            || !key.as_bytes()[0].is_ascii_lowercase()
            || !key
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
            || !numeric(value)
            || fields.insert(key, value).is_some()
        {
            return Err(Failure::State);
        }
    }
    let field = |key| {
        fields
            .get(key)
            .and_then(|v| decimal(v))
            .ok_or(Failure::State)
    };
    for key in ["blocked", "stop", "finished", "error"] {
        if fields.get(key).ok_or(Failure::State)? != &"0" {
            return Err(Failure::Unhealthy);
        }
    }
    if field("d17d_v")? != 1 || field("d17q_v")? != 1 {
        return Err(Failure::State);
    }
    let run = field("d17d_run")?;
    if expected_ms == 0
        || run == 0
        || run == u64::MAX
        || field("d17e_run")? != run
        || (run / 1_000_000) as u32 != expected_ms
        || field("t_first")? != u64::from(expected_ms)
    {
        return Err(Failure::Generation);
    }
    Ok(run)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Projection {
    /// Raw current domain evidence, independent of bearer and call states.
    pub registration: u32,
    pub access_technologies: u32,
    pub prerequisite: Registration,
}

/// Project just the confirmed domains newer than this card observation.
/// A registration prerequisite does not grant permission to use a bearer.
pub fn projection(sample: Snapshot, prerequisite: Registration) -> Projection {
    let mut networks = 0u8;
    let mut technologies = 0u32;
    for domain in [sample.cs(), sample.ps()].into_iter().flatten() {
        if sample.status() != Status::Ready
            || !domain.registered()
            || domain.event <= sample.key().card_event
        {
            continue;
        }
        networks |= if domain.code == 2 { 1 } else { 2 };
        technologies |= match domain.act {
            1 => 1 << 1,
            2 => 1 << 3,
            3 => 1 << 4,
            33 => 1 << 14,
            _ => 0,
        };
    }
    Projection {
        registration: match networks {
            1 => 1, // home
            2 => 5, // roaming
            _ => 4, // no current report or conflicting domains
        },
        // A circuit registration retained from LTE is not evidence that
        // standalone packet service is currently using an LTE anchor.
        access_technologies: if sample.standalone_nr() {
            1 << 15
        } else {
            technologies
        },
        prerequisite,
    }
}

pub struct Pair<'a> {
    pub state: [&'a [u8]; 3],
    pub sim2: [&'a [u8]; 2],
}

/// A startup snapshot can be cached. The observer never establishes a new
/// card admission, authorizes a profile or asserts service readiness.
#[derive(Default)]
pub struct Window {
    observer: Observer,
    last_time: Option<u64>,
    terminal: Option<Failure>,
}

impl Window {
    /// Fail closed for a changed owner, epoch, card witness or invalid record.
    /// The caller must obtain a fresh owner check before a new observation.
    pub fn observe(
        &mut self,
        now_ns: u64,
        expected_ms: u32,
        pair: Pair<'_>,
    ) -> Result<Projection, Failure> {
        if let Some(error) = self.terminal {
            return Err(error);
        }
        let result = self.check(now_ns, expected_ms, pair);
        if let Err(failure) = result {
            self.terminal = Some(failure);
        }
        result
    }

    fn check(
        &mut self,
        now_ns: u64,
        expected_ms: u32,
        pair: Pair<'_>,
    ) -> Result<Projection, Failure> {
        if self.last_time.is_some_and(|last| last > now_ns) {
            return Err(Failure::Clock);
        }
        self.last_time = Some(now_ns);
        let run = healthy_run(pair.state[0], expected_ms)?;
        for record in &pair.state[1..] {
            if healthy_run(record, expected_ms)? != run {
                return Err(Failure::Generation);
            }
        }
        let mut final_projection = None;
        for row in pair.sim2 {
            let sample = Snapshot::parse(row).map_err(|_| Failure::Record)?;
            if sample.key().run_ns != run {
                return Err(Failure::Generation);
            }
            if let Some(prev) = self.observer.high_water() {
                if prev.key().run_ns != run {
                    return Err(Failure::Generation);
                }
                if prev.key() != sample.key() {
                    return Err(if sample.follows(prev) {
                        Failure::CardChanged
                    } else {
                        Failure::Regression
                    });
                }
            }
            // No intermediate observation is skipped, including CS loss in
            // the first of a pair of otherwise equal-looking samples.
            let prerequisite = self
                .observer
                .observe_snapshot(now_ns, sample)
                .map_err(|_| Failure::Regression)?;
            final_projection = Some(projection(sample, prerequisite));
        }
        final_projection.ok_or(Failure::Record)
    }
}
