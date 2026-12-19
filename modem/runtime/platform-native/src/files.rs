// SPDX-License-Identifier: GPL-2.0-or-later
use crate::{Result, need};
use std::ffi::CString;
use std::fs::{File, Metadata};
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::MetadataExt;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Identity {
    device: u64,
    inode: u64,
    size: u64,
    ctime: (i64, i64),
    mode: u32,
}

impl From<&Metadata> for Identity {
    fn from(m: &Metadata) -> Self {
        Self {
            device: m.dev(),
            inode: m.ino(),
            size: m.len(),
            ctime: (m.ctime(), m.ctime_nsec()),
            mode: m.mode(),
        }
    }
}

pub struct Root {
    dir: File,
    uid: u32,
}

fn trusted(meta: &Metadata, uid: u32, dir: bool) -> Result<()> {
    need(
        meta.uid() == uid
            && meta.mode() & 0o7022 == 0
            && if dir {
                meta.is_dir()
            } else {
                meta.is_file() && meta.nlink() == 1
            },
        "untrusted-platform-path",
    )
}

fn at(parent: &File, name: &str, uid: u32, dir: bool) -> Result<File> {
    need(
        !matches!(name, "" | "." | "..") && !name.contains('/'),
        "platform-component",
    )?;
    let value = CString::new(name).map_err(|_| "platform-component")?;
    let flags = libc::O_RDONLY
        | libc::O_CLOEXEC
        | libc::O_NOFOLLOW
        | libc::O_NONBLOCK
        | if dir { libc::O_DIRECTORY } else { 0 };
    // SAFETY: parent and the NUL-terminated name outlive openat. No mode or
    // file creation flag. A successful descriptor has one owning File.
    let fd = unsafe { libc::openat(parent.as_raw_fd(), value.as_ptr(), flags) };
    need(fd >= 0, "missing-platform-path")?;
    // SAFETY: checked, newly allocated descriptor, transferred exactly once.
    let f = unsafe { File::from_raw_fd(fd) };
    trusted(&f.metadata().map_err(|_| "platform-stat")?, uid, dir)?;
    Ok(f)
}

impl Root {
    pub fn system() -> Result<Self> {
        Self::new(File::open("/").map_err(|_| "platform-root")?, 0)
    }

    pub(crate) fn new(dir: File, uid: u32) -> Result<Self> {
        trusted(&dir.metadata().map_err(|_| "platform-root")?, uid, true)?;
        Ok(Self { dir, uid })
    }

    pub fn open(&self, path: &str) -> Result<File> {
        self.walk(path, false)
    }

    /// Keep a descriptor for an already checked directory. All components,
    /// including the last one, are opened without following symbolic links.
    pub fn open_dir(&self, path: &str) -> Result<File> {
        self.walk(path, true)
    }

    fn walk(&self, path: &str, directory: bool) -> Result<File> {
        let mut current = self.dir.try_clone().map_err(|_| "platform-root")?;
        let mut parts = path.split('/').peekable();
        while let Some(p) = parts.next() {
            current = at(&current, p, self.uid, directory || parts.peek().is_some())?;
        }
        Ok(current)
    }

    pub fn checked(&self, path: &str, mode: u32, cap: usize) -> Result<(File, Vec<u8>, Identity)> {
        let mut file = self.open(path)?;
        let before = file.metadata().map_err(|_| "platform-stat")?;
        let id = Identity::from(&before);
        need(
            before.mode() & 0o7777 == mode && before.len() <= cap as u64,
            "platform-size-mode",
        )?;
        let mut data = Vec::with_capacity(before.len() as usize);
        Read::by_ref(&mut file)
            .take(cap as u64 + 1)
            .read_to_end(&mut data)
            .map_err(|_| "platform-read")?;
        let held = file.metadata().map_err(|_| "platform-stat")?;
        let named = self.open(path)?.metadata().map_err(|_| "platform-stat")?;
        need(
            data.len() as u64 == before.len()
                && id == Identity::from(&held)
                && id == Identity::from(&named),
            "platform-source-changed",
        )?;
        Ok((file, data, id))
    }
}
