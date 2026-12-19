// SPDX-License-Identifier: GPL-2.0-or-later
//! All production paths below / are fixed, single components relative to
//! previously checked directory descriptors. Directory entries are data only.
use crate::{require, Result};
use a22x_mm_launch_native::{FileId, Stamp, DIR_FLAGS};
use std::ffi::{CStr, CString};
use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{FileExt, MetadataExt};

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) struct Owner(pub u32, pub u32);
#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) struct Meta {
    pub stamp: Stamp,
    owner: Owner,
    pub mode: u32,
    pub links: u64,
    pub size: u64,
}

impl Meta {
    pub fn from(file: &File) -> Result<Self> {
        let m = file.metadata().map_err(|_| "snapshot-stat")?;
        let ns = u64::try_from(m.ctime())
            .ok()
            .and_then(|v| v.checked_mul(1_000_000_000))
            .and_then(|v| v.checked_add(u64::try_from(m.ctime_nsec()).ok()?))
            .ok_or("snapshot-time")?;
        require(
            ns != 0 && m.ino() != 0 && m.nlink() != 0,
            "snapshot-invalid-object",
        )?;
        Ok(Self {
            stamp: Stamp {
                id: FileId {
                    dev: m.dev(),
                    ino: m.ino(),
                },
                ctime_ns: ns,
            },
            owner: Owner(m.uid(), m.gid()),
            mode: m.mode(),
            links: m.nlink(),
            size: m.len(),
        })
    }
    fn directory(self, owner: Owner, exact: Option<u32>) -> Result<()> {
        require(
            self.owner == owner
                && self.mode & libc::S_IFMT == libc::S_IFDIR
                && self.mode & 0o7022 == 0
                && exact.is_none_or(|m| self.mode == (libc::S_IFDIR | m)),
            "snapshot-directory",
        )
    }
}

// O_PATH avoids opening a FIFO or device for I/O during the initial lookup.
// For a symbolic link this returns the metadata of the link itself.
fn open(parent: &File, component: &CStr, flags: i32) -> Result<Option<File>> {
    // SAFETY: parent remains owned. The name is NUL terminated. Flags are
    // fixed by this module and never include O_CREAT or O_TMPFILE.
    let fd = unsafe { libc::openat(parent.as_raw_fd(), component.as_ptr(), flags) };
    if fd < 0 {
        if std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT) {
            return Ok(None);
        }
        return Err("snapshot-open");
    }
    // SAFETY: successful openat returns an owned descriptor exactly once.
    Ok(Some(unsafe { File::from_raw_fd(fd) }))
}

fn name(component: &str) -> Result<CString> {
    require(
        !component.is_empty() && !matches!(component, "." | "..") && !component.contains('/'),
        "snapshot-component",
    )?;
    CString::new(component).map_err(|_| "snapshot-component")
}

pub(crate) struct Folder {
    file: File,
    pub meta: Meta,
    owner: Owner,
}
impl Folder {
    pub fn root(file: File, owner: Owner) -> Result<Self> {
        let meta = Meta::from(&file)?;
        meta.directory(owner, None)?;
        Ok(Self { file, meta, owner })
    }
    pub fn named(&self, key: &str) -> Result<Option<Meta>> {
        let flags = libc::O_PATH | libc::O_CLOEXEC | libc::O_NOFOLLOW;
        open(&self.file, &name(key)?, flags)?
            .as_ref()
            .map(Meta::from)
            .transpose()
    }
    pub fn optional(&self, key: &str, mode: Option<u32>) -> Result<Option<Self>> {
        let Some(expected) = self.named(key)? else {
            return Ok(None);
        };
        expected.directory(self.owner, mode)?;
        let file = open(&self.file, &name(key)?, DIR_FLAGS)?.ok_or("snapshot-directory-gone")?;
        let meta = Meta::from(&file)?;
        require(meta == expected, "snapshot-directory-changed")?;
        Ok(Some(Self {
            file,
            meta,
            owner: self.owner,
        }))
    }
    pub fn child(&self, key: &str, mode: Option<u32>) -> Result<Self> {
        self.optional(key, mode)?
            .ok_or("snapshot-directory-missing")
    }
    pub fn recheck(&self, parent: &Self, key: &str, exact: bool) -> Result<()> {
        let held = Meta::from(&self.file)?;
        let named = parent.named(key)?.ok_or("snapshot-directory-gone")?;
        // Parents like /run and /var/lib may acquire unrelated siblings.
        // The selected subtree and journal must also retain exact timestamps.
        require(
            held == named
                && held.stamp.id == self.meta.stamp.id
                && held.mode == self.meta.mode
                && held.owner == self.owner
                && (!exact || held == self.meta),
            "snapshot-directory-changed",
        )
    }
    pub fn unchanged(&self) -> Result<()> {
        require(
            Meta::from(&self.file)? == self.meta,
            "snapshot-directory-changed",
        )
    }
    pub fn read(&self, key: &str, mode: u32, max: usize) -> Result<(File, Meta, Vec<u8>)> {
        let m = self.named(key)?.ok_or("snapshot-file-missing")?;
        require(
            m.mode == (libc::S_IFREG | mode) && m.owner == self.owner && m.links == 1,
            "snapshot-file-mode",
        )?;
        require(m.size > 0 && m.size <= max as u64, "snapshot-file-size")?;
        let flags =
            libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY;
        let file = open(&self.file, &name(key)?, flags)?.ok_or("snapshot-file-gone")?;
        require(Meta::from(&file)? == m, "snapshot-file-changed")?;
        let mut bytes = vec![0; m.size as usize + 1];
        // pread preserves the position of a retained descriptor.
        let n = file.read_at(&mut bytes, 0).map_err(|_| "snapshot-read")?;
        require(
            n == m.size as usize && Meta::from(&file)? == m && self.named(key)? == Some(m),
            "snapshot-file-changed",
        )?;
        bytes.truncate(n);
        Ok((file, m, bytes))
    }
    pub fn list(&self, max: usize) -> Result<Vec<Vec<u8>>> {
        self.unchanged()?;
        let fresh = open(&self.file, c".", DIR_FLAGS)?.ok_or("snapshot-directory-gone")?;
        require(
            Meta::from(&fresh)? == self.meta,
            "snapshot-directory-changed",
        )?;
        let mut names = Vec::new();
        let mut buffer = [0u8; 8192];
        // A bounded scan is required even if a directory is concurrently
        // growing. Only Linux dirent64 records are consumed, never d_type.
        for _ in 0..=max + 3 {
            // SAFETY: exclusive writable buffer, live directory descriptor.
            let count = unsafe {
                libc::syscall(
                    libc::SYS_getdents64,
                    fresh.as_raw_fd(),
                    buffer.as_mut_ptr(),
                    buffer.len(),
                )
            };
            let count = usize::try_from(count).map_err(|_| "snapshot-list")?;
            if count == 0 {
                self.unchanged()?;
                names.sort_unstable();
                require(
                    !names.windows(2).any(|p| p[0] == p[1]),
                    "snapshot-list-duplicate",
                )?;
                return Ok(names);
            }
            let mut rows = buffer.get(..count).ok_or("snapshot-list")?;
            while !rows.is_empty() {
                require(rows.len() >= 20, "snapshot-dirent")?;
                let len = usize::from(u16::from_ne_bytes([rows[16], rows[17]]));
                let tail = rows.get(19..len).ok_or("snapshot-dirent")?;
                let end = tail.iter().position(|&b| b == 0).ok_or("snapshot-dirent")?;
                let key = &tail[..end];
                require(
                    !key.is_empty() && key.len() <= 255 && !key.contains(&b'/'),
                    "snapshot-dirent",
                )?;
                if !matches!(key, b"." | b"..") {
                    require(names.len() < max, "snapshot-too-many-entries")?;
                    names.push(key.to_vec());
                }
                rows = &rows[len..];
            }
        }
        Err("snapshot-unstable-list")
    }
}

pub(crate) fn retained(file: &File, m: Meta) -> Result<()> {
    let fd = file.as_raw_fd();
    // SAFETY: both fcntl commands only query a descriptor borrowed here.
    let (flags, fdflags) = unsafe {
        (
            libc::fcntl(fd, libc::F_GETFL),
            libc::fcntl(fd, libc::F_GETFD),
        )
    };
    require(
        fd > 2
            && Meta::from(file)? == m
            && flags >= 0
            && fdflags == libc::FD_CLOEXEC
            && flags & (libc::O_PATH | libc::O_ACCMODE | libc::O_NOFOLLOW)
                == (libc::O_RDONLY | libc::O_NOFOLLOW),
        "snapshot-retained-elf",
    )
}
