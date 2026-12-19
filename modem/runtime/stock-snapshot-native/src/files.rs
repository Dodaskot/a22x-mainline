// SPDX-License-Identifier: GPL-2.0-or-later
//! Pinned root, no-follow relative directory traversal, bounded enumeration.
use crate::{Result, CHANGED, UNVERIFIED};
use std::ffi::{CStr, CString};
use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

const FLAGS: i32 = libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
const DIRECTORY: i32 = libc::O_DIRECTORY | libc::O_RDONLY;
const MAX_ENTRIES: usize = 8192;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Stamp {
    dev: u64,
    ino: u64,
    sec: i64,
    ns: i64,
    size: u64,
    links: u64,
    mode: u32,
    gid: u32,
}

impl From<&Metadata> for Stamp {
    fn from(m: &Metadata) -> Self {
        Self {
            dev: m.dev(),
            ino: m.ino(),
            sec: m.ctime(),
            ns: m.ctime_nsec(),
            size: m.len(),
            links: m.nlink(),
            mode: m.mode(),
            gid: m.gid(),
        }
    }
}

fn metadata(file: &File) -> Result<Metadata> {
    file.metadata().map_err(|_| UNVERIFIED)
}

fn trusted_dir(file: &File, owner: u32) -> Result<Stamp> {
    let m = metadata(file)?;
    if !m.is_dir() || m.uid() != owner || m.mode() & 0o6022 != 0 {
        return Err("untrusted-directory");
    }
    Ok(Stamp::from(&m))
}

fn at(parent: &File, part: &str, flags: i32) -> Result<Option<File>> {
    if matches!(part, "" | "." | "..") || part.contains('/') {
        return Err(UNVERIFIED);
    }
    let name = CString::new(part).map_err(|_| UNVERIFIED)?;
    // SAFETY: name is a single terminated component. No caller uses O_CREAT.
    let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), FLAGS | flags) };
    if fd < 0 {
        return if io::Error::last_os_error().kind() == io::ErrorKind::NotFound {
            Ok(None)
        } else {
            Err(UNVERIFIED)
        };
    }
    // SAFETY: openat returned a fresh descriptor transferred to File once.
    Ok(Some(unsafe { File::from_raw_fd(fd) }))
}

fn target(file: &File, owner: u32) -> Result<String> {
    let info = metadata(file)?;
    if !info.is_symlink() || info.uid() != owner || info.nlink() != 1 {
        return Err(UNVERIFIED);
    }
    let mut buffer = [0u8; 4096];
    // SAFETY: the empty name queries only the pinned symlink itself.
    // readlinkat writes at most buffer.len() bytes to this live array.
    let n = unsafe {
        libc::readlinkat(
            file.as_raw_fd(),
            c"".as_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        )
    };
    if n <= 0 || n as usize >= buffer.len() {
        return Err(UNVERIFIED);
    }
    String::from_utf8(buffer[..n as usize].to_vec()).map_err(|_| UNVERIFIED)
}

pub(super) struct Tree {
    fd: File,
    owner: u32,
}

impl Tree {
    pub fn open(path: &Path, owner: u32) -> Result<Self> {
        let fd = OpenOptions::new()
            .read(true)
            .custom_flags(FLAGS | DIRECTORY)
            .open(path)
            .map_err(|_| UNVERIFIED)?;
        trusted_dir(&fd, owner)?;
        Ok(Self { fd, owner })
    }

    pub fn duplicate(&self) -> Result<File> {
        self.fd.try_clone().map_err(|_| UNVERIFIED)
    }

    pub fn still_root(&self, path: &Path) -> Result<bool> {
        let now = Tree::open(path, self.owner)?;
        let a = trusted_dir(&self.fd, self.owner)?;
        let b = trusted_dir(&now.fd, self.owner)?;
        Ok(a.dev == b.dev && a.ino == b.ino)
    }

    pub fn directory(&self, path: &str) -> Result<Option<Directory>> {
        let mut dir = self.duplicate()?;
        trusted_dir(&dir, self.owner)?;
        for part in path.split('/') {
            let Some(child) = at(&dir, part, DIRECTORY)? else {
                return Ok(None);
            };
            trusted_dir(&child, self.owner)?;
            dir = child;
        }
        let stamp = trusted_dir(&dir, self.owner)?;
        Ok(Some(Directory {
            fd: dir,
            owner: self.owner,
            stamp,
        }))
    }

    pub fn activation(&self, path: &str) -> Result<Option<Directory>> {
        if path == "lib/dbus-1/system-services" {
            let Some(lib) = at(&self.fd, "lib", libc::O_PATH)? else {
                return Ok(None);
            };
            if metadata(&lib)?.is_symlink() {
                if !matches!(target(&lib, self.owner)?.as_str(), "usr/lib" | "/usr/lib") {
                    return Err(UNVERIFIED);
                }
                // Resolve only the reviewed merged-usr layout, inside this
                // tree. No absolute host path is ever followed here.
                return self.directory("usr/lib/dbus-1/system-services");
            }
        }
        self.directory(path)
    }
}

pub(super) struct Directory {
    fd: File,
    owner: u32,
    pub stamp: Stamp,
}

struct Entries(*mut libc::DIR);
impl Drop for Entries {
    fn drop(&mut self) {
        // SAFETY: fdopendir succeeded, this wrapper is the sole owner.
        unsafe {
            libc::closedir(self.0);
        }
    }
}

impl Directory {
    // entry() already verifies ownership, file type and a single link.
    // Production reads always use owner 0. Keep synthetic trees unprivileged.
    pub fn exact_unit(&self, entry: &Entry) -> bool {
        entry.link.is_none()
            && entry.stamp.mode == 0o100644
            && (self.owner != 0 || entry.stamp.gid == 0)
    }

    /// Consume the directory stream once, retaining the pinned descriptor
    /// for all subsequent child opens. A failed readdir is never EOF.
    pub fn names(&mut self) -> Result<Vec<String>> {
        let fd = self.fd.try_clone().map_err(|_| UNVERIFIED)?;
        // SAFETY: fdopendir takes ownership only on success.
        let ptr = unsafe { libc::fdopendir(fd.as_raw_fd()) };
        if ptr.is_null() {
            return Err(UNVERIFIED);
        }
        let _ = fd.into_raw_fd();
        let stream = Entries(ptr);
        let mut names = Vec::new();
        loop {
            // SAFETY: stream is exclusively owned here. errno is thread
            // local. The borrowed dirent is consumed before the next call.
            let name = unsafe {
                *libc::__errno_location() = 0;
                let entry = libc::readdir(stream.0);
                if entry.is_null() {
                    if *libc::__errno_location() != 0 {
                        return Err(UNVERIFIED);
                    }
                    break;
                }
                CStr::from_ptr((*entry).d_name.as_ptr())
                    .to_str()
                    .map_err(|_| UNVERIFIED)?
            };
            if matches!(name, "." | "..") {
                continue;
            }
            if names.len() >= MAX_ENTRIES {
                return Err(UNVERIFIED);
            }
            names.push(name.to_owned());
        }
        names.sort_unstable();
        if names.windows(2).any(|w| w[0] == w[1]) {
            return Err(CHANGED);
        }
        Ok(names)
    }

    pub fn finish(self) -> Result<()> {
        if trusted_dir(&self.fd, self.owner)? != self.stamp {
            return Err(CHANGED);
        }
        Ok(())
    }

    pub fn entry(&self, name: &str) -> Result<Entry> {
        let fd = at(&self.fd, name, libc::O_PATH)?.ok_or(CHANGED)?;
        let info = metadata(&fd)?;
        // Packages may install one regular file under two names (Fedora's
        // RPMs hard-link identical units, 2026-12-19). Owner and mode belong
        // to the inode; callers that need one name ask Entry::single().
        if info.uid() != self.owner || (info.nlink() != 1 && !info.is_file()) {
            return Err(UNVERIFIED);
        }
        let link = if info.is_symlink() {
            Some(target(&fd, self.owner)?)
        } else if info.is_file() && info.mode() & 0o6022 == 0 {
            None
        } else {
            return Err(UNVERIFIED);
        };
        Ok(Entry {
            stamp: Stamp::from(&info),
            link,
        })
    }

    pub fn read(&self, name: &str, entry: &Entry, limit: u64) -> Result<Vec<u8>> {
        let size = entry.stamp.size;
        if entry.link.is_some() || size == 0 || size > limit {
            return Err(UNVERIFIED);
        }
        let file = at(&self.fd, name, libc::O_RDONLY)?.ok_or(CHANGED)?;
        if Stamp::from(&metadata(&file)?) != entry.stamp {
            return Err(CHANGED);
        }
        let mut bytes = Vec::with_capacity(size as usize + 1);
        (&file)
            .take(size + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| UNVERIFIED)?;
        if bytes.len() as u64 != size
            || Stamp::from(&metadata(&file)?) != entry.stamp
            || self.entry(name)?.stamp != entry.stamp
        {
            return Err(CHANGED);
        }
        Ok(bytes)
    }
}

pub(super) struct Entry {
    pub stamp: Stamp,
    pub link: Option<String>,
}

impl Entry {
    /// Exactly one name: required for everything this stack owns or pins.
    pub fn single(&self) -> bool {
        self.stamp.links == 1
    }
}
