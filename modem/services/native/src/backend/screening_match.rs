//! Pattern and phrase rules for incoming calls and messages. They refine the
//! exact-address list in `screening` and never replace it: an exact entry on a
//! card wins over a card pattern, which wins over any global entry. Patterns
//! never match a withheld, unknown or unavailable caller, and never touch
//! an empty address. No country-code guesses; digits keep their plus sign.
use super::screening::{Rule, Sms};
use super::Error;

/// Bound for each scope, independent of the exact-address list.
pub const MAX_MATCHERS: usize = 256;
const MAX_TEXT: usize = 256;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Part {
    Start,
    End,
    Contains,
}

/// `Address` matches the sender or caller; `Phrase` matches SMS words only.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Matcher {
    Address(Part, String),
    Phrase(String),
}

impl Matcher {
    /// Stable wire and disk name of this kind.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Address(Part::Start, _) => "starts",
            Self::Address(Part::End, _) => "ends",
            Self::Address(Part::Contains, _) => "contains",
            Self::Phrase(_) => "phrase",
        }
    }

    pub fn text(&self) -> &str {
        match self {
            Self::Address(_, t) | Self::Phrase(t) => t,
        }
    }

    /// Inverse of `kind` and `text`; a malformed value is an error.
    pub fn parse(kind: &str, text: &str) -> Result<Self, Error> {
        match kind {
            "starts" => Self::address(Part::Start, text),
            "ends" => Self::address(Part::End, text),
            "contains" => Self::address(Part::Contains, text),
            "phrase" => Self::phrase(text),
            _ => Err(Error::InvalidArgs),
        }
    }

    /// Reject an empty, control-bearing or oversized pattern. A numeric
    /// pattern is reduced to the plus sign and digits like an exact key.
    pub fn address(part: Part, raw: &str) -> Result<Self, Error> {
        Ok(Self::Address(part, normal(raw)?))
    }

    /// Words are compared whole and without case. A phrase needs at least
    /// one alphanumeric word; punctuation only separates words.
    pub fn phrase(raw: &str) -> Result<Self, Error> {
        if raw.len() > MAX_TEXT || raw.chars().any(char::is_control) {
            return Err(Error::InvalidArgs);
        }
        let words = words(raw);
        if words.is_empty() {
            return Err(Error::InvalidArgs);
        }
        Ok(Self::Phrase(words.join(" ")))
    }
}

fn numeric(raw: &str) -> Option<String> {
    let t = raw.trim_matches(' ');
    let digits = t.strip_prefix('+').unwrap_or(t);
    let ok = digits
        .bytes()
        .all(|c| c.is_ascii_digit() || matches!(c, b' ' | b'-' | b'(' | b')'))
        && digits.bytes().any(|c| c.is_ascii_digit());
    ok.then(|| {
        t.chars()
            .filter(|c| *c == '+' || c.is_ascii_digit())
            .collect()
    })
}

fn normal(raw: &str) -> Result<String, Error> {
    if raw.len() > MAX_TEXT || raw.chars().any(char::is_control) || raw.trim().is_empty() {
        return Err(Error::InvalidArgs);
    }
    Ok(numeric(raw).unwrap_or_else(|| raw.to_owned()))
}

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn phrase_in(phrase: &str, body: &str) -> bool {
    let want: Vec<&str> = phrase.split(' ').collect();
    let have = words(body);
    have.windows(want.len())
        .any(|w| w.iter().map(String::as_str).eq(want.iter().copied()))
}

fn address_hit(part: Part, pattern: &str, address: &str) -> bool {
    let value = numeric(address).unwrap_or_else(|| address.to_owned());
    if value.is_empty() {
        return false;
    }
    match part {
        Part::Start => value.starts_with(pattern),
        Part::End => value.ends_with(pattern),
        Part::Contains => value.contains(pattern),
    }
}

/// One scope's list. An empty rule removes the entry.
#[derive(Default)]
pub(super) struct Matchers(Vec<(Matcher, Rule)>);

impl Matchers {
    pub(super) fn clear(&mut self) {
        self.0.clear();
    }

    pub(super) fn set(&mut self, key: Matcher, rule: Rule) -> Result<(), Error> {
        // A phrase decides messages only, so a voice action there is nonsense.
        if matches!(key, Matcher::Phrase(_)) && rule.call.is_some() {
            return Err(Error::InvalidArgs);
        }
        let at = self.0.iter().position(|(k, _)| *k == key);
        match (at, rule == Rule::default()) {
            (Some(i), true) => {
                self.0.remove(i);
            }
            (Some(i), false) => self.0[i].1 = rule,
            (None, true) => {}
            (None, false) if self.0.len() >= MAX_MATCHERS => return Err(Error::TooMany),
            (None, false) => self.0.push((key, rule)),
        }
        Ok(())
    }

    pub(super) fn entries(&self) -> impl Iterator<Item = (&Matcher, Rule)> {
        self.0.iter().map(|(k, r)| (k, *r))
    }

    /// Fields come from the first entry that sets them, in insertion order.
    pub(super) fn address(&self, address: &str) -> Rule {
        let mut out = Rule::default();
        for (key, rule) in &self.0 {
            if let Matcher::Address(part, pattern) = key {
                if address_hit(*part, pattern, address) {
                    out.call = out.call.or(rule.call);
                    out.sms = out.sms.or(rule.sms);
                }
            }
        }
        out
    }

    pub(super) fn phrase(&self, body: &str) -> Option<Sms> {
        self.0
            .iter()
            .filter_map(|(k, r)| match k {
                Matcher::Phrase(p) if phrase_in(p, body) => r.sms,
                _ => None,
            })
            .next()
    }
}
