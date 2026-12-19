//! Linux event hints on a pinned private spool directory. Published names
//! are never extracted from inotify bytes. Only inbox-io can admit a file.
use crate::{Error, Result};
use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd};
use std::os::unix::fs::OpenOptionsExt;

pub(crate) struct Watch {
    events: File,
    _directory: File,
}

impl Watch {
    pub fn new(root: &File) -> Result<Self> {
        let path = format!("/proc/self/fd/{}/inbox", root.as_raw_fd());
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .map_err(|_| Error::Protocol)?;
        let pinned = CString::new(format!("/proc/self/fd/{}", directory.as_raw_fd()))
            .map_err(|_| Error::Protocol)?;
        // SAFETY: this call has no pointer arguments. A successful descriptor
        // is unique and is transferred once to a File before the next syscall.
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            return Err(Error::Unsupported);
        }
        // SAFETY: fd was just returned to this caller and has no other owner.
        let events = unsafe { File::from_raw_fd(fd) };
        let mask = libc::IN_ONLYDIR
            | libc::IN_CREATE
            | libc::IN_MOVED_TO
            | libc::IN_CLOSE_WRITE
            | libc::IN_ATTRIB
            | libc::IN_MOVED_FROM
            | libc::IN_DELETE
            | libc::IN_MOVE_SELF
            | libc::IN_DELETE_SELF;
        // SAFETY: both descriptors and the NUL-terminated, constant-prefix
        // path remain live for the complete synchronous call.
        if unsafe { libc::inotify_add_watch(events.as_raw_fd(), pinned.as_ptr(), mask) } < 0 {
            return Err(Error::Protocol);
        }
        Ok(Self {
            events,
            _directory: directory,
        })
    }

    pub fn fd(&self) -> BorrowedFd<'_> {
        self.events.as_fd()
    }

    /// One bounded nonblocking read per MM tick. Overflow requests a full
    /// identity scan. Losing the watched directory invalidates the spool.
    pub fn changed(&mut self) -> Result<bool> {
        let mut bytes = [0u8; 8192];
        let count = match self.events.read(&mut bytes) {
            Ok(0) => return Err(Error::Aborted),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
            Err(_) => return Err(Error::Aborted),
        };
        let mut input = &bytes[..count];
        while !input.is_empty() {
            let (head, rest) = input.split_at_checked(16).ok_or(Error::Protocol)?;
            let mask = u32::from_ne_bytes(head[4..8].try_into().unwrap());
            if mask
                & (libc::IN_MOVE_SELF | libc::IN_DELETE_SELF | libc::IN_UNMOUNT | libc::IN_IGNORED)
                != 0
            {
                return Err(Error::Stale);
            }
            let size = u32::from_ne_bytes(head[12..16].try_into().unwrap()) as usize;
            input = rest.get(size..).ok_or(Error::Protocol)?;
        }
        Ok(true)
    }
}
