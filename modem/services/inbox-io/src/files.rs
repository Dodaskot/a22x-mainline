//! Operations on pinned directories and committed files. No directory
//! traversal by caller-provided names. Public records are checked again
//! against both the scan cursor and fresh file contents before archival.
use crate::{Error, Folder, Stamp};
use a22x_inbox_core::file_slot;
use a22x_telephony::sms_store::file_name;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const MAX_BYTES: usize = 2 * (6 + u8::MAX as usize) + 1;

pub(crate) struct Directory {
    pub file: File,
    pub anchor: PathBuf,
    uid: u32,
    dev: u64,
}

pub(crate) fn same(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

pub(crate) fn checked_path(path: &Path) -> Result<(), Error> {
    if !path.is_absolute() || fs::canonicalize(path)?.as_os_str() != path.as_os_str() {
        return Err(Error::UnsafePath);
    }
    Ok(())
}

pub(crate) fn open_directory(path: &Path) -> Result<File, Error> {
    Ok(OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?)
}

fn private_directory(meta: &Metadata, uid: u32) -> Result<(), Error> {
    if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o7777 != 0o700 {
        return Err(Error::UnsafePath);
    }
    Ok(())
}

impl Directory {
    pub fn from_file(file: File, uid: u32) -> Result<Self, Error> {
        let meta = file.metadata()?;
        private_directory(&meta, uid)?;
        let anchor = PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()));
        if !same(&meta, &fs::metadata(&anchor)?) {
            return Err(Error::Changed);
        }
        Ok(Self {
            file,
            anchor,
            uid,
            dev: meta.dev(),
        })
    }

    pub fn child(&self, folder: Folder) -> Result<Option<Self>, Error> {
        let name = folder.name();
        let Some(expected) = self.metadata(name)? else {
            return Ok(None);
        };
        private_directory(&expected, self.uid)?;
        if expected.dev() != self.dev {
            return Err(Error::UnsafePath);
        }
        let path = self.anchor.join(name);
        let child = Self::from_file(open_directory(&path)?, self.uid)?;
        if !same(&expected, &child.file.metadata()?) {
            return Err(Error::Changed);
        }
        child.check(&path)?;
        Ok(Some(child))
    }

    pub fn check(&self, path: &Path) -> Result<(), Error> {
        let actual = fs::symlink_metadata(path)?;
        private_directory(&actual, self.uid)?;
        if !same(&actual, &self.file.metadata()?) {
            return Err(Error::Changed);
        }
        Ok(())
    }

    pub fn metadata(&self, name: &str) -> Result<Option<Metadata>, Error> {
        match fs::symlink_metadata(self.anchor.join(name)) {
            Ok(m) => Ok(Some(m)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn regular(&self, meta: &Metadata, links: u64) -> Result<(), Error> {
        if !meta.is_file()
            || meta.nlink() != links
            || meta.uid() != self.uid
            || meta.mode() & 0o7777 != 0o600
            || meta.dev() != self.dev
        {
            return Err(Error::UnsafePath);
        }
        Ok(())
    }

    pub fn version(&self, name: &str, links: u64) -> Result<Version, Error> {
        let meta = self.metadata(name)?.ok_or(Error::Changed)?;
        self.regular(&meta, links)?;
        Version::of(&meta)
    }

    /// Check the descriptor and the directory entry on both sides of a
    /// bounded read. The publication protocol never accepts another link
    /// except for the exact archive link under the durable marker.
    pub fn read(&self, name: &str, expected: Version, links: u64) -> Result<Loaded, Error> {
        if self.version(name, links)? != expected {
            return Err(Error::Changed);
        }
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_NOCTTY)
            .open(self.anchor.join(name))?;
        let meta = file.metadata()?;
        self.regular(&meta, links)?;
        if Version::of(&meta)? != expected {
            return Err(Error::Changed);
        }
        let mut buf = [0u8; MAX_BYTES];
        let bytes = &mut buf[..meta.len() as usize];
        file.read_exact(bytes)?;
        if file.read(&mut [0u8; 1])? != 0 {
            return Err(Error::Changed);
        }
        let raw = frame(name, bytes)?;
        let after = file.metadata()?;
        self.regular(&after, links)?;
        if Version::of(&after)? != expected || self.version(name, links)? != expected {
            return Err(Error::Changed);
        }
        Ok(Loaded { file, raw })
    }
}

pub(crate) struct Loaded {
    pub file: File,
    pub raw: Vec<u8>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Version {
    pub stamp: Stamp,
    // A name can be rewritten or replaced with a restored mtime.
    pub ctime_ns: i128,
}

impl Version {
    pub fn of(m: &Metadata) -> Result<Self, Error> {
        if !(17..=MAX_BYTES as u64).contains(&m.len()) || m.len().is_multiple_of(2) {
            return Err(Error::InvalidFrame);
        }
        let mtime_ns = i128::from(m.mtime()) * 1_000_000_000 + i128::from(m.mtime_nsec());
        if !(0..=i128::from(i64::MAX)).contains(&mtime_ns) {
            return Err(Error::InvalidFrame);
        }
        Ok(Self {
            stamp: Stamp {
                dev: m.dev(),
                ino: m.ino(),
                size: m.len(),
                mtime_ns: mtime_ns as i64,
            },
            ctime_ns: i128::from(m.ctime()) * 1_000_000_000 + i128::from(m.ctime_nsec()),
        })
    }
}

/// Exactly the producer's lowercase, 128-bit SHA prefix and slot suffix.
pub(crate) fn valid_name(name: &str) -> bool {
    let Some(stem) = name.as_bytes().get(..32) else {
        return false;
    };
    stem.iter().all(|c| matches!(c,b'0'..=b'9'|b'a'..=b'f'))
        && matches!(&name[32..], ".hex" | ".sim1.hex" | ".sim2.hex")
}

fn frame(name: &str, bytes: &[u8]) -> Result<Vec<u8>, Error> {
    let body = bytes.strip_suffix(b"\n").ok_or(Error::InvalidFrame)?;
    let hex = std::str::from_utf8(body).map_err(|_| Error::InvalidFrame)?;
    if file_name(file_slot(name), hex).map_err(|_| Error::InvalidFrame)? != name {
        return Err(Error::Changed);
    }
    // file_name has checked the alphabet, framing and even byte count.
    fn nibble(c: u8) -> u8 {
        if c <= b'9' {
            c - b'0'
        } else {
            c - b'a' + 10
        }
    }
    Ok(body
        .as_chunks::<2>()
        .0
        .iter()
        .map(|[a, b]| (nibble(*a) << 4) | nibble(*b))
        .collect())
}
