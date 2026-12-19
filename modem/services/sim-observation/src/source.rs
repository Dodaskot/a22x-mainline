// SPDX-License-Identifier: MIT
//! Passive reads only. The caller supplies complete reads, never filenames.
use crate::{slot2_card_exact, slot2_v1, CardSnapshot, Mode, Observation, Sample};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Node {
    Cards,
    V1,
    V2,
    Guard,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Fault {
    Unavailable,
    Pending,
    InvalidNumber,
    InvalidText,
    NoData,
}
/// Copy at most the supplied bound from one observation. None represents
/// the producer's deferred snapshot. Only the passive Local poll may defer.
pub trait Source {
    fn read(&mut self, node: Node, dst: &mut [u8]) -> Result<Option<usize>, Fault>;
    /// Return true only if the delay elapsed with the same bus and startup.
    fn defer(&mut self, _bus: u64, _startup: u32, _delay_ns: u64) -> bool {
        false
    }
}
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Record {
    Card(CardSnapshot),
    V1(Sample),
    V2(Observation),
}

fn ascii(data: &[u8]) -> Result<&str, Fault> {
    if !data.is_ascii() {
        return Err(Fault::InvalidText);
    }
    std::str::from_utf8(data).map_err(|_| Fault::InvalidText)
}

/// int(field, 0) on ASCII guard fields. Only zero and positive u32 values
/// have separate meanings. Larger nonzero integers never wrap into a witness.
fn number(text: &str) -> Result<u64, Fault> {
    let negative = text.starts_with('-');
    let body = text.strip_prefix(['+', '-']).unwrap_or(text);
    let (radix, digits, prefixed) = match body.as_bytes() {
        [b'0', b'x' | b'X', ..] => (16, &body[2..], true),
        [b'0', b'b' | b'B', ..] => (2, &body[2..], true),
        [b'0', b'o' | b'O', ..] => (8, &body[2..], true),
        _ => (10, body, false),
    };
    let mut before_digit = prefixed;
    let mut n = 0u64;
    let mut any = false;
    for c in digits.chars() {
        if c == '_' && before_digit {
            before_digit = false;
            continue;
        }
        let d = c.to_digit(radix).ok_or(Fault::InvalidNumber)?;
        n = n.saturating_mul(radix.into()).saturating_add(d.into());
        before_digit = true;
        any = true;
    }
    if !any || !before_digit || (!prefixed && digits.starts_with('0') && n != 0) {
        return Err(Fault::InvalidNumber);
    }
    Ok(if negative && n != 0 { u64::MAX } else { n })
}

pub fn guard(raw: &[u8], strict: bool) -> Result<Option<u32>, Fault> {
    if raw.len() > 4096 {
        return Ok(None);
    }
    let mut seen = BTreeSet::new();
    let mut first = None;
    let mut zeros = 0u8;
    for field in ascii(raw)?
        .split(|c: char| {
            c.is_ascii_whitespace() || c == '\u{b}' || ('\u{1c}'..='\u{1f}').contains(&c)
        })
        .filter(|s| !s.is_empty())
    {
        let Some((name, value)) = field.split_once('=') else {
            return Ok(None);
        };
        if !seen.insert(name) {
            return Ok(None);
        }
        let n = number(value)?;
        match name {
            "t_first" => first = u32::try_from(n).ok().filter(|v| *v != 0),
            "error" if n == 0 => zeros |= 1,
            "stop" if n == 0 => zeros |= 2,
            "finished" if n == 0 => zeros |= 4,
            "blocked" if n == 0 => zeros |= 8,
            _ => (),
        }
    }
    Ok(if zeros == 15 || !strict && zeros == 7 {
        first
    } else {
        None
    })
}

pub fn read(source: &mut impl Source, mode: Mode, startup: u32) -> Result<Option<Record>, Fault> {
    let node = match mode {
        Mode::Card => Node::Cards,
        Mode::V1 => Node::V1,
        Mode::V2 | Mode::Local => Node::V2,
    };
    let mut row = [0; 513];
    let len = source.read(node, &mut row)?.ok_or(if node == Node::V2 {
        Fault::Pending
    } else {
        Fault::NoData
    })?;
    if len > 512 {
        return Ok(None);
    }
    let mut raw = [0; 4097];
    let n = source.read(Node::Guard, &mut raw)?.ok_or(Fault::NoData)?;
    if n > 4096 || guard(&raw[..n], node == Node::V2)? != Some(startup) {
        return Ok(None);
    }
    let data = &row[..len];
    ascii(data)?;
    Ok(match node {
        Node::Cards => slot2_card_exact(data).ok().map(Record::Card),
        Node::V1 => slot2_v1(data).ok().map(Record::V1),
        Node::V2 => Observation::parse(data).ok().map(Record::V2),
        Node::Guard => unreachable!(),
    })
}

pub fn slot2_sample_now(source: &mut impl Source) -> Option<Observation> {
    let mut row = [0; 513];
    let n = source.read(Node::V2, &mut row).ok()??;
    Observation::parse(row.get(..n)?).ok()
}

/// A skipped service turn is distinct from a failed read. A failed read
/// revokes registration continuity. The MM owner must still validate the
/// binding and authorize each step of the service-ready pair independently.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum ServiceSample {
    Skipped,
    Lost,
    Observed(Observation),
}

pub fn service_sample(
    present: bool,
    has_secondary: bool,
    source: &mut impl Source,
) -> ServiceSample {
    if !present || !has_secondary {
        return ServiceSample::Skipped;
    }
    match slot2_sample_now(source) {
        Some(event) => ServiceSample::Observed(event),
        None => ServiceSample::Lost,
    }
}
