// SPDX-License-Identifier: MIT
//! Small Linux boundary. No path is accepted from a record or caller.
use super::{require, Error, Node};
use std::fs::File;
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};

#[derive(Clone, Copy)]
pub(super) struct Owner {
    pub uid: libc::uid_t,
    pub gid: libc::gid_t,
}

impl Owner {
    pub const ROOT: Self = Self { uid: 0, gid: 0 };

    fn check_process(self) -> Result<(), Error> {
        // SAFETY: both calls take no arguments and return the current IDs.
        let (real, effective) = unsafe { (libc::getuid(), libc::geteuid()) };
        self.check_ids(real, effective)
    }

    pub(super) fn check_ids(self, real: libc::uid_t, effective: libc::uid_t) -> Result<(), Error> {
        require(real == self.uid && effective == self.uid)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Identity {
    pub device: libc::dev_t,
    inode: libc::ino_t,
}

pub(super) fn identity(
    stat: &libc::stat,
    owner: Owner,
    directory: bool,
) -> Result<Identity, Error> {
    require(stat.st_uid == owner.uid && stat.st_gid == owner.gid)?;
    let mode = stat.st_mode;
    if directory {
        require(mode & libc::S_IFMT == libc::S_IFDIR && mode & 0o022 == 0)?;
    } else {
        require(
            mode & libc::S_IFMT == libc::S_IFREG && mode & 0o7777 == 0o400 && stat.st_nlink == 1,
        )?;
    }
    Ok(Identity {
        device: stat.st_dev,
        inode: stat.st_ino,
    })
}

fn descriptor(file: &File, required_flags: libc::c_int) -> Result<libc::stat, Error> {
    let fd = file.as_raw_fd();
    let mut stat = MaybeUninit::uninit();
    // SAFETY: the File borrow keeps fd open throughout these non-mutating
    // calls. fstat receives storage of the target's native struct stat size.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        let fd_flags = libc::fcntl(fd, libc::F_GETFD);
        require(
            flags >= 0
                && fd_flags >= 0
                && flags & (libc::O_ACCMODE | libc::O_PATH) == libc::O_RDONLY
                && flags & required_flags == required_flags
                && fd_flags & libc::FD_CLOEXEC != 0,
        )?;
        require(libc::fstat(fd, stat.as_mut_ptr()) == 0)?;
        Ok(stat.assume_init())
    }
}

pub(super) fn directory(root: &File, owner: Owner) -> Result<Identity, Error> {
    owner.check_process()?;
    let stat = descriptor(root, libc::O_NOFOLLOW | libc::O_DIRECTORY)?;
    identity(&stat, owner, true)
}

pub(super) fn record(file: &File, owner: Owner) -> Result<Identity, Error> {
    let stat = descriptor(file, libc::O_NOFOLLOW | libc::O_NONBLOCK)?;
    identity(&stat, owner, false)
}

pub(super) fn entry(root: &File, node: Node, owner: Owner) -> Result<Identity, Error> {
    let mut stat = MaybeUninit::uninit();
    // SAFETY: each node has a fixed, NUL-terminated single-component name.
    // The target struct is read only after a successful no-follow lookup.
    let metadata = unsafe {
        let result = libc::fstatat(
            root.as_raw_fd(),
            node.name().as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        );
        require(result == 0)?;
        stat.assume_init()
    };
    identity(&metadata, owner, false)
}

pub(super) fn open_readonly(root: &File, node: Node) -> Result<File, Error> {
    let flags = libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: the borrowed directory stays open, the fixed name is valid,
    // and there is no creation mode. A successful descriptor is owned once.
    unsafe {
        let fd = libc::openat(root.as_raw_fd(), node.name().as_ptr(), flags);
        require(fd >= 0)?;
        Ok(File::from_raw_fd(fd))
    }
}

pub(super) fn close(file: File) -> Result<(), Error> {
    // SAFETY: into_raw_fd relinquishes ownership exactly once. Linux close
    // must not be retried on an error, as the fd number may have been reused.
    require(unsafe { libc::close(file.into_raw_fd()) } == 0)
}
