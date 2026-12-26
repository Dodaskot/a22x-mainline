// SPDX-License-Identifier: GPL-2.0-or-later
//! For which cards the user has allowed calls over Wi-Fi. A slot is no card:
//! the choice goes with the SIM into the other slot, and a new SIM starts
//! without it. The file has only keyed digests, never a subscriber number.
use std::{
    fs::{self, File, OpenOptions},
    io::{self, ErrorKind, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

const HEADER: &str = "WIFI-CALLING-v1";
const NAME: &str = "wifi-calling";
const LIMIT: u64 = 4096;
const CARDS: usize = 32;

pub type Salt = [u8; 16];
pub type Key = [u8; 32];

/// What the user has decided for one card.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Choice {
    #[default]
    Off,
    Allowed,
    /// Its number may also go to a gateway which has not yet proven who it
    /// is. Some operators answer nobody else.
    Early,
}

const EARLY: &str = " early";
const ROAMING: &str = " roaming";
const FIRST: &str = " wifi-first";

#[derive(Clone, PartialEq, Eq)]
pub struct Cards {
    salt: Salt,
    allowed: Vec<Card>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Card {
    key: Key,
    choice: Choice,
    /// Also while the mobile network is a foreign one.
    roaming: bool,
    /// Wi-Fi is used even when VoLTE is there.
    first: bool,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex<const N: usize>(text: &str) -> Option<[u8; N]> {
    let digit = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    };
    let mut out = [0; N];
    let text = text.as_bytes();
    for (o, pair) in out.iter_mut().zip(text.as_chunks::<2>().0) {
        *o = digit(pair[0])? << 4 | digit(pair[1])?;
    }
    (text.len() == 2 * N).then_some(out)
}

impl Cards {
    /// No card yet. The salt is random and stays with the file.
    pub fn new() -> io::Result<Self> {
        let mut salt = [0; 16];
        File::open("/dev/urandom")?.read_exact(&mut salt)?;
        Ok(Self {
            salt,
            allowed: Vec::new(),
        })
    }

    pub fn salt(&self) -> &Salt {
        &self.salt
    }

    pub fn is_empty(&self) -> bool {
        self.allowed.is_empty()
    }

    pub fn choice(&self, key: &Key) -> Choice {
        self.card(key).map_or(Choice::Off, |c| c.choice)
    }

    fn card(&self, key: &Key) -> Option<&Card> {
        self.allowed.iter().find(|c| c.key == *key)
    }

    /// False for a card which is not allowed at all.
    pub fn roaming(&self, key: &Key) -> bool {
        self.card(key).is_some_and(|c| c.roaming)
    }

    /// Whether Wi-Fi comes before VoLTE. False for a card which is not
    /// allowed at all.
    pub fn first(&self, key: &Key) -> bool {
        self.card(key).is_some_and(|c| c.first)
    }

    /// Nothing changes for a card which is not allowed at all.
    pub fn set_first(&mut self, key: &Key, first: bool) {
        if let Some(card) = self.allowed.iter_mut().find(|c| c.key == *key) {
            card.first = first;
        }
    }

    /// Nothing changes for a card which is not allowed at all.
    pub fn set_roaming(&mut self, key: &Key, roaming: bool) {
        if let Some(card) = self.allowed.iter_mut().find(|c| c.key == *key) {
            card.roaming = roaming;
        }
    }

    /// False if this many cards are allowed already. A card which is turned
    /// off loses its permission for roaming and its order, too.
    pub fn set(&mut self, key: Key, choice: Choice) -> bool {
        let (roaming, first) = (self.roaming(&key), self.first(&key));
        self.allowed.retain(|c| c.key != key);
        if choice != Choice::Off && self.allowed.len() < CARDS {
            self.allowed.push(Card {
                key,
                choice,
                roaming,
                first,
            });
        }
        self.choice(&key) == choice
    }

    fn encode(&self) -> String {
        let mut out = format!("{HEADER}\n{}\n", hex(&self.salt));
        for card in &self.allowed {
            out.push_str(&hex(&card.key));
            for (word, on) in [
                (EARLY, card.choice == Choice::Early),
                (ROAMING, card.roaming),
                (FIRST, card.first),
            ] {
                if on {
                    out.push_str(word);
                }
            }
            out.push('\n');
        }
        out
    }

    fn decode(text: &str) -> Option<Self> {
        let mut lines = text.strip_suffix('\n')?.split('\n');
        if lines.next()? != HEADER {
            return None;
        }
        let salt = unhex(lines.next()?)?;
        let word = |line: &mut &str, word: &str| {
            let rest = line.strip_suffix(word);
            *line = rest.unwrap_or(line);
            rest.is_some()
        };
        let card = |mut line: &str| {
            let first = word(&mut line, FIRST);
            let roaming = word(&mut line, ROAMING);
            let choice = match word(&mut line, EARLY) {
                true => Choice::Early,
                false => Choice::Allowed,
            };
            Some(Card {
                key: unhex(line)?,
                choice,
                roaming,
                first,
            })
        };
        let allowed: Option<Vec<_>> = lines.map(card).collect();
        let this = Self {
            salt,
            allowed: allowed?,
        };
        (this.allowed.len() <= CARDS).then_some(this)
    }

    /// Ok(None) without a file. A file which somebody else could have
    /// written, or which is damaged, allows nothing and is an error.
    pub fn load(dir: &Path, uid: u32) -> io::Result<Option<Self>> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(dir.join(NAME));
        let file = match file {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            other => other?,
        };
        let m = file.metadata()?;
        let bad = || io::Error::from(ErrorKind::InvalidData);
        if !m.is_file()
            || m.uid() != uid
            || m.nlink() != 1
            || m.mode() & 0o7777 != 0o600
            || m.len() > LIMIT
        {
            return Err(bad());
        }
        let mut text = String::new();
        file.take(LIMIT + 1).read_to_string(&mut text)?;
        Self::decode(&text).map(Some).ok_or_else(bad)
    }

    /// Complete or not at all, also after a power loss.
    pub fn save(&self, dir: &Path) -> io::Result<()> {
        let new: PathBuf = dir.join(format!("{NAME}.new"));
        match fs::remove_file(&new) {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&new)?;
        file.write_all(self.encode().as_bytes())?;
        file.sync_all()?;
        fs::rename(&new, dir.join(NAME))?;
        File::open(dir)?.sync_all()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let name = format!("a22x-wifi-cards-{}-{name}", std::process::id());
            let dir = std::env::temp_dir().join(name);
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_choice_belongs_to_a_card_and_survives_a_restart() {
        let dir = Dir::new("round");
        let uid = fs::metadata(&dir.0).unwrap().uid();
        assert!(Cards::load(&dir.0, uid).unwrap().is_none());
        let mut cards = Cards::new().unwrap();
        assert!(cards.is_empty() && cards.salt() != Cards::new().unwrap().salt());
        let (a, b) = ([1; 32], [2; 32]);
        assert!(
            cards.set(a, Choice::Allowed)
                && cards.set(b, Choice::Early)
                && cards.set(a, Choice::Allowed)
        );
        cards.save(&dir.0).unwrap();
        cards.set(b, Choice::Off);
        assert_eq!(cards.choice(&a), Choice::Allowed);
        assert_eq!(cards.choice(&b), Choice::Off);
        let old = Cards::load(&dir.0, uid).unwrap().unwrap();
        assert_eq!(old.choice(&b), Choice::Early);
        cards.save(&dir.0).unwrap();
        let read = Cards::load(&dir.0, uid).unwrap().unwrap();
        assert!(read == cards);
        for n in 0..40 {
            let done = cards.set([n + 10; 32], Choice::Allowed);
            assert_eq!(done, n < 31);
        }
        assert!(cards.set(a, Choice::Off) && !cards.is_empty());
    }

    #[test]
    fn roaming_is_a_second_permission_of_an_allowed_card() {
        let dir = Dir::new("roaming");
        let uid = fs::metadata(&dir.0).unwrap().uid();
        let mut cards = Cards::new().unwrap();
        let (a, b) = ([1; 32], [2; 32]);
        cards.set_roaming(&a, true);
        assert!(!cards.roaming(&a) && cards.is_empty());
        assert!(cards.set(a, Choice::Early) && cards.set(b, Choice::Allowed));
        cards.set_roaming(&a, true);
        cards.set_roaming(&b, true);
        cards.set_roaming(&b, false);
        // Another choice about the identity keeps it.
        assert!(cards.set(a, Choice::Allowed) && cards.set(a, Choice::Early));
        cards.save(&dir.0).unwrap();
        let mut read = Cards::load(&dir.0, uid).unwrap().unwrap();
        assert!(read == cards && read.roaming(&a) && !read.roaming(&b));
        assert_eq!(read.choice(&a), Choice::Early);
        assert!(read.set(a, Choice::Off) && read.set(a, Choice::Allowed));
        assert!(!read.roaming(&a));
        let file = dir.0.join(NAME);
        let good = fs::read_to_string(&file).unwrap();
        for bad in [" roaming early", " early roaming roaming", " Roaming"] {
            fs::write(&file, good.replace(" early roaming", bad)).unwrap();
            assert!(Cards::load(&dir.0, uid).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_order_stays_with_an_allowed_card() {
        let dir = Dir::new("order");
        let uid = fs::metadata(&dir.0).unwrap().uid();
        let mut cards = Cards::new().unwrap();
        let (a, b) = ([1; 32], [2; 32]);
        cards.set_first(&a, true);
        assert!(!cards.first(&a) && cards.is_empty());
        assert!(cards.set(a, Choice::Early) && cards.set(b, Choice::Allowed));
        cards.save(&dir.0).unwrap();
        // Without the word the file is the one of an older service.
        let old = fs::read_to_string(dir.0.join(NAME)).unwrap();
        assert!(!old.contains(FIRST));
        cards.set_first(&a, true);
        cards.set_roaming(&a, true);
        cards.set_first(&b, true);
        assert!(cards.set(b, Choice::Early) && cards.first(&b));
        cards.set_first(&b, false);
        cards.save(&dir.0).unwrap();
        let mut read = Cards::load(&dir.0, uid).unwrap().unwrap();
        assert!(read == cards && read.first(&a) && read.roaming(&a) && !read.first(&b));
        assert!(read.set(a, Choice::Off) && read.set(a, Choice::Allowed));
        assert!(!read.first(&a));
        let file = dir.0.join(NAME);
        let good = fs::read_to_string(&file).unwrap();
        for bad in [" wifi-first roaming", " roaming wifi-first wifi-first"] {
            fs::write(&file, good.replace(" roaming wifi-first", bad)).unwrap();
            assert!(Cards::load(&dir.0, uid).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_doubtful_file_allows_nothing() {
        let dir = Dir::new("doubt");
        let uid = fs::metadata(&dir.0).unwrap().uid();
        let mut cards = Cards::new().unwrap();
        cards.set([7; 32], Choice::Early);
        let file = dir.0.join(NAME);
        cards.save(&dir.0).unwrap();
        assert!(Cards::load(&dir.0, uid + 1).is_err());
        for mode in [0o640, 0o622, 0o4600] {
            fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
            assert!(Cards::load(&dir.0, uid).is_err());
        }
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        let good = fs::read_to_string(&file).unwrap();
        for bad in [
            "",
            "\n",
            &good[..good.len() - 1],
            &good.replace("v1", "v2"),
            &good.replace("07", "0G"),
            &format!("{good}\n"),
            &format!("{good}00\n"),
            &good.replace(" early", " Early"),
            &good.replace(" early", " early early"),
        ] {
            fs::write(&file, bad).unwrap();
            assert!(Cards::load(&dir.0, uid).is_err(), "{bad:?}");
        }
        fs::rename(&file, dir.0.join("other")).unwrap();
        symlink("other", &file).unwrap();
        assert!(Cards::load(&dir.0, uid).is_err());
    }
}
