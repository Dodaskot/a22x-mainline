// SPDX-License-Identifier: GPL-2.0-or-later
//! The strict reader of a table. Any line it does not know, a value out of
//! its bounds, a wrong order or a wrong digest refuses the whole file: half
//! a table would choose settings which nobody wrote.
//!
//! ```text
//! a22x-carrier-profiles 1
//! base <digest of the default profile>
//! v <field>=<value>                     once per distinct value
//! p <name> <v>,<v>,...                  differences from the default
//! r <code> <p|-> <gid1> <gid2> <imsi> <name of the operator on the card>
//! end <digest of everything above>
//! ```
//! `v` and `p` count from 0 and are referred to in base 36. In a row `-` is
//! no condition; instead of a profile it is an operator known without IMS.
use crate::card::Card;
use crate::profile::Profile;
use crate::rows::{index, open, Digest, Fault, Pick, Rows};

const MAX_VALUES: usize = 1296;
const MAX_PROFILES: usize = 1296;
const MAGIC: &str = "a22x-carrier-profiles 1";

struct Entry {
    name: Box<str>,
    values: Vec<u16>,
}

pub struct Table {
    values: Vec<(Box<str>, Box<str>)>,
    profiles: Vec<Entry>,
    rows: Rows,
}

/// How a card was matched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Match {
    Row,
    /// The table knows this operator, but no IMS settings for it.
    WithoutIms,
    Unknown,
    /// Two rows fit equally well. Neither is taken.
    Ambiguous,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub kind: Match,
    /// Of the profile; empty for the default.
    pub name: Box<str>,
    pub profile: Profile,
}

impl Found {
    pub(crate) fn default_for(kind: Match) -> Self {
        Self {
            kind,
            name: "".into(),
            profile: Profile::default(),
        }
    }

    /// The choice without a usable table.
    pub fn without_table() -> Self {
        Self::default_for(Match::Unknown)
    }
}

/// The digest by which a table names the default it was made for.
pub fn base(digest: Digest) -> String {
    let text: String = Profile::default()
        .values()
        .iter()
        .map(|(name, value)| format!("{name}={value}\n"))
        .collect();
    digest(text.as_bytes())
}

impl Table {
    pub fn parse(raw: &[u8], digest: Digest) -> Result<Self, Fault> {
        let mut lines = open(raw, MAGIC, digest)?.split_terminator('\n').zip(2..);
        let (first, _) = lines.next().ok_or(Fault::Base)?;
        if first.strip_prefix("base ") != Some(&base(digest)) {
            return Err(Fault::Base);
        }
        let mut table = Self {
            values: Vec::new(),
            profiles: Vec::new(),
            rows: Rows::default(),
        };
        for (line, number) in lines {
            table.line(line).ok_or(Fault::Line(number))?;
        }
        Ok(table)
    }

    fn line(&mut self, line: &str) -> Option<()> {
        let (kind, rest) = line.split_once(' ')?;
        match kind {
            "v" if self.profiles.is_empty() && self.rows.is_empty() => self.value(rest),
            "p" if self.rows.is_empty() => self.profile(rest),
            "r" => self.rows.read(rest, self.profiles.len()),
            _ => None,
        }
    }

    fn value(&mut self, text: &str) -> Option<()> {
        let (name, value) = text.split_once('=')?;
        Profile::default().set(name, value)?;
        let new = (Box::from(name), Box::from(value));
        // Ascending order also excludes a second copy.
        let ordered = self.values.last().is_none_or(|last| *last < new);
        (ordered && self.values.len() < MAX_VALUES).then(|| self.values.push(new))
    }

    fn profile(&mut self, text: &str) -> Option<()> {
        let (name, list) = text.split_once(' ')?;
        let named = (1..=48).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_graphic());
        let ordered = self.profiles.last().is_none_or(|p| *p.name < *name);
        if !named || !ordered || self.profiles.len() == MAX_PROFILES {
            return None;
        }
        let mut values: Vec<u16> = Vec::new();
        let words = if list == "-" { "" } else { list };
        for word in words.split_terminator(',') {
            let next = index(word, self.values.len())?;
            // Values are sorted by field, so a field cannot come twice
            // unless it comes twice in a row.
            if let Some(&last) = values.last() {
                let field = |i: u16| &self.values[usize::from(i)].0;
                if last >= next || field(last) == field(next) {
                    return None;
                }
            }
            values.push(next);
        }
        // "1," and "" are no other spelling of "1" and "-".
        if list.is_empty() || list.ends_with(',') {
            return None;
        }
        self.profiles.push(Entry {
            name: name.into(),
            values,
        });
        Some(())
    }

    /// Names of the profiles, in the order of the file.
    pub fn names(&self) -> impl ExactSizeIterator<Item = &str> {
        self.profiles.iter().map(|p| p.name.as_ref())
    }

    /// The settings under a name of `names`.
    pub fn named(&self, name: &str) -> Option<Profile> {
        let at = self
            .profiles
            .binary_search_by(|p| p.name.as_ref().cmp(name))
            .ok()?;
        self.build(&self.profiles[at])
    }

    fn build(&self, entry: &Entry) -> Option<Profile> {
        let mut out = Profile::default();
        for &i in &entry.values {
            let (name, value) = self.values.get(usize::from(i))?;
            out.set(name, value)?;
        }
        Some(out)
    }

    /// Whether the table has a row for this network code at all.
    pub fn knows(&self, home: &str) -> bool {
        self.rows.knows(home)
    }

    pub fn select(&self, card: &Card<'_>) -> Found {
        let entry = match self.rows.pick(card) {
            Pick::Unknown => return Found::default_for(Match::Unknown),
            Pick::Ambiguous => return Found::default_for(Match::Ambiguous),
            Pick::Row(target) => target.and_then(|i| self.profiles.get(usize::from(i))),
        };
        let Some(entry) = entry else {
            return Found::default_for(Match::WithoutIms);
        };
        match self.build(entry) {
            Some(profile) => Found {
                kind: Match::Row,
                name: entry.name.clone(),
                profile,
            },
            None => Found::default_for(Match::Unknown),
        }
    }
}
