// SPDX-License-Identifier: GPL-2.0-or-later
//! What the user chooses for a card goes with it into the other slot: the
//! networks it may use, VoLTE, and that it has the mobile data. The files and
//! profiles which other programs know say what each slot has now. This one
//! remembers whose choice that was, and the choices of the other cards. A
//! new card may use all networks and VoLTE. A card is known only by a digest
//! with a random salt of this file.
use crate::sha::digest;
use a22x_telephony::subscription::Slot;
use std::{
    fmt::Write as _,
    fs::{self, File, OpenOptions},
    io::{self, ErrorKind, Read, Write as _},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

const HEADER: &str = "CARDS-v1";
const FILE: &str = "var/lib/a22x-modem/card-choices";
/// The networks alone, as the first version had them.
const OLD_HEADER: &str = "NETWORKS-v1";
const OLD_FILE: &str = "var/lib/a22x-modem/network-cards";
const LIMIT: u64 = 8192;
const CARDS: usize = 32;
const HEX: usize = 64;
/// 2G, 3G, 4G and 5G, as a new phone does.
pub(crate) const ALL: u32 = 30;

fn hex(text: &str) -> bool {
    text.len() == HEX
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn card_name(text: &str) -> Option<String> {
    hex(text).then(|| text.to_owned())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Row {
    key: String,
    networks: Option<u32>,
    volte: Option<bool>,
}

impl Row {
    /// Nothing is lost without this row.
    fn plain(&self) -> bool {
        self.networks.is_none_or(|n| n == ALL) && self.volte != Some(false)
    }
}

/// For which card each slot has its present value.
type Held = [Option<String>; 2];

#[derive(Clone, Debug, PartialEq, Eq)]
struct Cards {
    salt: String,
    networks: Held,
    volte: Held,
    /// The slot which the user has chosen for the data, and its card then.
    data: Option<(Slot, String)>,
    /// In the order in which they were seen first.
    rows: Vec<Row>,
}

impl Cards {
    fn with(salt: String) -> Self {
        Self {
            salt,
            networks: [None, None],
            volte: [None, None],
            data: None,
            rows: Vec::new(),
        }
    }

    fn new() -> io::Result<Self> {
        let mut raw = [0; 32];
        File::open("/dev/urandom")?.read_exact(&mut raw)?;
        Ok(Self::with(digest(&raw)))
    }

    fn row(&self, key: &str) -> Option<&Row> {
        self.rows.iter().find(|r| r.key == key)
    }

    fn row_mut(&mut self, key: &str) -> &mut Row {
        let at = match self.rows.iter().position(|r| r.key == key) {
            Some(at) => at,
            None => {
                self.make_room();
                self.rows.push(Row {
                    key: key.to_owned(),
                    networks: None,
                    volte: None,
                });
                self.rows.len() - 1
            }
        };
        &mut self.rows[at]
    }

    fn make_room(&mut self) {
        if self.rows.len() < CARDS {
            return;
        }
        let here = |r: &Row| {
            let held = self.networks.iter().chain(&self.volte).flatten();
            held.chain(self.data.as_ref().map(|d| &d.1))
                .any(|k| *k == r.key)
        };
        let old = (self.rows.iter())
            .position(|r| !here(r) && r.plain())
            .or_else(|| self.rows.iter().position(|r| !here(r)));
        if let Some(old) = old {
            self.rows.remove(old);
        }
    }

    fn encode(&self) -> String {
        let mut out = format!("{HEADER}\n{}\n", self.salt);
        for (word, held) in [("networks", &self.networks), ("volte", &self.volte)] {
            for (slot, key) in Slot::ALL.iter().zip(held) {
                if let Some(key) = key {
                    let _ = writeln!(out, "{word} {} {key}", slot.number());
                }
            }
        }
        if let Some((slot, key)) = &self.data {
            let _ = writeln!(out, "data {} {key}", slot.number());
        }
        for r in &self.rows {
            let networks = r.networks.map_or("-".to_owned(), |n| n.to_string());
            let volte = match r.volte {
                None => "-",
                Some(true) => "on",
                Some(false) => "off",
            };
            let _ = writeln!(out, "card {} {networks} {volte}", r.key);
        }
        out
    }

    fn decode(text: &str) -> Option<Self> {
        let mut lines = text.lines();
        if lines.next()? != HEADER {
            return None;
        }
        let mut this = Self::with(card_name(lines.next()?)?);
        let slot = |word: &str| {
            Slot::ALL
                .into_iter()
                .find(|s| word == s.number().to_string())
        };
        for line in lines {
            let words: Vec<_> = line.split(' ').collect();
            match words[..] {
                ["networks", s, key] => {
                    this.networks[slot(s)? as usize] = Some(card_name(key)?);
                }
                ["volte", s, key] => this.volte[slot(s)? as usize] = Some(card_name(key)?),
                ["data", s, key] => this.data = Some((slot(s)?, card_name(key)?)),
                ["card", key, networks, volte] => this.rows.push(Row {
                    key: card_name(key)?,
                    networks: match networks {
                        "-" => None,
                        n => Some(n.parse().ok().filter(|n| matches!(n, 2 | 6 | 14 | 30))?),
                    },
                    volte: match volte {
                        "-" => None,
                        "on" => Some(true),
                        "off" => Some(false),
                        _ => return None,
                    },
                }),
                _ => return None,
            }
        }
        // Reject partial lines, another order and another spelling.
        (this.rows.len() <= CARDS && this.encode() == text).then_some(this)
    }

    fn decode_old(text: &str) -> Option<Self> {
        let mut lines = text.strip_suffix('\n')?.split('\n');
        if lines.next()? != OLD_HEADER {
            return None;
        }
        let mut this = Self::with(card_name(lines.next()?)?);
        for held in &mut this.networks {
            *held = match lines.next()? {
                "-" => None,
                key => Some(card_name(key)?),
            };
        }
        for line in lines {
            let (key, networks) = line.split_once(' ')?;
            this.rows.push(Row {
                key: card_name(key)?,
                networks: Some(networks.parse().ok()?),
                volte: None,
            });
        }
        (this.rows.len() <= CARDS).then_some(this)
    }

    /// A damaged file, or one which somebody else could have written, is
    /// none: it holds nothing that cannot be chosen again.
    fn load(root: &Path, uid: u32) -> Option<Self> {
        read(&root.join(FILE), uid)
            .and_then(|text| Self::decode(&text))
            .or_else(|| Self::decode_old(&read(&root.join(OLD_FILE), uid)?))
    }

    /// The old file or the whole new one, also after a power cut.
    fn save(&self, path: &Path) -> io::Result<()> {
        let next = PathBuf::from(format!("{}.new", path.display()));
        match fs::remove_file(&next) {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
            _ => (),
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&next)?;
        file.write_all(self.encode().as_bytes())?;
        file.sync_all()?;
        fs::rename(&next, path)
    }
}

fn read(path: &Path, uid: u32) -> Option<String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .ok()?;
    let m = file.metadata().ok()?;
    if !m.is_file() || m.uid() != uid || m.mode() & 0o7777 != 0o600 {
        return None;
    }
    let mut text = String::new();
    file.take(LIMIT).read_to_string(&mut text).ok()?;
    Some(text)
}

/// What a card is to have in a slot which has `now`. The files of an older
/// version do not say whose choice they have: it is taken for the first card
/// which is seen there. `new` is for a card which nobody has chosen for.
fn wanted<T: Copy>(held: Option<&str>, key: &str, known: Option<T>, now: T, new: T) -> T {
    match held {
        Some(k) if k == key => now,
        None => known.unwrap_or(now),
        Some(_) => known.unwrap_or(new),
    }
}

#[derive(Default)]
pub(crate) struct Choices {
    cards: Option<Cards>,
    path: PathBuf,
}

impl Choices {
    pub(crate) fn load(root: &Path, uid: u32) -> Self {
        Self {
            cards: Cards::load(root, uid).or_else(|| Cards::new().ok()),
            path: root.join(FILE),
        }
    }

    /// The name of a card in this file.
    pub(crate) fn key(&self, card: &[u8; 10]) -> Option<String> {
        let salt = &self.cards.as_ref()?.salt;
        Some(digest(&[salt.as_bytes(), b"\0", card].concat()))
    }

    /// What this card may use, in a slot which allows `now`.
    pub(crate) fn networks(&self, slot: Slot, key: &str, now: u32) -> u32 {
        let Some(cards) = &self.cards else { return now };
        let held = cards.networks[slot as usize].as_deref();
        let known = cards.row(key).and_then(|r| r.networks);
        wanted(held, key, known, now, ALL)
    }

    /// Remember that the slot has the networks of this card.
    pub(crate) fn keep_networks(&mut self, slot: Slot, key: &str, now: u32) {
        self.change(|cards| {
            cards.row_mut(key).networks = Some(now);
            cards.networks[slot as usize] = Some(key.to_owned());
        });
    }

    /// The same for VoLTE. `new` is the choice of the administrator.
    pub(crate) fn volte(&self, slot: Slot, key: &str, now: bool, new: bool) -> bool {
        let Some(cards) = &self.cards else { return now };
        let held = cards.volte[slot as usize].as_deref();
        let known = cards.row(key).and_then(|r| r.volte);
        wanted(held, key, known, now, new)
    }

    pub(crate) fn keep_volte(&mut self, slot: Slot, key: &str, now: bool) {
        self.change(|cards| {
            cards.row_mut(key).volte = Some(now);
            cards.volte[slot as usize] = Some(key.to_owned());
        });
    }

    /// The user has chosen `now` for the data. Some: the card of that choice
    /// is in the other slot now. While it is not in the phone nothing changes,
    /// and a choice which names the other slot is a new one.
    pub(crate) fn data(&mut self, now: Slot, keys: [Option<&str>; 2]) -> Option<Slot> {
        let other = Slot::ALL[1 - now as usize];
        if let Some((slot, card)) = &self.cards.as_ref()?.data {
            if *slot == now {
                let here = |slot: Slot| keys[slot as usize] == Some(card);
                return (!here(now) && here(other)).then_some(other);
            }
        }
        if let Some(key) = keys[now as usize] {
            self.keep_data(now, key);
        }
        None
    }

    pub(crate) fn keep_data(&mut self, slot: Slot, key: &str) {
        self.change(|cards| cards.data = Some((slot, key.to_owned())));
    }

    fn change(&mut self, change: impl FnOnce(&mut Cards)) {
        let Some(cards) = &mut self.cards else { return };
        let mut next = cards.clone();
        change(&mut next);
        // Nothing is taken for remembered which is not.
        if next != *cards && next.save(&self.path).is_ok() {
            *cards = next;
        }
    }
}

/// For the programs of the user: the same card has the same name after a
/// restart and in the other slot. It says nothing about the card, and nobody
/// can tell from it how this file names it.
pub(crate) fn public_name(key: &str) -> String {
    digest(format!("a22x line\n{key}\n").as_bytes())[..32].to_owned()
}

#[cfg(test)]
#[path = "card_choices_tests.rs"]
mod tests;
