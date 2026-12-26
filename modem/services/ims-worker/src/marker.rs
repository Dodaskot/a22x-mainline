//! Durable, identity-free upper bound for a registration possibly still held
//! by the registrar. Treat an unreadable or malformed lifetime as unknown.
use crate::{Slot, SECOND};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum Bound {
    #[default]
    Clear,
    Until(u64),
    Unknown,
}

impl Bound {
    pub fn parse(bytes: &[u8], now_ns: u64) -> Self {
        let Some(digits) = bytes
            .strip_prefix(b"ttl ")
            .and_then(|b| b.strip_suffix(b"\n"))
        else {
            return Self::Unknown;
        };
        if !(1..=10).contains(&digits.len())
            || digits[0] == b'0'
            || !digits.iter().all(u8::is_ascii_digit)
        {
            return Self::Unknown;
        }
        let seconds = digits
            .iter()
            .fold(0u64, |v, b| v * 10 + u64::from(*b - b'0'));
        now_ns
            .checked_add(seconds * SECOND)
            .map_or(Self::Unknown, Self::Until)
    }

    pub fn encode(self, now_ns: u64) -> Option<String> {
        match self {
            Self::Clear => None,
            Self::Unknown => Some("unknown\n".into()),
            Self::Until(ns) => {
                let left = ns.saturating_sub(now_ns).div_ceil(SECOND).max(1);
                Some(if left > 9_999_999_999 {
                    "unknown\n".into()
                } else {
                    format!("ttl {left}\n")
                })
            }
        }
    }
}

pub trait Store {
    fn load(&self, slot: Slot, now_ns: u64) -> io::Result<Bound>;
    fn write(&mut self, slot: Slot, now_ns: u64, bound: Bound) -> io::Result<()>;
}

/// One owner per slot, in a directory controlled by the supervisor.
pub struct Directory(PathBuf);
impl Directory {
    pub fn new(root: impl AsRef<Path>) -> Self {
        Self(root.as_ref().to_owned())
    }
    /// Hold the file for the entire process lifetime. Never unlink the lock
    /// on release because another process can already have opened its inode.
    pub fn claim(&self, slot: Slot) -> io::Result<File> {
        let path = self.0.join(format!(".a22x-ims-{}.lock", slot.number()));
        let fd = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        if !fd.metadata()?.is_file() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        fd.try_lock()?;
        Ok(fd)
    }

    fn path(&self, slot: Slot) -> PathBuf {
        self.0.join(match slot {
            Slot::One => "volte-registered",
            Slot::Two => "volte-registered2",
        })
    }

    // The slot lock spans this operation. An abrupt shutdown while rewriting
    // an identical unknown bound can leave a named staging file, preventing
    // admission of either worker. Re-sync the existing canonical inode in
    // that one case. A parsed Unknown can also mean malformed input, so it
    // is never sufficient evidence for reuse.
    fn sync_unknown(&self, slot: Slot) -> io::Result<bool> {
        let path = self.path(slot);
        let mut file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
        {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        };
        let dir = self.0.metadata()?;
        let md = file.metadata()?;
        if !md.is_file()
            || md.nlink() != 1
            || md.dev() != dir.dev()
            || md.uid() != dir.uid()
            || md.gid() != dir.gid()
            || md.mode() & 0o7777 != 0o600
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut data = [0; 8];
        if md.len() != data.len() as u64 {
            return Ok(false);
        }
        file.read_exact(&mut data)?;
        if &data != b"unknown\n" {
            return Ok(false);
        }
        file.sync_all()?;
        self.sync_directory()?;
        let current = path.symlink_metadata()?;
        if current.dev() != md.dev()
            || current.ino() != md.ino()
            || current.nlink() != 1
            || current.len() != md.len()
            || (current.ctime(), current.ctime_nsec()) != (md.ctime(), md.ctime_nsec())
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(true)
    }
}
impl Store for Directory {
    fn load(&self, slot: Slot, now_ns: u64) -> io::Result<Bound> {
        let mut file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.path(slot))
        {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Bound::Clear),
            Err(e) => return Err(e),
        };
        if !file.metadata()?.is_file() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut bytes = Vec::with_capacity(64);
        (&mut file).take(64).read_to_end(&mut bytes)?;
        Ok(Bound::parse(&bytes, now_ns))
    }

    fn write(&mut self, slot: Slot, now_ns: u64, bound: Bound) -> io::Result<()> {
        if bound == Bound::Unknown && self.sync_unknown(slot)? {
            return Ok(());
        }
        persist(self, slot, bound.encode(now_ns).as_deref())
    }
}

/// Keep publication and directory durability distinct. A failed directory
/// sync may already have published the new bound. Never issue it again here.
trait AtomicStore {
    type Record: Write;
    type Name;
    fn create(&self, slot: Slot) -> io::Result<(Self::Name, Self::Record)>;
    fn sync(file: &Self::Record) -> io::Result<()>;
    fn publish(&self, slot: Slot, name: &Self::Name) -> io::Result<()>;
    fn discard(&self, name: Self::Name);
    fn clear(&self, slot: Slot) -> io::Result<()>;
    fn sync_directory(&self) -> io::Result<()>;
}

fn persist<S: AtomicStore>(store: &S, slot: Slot, record: Option<&str>) -> io::Result<()> {
    if let Some(record) = record {
        let (name, mut file) = store.create(slot)?;
        let written = file
            .write_all(record.as_bytes())
            .and_then(|_| file.flush())
            .and_then(|_| S::sync(&file));
        drop(file);
        if let Err(error) = written.and_then(|_| store.publish(slot, &name)) {
            store.discard(name);
            return Err(error);
        }
    } else {
        match store.clear(slot) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            result => result?,
        }
    }
    store.sync_directory()
}

impl AtomicStore for Directory {
    type Record = File;
    type Name = PathBuf;

    fn create(&self, slot: Slot) -> io::Result<(PathBuf, File)> {
        static TEMP: AtomicU64 = AtomicU64::new(0);
        let name = self.0.join(format!(
            ".ims-{}-{}-{}",
            slot.number(),
            std::process::id(),
            TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&name)?;
        Ok((name, file))
    }
    fn sync(file: &File) -> io::Result<()> {
        file.sync_all()
    }
    fn publish(&self, slot: Slot, name: &PathBuf) -> io::Result<()> {
        std::fs::rename(name, self.path(slot))
    }
    fn discard(&self, name: PathBuf) {
        let _ = std::fs::remove_file(name);
    }
    fn clear(&self, slot: Slot) -> io::Result<()> {
        std::fs::remove_file(self.path(slot))
    }
    fn sync_directory(&self) -> io::Result<()> {
        File::open(&self.0)?.sync_all()
    }
}

#[cfg(test)]
mod tests;

pub struct Marker<S> {
    store: S,
    slot: Slot,
    prior: Bound,
    current: Bound,
}
impl<S: Store> Marker<S> {
    pub fn new(store: S, slot: Slot, now_ns: u64) -> io::Result<Self> {
        let prior = store.load(slot, now_ns)?;
        Ok(Self {
            store,
            slot,
            prior,
            current: Bound::Clear,
        })
    }

    pub fn prior(&self) -> Bound {
        self.prior
    }
    pub fn current(&self) -> Bound {
        self.current
    }
    pub fn store(&self) -> &S {
        &self.store
    }

    /// The positive request must not be sent until this returns success.
    pub fn begin(&mut self, now_ns: u64) -> io::Result<()> {
        self.store.write(self.slot, now_ns, Bound::Unknown)?;
        self.current = Bound::Unknown;
        Ok(())
    }

    pub fn confirmed(&mut self, now_ns: u64, expires_ns: u64) -> io::Result<()> {
        if expires_ns <= now_ns || self.current != Bound::Unknown {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.current = Bound::Until(expires_ns);
        self.store
            .write(self.slot, now_ns, self.current.max(self.prior))
    }

    pub fn finish(&mut self, now_ns: u64, removed: bool) -> io::Result<()> {
        if !removed || self.current == Bound::Unknown {
            self.prior = self.prior.max(self.current);
        }
        self.current = Bound::Clear;
        if matches!(self.prior, Bound::Until(t) if t <= now_ns) {
            self.prior = Bound::Clear;
        }
        if let Err(e) = self.store.write(self.slot, now_ns, self.prior) {
            self.prior = Bound::Unknown;
            return Err(e);
        }
        Ok(())
    }

    pub fn expire_prior(&mut self, now_ns: u64) -> io::Result<()> {
        if matches!(self.prior, Bound::Until(t) if t <= now_ns) {
            self.store.write(self.slot, now_ns, self.current)?;
            self.prior = Bound::Clear;
        }
        Ok(())
    }
}
