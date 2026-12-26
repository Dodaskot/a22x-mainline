// SPDX-License-Identifier: GPL-2.0-or-later
//! The LTE access point of SIM2, kept from one start to the next.
//!
//! The modem forgets it on every start. Without it the network refuses LTE,
//! SIM2 falls back to 2G and needs half a minute to a minute and a half to
//! come back. With it in place before the radio goes on, LTE takes a second.
//! So the profile which last worked is given to the same card again, before
//! its radio. Any difference in the card or in the settings leaves the
//! ordinary way, which then also renews this record.
use crate::sha::digest;
use a22x_sim_settings::CardKey;
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

pub(crate) const BODY: usize = 320;
const RECORD: &str = "var/lib/a22x-modem/sim2-access.v1";
/// The files that can change the access point. Their times do not count:
/// some programs write the same contents on every start.
const SETTINGS: &str = "etc/NetworkManager/system-connections";
const MS: u64 = 1_000_000;
/// The answer comes within 10 ms. A card must not stay without a radio.
const ANSWER_NS: u64 = 1_500 * MS;
const LIMIT_NS: u64 = 4_000 * MS;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Keep,
    /// Ask SIM2 for its identity, then report with `asked`.
    Ask,
    Give(Box<[u8; BODY]>),
    /// No profile is kept for this card. Its network by five and six digits.
    Fresh([u8; 6]),
    Store,
}

#[derive(Default)]
enum Phase {
    #[default]
    New,
    Asked {
        floor: u32,
        since: u64,
    },
    Done,
}

/// What the caller sees in this turn.
pub(crate) struct View<'a> {
    pub now_ns: u64,
    /// The present and unlocked SIM2.
    pub card: Option<CardKey>,
    pub registered: bool,
    pub lte: bool,
    pub radio_off: bool,
    /// No other request of this SIM is open.
    pub idle: bool,
    /// The profile this service itself gave to the modem in this run.
    pub given: Option<&'a [u8; BODY]>,
}

#[derive(Default)]
pub(crate) struct Early {
    run: u64,
    since: u64,
    phase: Phase,
    record: Option<(String, Box<[u8; BODY]>)>,
    loaded: bool,
    store: Phase,
}

impl Early {
    /// SIM2 keeps its radio off while this is true.
    pub(crate) fn holds(&self) -> bool {
        !matches!(self.phase, Phase::Done)
    }

    pub(crate) fn step(&mut self, v: &View<'_>, root: &Path, uid: u32, sec: &str) -> Step {
        let Some(card) = v.card else {
            return Step::Keep;
        };
        if self.run != card.run_ns {
            *self = Self {
                run: card.run_ns,
                since: v.now_ns,
                ..Self::default()
            };
        }
        match self.phase {
            Phase::New | Phase::Asked { .. }
                if v.registered
                    || v.radio_off
                    || v.now_ns.saturating_sub(self.since) >= LIMIT_NS =>
            {
                self.phase = Phase::Done;
            }
            Phase::New => {
                if !std::mem::replace(&mut self.loaded, true) {
                    self.record = load(root, uid);
                }
                return Step::Ask;
            }
            Phase::Asked { floor, since } => match identity(sec, floor) {
                Some(id) => {
                    self.phase = Phase::Done;
                    let key = fingerprint(root, id);
                    if let Some((_, body)) = self.record.take().filter(|(k, _)| *k == key) {
                        return Step::Give(body);
                    }
                    if let Some(digits) = network(id) {
                        return Step::Fresh(digits);
                    }
                }
                None if v.now_ns.saturating_sub(since) >= ANSWER_NS => self.phase = Phase::Done,
                None => (),
            },
            Phase::Done => return self.keep(v, root, uid, sec),
        }
        Step::Keep
    }

    /// Only a profile which has really led to LTE is worth keeping.
    fn keep(&mut self, v: &View<'_>, root: &Path, uid: u32, sec: &str) -> Step {
        let (true, true, Some(body)) = (v.lte, v.idle, v.given) else {
            return Step::Keep;
        };
        match self.store {
            Phase::New => return Step::Ask,
            Phase::Asked { floor, since } => match identity(sec, floor) {
                Some(id) => {
                    self.store = Phase::Done;
                    if save(root, uid, &fingerprint(root, id), body).is_ok() {
                        return Step::Store;
                    }
                }
                None if v.now_ns.saturating_sub(since) >= ANSWER_NS => self.store = Phase::Done,
                None => (),
            },
            Phase::Done => (),
        }
        Step::Keep
    }

    /// Another card is in the slot. What led to LTE is learned anew.
    pub(crate) fn changed(&mut self) {
        self.store = Phase::New;
    }

    pub(crate) fn asked(&mut self, sec: &str, now_ns: u64) {
        let next = Phase::Asked {
            floor: head(sec),
            since: now_ns,
        };
        match self.phase {
            Phase::Done => self.store = next,
            _ => self.phase = next,
        }
    }
}

fn rows(sec: &str) -> impl Iterator<Item = (u32, &str, &str, &str)> {
    sec.lines().filter_map(|line| {
        let mut words = line.split_ascii_whitespace();
        let sequence = words.next()?.parse().ok()?;
        let _ms = words.next()?;
        Some((sequence, words.next()?, words.next()?, words.next()?))
    })
}

pub(crate) fn head(sec: &str) -> u32 {
    rows(sec).map(|r| r.0).max().unwrap_or(0)
}

/// A newer answer of SIM2 to the identity request, as its raw text.
fn identity(sec: &str, floor: u32) -> Option<&str> {
    answer(sec, floor, "ipc1")
}

fn answer<'a>(sec: &'a str, floor: u32, port: &str) -> Option<&'a str> {
    rows(sec)
        .filter(|r| r.0 > floor && r.1 == port && r.2 == "0a02/2" && r.3.len() >= 14)
        .last()
        .map(|r| r.3)
}

/// The network which a card names in a newer answer of its slot.
pub(crate) fn card_network(sec: &str, floor: u32, second: bool) -> Option<[u8; 6]> {
    network(answer(sec, floor, if second { "ipc1" } else { "ipc0" })?)
}

/// The five and the six digits with which a card names its network. Nothing
/// of the subscriber's own number is taken out of the answer.
fn network(answer: &str) -> Option<[u8; 6]> {
    let text = answer.as_bytes();
    let count = usize::from_str_radix(std::str::from_utf8(text.get(..2)?).ok()?, 16).ok()?;
    if !(6..=15).contains(&count) {
        return None;
    }
    let mut out = [0; 6];
    for (digit, pair) in out.iter_mut().zip(text.get(2..14)?.as_chunks::<2>().0) {
        if pair[0] != b'3' || !pair[1].is_ascii_digit() {
            return None;
        }
        *digit = pair[1];
    }
    Some(out)
}

/// The card and the settings the profile was made from. Only this digest is
/// stored, never the identity.
fn fingerprint(root: &Path, id: &str) -> String {
    let mut text = format!("a22x SIM2 access 1\n{id}\n");
    let mut files: Vec<_> = fs::read_dir(root.join(SETTINGS))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| {
            let mut data = Vec::new();
            let file = fs::File::open(e.path()).ok()?;
            file.take(1 << 16).read_to_end(&mut data).ok()?;
            let name = e.file_name();
            Some(format!("{} {}\n", name.to_string_lossy(), digest(&data)))
        })
        .collect();
    files.sort_unstable();
    text.extend(files);
    digest(text.as_bytes())
}

fn load(root: &Path, uid: u32) -> Option<(String, Box<[u8; BODY]>)> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(root.join(RECORD))
        .ok()?;
    let m = file.metadata().ok()?;
    if !m.is_file() || m.uid() != uid || m.mode() & 0o7777 != 0o600 {
        return None;
    }
    let mut text = String::new();
    file.take(1024).read_to_string(&mut text).ok()?;
    let (key, hex) = text.strip_suffix('\n')?.split_once(' ')?;
    if key.len() != 64 || hex.len() != 2 * BODY || !hex.is_ascii() {
        return None;
    }
    let mut body = Box::new([0; BODY]);
    for (byte, pair) in body.iter_mut().zip(hex.as_bytes().as_chunks::<2>().0) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some((key.to_owned(), body))
}

fn save(root: &Path, uid: u32, key: &str, body: &[u8; BODY]) -> std::io::Result<()> {
    use std::fmt::Write as _;
    if load(root, uid).is_some_and(|(k, b)| k == key && *b == *body) {
        return Ok(());
    }
    let mut text = format!("{key} ");
    for byte in body {
        let _ = write!(text, "{byte:02x}");
    }
    text.push('\n');
    let path = root.join(RECORD);
    let next = path.with_extension("new");
    let _ = fs::remove_file(&next);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(&next)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    fs::rename(&next, &path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const CARD: CardKey = CardKey {
        run_ns: 7,
        epoch: 2,
        card_event: 4,
    };
    const OLD: &str = "3 900 ipc1 0a02/2 0f3030303031\n4 901 ipc0 0a02/2 0f3030303032\n";

    fn root(name: &str) -> (PathBuf, u32) {
        let root = std::env::temp_dir().join(format!("a22x-early-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for dir in ["var/lib/a22x-modem", SETTINGS] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        fs::write(root.join(SETTINGS).join("sim2.nmconnection"), "apn=a").unwrap();
        let uid = root.metadata().unwrap().uid();
        (root, uid)
    }

    fn view(now_ms: u64) -> View<'static> {
        View {
            now_ns: 1 + now_ms * MS,
            card: Some(CARD),
            registered: false,
            lte: false,
            radio_off: false,
            idle: true,
            given: None,
        }
    }

    fn answer(id: &str) -> String {
        format!("{OLD}5 950 ipc1 0a02/2 {id}\n")
    }

    fn learn(root: &Path, uid: u32, id: &str, body: &'static [u8; BODY]) {
        let mut early = Early::default();
        let on = |ms| View {
            registered: true,
            lte: true,
            given: Some(body),
            ..view(ms)
        };
        assert_eq!(early.step(&on(0), root, uid, OLD), Step::Keep);
        assert!(!early.holds());
        assert_eq!(early.step(&on(1), root, uid, OLD), Step::Ask);
        early.asked(OLD, 2 * MS);
        assert_eq!(early.step(&on(3), root, uid, OLD), Step::Keep);
        assert_eq!(early.step(&on(4), root, uid, &answer(id)), Step::Store);
        assert_eq!(early.step(&on(5), root, uid, &answer(id)), Step::Keep);
    }

    #[test]
    fn the_network_of_a_card_comes_from_its_own_newer_answer() {
        let sec = "3 900 ipc1 0a02/2 0f323632303137303030303030303030\n\
                   4 901 ipc0 0a02/2 0f323632303237303030303030303030\n\
                   5 902 ipc0 0a02/3 0f323632303337303030303030303030\n";
        assert_eq!(card_network(sec, 3, false), Some(*b"262027"));
        assert_eq!(card_network(sec, 4, false), None);
        assert_eq!(card_network(sec, 2, true), Some(*b"262017"));
        for bad in [
            "05323632303237",
            "10323632303237",
            "0f3236323032",
            "0f326132303237",
            "zz323632303237",
        ] {
            assert_eq!(
                card_network(&format!("9 1 ipc0 0a02/2 {bad}\n"), 0, false),
                None,
                "{bad}"
            );
        }
    }

    #[test]
    fn a_working_profile_returns_to_the_same_card_before_its_radio() {
        static BODY_A: [u8; BODY] = [0xa5; BODY];
        let (root, uid) = root("same");
        learn(&root, uid, "0f303030303030303033", &BODY_A);
        let stored = fs::read_to_string(root.join(RECORD)).unwrap();
        assert!(!stored.contains("303030303030303033"));
        let mut early = Early::default();
        assert!(early.holds());
        assert_eq!(early.step(&view(0), &root, uid, OLD), Step::Ask);
        // A refused write is asked again.
        assert_eq!(early.step(&view(1), &root, uid, OLD), Step::Ask);
        early.asked(OLD, 2 * MS);
        assert_eq!(early.step(&view(3), &root, uid, OLD), Step::Keep);
        assert!(early.holds());
        let Step::Give(body) = early.step(&view(4), &root, uid, &answer("0f303030303030303033"))
        else {
            panic!("profile")
        };
        assert_eq!(*body, BODY_A);
        assert!(!early.holds());
        // The radio restarts the card. Nothing is given twice in one run.
        let again = View {
            card: Some(CardKey { epoch: 5, ..CARD }),
            ..view(900)
        };
        assert_eq!(early.step(&again, &root, uid, OLD), Step::Keep);
        assert!(!early.holds());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn another_card_and_changed_settings_never_get_the_kept_profile() {
        static BODY_B: [u8; BODY] = [0x5a; BODY];
        let (root, uid) = root("other");
        learn(&root, uid, "0f303030303030303033", &BODY_B);
        let ask = |early: &mut Early| {
            assert_eq!(early.step(&view(0), &root, uid, OLD), Step::Ask);
            early.asked(OLD, MS);
        };
        let mut early = Early::default();
        ask(&mut early);
        assert_eq!(
            early.step(&view(2), &root, uid, &answer("0f303030303030303034")),
            Step::Fresh(*b"000000")
        );
        assert!(!early.holds());
        let mut early = Early::default();
        ask(&mut early);
        assert_eq!(early.step(&view(1000), &root, uid, OLD), Step::Keep);
        assert!(early.holds());
        assert_eq!(early.step(&view(1600), &root, uid, OLD), Step::Keep);
        assert!(!early.holds());
        for v in [
            View {
                registered: true,
                ..view(0)
            },
            View {
                radio_off: true,
                ..view(0)
            },
        ] {
            let mut early = Early::default();
            assert_eq!(early.step(&v, &root, uid, OLD), Step::Keep);
            assert!(!early.holds());
        }
        fs::write(root.join(SETTINGS).join("sim2.nmconnection"), "apn=bb").unwrap();
        let mut early = Early::default();
        ask(&mut early);
        assert_eq!(
            early.step(&view(2), &root, uid, &answer("0f303030303030303033")),
            Step::Fresh(*b"000000")
        );
        // Never seen before: its profile comes from the tables.
        fs::remove_file(root.join(RECORD)).unwrap();
        let mut early = Early::default();
        ask(&mut early);
        assert!(early.holds());
        assert_eq!(
            early.step(&view(2), &root, uid, &answer("0f303030303030303033")),
            Step::Fresh(*b"000000")
        );
        assert!(!early.holds());
        fs::remove_dir_all(root).unwrap();
    }
}
