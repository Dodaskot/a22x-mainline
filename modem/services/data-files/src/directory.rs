//! Fixed, single-component names relative to owner-supplied directories.
//! Probe inert handles before opening any stream. Pin the device and inode.
use crate::Error;
use std::ffi::CStr;
use std::fs::{File, Metadata};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::MetadataExt;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Node {
    State,
    Lane,
    Alias,
    Choice,
    NewChoice,
    Dns64,
    DataOff,
    RadioOff,
}

impl Node {
    fn name(self) -> &'static CStr {
        match self {
            Self::State => c"state",
            Self::Lane => c"data_lane",
            Self::Alias => c"ifalias",
            Self::Choice => c"data-sim",
            Self::NewChoice => c"data-sim.new",
            Self::Dns64 => c"dns64",
            Self::DataOff => c"a22x-data-off",
            Self::RadioOff => c"a22x-radio-off",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Identity(u64, u64);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Stamp {
    pub id: Identity,
    length: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl From<&Metadata> for Stamp {
    fn from(m: &Metadata) -> Self {
        Self {
            id: Identity(m.dev(), m.ino()),
            length: m.len(),
            modified: (m.mtime(), m.mtime_nsec()),
            changed: (m.ctime(), m.ctime_nsec()),
        }
    }
}

pub(super) struct Directory {
    root: File,
    uid: u32,
    id: Identity,
}

fn stat(file: &File) -> Result<Metadata, Error> {
    file.metadata().map_err(|_| Error::Io)
}

impl Directory {
    pub fn new(root: File) -> Result<Self, Error> {
        // SAFETY: geteuid has no arguments.
        let uid = unsafe { libc::geteuid() };
        // SAFETY: the owner-supplied descriptor is live throughout the call.
        let flags = unsafe { libc::fcntl(root.as_raw_fd(), libc::F_GETFL) };
        // SAFETY: F_GETFD only inspects the supplied live descriptor.
        let fd_flags = unsafe { libc::fcntl(root.as_raw_fd(), libc::F_GETFD) };
        if flags < 0
            || flags & (libc::O_PATH | libc::O_ACCMODE) != libc::O_RDONLY
            || fd_flags < 0
            || fd_flags & libc::FD_CLOEXEC == 0
        {
            return Err(Error::Root);
        }
        let id = Stamp::from(&stat(&root)?).id;
        let dir = Self { root, uid, id };
        dir.verify()?;
        Ok(dir)
    }

    pub fn verify(&self) -> Result<(), Error> {
        let m = stat(&self.root)?;
        if !m.is_dir()
            || m.uid() != self.uid
            || m.mode() & 0o022 != 0
            || m.nlink() == 0
            || Stamp::from(&m).id != self.id
        {
            return Err(Error::Root);
        }
        Ok(())
    }

    fn open(&self, node: Node, flags: i32) -> io::Result<File> {
        let flags = flags | libc::O_CLOEXEC | libc::O_NONBLOCK | libc::O_NOFOLLOW;
        // SAFETY: name is a static, terminated component. root is alive.
        // The extra mode argument applies only when creating the staging file.
        let fd = unsafe {
            libc::openat(
                self.root.as_raw_fd(),
                node.name().as_ptr(),
                flags,
                0o644 as libc::mode_t,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: openat returned a new descriptor owned by this scope.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    fn validate(&self, file: &File) -> Result<Stamp, Error> {
        let m = stat(file)?;
        if !m.is_file()
            || m.dev() != self.id.0
            || m.uid() != self.uid
            || m.nlink() != 1
            || m.mode() & 0o7133 != 0
        {
            return Err(Error::Node);
        }
        Ok(Stamp::from(&m))
    }

    /// O_PATH does not open a FIFO or touch device data. Only ENOENT on
    /// the final exact component is a genuine missing setting.
    pub fn probe(&self, node: Node) -> Result<Option<Stamp>, Error> {
        self.verify()?;
        match self.open(node, libc::O_PATH) {
            Ok(f) => self.validate(&f).map(Some),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(Error::Io),
        }
    }

    fn checked(&self, node: Node, stamp: Stamp, flags: i32) -> Result<File, Error> {
        if self.probe(node)? != Some(stamp) {
            return Err(Error::Changed);
        }
        let file = self.open(node, flags).map_err(|_| Error::Io)?;
        if self.validate(&file)? != stamp || self.probe(node)? != Some(stamp) {
            return Err(Error::Changed);
        }
        Ok(file)
    }

    pub fn read(&self, node: Node, stamp: Stamp, dst: &mut [u8]) -> Result<usize, Error> {
        let mut file = self.checked(node, stamp, libc::O_RDONLY)?;
        let mut n = 0;
        loop {
            let count = if n == dst.len() {
                file.read(&mut [0])
            } else {
                file.read(&mut dst[n..])
            }
            .map_err(|_| Error::Io)?;
            if count == 0 {
                break;
            }
            if n == dst.len() {
                return Err(Error::TooLarge);
            }
            n += count;
        }
        if self.validate(&file)? != stamp || self.probe(node)? != Some(stamp) {
            return Err(Error::Changed);
        }
        // debugfs files report zero and sysfs advertises a full page.
        // Files carrying operator preferences must match their exact size.
        if matches!(node, Node::Choice | Node::NewChoice | Node::Dns64) && stamp.length != n as u64
        {
            return Err(Error::Changed);
        }
        Ok(n)
    }

    pub fn lane_writer(&self, stamp: Stamp) -> Result<File, Error> {
        self.checked(Node::Lane, stamp, libc::O_WRONLY)
    }

    pub fn create_choice(&self) -> Result<File, Error> {
        self.verify()?;
        let file = self
            .open(
                Node::NewChoice,
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
            )
            .map_err(|_| Error::Io)?;
        self.validate(&file)?;
        Ok(file)
    }

    pub fn publish(&self, file: &File, old: Option<Stamp>, bytes: &[u8]) -> Result<(), Error> {
        file.sync_all().map_err(|_| Error::Io)?;
        let staged = self.validate(file)?;
        let mut check = [0; 2];
        if self.read(Node::NewChoice, staged, &mut check)? != bytes.len()
            || check != bytes
            || self.probe(Node::Choice)? != old
            || self.probe(Node::NewChoice)? != Some(staged)
        {
            return Err(Error::Changed);
        }
        // Only the MM owner can write this directory during a transaction.
        // Linux has no rename that conditionally compares a destination inode.
        let flags = if old.is_none() {
            libc::RENAME_NOREPLACE
        } else {
            0
        };
        let fd = self.root.as_raw_fd();
        // SAFETY: both names are fixed C strings and fd is kept open.
        let ret = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                fd,
                Node::NewChoice.name().as_ptr(),
                fd,
                Node::Choice.name().as_ptr(),
                flags,
            ) as libc::c_int
        };
        if ret != 0 {
            return Err(Error::Io);
        }
        self.root.sync_all().map_err(|_| Error::Io)?;
        let installed = self.probe(Node::Choice)?.ok_or(Error::Changed)?;
        if installed.id != staged.id
            || self.validate(file)? != installed
            || self.read(Node::Choice, installed, &mut check)? != bytes.len()
            || check != bytes
            || self.probe(Node::NewChoice)?.is_some()
        {
            return Err(Error::Changed);
        }
        Ok(())
    }
}

/// Exactly one write, including the interrupted or partial case.
pub(super) fn write_once(file: &File, data: &[u8]) -> Result<(), Error> {
    // SAFETY: file is live and data belongs to this call for its full length.
    let n = unsafe { libc::write(file.as_raw_fd(), data.as_ptr().cast(), data.len()) };
    if n == data.len() as isize {
        Ok(())
    } else {
        Err(Error::Io)
    }
}
