// SPDX-License-Identifier: MIT
//! Only this module crosses the Linux descriptor boundary. File names are
//! fixed leaves or decimal ordinals assembled by the journal.
use super::{Error, Result};
use std::ffi::CStr;
use std::fs::File;
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
use std::os::unix::fs::MetadataExt;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Owner {
    pub uid: u32,
    pub gid: u32,
}

impl Owner {
    pub fn root() -> Result<Self> {
        // SAFETY: the four process identity calls take no pointers.
        let ids = unsafe {
            (
                libc::getuid(),
                libc::geteuid(),
                libc::getgid(),
                libc::getegid(),
            )
        };
        if ids != (0, 0, 0, 0) {
            return Err(Error::Rejected);
        }
        Ok(Self { uid: 0, gid: 0 })
    }

    #[cfg(test)]
    pub fn test() -> Self {
        // SAFETY: no arguments or pointers.
        unsafe {
            Self {
                uid: libc::geteuid(),
                gid: libc::getegid(),
            }
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) struct Stamp {
    pub device: u64,
    pub inode: u64,
    pub mode: u32,
    pub owner: Owner,
    pub links: u64,
    pub size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl Stamp {
    pub fn file(file: &File) -> Result<Self> {
        let m = file.metadata().map_err(|_| Error::Rejected)?;
        Ok(Self {
            device: m.dev(),
            inode: m.ino(),
            mode: m.mode(),
            owner: Owner {
                uid: m.uid(),
                gid: m.gid(),
            },
            links: m.nlink(),
            size: m.size(),
            modified: (m.mtime(), m.mtime_nsec()),
            changed: (m.ctime(), m.ctime_nsec()),
        })
    }

    pub fn check(self, owner: Owner, mode: u32, max: u64) -> Result<()> {
        if self.owner != owner
            || self.mode != libc::S_IFREG | mode
            || self.links != 1
            || self.size > max
        {
            return Err(Error::Rejected);
        }
        Ok(())
    }
}

pub(crate) fn check_flags(file: &File, directory: bool) -> Result<()> {
    let n = file.as_raw_fd();
    // SAFETY: both fcntl commands only query flags on the borrowed file.
    let (flags, fd_flags) =
        unsafe { (libc::fcntl(n, libc::F_GETFL), libc::fcntl(n, libc::F_GETFD)) };
    if flags < 0
        || fd_flags < 0
        || flags & (libc::O_ACCMODE | libc::O_PATH) != libc::O_RDONLY
        || fd_flags & libc::FD_CLOEXEC == 0
        || directory && flags & libc::O_DIRECTORY == 0
    {
        return Err(Error::Rejected);
    }
    Ok(())
}

pub(crate) struct Dir {
    file: File,
    original: Stamp,
}

impl Dir {
    pub fn new(file: File, owner: Owner) -> Result<Self> {
        check_flags(&file, true)?;
        let original = Stamp::file(&file)?;
        if original.mode & libc::S_IFMT != libc::S_IFDIR
            || original.owner != owner
            || !matches!(original.mode & 0o7777, 0o700 | 0o750 | 0o755)
            || original.links == 0
        {
            return Err(Error::Rejected);
        }
        Ok(Self { file, original })
    }

    pub fn owner(&self) -> Owner {
        self.original.owner
    }

    pub fn verify(&self) -> Result<()> {
        let now = Stamp::file(&self.file)?;
        if now.device != self.original.device
            || now.inode != self.original.inode
            || now.mode != self.original.mode
            || now.owner != self.original.owner
            || now.links == 0
        {
            return Err(Error::Stale);
        }
        Ok(())
    }

    #[allow(clippy::useless_conversion)] // Linux nlink_t is u32 on arm64, u64 on x86_64.
    pub fn entry(&self, name: &CStr) -> Result<Option<Stamp>> {
        self.verify()?;
        let mut st = MaybeUninit::<libc::stat>::uninit();
        // SAFETY: file and nul-terminated leaf name stay alive. fstatat fills st on success.
        let result = unsafe {
            libc::fstatat(
                self.file.as_raw_fd(),
                name.as_ptr(),
                st.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if result != 0 {
            return if io::Error::last_os_error().kind() == io::ErrorKind::NotFound {
                Ok(None)
            } else {
                Err(Error::Rejected)
            };
        }
        // SAFETY: successful fstatat initialized the result above.
        let st = unsafe { st.assume_init() };
        Ok(Some(Stamp {
            device: st.st_dev,
            inode: st.st_ino,
            mode: st.st_mode,
            owner: Owner {
                uid: st.st_uid,
                gid: st.st_gid,
            },
            links: u64::from(st.st_nlink),
            size: st.st_size.try_into().map_err(|_| Error::Rejected)?,
            modified: (st.st_mtime, st.st_mtime_nsec),
            changed: (st.st_ctime, st.st_ctime_nsec),
        }))
    }

    pub fn read(&self, name: &CStr, expected: Stamp) -> Result<File> {
        self.verify()?;
        let file = self
            .open(name, libc::O_RDONLY)
            .map_err(|_| Error::Rejected)?;
        if Stamp::file(&file)? != expected {
            return Err(Error::Stale);
        }
        Ok(file)
    }

    /// A missing name is already the wanted state.
    pub fn remove(&self, name: &CStr) -> io::Result<()> {
        // SAFETY: the descriptor and nul-terminated leaf name are both borrowed.
        if unsafe { libc::unlinkat(self.file.as_raw_fd(), name.as_ptr(), 0) } == 0 {
            return Ok(());
        }
        match io::Error::last_os_error() {
            e if e.kind() == io::ErrorKind::NotFound => Ok(()),
            e => Err(e),
        }
    }

    pub fn create(&self, name: &CStr) -> io::Result<File> {
        self.open(name, libc::O_WRONLY | libc::O_EXCL | libc::O_CREAT)
    }

    fn open(&self, name: &CStr, flags: i32) -> io::Result<File> {
        let flags = flags | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK;
        // SAFETY: the descriptor and nul-terminated leaf name are both borrowed.
        // The explicit mode is consumed only when creating a marker.
        let n = unsafe { libc::openat(self.file.as_raw_fd(), name.as_ptr(), flags, 0o600u32) };
        if n == -1 {
            Err(io::Error::last_os_error())
        } else {
            // SAFETY: openat returned a new and exclusively owned descriptor.
            Ok(unsafe { File::from_raw_fd(n) })
        }
    }

    pub fn sync(&self) -> Result<()> {
        self.file.sync_all().map_err(|_| Error::Rejected)?;
        self.verify()
    }
}

pub(crate) fn close(file: File) -> Result<()> {
    // SAFETY: ownership of the descriptor was transferred. Never retry close.
    if unsafe { libc::close(file.into_raw_fd()) } == 0 {
        Ok(())
    } else {
        Err(Error::Rejected)
    }
}
