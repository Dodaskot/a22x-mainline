//! Linux descriptor-relative operations on two fixed D18 marker names.
//! No path provided by the caller is ever resolved here.

use crate::Error;
use std::ffi::CStr;
use std::fs::{File, Metadata};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::MetadataExt;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Marker {
    Data,
    Flight,
}

impl Marker {
    fn name(self) -> &'static CStr {
        match self {
            Self::Data => c"a22x-data-off",
            Self::Flight => c"a22x-radio-off",
        }
    }

    pub(super) fn other(self) -> Self {
        match self {
            Self::Data => Self::Flight,
            Self::Flight => Self::Data,
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) struct Stamp {
    dev: u64,
    ino: u64,
    changed: (i64, i64),
    modified: (i64, i64),
}

impl From<&Metadata> for Stamp {
    fn from(file: &Metadata) -> Self {
        Self {
            dev: file.dev(),
            ino: file.ino(),
            changed: (file.ctime(), file.ctime_nsec()),
            modified: (file.mtime(), file.mtime_nsec()),
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) struct Pair {
    parent: Stamp,
    data: Option<Stamp>,
    flight: Option<Stamp>,
}

impl Pair {
    pub(super) fn get(self, marker: Marker) -> Option<Stamp> {
        match marker {
            Marker::Data => self.data,
            Marker::Flight => self.flight,
        }
    }
}

pub(super) struct Directory {
    root: File,
    uid: u32,
    dev: u64,
    access: Access,
}

/// The service receives the already pinned run directory from MM admission.
/// Only that variant accepts legacy read-only-for-others D18 markers.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Access {
    Private,
    Runtime,
}

impl Access {
    fn parent(self, mode: u32, gid: u32) -> bool {
        match self {
            Self::Private => mode == 0o700,
            Self::Runtime => mode == 0o755 && gid == 0,
        }
    }

    fn marker(self, mode: u32, gid: u32, existing: bool) -> bool {
        match self {
            Self::Private => mode == 0o600,
            Self::Runtime => gid == 0 && (mode == 0o600 || existing && mode == 0o644),
        }
    }
}

fn stat(file: &File) -> Result<Metadata, Error> {
    file.metadata().map_err(|_| Error::Io)
}

impl Directory {
    pub(super) fn open(root: File, access: Access) -> Result<Self, Error> {
        // SAFETY: geteuid has no parameters and returns the effective UID.
        let uid = unsafe { libc::geteuid() };
        let dev = stat(&root)?.dev();
        // SAFETY: getegid has no parameters. A new marker must already
        // have the admitted group at creation, with no later chmod/chown.
        if access == Access::Runtime && (uid != 0 || unsafe { libc::getegid() } != 0) {
            return Err(Error::Root);
        }
        let directory = Self {
            root,
            uid,
            dev,
            access,
        };
        directory.parent()?;
        // SAFETY: F_GETFL takes only the root descriptor and a command.
        let flags = unsafe { libc::fcntl(directory.root.as_raw_fd(), libc::F_GETFL) };
        if flags < 0 || flags & libc::O_PATH != 0 {
            return Err(Error::Root);
        }
        Ok(directory)
    }

    pub(super) fn data_only(&self) -> bool {
        self.access == Access::Runtime
    }

    fn parent(&self) -> Result<Stamp, Error> {
        let node = stat(&self.root)?;
        if !node.is_dir()
            || !self.access.parent(node.mode() & 0o7777, node.gid())
            || node.uid() != self.uid
            || node.nlink() == 0
            || node.dev() != self.dev
        {
            return Err(Error::Root);
        }
        Ok(Stamp::from(&node))
    }

    fn open_at(&self, marker: Marker, flags: i32) -> io::Result<File> {
        let flags = flags | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
        // SAFETY: root remains open for this call. The name is a static,
        // NUL-terminated single component. Mode is supplied even without O_CREAT.
        let fd = unsafe {
            libc::openat(
                self.root.as_raw_fd(),
                marker.name().as_ptr(),
                flags,
                0o600 as libc::mode_t,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a successful openat returns a fresh descriptor owned by us.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    fn validate(&self, file: &File, existing: bool) -> Result<Stamp, Error> {
        let node = stat(file)?;
        if !node.is_file()
            || !self
                .access
                .marker(node.mode() & 0o7777, node.gid(), existing)
            || node.uid() != self.uid
            || node.nlink() != 1
            || node.len() != 0
            || node.dev() != self.dev
        {
            return Err(Error::Marker);
        }
        Ok(Stamp::from(&node))
    }

    fn probe(&self, marker: Marker) -> Result<Option<Stamp>, Error> {
        // O_PATH also keeps a special file inert until we reject its type.
        match self.open_at(marker, libc::O_PATH) {
            Ok(file) => self.validate(&file, true).map(Some),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(Error::Io),
        }
    }

    pub(super) fn read(&self) -> Result<Pair, Error> {
        let parent = self.parent()?;
        let data = self.probe(Marker::Data)?;
        let flight = self.probe(Marker::Flight)?;
        if data != self.probe(Marker::Data)?
            || flight != self.probe(Marker::Flight)?
            || parent != self.parent()?
        {
            return Err(Error::Changed);
        }
        Ok(Pair {
            parent,
            data,
            flight,
        })
    }

    /// Pin the exact inode before removal. A failed preflight has not
    /// changed anything. The MM owner must serialize all directory writers.
    pub(super) fn removal_target(&self, marker: Marker, before: Pair) -> Result<File, Error> {
        let file = self
            .open_at(marker, libc::O_PATH)
            .map_err(|_| Error::Changed)?;
        if Some(self.validate(&file, true)?) != before.get(marker)
            || self.parent()? != before.parent
        {
            return Err(Error::Changed);
        }
        Ok(file)
    }

    /// All failures from this point on have an uncertain outcome. Never
    /// retry, roll back or remove a name while reporting such a failure.
    pub(super) fn commit(
        &self,
        marker: Marker,
        before: Pair,
        remove: Option<File>,
        created: &mut Option<Stamp>,
        sync_parent: impl FnOnce(&File) -> io::Result<()>,
    ) -> Result<Pair, Error> {
        let expected = if let Some(target) = remove {
            // SAFETY: the valid directory fd is held by self and the static
            // single component cannot traverse the directory hierarchy.
            let rc = unsafe { libc::unlinkat(self.root.as_raw_fd(), marker.name().as_ptr(), 0) };
            if rc != 0 || stat(&target)?.nlink() != 0 {
                return Err(Error::Changed);
            }
            None
        } else {
            let file = self
                .open_at(marker, libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY)
                .map_err(|_| Error::Io)?;
            let stamp = self.validate(&file, false)?;
            *created = Some(stamp);
            file.sync_all().map_err(|_| Error::Io)?;
            Some(stamp)
        };
        sync_parent(&self.root).map_err(|_| Error::Io)?;
        let after = self.read()?;
        if after.get(marker) != expected || after.get(marker.other()) != before.get(marker.other())
        {
            return Err(Error::Changed);
        }
        Ok(after)
    }
}

#[cfg(test)]
mod tests {
    use super::Access::{Private, Runtime};

    #[test]
    fn private_and_runtime_modes_have_separate_contracts() {
        for mode in 0..=0o7777 {
            assert_eq!(Private.parent(mode, 7), mode == 0o700);
            assert_eq!(Private.marker(mode, 7, true), mode == 0o600);
            assert_eq!(Runtime.parent(mode, 0), mode == 0o755);
            assert!(!Runtime.parent(mode, 7));
            assert_eq!(Runtime.marker(mode, 0, true), matches!(mode, 0o600 | 0o644));
            assert_eq!(Runtime.marker(mode, 0, false), mode == 0o600);
            assert!(!Runtime.marker(mode, 7, true));
        }
    }
}
