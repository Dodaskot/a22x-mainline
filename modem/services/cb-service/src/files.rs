//! All filenames are fixed basenames under one owner-supplied directory.
//! The lock is on an independent open file description, even if the caller
//! supplied two duplicated directory handles.
use crate::{Error, Result};
use std::ffi::CStr;
use std::fs::{File, Metadata};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::MetadataExt;

const CURRENT: &CStr = c"receipts";
const STAGING: &CStr = c"receipts.new";

pub(super) fn open_at(root: &File, name: &CStr, flags: i32) -> io::Result<File> {
    // SAFETY: both borrows remain valid for openat, name is NUL terminated,
    // and the mode parameter is present for O_CREAT.
    let fd = unsafe {
        libc::openat(
            root.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600 as libc::mode_t,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned a new descriptor, transferred exactly once.
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn private_dir(dir: &File) -> Result<Metadata> {
    let m = dir.metadata().map_err(|_| Error::Aborted)?;
    // SAFETY: geteuid has no arguments or preconditions.
    let uid = unsafe { libc::geteuid() };
    if !m.is_dir() || m.nlink() == 0 || m.mode() & 0o7777 != 0o700 || m.uid() != uid {
        return Err(Error::Protocol);
    }
    Ok(m)
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct Stamp {
    ino: u64,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

fn stamp(file: &File, root: &Metadata) -> Result<Stamp> {
    let m = file.metadata().map_err(|_| Error::Aborted)?;
    if !m.is_file()
        || m.nlink() != 1
        || m.mode() & 0o7777 != 0o600
        || m.uid() != root.uid()
        || m.dev() != root.dev()
    {
        return Err(Error::Protocol);
    }
    Ok(Stamp {
        ino: m.ino(),
        size: m.len(),
        modified: (m.mtime(), m.mtime_nsec()),
        changed: (m.ctime(), m.ctime_nsec()),
    })
}

fn lookup(dir: &File, name: &CStr, root: &Metadata) -> Result<Option<(File, Stamp)>> {
    match open_at(dir, name, libc::O_RDONLY) {
        Ok(f) => {
            let metadata = stamp(&f, root)?;
            Ok(Some((f, metadata)))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(Error::Protocol),
    }
}

pub(crate) struct Directory {
    root: File,
    current: Option<Stamp>,
}

impl Directory {
    pub fn open(handle: File, limit: usize) -> Result<(Self, Option<Vec<u8>>)> {
        let supplied = private_dir(&handle)?;
        let root = open_at(&handle, c".", libc::O_DIRECTORY | libc::O_RDONLY)
            .map_err(|_| Error::Aborted)?;
        let meta = private_dir(&root)?;
        if (supplied.dev(), supplied.ino()) != (meta.dev(), meta.ino()) {
            return Err(Error::Stale);
        }
        root.try_lock().map_err(|_| Error::InProgress)?;
        if lookup(&root, STAGING, &meta)?.is_some() {
            // An uncommitted file is never treated as a fresh empty store.
            return Err(Error::InProgress);
        }
        let (current, contents) = match lookup(&root, CURRENT, &meta)? {
            Some((mut f, before)) => {
                if before.size == 0 || before.size > limit as u64 {
                    return Err(Error::Protocol);
                }
                let mut bytes = Vec::with_capacity(before.size as usize);
                (&mut f)
                    .take(limit as u64 + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|_| Error::Aborted)?;
                if bytes.len() as u64 != before.size || before != stamp(&f, &meta)? {
                    return Err(Error::Stale);
                }
                (Some(before), Some(bytes))
            }
            None => (None, None),
        };
        let dir = Self { root, current };
        dir.verify(&meta)?;
        Ok((dir, contents))
    }

    fn verify(&self, meta: &Metadata) -> Result<()> {
        if lookup(&self.root, CURRENT, meta)?.map(|(_, m)| m) != self.current {
            return Err(Error::Stale);
        }
        Ok(())
    }

    pub fn check(&self) -> Result<()> {
        self.verify(&private_dir(&self.root)?)
    }

    pub fn commit(&mut self, data: &[u8]) -> Result<()> {
        let meta = private_dir(&self.root)?;
        self.verify(&meta)?;
        let mut f = open_at(
            &self.root,
            STAGING,
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
        )
        .map_err(|_| Error::Aborted)?;
        let initial = stamp(&f, &meta)?;
        f.write_all(data)
            .and_then(|_| f.sync_all())
            .map_err(|_| Error::Aborted)?;
        let wrote = stamp(&f, &meta)?;
        if initial.ino != wrote.ino
            || wrote.size != data.len() as u64
            || lookup(&self.root, STAGING, &meta)?.map(|(_, m)| m) != Some(wrote)
        {
            return Err(Error::Stale);
        }
        self.verify(&private_dir(&self.root)?)?;
        let fd = self.root.as_raw_fd();
        let flags = if self.current.is_some() {
            0
        } else {
            libc::RENAME_NOREPLACE
        };
        // SAFETY: both names are fixed C strings and both directories are
        // the same live, exclusively locked private directory descriptor.
        if unsafe { libc::syscall(libc::SYS_renameat2, fd, STAGING.as_ptr(), fd, CURRENT.as_ptr(), flags) as libc::c_int } != 0 {
            return Err(Error::Aborted);
        }
        self.root.sync_all().map_err(|_| Error::Aborted)?;
        self.current = Some(stamp(&f, &meta)?);
        self.verify(&private_dir(&self.root)?)
    }
}

#[cfg(feature = "history-append")]
impl Directory {
    pub fn check_history(&self, file: &File) -> Result<()> {
        let dir = private_dir(&self.root)?;
        self.verify(&dir)?;
        if lookup(&self.root, STAGING, &dir)?.is_some() {
            return Err(Error::InProgress);
        }
        let m = file.metadata().map_err(|_| Error::Aborted)?;
        // SAFETY: F_GETFL only inspects the supplied live descriptor.
        let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
        if flags < 0
            || flags & libc::O_ACCMODE != libc::O_WRONLY
            || flags & libc::O_APPEND == 0
            || flags & libc::O_NOFOLLOW == 0
            || !m.is_file()
            || m.uid() != dir.uid()
            || m.nlink() != 1
            || m.mode() & 0o7777 != 0o600
            || (m.dev() == dir.dev() && self.current.is_some_and(|s| s.ino == m.ino()))
        {
            return Err(Error::Protocol);
        }
        Ok(())
    }
}
