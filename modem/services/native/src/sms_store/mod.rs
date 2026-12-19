//! Optional in-process spool for one owner. This module has no queue
//! descriptors, transport, command paths or scheduling thread.
//! The caller supplies a complete snapshot and an explicit receipt sink.
mod batch;
mod worker;
pub use worker::Progress;
pub(crate) use worker::Writer;

use crate::backend::Backend;
pub use batch::{file_name, MAX_SNAPSHOT};
use batch::{parse, suffix, Row, MAX_HEX};
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Layout {
    Inbox2,
    /// Explicit unlabelled historical input. Never inferred after an I/O error.
    Legacy,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StoreError {
    Snapshot,
    Busy,
    Unavailable,
    UnsafePath,
    Conflict,
    Storage,
    ConfirmationUnknown,
    AfterConfirmation,
}
impl From<io::Error> for StoreError {
    fn from(_: io::Error) -> Self {
        Self::Storage
    }
}

#[derive(Default, Clone, Copy, Debug, Eq, PartialEq)]
pub struct Stored {
    pub created: u8,
    pub existing: u8,
    pub confirmed: u8,
    pub already_confirmed: u8,
}

/// Only a successful return proves a complete confirmation. A short write
/// or an uncertain result must never be treated as permission to repeat it.
pub trait ReceiptSink {
    fn confirm(&mut self, sequence: u32) -> io::Result<()>;
}

impl Backend {
    /// The caller has already selected a unique owner and private durable
    /// directory. A second backend must be denied before reading a snapshot.
    pub fn attach_sms_store(
        &mut self,
        root: &Path,
        layout: Layout,
        uptime_cs: u64,
    ) -> Result<(), StoreError> {
        if self.store.is_some() || self.writer.is_some() {
            return Err(StoreError::Busy);
        }
        self.store = Some(Box::new(Store::open(root, layout, uptime_cs)?));
        Ok(())
    }

    /// The slot suffix is the recorded source of this delivery. Do not
    /// relabel it using the current outgoing preference or a path suffix.
    pub fn store_incoming_sms(
        &mut self,
        snapshot: &[u8],
        uptime_cs: u64,
        sink: &mut impl ReceiptSink,
    ) -> Result<Stored, StoreError> {
        self.store
            .as_mut()
            .ok_or(StoreError::Unavailable)?
            .apply(snapshot, uptime_cs, sink)
    }
}

struct Directory {
    file: File,
    anchored: PathBuf,
    uid: u32,
}

fn same(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

impl Directory {
    fn open(path: &Path, uid: u32) -> Result<Self, StoreError> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        let metadata = file.metadata()?;
        if metadata.uid() != uid || metadata.mode() & 0o7777 != 0o700 {
            return Err(StoreError::UnsafePath);
        }
        let anchored = PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()));
        if !same(&metadata, &fs::metadata(&anchored)?) {
            return Err(StoreError::UnsafePath);
        }
        Ok(Self {
            file,
            anchored,
            uid,
        })
    }

    fn check(&self, path: &Path) -> Result<(), StoreError> {
        let current = fs::symlink_metadata(path)?;
        if !same(&current, &self.file.metadata()?)
            || current.uid() != self.uid
            || current.mode() & 0o7777 != 0o700
        {
            return Err(StoreError::UnsafePath);
        }
        Ok(())
    }

    fn path(&self, name: &str) -> PathBuf {
        self.anchored.join(name)
    }
    fn regular(&self, meta: &Metadata, links: u64) -> Result<(), StoreError> {
        if !meta.is_file()
            || meta.uid() != self.uid
            || meta.mode() & 0o7777 != 0o600
            || meta.nlink() != links
        {
            return Err(StoreError::UnsafePath);
        }
        Ok(())
    }

    fn entry(&self, name: &str) -> Result<Option<Metadata>, StoreError> {
        match fs::symlink_metadata(self.path(name)) {
            Ok(meta) => Ok(Some(meta)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn create(&self, name: &str) -> Result<File, StoreError> {
        let f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.path(name))?;
        self.regular(&f.metadata()?, 1)?;
        Ok(f)
    }

    fn existing(&self, name: &str, write: bool) -> Result<File, StoreError> {
        let expected = self.entry(name)?.ok_or(StoreError::Conflict)?;
        self.regular(&expected, 1)?;
        let f = OpenOptions::new()
            .read(true)
            .write(write)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.path(name))?;
        let meta = f.metadata()?;
        self.regular(&meta, 1)?;
        if !same(&meta, &expected) {
            return Err(StoreError::Conflict);
        }
        Ok(f)
    }
}

const FENCE: &str = "confirming.v1";

pub(crate) struct Store {
    layout: Layout,
    path: PathBuf,
    root: Directory,
    inbox: Directory,
    status: File,
    seen: Vec<(u32, String)>,
    fault: Option<StoreError>,
}

impl Store {
    // try_lock is available from 1.89. Only builds explicitly enabling
    // this feature require the newer compiler. Other targets retain 1.74.
    #[allow(clippy::incompatible_msrv)]
    fn open(path: &Path, layout: Layout, uptime_cs: u64) -> Result<Self, StoreError> {
        if !path.is_absolute() || fs::canonicalize(path)? != path {
            return Err(StoreError::UnsafePath);
        }
        let uid = fs::metadata("/proc/self")?.uid();
        let root = Directory::open(path, uid)?;
        root.file.try_lock().map_err(|_| StoreError::Busy)?;
        if root.entry(FENCE)?.is_some() {
            return Err(StoreError::ConfirmationUnknown);
        }
        let destination = root.path("inbox");
        if root.entry("inbox")?.is_none() {
            DirBuilder::new().mode(0o700).create(&destination)?;
        }
        let inbox = Directory::open(&destination, uid)?;
        let mut status = if root.entry("status")?.is_none() {
            root.create("status")?
        } else {
            let f = root.existing("status", true)?;
            f.set_len(0)?;
            f
        };
        writeln!(status, "started {}.{:02}", uptime_cs / 100, uptime_cs % 100)?;
        root.file.sync_all()?;
        // The root may itself have been created by the launcher.
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path.parent().ok_or(StoreError::UnsafePath)?)?
            .sync_all()?;
        Ok(Self {
            layout,
            path: path.to_owned(),
            root,
            inbox,
            status,
            seen: Vec::new(),
            fault: None,
        })
    }

    fn check(&self) -> Result<(), StoreError> {
        self.root.check(&self.path)?;
        self.inbox.check(&self.root.path("inbox"))?;
        let log = self.root.entry("status")?.ok_or(StoreError::Conflict)?;
        self.root.regular(&log, 1)?;
        if !same(&self.status.metadata()?, &log) {
            return Err(StoreError::Conflict);
        }
        Ok(())
    }

    fn apply(
        &mut self,
        snapshot: &[u8],
        uptime_cs: u64,
        sink: &mut impl ReceiptSink,
    ) -> Result<Stored, StoreError> {
        if let Some(fault) = self.fault {
            return Err(fault);
        }
        let rows = parse(snapshot, self.layout)?;
        self.seen
            .retain(|(seq, _)| rows.iter().any(|r| r.seq == *seq));
        let mut counts = Stored::default();
        for row in rows {
            let name = row.file_name();
            if let Some((_, first)) = self.seen.iter().find(|(seq, _)| *seq == row.seq) {
                if *first != name {
                    return Err(StoreError::Conflict);
                }
                counts.already_confirmed += 1;
                continue;
            }
            self.check()?;
            let created = self.persist(&row, &name)?;
            self.check()?;
            // No content, number or filename in this crash fence. If the
            // outcome is unknowable a new owner must not repeat the write.
            self.prepare()?;
            self.fault = Some(StoreError::ConfirmationUnknown);
            sink.confirm(row.seq)
                .map_err(|_| StoreError::ConfirmationUnknown)?;
            self.fault = Some(StoreError::AfterConfirmation);
            self.seen.push((row.seq, name));
            self.finish(&row, uptime_cs)
                .map_err(|_| StoreError::AfterConfirmation)?;
            self.fault = None;
            if created {
                counts.created += 1
            } else {
                counts.existing += 1
            }
            counts.confirmed += 1;
        }
        Ok(counts)
    }

    fn prepare(&self) -> Result<(), StoreError> {
        let mut fence = self.root.create(FENCE)?;
        if let Err(e) = fence
            .write_all(b"pending-v1\n")
            .and_then(|_| fence.sync_all())
            .and_then(|_| self.root.file.sync_all())
        {
            // We have not called the sink. Remove our own failed marker
            // only, so a later valid snapshot can still be considered.
            let entry = self.root.entry(FENCE)?.ok_or(StoreError::Conflict)?;
            if same(&entry, &fence.metadata()?) {
                fs::remove_file(self.root.path(FENCE))?;
                self.root.file.sync_all()?;
            }
            return Err(e.into());
        }
        Ok(())
    }

    fn finish(&mut self, row: &Row<'_>, uptime_cs: u64) -> io::Result<()> {
        writeln!(
            self.status,
            "stored and confirmed {}{} at {}.{:02}",
            row.seq,
            suffix(row.slot),
            uptime_cs / 100,
            uptime_cs % 100
        )?;
        fs::remove_file(self.root.path(FENCE))?;
        self.root.file.sync_all()
    }

    fn persist(&self, row: &Row<'_>, name: &str) -> Result<bool, StoreError> {
        let d = &self.inbox;
        let temp = format!("{name}.rust-v1.tmp");
        let final_entry = d.entry(name)?;
        if let Some(stale) = d.entry(&temp)? {
            // Recover only our unpublished scratch or a crash after the
            // no-replace hard link, never an unrelated inode.
            match &final_entry {
                None => d.regular(&stale, 1)?,
                Some(target) if same(target, &stale) => d.regular(&stale, 2)?,
                _ => return Err(StoreError::Conflict),
            }
            fs::remove_file(d.path(&temp))?;
        }
        let created = final_entry.is_none();
        if created {
            let mut f = d.create(&temp)?;
            f.write_all(row.hex.as_bytes())?;
            f.write_all(b"\n")?;
            f.sync_all()?;
            // Atomic publication without replacing a pre-existing record.
            fs::hard_link(d.path(&temp), d.path(name))?;
            fs::remove_file(d.path(&temp))?;
        }
        let mut f = d.existing(name, false)?;
        if !created {
            f.sync_all()?
        }
        d.file.sync_all()?;
        let mut bytes = [0u8; MAX_HEX + 1];
        let meta = f.metadata()?;
        if meta.len() != row.hex.len() as u64 + 1 {
            return Err(StoreError::Conflict);
        }
        let read = &mut bytes[..meta.len() as usize];
        f.read_exact(read)?;
        if !row.same(read) || f.read(&mut [0u8; 1])? != 0 {
            return Err(StoreError::Conflict);
        }
        let actual = d.entry(name)?.ok_or(StoreError::Conflict)?;
        d.regular(&actual, 1)?;
        if !same(&actual, &meta) || actual.len() != meta.len() {
            return Err(StoreError::Conflict);
        }
        Ok(created)
    }
}
