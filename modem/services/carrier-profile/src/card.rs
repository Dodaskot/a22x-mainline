// SPDX-License-Identifier: GPL-2.0-or-later
//! Which rows fit a card. The rule is the one of Android's open carrier
//! resolver: every condition of a row has to hold, and among those rows the
//! more telling condition wins, IMSI before GID1, GID2 and the name. Between
//! two of the same kind the longer one does.

/// What the card says about its operator. No Debug: `imsi` holds digits of
/// the subscriber identity, which must not reach a journal.
#[derive(Clone, Copy, Default)]
pub struct Card<'a> {
    /// The network code of the card, five or six digits.
    pub home: &'a str,
    /// The digits after the network code, as many as the caller has.
    pub imsi: &'a str,
    pub gid1: &'a [u8],
    pub gid2: &'a [u8],
    pub spn: &'a str,
}

/// The conditions of one row; empty is no condition.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct Rule {
    pub imsi: Box<str>,
    pub gid1: Box<str>,
    pub gid2: Box<str>,
    pub spn: Box<str>,
}

/// A rule in half bytes against the bytes of the file. An unused rest of a
/// card file is FF, and so is a file which the card made shorter.
fn group(rule: &str, card: &[u8]) -> bool {
    let used = card.iter().any(|&b| b != 0xff);
    used && rule.bytes().enumerate().all(|(i, want)| {
        let byte = card.get(i / 2).copied().unwrap_or(0xff);
        let half = if i % 2 == 0 { byte >> 4 } else { byte & 15 };
        char::from(want).to_digit(16) == Some(u32::from(half))
    })
}

/// Digits from the first after the network code; `x` is any digit.
fn prefix(rule: &str, card: &str) -> bool {
    card.len() >= rule.len()
        && rule
            .bytes()
            .zip(card.bytes())
            .all(|(r, c)| r == b'x' || r == c)
}

impl Rule {
    pub fn fits(&self, card: &Card<'_>) -> bool {
        prefix(&self.imsi, card.imsi)
            && (self.gid1.is_empty() || group(&self.gid1, card.gid1))
            && (self.gid2.is_empty() || group(&self.gid2, card.gid2))
            && (self.spn.is_empty() || self.spn.to_lowercase() == card.spn.trim().to_lowercase())
    }

    /// Which conditions there are, and then how much they say: of two
    /// prefixes of the same number the longer one is meant.
    pub fn rank(&self) -> (u8, usize) {
        let parts = [&self.imsi, &self.gid1, &self.gid2, &self.spn];
        let kinds = parts
            .iter()
            .fold(0, |rank, part| rank << 1 | u8::from(!part.is_empty()));
        (kinds, parts.iter().map(|part| part.len()).sum())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_compare_half_bytes_and_ignore_padding() {
        assert!(group("537", &[0x53, 0x7a]));
        assert!(!group("537", &[0x53, 0x8a]));
        assert!(group("21ff", &[0x21]) && group("21ff", &[0x21, 0xff, 0xff]));
        assert!(!group("21ff", &[0x21, 0x01]));
        // An unused file is no group, not even the group FF.
        assert!(!group("ff", &[0xff; 4]) && !group("ff", &[]));
    }

    #[test]
    fn a_short_identity_fits_no_longer_prefix() {
        assert!(prefix("x84", "184") && prefix("x84", "9841"));
        assert!(!prefix("x84", "18") && !prefix("x84", "185"));
        assert!(prefix("", ""));
    }
}
