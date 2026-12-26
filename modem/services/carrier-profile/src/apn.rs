// SPDX-License-Identifier: GPL-2.0-or-later
//! Access points of the home operator, matched with the same rows as the
//! IMS settings. This table comes from open sources, so it can travel with
//! the service, and says nothing about IMS.
//!
//! ```text
//! a22x-access-points 1
//! i <family> <roaming> <mtu> <login> <name>
//! m <family> <server> <proxy> <name>
//! p <i|-> <m|->
//! r <code> <p|-> <gid1> <gid2> <imsi> <name of the operator on the card>
//! end <digest of everything above>
//! ```
//! `login` is `yes` where the source names a user or a password. They are
//! not carried over: the service has no way to send them, and most networks
//! do not look at them. Whoever needs them enters them by hand.
use crate::card::Card;
use crate::rows::{index, open, Digest, Fault, Pick, Rows};
use crate::value::{Number, Value};

const MAGIC: &str = "a22x-access-points 1";
const MAX_ENTRIES: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    V4,
    V6,
    Both,
}

fn family(text: &str) -> Option<Family> {
    match text {
        "4" => Some(Family::V4),
        "6" => Some(Family::V6),
        "46" => Some(Family::Both),
        _ => None,
    }
}

/// The access point of mobile data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Internet {
    pub name: Box<str>,
    pub family: Family,
    pub roaming: Family,
    /// Larger packets than this are lost on the way.
    pub mtu: Option<u16>,
    /// The source has a user or a password, which this table leaves out.
    pub login: bool,
}

/// The access point and server of multimedia messages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Messages {
    pub name: Box<str>,
    pub family: Family,
    pub server: Box<str>,
    pub proxy: Option<Box<str>>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ApnMatch<'a> {
    Row {
        internet: Option<&'a Internet>,
        messages: Option<&'a Messages>,
        /// Told by more than the network code, as a virtual operator is.
        special: bool,
    },
    Unknown,
    Ambiguous,
}

#[derive(Default)]
pub struct ApnTable {
    internet: Vec<Internet>,
    messages: Vec<Messages>,
    sets: Vec<(Option<u16>, Option<u16>)>,
    rows: Rows,
}

fn name(text: &str) -> Option<Box<str>> {
    let label = |l: &str| {
        (1..=63).contains(&l.len())
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    (text.len() <= 99 && text.split('.').all(label)).then(|| text.into())
}

/// Part of a URL or address in plain characters, without a login.
fn address(text: &str) -> Option<Box<str>> {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"-._~:/?=&%".contains(&b);
    ((1..=200).contains(&text.len()) && text.bytes().all(plain)).then(|| text.into())
}

fn optional<T>(text: &str, read: impl FnOnce(&str) -> Option<T>) -> Option<Option<T>> {
    if text == "-" {
        return Some(None);
    }
    read(text).map(Some)
}

impl ApnTable {
    pub fn parse(raw: &[u8], digest: Digest) -> Result<Self, Fault> {
        let mut table = Self::default();
        let lines = open(raw, MAGIC, digest)?.split_terminator('\n');
        for (line, number) in lines.zip(2..) {
            table.line(line).ok_or(Fault::Line(number))?;
        }
        Ok(table)
    }

    fn line(&mut self, line: &str) -> Option<()> {
        let (kind, rest) = line.split_once(' ')?;
        let words: Vec<&str> = rest.split(' ').collect();
        let sets = self.sets.is_empty() && self.rows.is_empty();
        match (kind, &words[..]) {
            ("i", [home, roaming, mtu, login, text]) if sets && self.messages.is_empty() => {
                let new = Internet {
                    name: name(text)?,
                    family: family(home)?,
                    roaming: family(roaming)?,
                    mtu: optional(mtu, Number::<1280, 1500>::read)?.map(|n| n.get() as u16),
                    login: match *login {
                        "yes" => true,
                        "no" => false,
                        _ => return None,
                    },
                };
                add(&mut self.internet, new)
            }
            ("m", [home, server, proxy, text]) if sets => {
                let new = Messages {
                    name: name(text)?,
                    family: family(home)?,
                    server: address(server).filter(|s| s.starts_with("http"))?,
                    proxy: optional(proxy, address)?,
                };
                add(&mut self.messages, new)
            }
            ("p", [internet, messages]) if self.rows.is_empty() => {
                let set = (
                    optional(internet, |t| index(t, self.internet.len()))?,
                    optional(messages, |t| index(t, self.messages.len()))?,
                );
                (set != (None, None)).then_some(())?;
                add(&mut self.sets, set)
            }
            ("r", _) => self.rows.read(rest, self.sets.len()),
            _ => None,
        }
    }

    pub fn len(&self) -> usize {
        self.sets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.sets.is_empty()
    }

    pub fn knows(&self, home: &str) -> bool {
        self.rows.knows(home)
    }

    pub fn select(&self, card: &Card<'_>) -> ApnMatch<'_> {
        let set = |c: &Card<'_>| match self.rows.pick(c) {
            Pick::Row(target) => target,
            _ => None,
        };
        match self.rows.pick(card) {
            Pick::Ambiguous => ApnMatch::Ambiguous,
            Pick::Row(Some(i)) => {
                let (internet, messages) = self.sets[usize::from(i)];
                let plain = Card {
                    home: card.home,
                    ..Card::default()
                };
                ApnMatch::Row {
                    internet: internet.map(|i| &self.internet[usize::from(i)]),
                    messages: messages.map(|i| &self.messages[usize::from(i)]),
                    special: set(&plain) != Some(i),
                }
            }
            Pick::Row(None) | Pick::Unknown => ApnMatch::Unknown,
        }
    }
}

/// Each entry once. The order is that of first use, so equal tables from
/// equal sources stay equal.
fn add<T: PartialEq>(list: &mut Vec<T>, new: T) -> Option<()> {
    (!list.contains(&new) && list.len() < MAX_ENTRIES).then(|| list.push(new))
}
