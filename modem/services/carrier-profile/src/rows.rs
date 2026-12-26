// SPDX-License-Identifier: GPL-2.0-or-later
//! What both tables share: a sealed text file and its rows for cards.
use crate::card::{Card, Rule};

/// SHA-256 in lower-case hexadecimal, from the caller. It finds a damaged
/// table; it is no signature.
pub type Digest = fn(&[u8]) -> String;

pub const MAX_BYTES: usize = 256 << 10;
const MAX_ROWS: usize = 4096;

/// Why a file was refused. `Line` counts from 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    Size,
    Text,
    Version,
    /// Made for another default profile, so its differences mean nothing.
    Base,
    Digest,
    Line(usize),
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Size => write!(f, "size"),
            Self::Text => write!(f, "text"),
            Self::Version => write!(f, "version"),
            Self::Base => write!(f, "made for another version of the service"),
            Self::Digest => write!(f, "checksum"),
            Self::Line(n) => write!(f, "line {n}"),
        }
    }
}

/// The lines between the first line `magic` and the last line `end`, after
/// the whole file has been compared with its digest.
pub(crate) fn open<'a>(raw: &'a [u8], magic: &str, digest: Digest) -> Result<&'a str, Fault> {
    if raw.is_empty() || raw.len() > MAX_BYTES {
        return Err(Fault::Size);
    }
    let text = std::str::from_utf8(raw).map_err(|_| Fault::Text)?;
    let rest = text.strip_prefix(magic).and_then(|t| t.strip_prefix('\n'));
    let rest = rest.ok_or(Fault::Version)?;
    // Check the whole before believing any part of it.
    let body = text.strip_suffix('\n').ok_or(Fault::Digest)?;
    let at = body.rfind('\n').ok_or(Fault::Digest)? + 1;
    if body[at..].strip_prefix("end ") != Some(&digest(&raw[..at])) {
        return Err(Fault::Digest);
    }
    Ok(&rest[..at - (magic.len() + 1)])
}

pub(crate) fn index(text: &str, end: usize) -> Option<u16> {
    let value = u16::from_str_radix(text, 36).ok()?;
    let plain = !text.starts_with(['0', '+']) || text == "0";
    let lower = !text.bytes().any(|b| b.is_ascii_uppercase());
    (plain && lower && usize::from(value) < end).then_some(value)
}

fn condition(text: &str, max: usize, allowed: impl Fn(u8) -> bool) -> Option<Box<str>> {
    if text == "-" {
        return Some("".into());
    }
    ((1..=max).contains(&text.len()) && text.bytes().all(allowed)).then(|| text.into())
}

fn hex(b: u8) -> bool {
    b.is_ascii_digit() || (b'a'..=b'f').contains(&b)
}

struct Row {
    home: Box<str>,
    rule: Rule,
    target: Option<u16>,
}

/// Which target a card has. A target of None is an operator without one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pick {
    Row(Option<u16>),
    Unknown,
    Ambiguous,
}

/// The rows of a table, ascending and each condition once.
#[derive(Default)]
pub(crate) struct Rows(Vec<Row>);

impl Rows {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn read(&mut self, text: &str, targets: usize) -> Option<()> {
        let mut words = text.splitn(6, ' ');
        let mut next = || words.next();
        let home = next()?;
        if !matches!(home.len(), 5 | 6) || !home.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let target = match next()? {
            "-" => None,
            word => Some(index(word, targets)?),
        };
        let row = Row {
            home: home.into(),
            target,
            rule: Rule {
                gid1: condition(next()?, 40, hex)?,
                gid2: condition(next()?, 40, hex)?,
                imsi: condition(next()?, 6, |b| b.is_ascii_digit() || b == b'x')?,
                spn: condition(next()?, 40, |b| matches!(b, b' '..=b'~'))?,
            },
        };
        let key = |r: &Row| {
            let c = &r.rule;
            [&r.home, &c.gid1, &c.gid2, &c.imsi, &c.spn].map(Box::clone)
        };
        let ordered = self.0.last().is_none_or(|last| key(last) < key(&row));
        (ordered && self.0.len() < MAX_ROWS).then(|| self.0.push(row))
    }

    /// Whether the table has a row for this network code at all.
    pub fn knows(&self, home: &str) -> bool {
        self.0.iter().any(|r| *r.home == *home)
    }

    pub fn pick(&self, card: &Card<'_>) -> Pick {
        let mut best: Option<(&Row, bool)> = None;
        let fitting = self
            .0
            .iter()
            .filter(|r| *r.home == *card.home && r.rule.fits(card));
        for row in fitting {
            best = match best {
                Some((old, twice)) if old.rule.rank() == row.rule.rank() => {
                    // Two rows to the same target are no contradiction.
                    Some((old, twice || old.target != row.target))
                }
                Some((old, twice)) if old.rule.rank() > row.rule.rank() => Some((old, twice)),
                _ => Some((row, false)),
            };
        }
        match best {
            None => Pick::Unknown,
            Some((_, true)) => Pick::Ambiguous,
            Some((row, false)) => Pick::Row(row.target),
        }
    }
}
