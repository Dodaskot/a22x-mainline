// SPDX-License-Identifier: GPL-2.0-or-later
use crate::{check, Error, Result};
use a22x_platform_native::Root;
use std::ffi::CStr;
use std::fs::{File, Metadata};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::MetadataExt;

const DIR: i32 = libc::O_PATH | libc::O_DIRECTORY;
const MAX_SIZE: usize = 11;
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Attempts,
    Charging,
}
impl Kind {
    fn name(self) -> &'static CStr {
        match self {
            Self::Attempts => c"attempts",
            Self::Charging => c"charging-mode-starts",
        }
    }
}
fn at(parent: &File, name: &CStr, flags: i32) -> Result<Option<File>> {
    // SAFETY: parent is held, name is a fixed basename with a terminating NUL.
    // No creation, truncation or following links. Each result is owned once.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK,
        )
    };
    if fd < 0 {
        return if io::Error::last_os_error().kind() == io::ErrorKind::NotFound {
            Ok(None)
        } else {
            Err(Error::Unknown)
        };
    }
    // SAFETY: fd is a newly opened, nonnegative descriptor.
    Ok(Some(unsafe { File::from_raw_fd(fd) }))
}
fn stat(file: &File) -> Result<Metadata> {
    file.metadata().map_err(|_| Error::Unknown)
}

pub(super) struct Directory {
    var: File,
    lib: File,
    store: File,
    uid: u32,
    gid: u32,
}
impl Directory {
    pub fn open(root: &Root) -> Result<Self> {
        let open = |path| root.open_dir(path).map_err(|_| Error::Unknown);
        Self::held(
            open("var")?,
            open("var/lib")?,
            open("var/lib/a22x-modem")?,
            0,
            0,
        )
    }
    pub(super) fn held(var: File, lib: File, store: File, uid: u32, gid: u32) -> Result<Self> {
        let dir = Self {
            var,
            lib,
            store,
            uid,
            gid,
        };
        dir.current()?;
        Ok(dir)
    }
    fn id(&self, dir: &File) -> Result<(u64, u64)> {
        let m = stat(dir)?;
        check(m.is_dir() && m.uid() == self.uid && m.mode() & 0o7022 == 0)?;
        Ok((m.dev(), m.ino()))
    }
    fn current(&self) -> Result<()> {
        self.id(&self.var)?;
        let lib = at(&self.var, c"lib", DIR)?.ok_or(Error::CountChanged)?;
        check(self.id(&lib)? == self.id(&self.lib)?)?;
        let store = at(&lib, c"a22x-modem", DIR)?.ok_or(Error::CountChanged)?;
        check(self.id(&store)? == self.id(&self.store)?)
    }
    fn stamp(&self, f: &File, kind: Kind) -> Result<Stamp> {
        let m = stat(f)?;
        check(
            m.is_file()
                && m.uid() == self.uid
                && m.gid() == self.gid
                && m.nlink() == 1
                && matches!(m.mode() & 0o7777, 0o600 | 0o644),
        )?;
        let max = match kind {
            Kind::Attempts => 2,
            Kind::Charging => MAX_SIZE as u64,
        };
        if m.len() == 0 || m.len() > max {
            return Err(Error::Count);
        }
        Ok(Stamp {
            dev: m.dev(),
            ino: m.ino(),
            mode: m.mode(),
            size: m.len() as usize,
            ctime: (m.ctime(), m.ctime_nsec()),
            mtime: (m.mtime(), m.mtime_nsec()),
        })
    }
    pub fn named(&self, kind: Kind) -> Result<Option<Stamp>> {
        self.current()?;
        at(&self.store, kind.name(), libc::O_PATH)?
            .map(|f| self.stamp(&f, kind))
            .transpose()
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Stamp {
    dev: u64,
    ino: u64,
    mode: u32,
    size: usize,
    ctime: (i64, i64),
    mtime: (i64, i64),
}

pub(super) struct FileCounter {
    file: File,
    kind: Kind,
    stamp: Stamp,
    pub value: Vec<u8>,
}
impl FileCounter {
    pub fn lock(directory: &Directory, kind: Kind) -> Result<Option<Self>> {
        let Some(stamp) = directory.named(kind)? else {
            return Ok(None);
        };
        let file = at(&directory.store, kind.name(), libc::O_RDWR)?.ok_or(Error::CountChanged)?;
        check(directory.stamp(&file, kind)? == stamp)?;
        // SAFETY: flock borrows the locked file description until close.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            return Err(Error::Unknown);
        }
        let mut locked = Self {
            file,
            kind,
            stamp,
            value: Vec::new(),
        };
        locked.value = locked.read(directory)?;
        Ok(Some(locked))
    }
    fn unchanged(&self, directory: &Directory) -> Result<()> {
        check(
            directory.stamp(&self.file, self.kind)? == self.stamp
                && directory.named(self.kind)? == Some(self.stamp),
        )
    }
    fn read(&self, directory: &Directory) -> Result<Vec<u8>> {
        self.unchanged(directory)?;
        let mut data = [0u8; MAX_SIZE + 1];
        // SAFETY: data is writable for exactly data.len() bytes. Offset zero
        // is fixed. A short read or EINTR is an unverified observation.
        let n = unsafe {
            libc::pread(
                self.file.as_raw_fd(),
                data.as_mut_ptr().cast(),
                data.len(),
                0,
            )
        };
        check(n == self.stamp.size as isize)?;
        self.unchanged(directory)?;
        Ok(data[..self.stamp.size].to_vec())
    }
    pub fn current(&self, directory: &Directory) -> Result<Vec<u8>> {
        let data = self.read(directory)?;
        check(data == self.value)?;
        Ok(data)
    }
    // Only the recorded length, mtime and ctime may change after a syscall.
    // The full expected bytes and current name are checked before moving on.
    fn readback(&mut self, directory: &Directory, expected: &[u8]) -> Result<()> {
        let next = directory.stamp(&self.file, self.kind)?;
        check(
            (next.dev, next.ino, next.mode, next.size)
                == (
                    self.stamp.dev,
                    self.stamp.ino,
                    self.stamp.mode,
                    expected.len(),
                ),
        )?;
        self.stamp = next;
        check(self.read(directory)? == expected)?;
        self.value = expected.to_vec();
        Ok(())
    }
    pub fn replace(
        &mut self,
        directory: &Directory,
        data: &[u8],
        io: &mut crate::Changes,
    ) -> Result<()> {
        let mut expected = self.current(directory)?;
        check(!data.is_empty() && data.len() <= expected.len())?;
        expected[..data.len()].copy_from_slice(data);
        io.apply(self.kind, &self.file, Op::Put(data))?;
        self.readback(directory, &expected)?;
        if self.kind == Kind::Charging && data.len() < expected.len() {
            // The one permitted shrink removes leftover decimal places.
            // No second write, file recreation or truncation of attempts.
            io.apply(self.kind, &self.file, Op::Shorten(data.len()))?;
            self.readback(directory, data)?;
        }
        Ok(())
    }
    pub fn persist(&self, directory: &Directory, io: &mut crate::Changes) -> Result<()> {
        self.current(directory)?;
        io.apply(self.kind, &self.file, Op::Persist)?;
        self.current(directory)?;
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(super) enum Op<'a> {
    Put(&'a [u8]),
    Shorten(usize),
    Persist,
}
pub(super) fn apply(file: &File, op: Op<'_>) -> Result<()> {
    let fd = file.as_raw_fd();
    // SAFETY: fd is valid throughout the call. The fixed, bounded slice
    // remains live and the only truncate length is at most two bytes.
    // Each action is one syscall. No libc result, including EINTR, is retried.
    let ok = unsafe {
        match op {
            Op::Put(b) => libc::pwrite(fd, b.as_ptr().cast(), b.len(), 0) == b.len() as isize,
            Op::Shorten(n) => libc::ftruncate(fd, n as libc::off_t) == 0,
            Op::Persist => libc::fsync(fd) == 0,
        }
    };
    ok.then_some(()).ok_or(Error::Unknown)
}

#[cfg(not(test))]
#[derive(Default)]
pub(super) struct Changes {}
#[cfg(not(test))]
impl Changes {
    pub fn apply(&mut self, _: Kind, file: &File, op: Op<'_>) -> Result<()> {
        apply(file, op)
    }
    pub fn global(&mut self) -> Result<()> {
        // SAFETY: Linux sync has no arguments and returns no status. Both
        // file-level fsync results have already been checked.
        unsafe { libc::sync() };
        Ok(())
    }
}

fn os(rc: libc::c_int) -> Result<()> {
    if rc == 0 {
        Ok(())
    } else {
        Err(Error::Unknown)
    }
}

pub(super) fn prepare(root: &Root) -> Result<bool> {
    let lib = root.open_dir("var/lib").map_err(|_| Error::Unknown)?;
    prepare_in(&lib, 0)
}

/// `lib` is the held `var/lib`; `uid` the owner the store must have.
pub(super) fn prepare_in(lib: &File, uid: u32) -> Result<bool> {
    // SAFETY: lib is held; the name is a fixed basename with a terminating NUL.
    let rc = unsafe { libc::mkdirat(lib.as_raw_fd(), c"a22x-modem".as_ptr(), 0o700) };
    if rc != 0 && io::Error::last_os_error().kind() != io::ErrorKind::AlreadyExists {
        return Err(Error::Unknown);
    }
    let store =
        at(lib, c"a22x-modem", libc::O_RDONLY | libc::O_DIRECTORY)?.ok_or(Error::Unknown)?;
    let meta = stat(&store)?;
    check(meta.is_dir() && meta.uid() == uid && meta.mode() & 0o7022 == 0)?;
    if at(&store, Kind::Attempts.name(), libc::O_PATH)?.is_some() {
        return Ok(false);
    }
    // SAFETY: store is a held directory; O_TMPFILE makes a nameless file in it.
    let fd = unsafe {
        libc::openat(
            store.as_raw_fd(),
            c".".as_ptr(),
            libc::O_TMPFILE | libc::O_WRONLY | libc::O_CLOEXEC,
            0o644 as libc::c_uint,
        )
    };
    if fd < 0 {
        return Err(Error::Unknown);
    }
    // SAFETY: fd is a newly opened, nonnegative descriptor.
    let file = unsafe { File::from_raw_fd(fd) };
    // SAFETY: the buffer is two readable bytes; fchmod and fsync take the fd.
    unsafe {
        check(libc::write(file.as_raw_fd(), c"0\n".as_ptr().cast(), 2) == 2)?;
        os(libc::fchmod(file.as_raw_fd(), 0o644))?;
        os(libc::fsync(file.as_raw_fd()))?;
    }
    // SAFETY: AT_EMPTY_PATH links the open nameless file; an existing name
    // (another starter was quicker) fails with EEXIST and leaves it alone.
    let rc = unsafe {
        libc::linkat(
            file.as_raw_fd(),
            c"".as_ptr(),
            store.as_raw_fd(),
            Kind::Attempts.name().as_ptr(),
            libc::AT_EMPTY_PATH,
        )
    };
    if rc != 0 {
        return if io::Error::last_os_error().kind() == io::ErrorKind::AlreadyExists {
            Ok(false)
        } else {
            Err(Error::Unknown)
        };
    }
    // SAFETY: store is a held directory opened for reading.
    os(unsafe { libc::fsync(store.as_raw_fd()) })?;
    Ok(true)
}
