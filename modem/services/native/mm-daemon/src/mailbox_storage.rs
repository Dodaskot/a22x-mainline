// SPDX-License-Identifier: GPL-2.0-or-later
//! Voicemail numbers which the user entered, one per card. A card is known
//! only by a digest with a random salt of this file. Neither its serial
//! number nor a SIM slot is written. An unreadable file is never replaced.
use crate::admission::{
    service::{missing, read, Profile},
    Fail,
};
use crate::sha::digest;
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs::{self, File, OpenOptions},
    io::{Read, Write as _},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::PathBuf,
};

type Check<T> = Result<T, Fail>;
const HEADER: &str = "MAILBOX-v1\n";
const CURRENT: &str = "mailbox";
const PENDING: &str = "mailbox.new";
/// Cards remembered. The next one is refused instead of dropping another.
pub(super) const MAX_CARDS: usize = 32;
const LIMIT: u64 = 100 * (MAX_CARDS as u64 + 1);
const HEX: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Numbers {
    salt: String,
    rows: BTreeMap<String, String>,
}

fn hex(s: &str) -> bool {
    s.len() == HEX
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Numbers {
    pub(super) fn new(salt: [u8; 32]) -> Self {
        let salt = salt.iter().fold(String::new(), |mut out, b| {
            let _ = write!(out, "{b:02x}");
            out
        });
        Self {
            salt,
            rows: BTreeMap::new(),
        }
    }

    /// The name of one card in this file.
    pub(super) fn key(&self, card: &[u8; 10]) -> String {
        digest(&[self.salt.as_bytes(), b"\0", card].concat())
    }

    pub(super) fn get(&self, key: &str) -> Option<&str> {
        self.rows.get(key).map(String::as_str)
    }

    /// False if one more card does not fit. An empty number removes a row.
    #[must_use]
    pub(super) fn set(&mut self, key: &str, number: &str) -> bool {
        if number.is_empty() {
            self.rows.remove(key);
        } else if self.rows.len() < MAX_CARDS || self.rows.contains_key(key) {
            self.rows.insert(key.to_owned(), number.to_owned());
        } else {
            return false;
        }
        true
    }

    fn encode(&self) -> String {
        let mut out = format!("{HEADER}{}\n", self.salt);
        for (key, number) in &self.rows {
            let _ = writeln!(out, "{key}\t{number}");
        }
        out
    }

    fn decode(body: &str) -> Check<Self> {
        let mut lines = body.strip_prefix(HEADER).ok_or(Fail::Policy)?.lines();
        let salt = lines.next().filter(|s| hex(s)).ok_or(Fail::Policy)?;
        let mut out = Self {
            salt: salt.to_owned(),
            rows: BTreeMap::new(),
        };
        for line in lines {
            let (key, number) = line.split_once('\t').ok_or(Fail::Policy)?;
            // Each row belongs to a card and is used only while it is present.
            if !hex(key) || !crate::sim_mailbox::callable(number, true) || !out.set(key, number) {
                return Err(Fail::Policy);
            }
        }
        // Reject partial lines, another order and duplicate cards.
        (out.encode() == body).then_some(out).ok_or(Fail::Policy)
    }
}

fn random() -> Check<[u8; 32]> {
    let mut out = [0; 32];
    File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut out))
        .map_err(|_| Fail::Policy)?;
    Ok(out)
}

pub(super) struct Disk {
    dir: File,
    uid: u32,
    present: bool,
}

impl Disk {
    fn path(&self, name: &str) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}/{name}", self.dir.as_raw_fd()))
    }

    fn contents(&self, name: &str) -> Check<String> {
        // Bounded regular file, same owner, one link, private, no symlink.
        read(&self.path(name), self.uid, true, LIMIT)
    }

    pub(super) fn load(profile: &Profile) -> Check<(Self, Numbers)> {
        let mut disk = Self {
            dir: profile.incoming_directory()?,
            uid: profile.uid(),
            present: false,
        };
        let numbers = if missing(&disk.path(CURRENT)) {
            Numbers::new(random()?)
        } else {
            disk.present = true;
            Numbers::decode(&disk.contents(CURRENT)?)?
        };
        // Never take over a number that was not acknowledged.
        if !missing(&disk.path(PENDING)) {
            disk.contents(PENDING)?;
            fs::remove_file(disk.path(PENDING)).map_err(|_| Fail::Policy)?;
            disk.dir.sync_all().map_err(|_| Fail::Policy)?;
        }
        Ok((disk, numbers))
    }

    fn verify(&self, profile: &Profile, numbers: &Numbers) -> Check<()> {
        profile.confirm_incoming_directory(&self.dir)?;
        let same = if self.present {
            self.contents(CURRENT)? == numbers.encode()
        } else {
            missing(&self.path(CURRENT))
        };
        same.then_some(()).ok_or(Fail::Policy)
    }

    /// Replace the file as a whole. After an error the outcome is unknown.
    pub(super) fn commit(
        &mut self,
        profile: &Profile,
        before: &Numbers,
        after: &Numbers,
    ) -> Check<()> {
        self.verify(profile, before)?;
        let tmp = self.path(PENDING);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&tmp)
            .map_err(|_| Fail::Policy)?;
        file.write_all(after.encode().as_bytes())
            .and_then(|()| file.sync_all())
            .and_then(|()| fs::rename(&tmp, self.path(CURRENT)))
            .and_then(|()| self.dir.sync_all())
            .map_err(|_| Fail::Policy)?;
        self.present = true;
        self.verify(profile, after)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: [u8; 10] = [0x98, 1, 2, 3, 4, 5, 6, 7, 8, 9];
    const TWO: [u8; 10] = [0x98, 1, 2, 3, 4, 5, 6, 7, 8, 8];

    #[test]
    fn a_number_belongs_to_one_card_and_the_file_names_no_card() {
        let mut n = Numbers::new([7; 32]);
        let (one, two) = (n.key(&ONE), n.key(&TWO));
        assert_ne!(one, two);
        assert_ne!(one, Numbers::new([8; 32]).key(&ONE));
        assert!(n.set(&one, "3311"));
        assert_eq!((n.get(&one), n.get(&two)), (Some("3311"), None));
        let body = n.encode();
        assert!(!body.contains("9801020304") && !body.contains("8910203040"));
        assert_eq!(Numbers::decode(&body).unwrap(), n);
        assert!(n.set(&one, ""));
        assert_eq!(n.get(&one), None);
    }

    #[test]
    fn a_damaged_list_is_refused_as_a_whole() {
        let mut n = Numbers::new([1; 32]);
        let key = n.key(&ONE);
        assert!(n.set(&key, "+4915112345"));
        let good = n.encode();
        let row = format!("{key}\t+4915112345\n");
        for bad in [
            String::new(),
            good.trim_end().to_owned(),
            good.replace("MAILBOX-v1", "MAILBOX-v2"),
            good.replace("+4915112345", "112"),
            good.replace("+4915112345", "*100#"),
            format!("{good}{row}"),
            good.replace(&key, &key[1..]),
            good.replace(&key, &key.to_uppercase()),
        ] {
            assert!(Numbers::decode(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn one_card_too_many_is_refused_and_none_is_dropped() {
        let mut n = Numbers::new([2; 32]);
        for i in 0..MAX_CARDS {
            assert!(n.set(&digest(&[i as u8]), "3311"));
        }
        let extra = digest(b"extra");
        assert!(!n.set(&extra, "3311"));
        assert!(n.get(&extra).is_none());
        // A known card can still change its number.
        assert!(n.set(&digest(&[0]), "5500"));
        assert_eq!(n.rows.len(), MAX_CARDS);
        assert!(n.encode().len() as u64 <= LIMIT);
    }
}
