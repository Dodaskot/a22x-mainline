//! One pending write or archive in the MM owner's existing private journal.
//! MM's pending.* startup rule covers crashes even before the separate
//! durable inbox-io marker is installed. No names, bodies, or addressing.
use crate::{Binding, Error, Result};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::PathBuf;

pub(crate) fn path(file: &File) -> Result<PathBuf> {
    let pinned = file.metadata().map_err(|_| Error::Protocol)?;
    let uid = fs::metadata("/proc/self")
        .map_err(|_| Error::Protocol)?
        .uid();
    if !pinned.is_dir() || pinned.mode() & 0o7777 != 0o700 || pinned.uid() != uid {
        return Err(Error::Protocol);
    }
    let path = fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))
        .map_err(|_| Error::Protocol)?;
    if !path.is_absolute()
        || fs::canonicalize(&path).map_err(|_| Error::Stale)? != path
        || !same(
            &pinned,
            &fs::symlink_metadata(&path).map_err(|_| Error::Stale)?,
        )
    {
        return Err(Error::Stale);
    }
    Ok(path)
}

fn same(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

pub(crate) struct Journal {
    directory: File,
    root: PathBuf,
    marker: PathBuf,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Operation {
    pub owner: Binding,
    pub serial: u64,
    pub count: u8,
    /// A targetless archive (duplicate or discard-only indicator).
    pub automatic: bool,
}

impl Operation {
    pub fn bytes(self) -> [u8; 32] {
        let mut bytes = [0u8; 32];
        bytes[..6].copy_from_slice(b"MMRX01");
        bytes[6] = self.owner.slot.number();
        bytes[7] = self.count;
        bytes[8..16].copy_from_slice(&self.owner.generation.to_le_bytes());
        bytes[16..24].copy_from_slice(&self.serial.to_le_bytes());
        bytes[24] = u8::from(self.automatic);
        bytes
    }
}

impl Journal {
    pub fn new(directory: File) -> Result<Self> {
        let root = path(&directory)?;
        // A cloned descriptor shares its open file description and flock.
        // Reopen the pinned directory to get an independent exclusive lock.
        let pinned = directory.metadata().map_err(|_| Error::Protocol)?;
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NONBLOCK)
            .open(format!("/proc/self/fd/{}", directory.as_raw_fd()))
            .map_err(|_| Error::Stale)?;
        if path(&directory)? != root
            || !same(&pinned, &directory.metadata().map_err(|_| Error::Stale)?)
        {
            return Err(Error::Stale);
        }
        directory.try_lock().map_err(|_| Error::InProgress)?;
        if fs::read_dir(&root)
            .map_err(|_| Error::Protocol)?
            .next()
            .is_some()
        {
            return Err(Error::InProgress);
        }
        let marker = PathBuf::from(format!(
            "/proc/self/fd/{}/pending.inbox",
            directory.as_raw_fd()
        ));
        match fs::symlink_metadata(&marker) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            _ => return Err(Error::InProgress),
        }
        Ok(Self {
            directory,
            root,
            marker,
        })
    }
    fn check(&self) -> Result<()> {
        if path(&self.directory)? != self.root {
            return Err(Error::Stale);
        }
        Ok(())
    }
    pub fn begin(&self, op: [u8; 32]) -> Result<File> {
        self.check()?;
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
            .open(&self.marker)
            .map_err(|_| Error::InProgress)?;
        file.write_all(&op)
            .and_then(|_| file.sync_all())
            .and_then(|_| self.directory.sync_all())
            .map_err(|_| Error::Aborted)?;
        self.verify(op, &file)?;
        Ok(file)
    }
    fn verify(&self, op: [u8; 32], pinned: &File) -> Result<()> {
        self.check()?;
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&self.marker)
            .map_err(|_| Error::Aborted)?;
        let m = file.metadata().map_err(|_| Error::Aborted)?;
        if !m.is_file()
            || m.nlink() != 1
            || m.mode() & 0o7777 != 0o600
            || m.len() != 32
            || m.uid() != self.directory.metadata().map_err(|_| Error::Aborted)?.uid()
            || !same(&m, &pinned.metadata().map_err(|_| Error::Aborted)?)
        {
            return Err(Error::Aborted);
        }
        let mut data = [0u8; 32];
        file.read_exact(&mut data).map_err(|_| Error::Aborted)?;
        if data != op
            || !same(
                &m,
                &fs::symlink_metadata(&self.marker).map_err(|_| Error::Aborted)?,
            )
        {
            return Err(Error::Aborted);
        }
        Ok(())
    }
    pub fn settle(&self, op: [u8; 32], pinned: File) -> Result<()> {
        self.verify(op, &pinned)?;
        fs::remove_file(&self.marker)
            .and_then(|_| self.directory.sync_all())
            .map_err(|_| Error::Aborted)
    }
}
