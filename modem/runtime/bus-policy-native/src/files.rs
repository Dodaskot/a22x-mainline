// SPDX-License-Identifier: GPL-2.0-or-later
//! Descriptor-relative access. Never follow links; rule files and their
//! directories must be root's and writable by nobody else.
use a22x_admission_native::{Digest, Result, sha256};
use std::ffi::{CStr, CString};
use std::fs::{File, Metadata, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

const FLAGS: i32 = libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
const DIRECTORY: i32 = libc::O_RDONLY | libc::O_DIRECTORY;
const LIMIT: u64 = 32 * 1024;

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Stamp(u64, u64, u64, i64, i64);

fn stamp(m: &Metadata) -> Stamp {
    Stamp(m.dev(), m.ino(), m.len(), m.ctime(), m.ctime_nsec())
}

fn io(_: std::io::Error) -> &'static str {
    "policy-io"
}

fn at(parent: &File, name: &str, flags: i32) -> Result<Option<File>> {
    if matches!(name, "" | "." | "..") || name.contains('/') {
        return Err("policy-component");
    }
    let name = CString::new(name).map_err(|_| "policy-component")?;
    // SAFETY: parent is held across openat, name is NUL-terminated, and no
    // caller supplies creation flags. The result is a fresh descriptor.
    let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), FLAGS | flags) };
    if fd < 0 {
        return match std::io::Error::last_os_error().kind() {
            ErrorKind::NotFound => Ok(None),
            _ => Err("policy-open"),
        };
    }
    // SAFETY: the successful call transferred ownership exactly once.
    Ok(Some(unsafe { File::from_raw_fd(fd) }))
}

pub(crate) struct Dir {
    fd: File,
    uid: u32,
}

impl Dir {
    pub fn root(root: &Path, uid: u32) -> Result<Self> {
        let fd = OpenOptions::new()
            .read(true)
            .custom_flags(FLAGS | DIRECTORY)
            .open(root)
            .map_err(io)?;
        let this = Self { fd, uid };
        this.verify()?;
        Ok(this)
    }

    pub fn verify(&self) -> Result<Stamp> {
        let m = self.fd.metadata().map_err(io)?;
        // Any group: distributions differ. Nobody else may write.
        if !m.is_dir() || m.uid() != self.uid || m.mode() & 0o022 != 0 {
            return Err("policy-directory");
        }
        Ok(stamp(&m))
    }

    pub fn dir(&self, path: &str) -> Result<Self> {
        let mut current = Self {
            fd: self.fd.try_clone().map_err(io)?,
            ..*self
        };
        for part in path.split('/') {
            current.fd = at(&current.fd, part, DIRECTORY)?.ok_or("policy-no-directory")?;
            current.verify()?;
        }
        Ok(current)
    }

    /// The directory if it exists (it is then checked like any other).
    pub fn dir_if(&self, path: &str) -> Result<Option<Self>> {
        let mut current = Self {
            fd: self.fd.try_clone().map_err(io)?,
            ..*self
        };
        for part in path.split('/') {
            match at(&current.fd, part, DIRECTORY)? {
                Some(fd) => current.fd = fd,
                None => return Ok(None),
            }
            current.verify()?;
        }
        Ok(Some(current))
    }

    pub fn has(&self, name: &str) -> Result<bool> {
        Ok(at(&self.fd, name, libc::O_PATH)?.is_some())
    }

    /// The text of a rule file and the digest of its bytes.
    pub fn text(&self, name: &str) -> Result<(String, Digest)> {
        let (bytes, _) = self.bytes(name)?;
        let digest = sha256(bytes.clone());
        Ok((String::from_utf8(bytes).map_err(|_| "policy-text")?, digest))
    }

    fn file_stamp(&self, fd: &File) -> Result<Stamp> {
        let m = fd.metadata().map_err(io)?;
        if !m.is_file()
            || m.uid() != self.uid
            || m.mode() & 0o7022 != 0
            || !(1..=LIMIT).contains(&m.len())
        {
            return Err("policy-file");
        }
        Ok(stamp(&m))
    }

    fn bytes(&self, name: &str) -> Result<(Vec<u8>, Stamp)> {
        let open = |flags| at(&self.fd, name, flags)?.ok_or("policy-missing");
        let entry = open(libc::O_PATH)?;
        let before = self.file_stamp(&entry)?;
        let file = open(libc::O_RDONLY)?;
        if self.file_stamp(&file)? != before {
            return Err("policy-changed");
        }
        let mut bytes = Vec::with_capacity(before.2 as usize + 1);
        (&file)
            .take(before.2 + 1)
            .read_to_end(&mut bytes)
            .map_err(io)?;
        if bytes.len() as u64 != before.2
            || self.file_stamp(&file)? != before
            || self.file_stamp(&open(libc::O_PATH)?)? != before
        {
            return Err("policy-changed");
        }
        Ok((bytes, before))
    }

    /// Every entry name, sorted bytewise. The fd must be fresh; no procfs
    /// paths or d_type hints are used.
    pub fn names(&self) -> Result<Vec<String>> {
        let mut list = Vec::new();
        let stream = Stream::new(&self.fd)?;
        loop {
            // SAFETY: this thread owns stream until the next iteration.
            // A null return means EOF only when errno is zero.
            let name = unsafe {
                *libc::__errno_location() = 0;
                let entry = libc::readdir64(stream.0);
                if entry.is_null() {
                    if *libc::__errno_location() != 0 {
                        return Err("policy-enumerate");
                    }
                    break;
                }
                CStr::from_ptr((*entry).d_name.as_ptr()).to_bytes().to_vec()
            };
            if name == b"." || name == b".." {
                continue;
            }
            list.push(String::from_utf8(name).map_err(|_| "policy-name")?);
        }
        list.sort_unstable();
        Ok(list)
    }
}

struct Stream(*mut libc::DIR);
impl Stream {
    fn new(fd: &File) -> Result<Self> {
        let input = fd.try_clone().map_err(io)?.into_raw_fd();
        // SAFETY: the stream takes ownership of the duplicate on success.
        let ptr = unsafe { libc::fdopendir(input) };
        if ptr.is_null() {
            // SAFETY: fdopendir failed without consuming input.
            drop(unsafe { File::from_raw_fd(input) });
            Err("policy-enumerate")
        } else {
            Ok(Self(ptr))
        }
    }
}
impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: the unique stream pointer was returned by fdopendir.
        unsafe {
            libc::closedir(self.0);
        }
    }
}
