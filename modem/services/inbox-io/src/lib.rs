//! Typed D18 spool consumer. One reader holds the inbox lock while the
//! existing producer retains its own root lock and confirmation protocol.
//! No daemon, queue access, generation inference or automatic retry.
#![forbid(unsafe_code)]
pub use a22x_inbox_core::Binding;
use a22x_inbox_core::{file_slot, Entry, Slot, MAX_FILES};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
mod archive;
mod files;
pub use archive::Receipt;
use files::{checked_path, open_directory, valid_name, Directory, Version};

const ARCHIVE_MARKER: &str = "archive-pending.v1";
const PRODUCER_MARKER: &str = "confirming.v1";
const MAX_BATCH: usize = 2 * MAX_FILES;

/// Errors never carry file paths, numbers or message contents. ArchivePending
/// requires independent reconciliation before a new owner may proceed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidArgs,
    InvalidFrame,
    UnsafePath,
    Missing,
    Busy,
    Changed,
    Stale,
    TooMany,
    Conflict,
    Storage,
    IngressPending,
    ArchivePending,
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        match e.kind() {
            io::ErrorKind::NotFound => Self::Missing,
            io::ErrorKind::AlreadyExists => Self::Conflict,
            _ => Self::Storage,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Folder {
    Inbox,
    Read,
}
impl Folder {
    fn name(self) -> &'static str {
        match self {
            Self::Inbox => "inbox",
            Self::Read => "read",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    pub dev: u64,
    pub ino: u64,
    pub mtime_ns: i64,
    pub size: u64,
}

/// A record only proves which file was observed. Bindings and the distinction
/// between historical and live arrivals belong to the MM owner.
pub struct Record {
    pub id: u64,
    pub name: String,
    pub stamp: Stamp,
    pub mtime_ns: u64,
    pub raw: Vec<u8>,
    pub folder: Folder,
    source: Arc<()>,
}
impl Record {
    pub fn entry(&self) -> Result<Option<Entry<'_>>, Error> {
        Entry::from_pdu(&self.name, self.mtime_ns, &self.raw).map_err(|_| Error::InvalidFrame)
    }
    pub fn slot(&self) -> Option<Slot> {
        file_slot(&self.name)
    }
}

#[derive(Clone, Copy)]
struct Seen {
    version: Version,
    id: u64,
}

pub struct Spool {
    path: PathBuf,
    root: Directory,
    inbox: Directory,
    read: Option<Directory>,
    source: Arc<()>,
    cursor: [HashMap<String, Seen>; 2],
    last_id: u64,
    last_serial: u64,
    uncertain: Option<(Binding, u64)>,
}

impl Spool {
    /// Prefer from_file when the MM owner has already opened its private root.
    pub fn open(root: &Path) -> Result<Self, Error> {
        checked_path(root)?;
        let spool = Self::from_file(open_directory(root)?)?;
        if spool.path.as_os_str() != root.as_os_str() {
            return Err(Error::Changed);
        }
        Ok(spool)
    }

    pub fn from_file(file: File) -> Result<Self, Error> {
        let uid = fs::metadata("/proc/self")?.uid();
        let root = Directory::from_file(file, uid)?;
        let path = fs::read_link(&root.anchor)?;
        checked_path(&path)?;
        root.check(&path)?;
        let inbox = root.child(Folder::Inbox)?.ok_or(Error::Missing)?;
        inbox.file.try_lock().map_err(|_| Error::Busy)?;
        let read = root.child(Folder::Read)?;
        let spool = Self {
            path,
            root,
            inbox,
            read,
            source: Arc::new(()),
            cursor: Default::default(),
            last_id: 0,
            last_serial: 0,
            uncertain: None,
        };
        spool.guard()?;
        Ok(spool)
    }

    fn folder(&self, which: Folder) -> Option<&Directory> {
        match which {
            Folder::Inbox => Some(&self.inbox),
            Folder::Read => self.read.as_ref(),
        }
    }

    fn check_directories(&self) -> Result<(), Error> {
        checked_path(&self.path)?;
        self.root.check(&self.path)?;
        for area in [Folder::Inbox, Folder::Read] {
            if let Some(dir) = self.folder(area) {
                dir.check(&self.root.anchor.join(area.name()))?;
            } else if self.root.metadata(area.name())?.is_some() {
                return Err(Error::Changed);
            }
        }
        if self.root.metadata(PRODUCER_MARKER)?.is_some() {
            return Err(Error::IngressPending);
        }
        Ok(())
    }

    fn guard(&self) -> Result<(), Error> {
        if self.uncertain.is_some() || self.root.metadata(ARCHIVE_MARKER)?.is_some() {
            return Err(Error::ArchivePending);
        }
        self.check_directories()
    }

    /// The caller can correlate an interrupted operation without any PDU
    /// or subscriber data in the persistent marker.
    pub fn uncertain(&self) -> Option<(Binding, u64)> {
        self.uncertain
    }

    fn inventory(&self, folder: Folder) -> Result<HashMap<String, Version>, Error> {
        self.guard()?;
        let mut files = HashMap::new();
        let Some(dir) = self.folder(folder) else {
            return Ok(files);
        };
        let before = dir.file.metadata()?;
        let mut counts = [0usize; 2];
        for (index, entry) in fs::read_dir(&dir.anchor)?.enumerate() {
            // Include scratch names in the traversal bound.
            if index >= MAX_BATCH + 256 {
                return Err(Error::TooMany);
            }
            let name = entry?.file_name();
            if !name.as_encoded_bytes().ends_with(b".hex") {
                continue;
            }
            let name = name.into_string().map_err(|_| Error::UnsafePath)?;
            if !valid_name(&name) {
                return Err(Error::UnsafePath);
            }
            let lane = file_slot(&name).unwrap_or(Slot::One) as usize;
            counts[lane] += 1;
            if counts[lane] > MAX_FILES {
                return Err(Error::TooMany);
            }
            let version = dir.version(&name, 1)?;
            if files.insert(name, version).is_some() {
                return Err(Error::Changed);
            }
        }
        let after = dir.file.metadata()?;
        if (before.ctime(), before.ctime_nsec()) != (after.ctime(), after.ctime_nsec()) {
            return Err(Error::Changed);
        }
        self.guard()?;
        Ok(files)
    }

    /// This check reads metadata only and never consumes a cursor.
    pub fn has_new(&self, folder: Folder) -> Result<bool, Error> {
        let files = self.inventory(folder)?;
        let seen = &self.cursor[folder as usize];
        Ok(files
            .iter()
            .any(|(name, v)| seen.get(name).is_none_or(|s| s.version != *v)))
    }

    /// Return all new records in mtime order. The caller retains returned
    /// records until it has resolved ownership and disposition.
    pub fn scan(&mut self, folder: Folder) -> Result<Vec<Record>, Error> {
        self.scan_batch(folder, MAX_BATCH)
    }

    /// The MM owner retains messages between watch events. A missing or
    /// replaced source invalidates that publication, even if this scan has
    /// no new records. Only a committed archive removes a tracked source.
    pub fn scan_owned_inbox(&mut self) -> Result<Vec<Record>, Error> {
        let files = self.inventory(Folder::Inbox)?;
        if self.cursor[Folder::Inbox as usize]
            .iter()
            .any(|(name, seen)| files.get(name) != Some(&seen.version))
        {
            return Err(Error::Changed);
        }
        self.read_batch(Folder::Inbox, MAX_BATCH, files)
    }

    /// Advance only when the entire returned batch passed verification.
    /// No high-water timestamp or readdir offset can skip an earlier arrival.
    pub fn scan_batch(&mut self, folder: Folder, limit: usize) -> Result<Vec<Record>, Error> {
        if !(1..=MAX_BATCH).contains(&limit) {
            return Err(Error::InvalidArgs);
        }
        let files = self.inventory(folder)?;
        self.read_batch(folder, limit, files)
    }

    fn read_batch(
        &mut self,
        folder: Folder,
        limit: usize,
        files: HashMap<String, Version>,
    ) -> Result<Vec<Record>, Error> {
        let Some(directory) = self.folder(folder) else {
            return Ok(Vec::new());
        };
        let seen = &self.cursor[folder as usize];
        let mut candidates: Vec<_> = files
            .iter()
            .filter(|(name, version)| seen.get(*name).is_none_or(|s| s.version != **version))
            .collect();
        candidates.sort_unstable_by_key(|(name, v)| (v.stamp.mtime_ns, name.as_str()));
        candidates.truncate(limit);
        let mut records = Vec::with_capacity(candidates.len());
        let mut last_id = self.last_id;
        for (name, &version) in candidates {
            let frame = directory.read(name, version, 1)?;
            last_id = last_id.checked_add(1).ok_or(Error::TooMany)?;
            records.push(Record {
                id: last_id,
                name: name.clone(),
                stamp: version.stamp,
                mtime_ns: version.stamp.mtime_ns as u64,
                raw: frame.raw,
                folder,
                source: self.source.clone(),
            });
        }
        self.guard()?;
        for record in &records {
            if directory.version(&record.name, 1)? != files[&record.name] {
                return Err(Error::Changed);
            }
        }
        let seen = &mut self.cursor[folder as usize];
        seen.retain(|name, v| files.get(name) == Some(&v.version));
        for record in &records {
            seen.insert(
                record.name.clone(),
                Seen {
                    id: record.id,
                    version: files[&record.name],
                },
            );
        }
        self.last_id = last_id;
        Ok(records)
    }
}
