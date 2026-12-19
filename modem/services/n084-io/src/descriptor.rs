// SPDX-License-Identifier: GPL-2.0-or-later
//! Never resolve paths here. MM vouches for endpoint provenance and policy.
use crate::Error;
use std::fs::File;
use std::io::{self, Seek};
use std::os::fd::{AsRawFd, IntoRawFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::sync::Mutex;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Identity(u64, u64);

/// Require a fresh regular descriptor, or a nonblocking pipe. A pipe must
/// never block the dispatcher when no complete snapshot or space is available.
pub(super) fn check(file: &mut File, writing: bool) -> Result<Identity, Error> {
    let meta = file.metadata().map_err(|_| Error::Aborted)?;
    // SAFETY: F_GETFL takes only a valid borrowed fd and returns scalar flags.
    let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
    if flags < 0
        || flags & libc::O_PATH != 0
        || (writing && (flags & libc::O_ACCMODE == libc::O_RDONLY || flags & libc::O_APPEND != 0))
        || (!writing && flags & libc::O_ACCMODE == libc::O_WRONLY)
    {
        return Err(Error::InvalidArgs);
    }
    if meta.is_file() {
        if writing && meta.nlink() != 1 {
            return Err(Error::Stale);
        }
        // seq_file and ordinary fixtures start at offset zero. Some nodes
        // implement no seek operation at all and require a fresh fd from MM.
        match file.stream_position() {
            Ok(0) => {}
            Err(e) if e.raw_os_error() == Some(libc::ESPIPE) => {}
            _ => return Err(Error::Stale),
        }
    } else if !meta.file_type().is_fifo() || flags & libc::O_NONBLOCK == 0 {
        return Err(Error::InvalidArgs);
    }
    Ok(Identity(meta.dev(), meta.ino()))
}

// Linux flock is per open file description, so a dup of the same fd could
// otherwise acquire the lock twice in one process. Also catch two different
// owner files presented for the same command node.
static ACTIVE: Mutex<Vec<Identity>> = Mutex::new(Vec::new());

#[derive(Clone, Copy)]
enum Node {
    Inbox,
    Home,
    Apn,
    Secondary,
}

pub(super) struct Lease {
    lock: File,
    owner: Identity,
    command: Identity,
    command_owner: (u32, u32),
    regular: bool,
    targets: [Option<Identity>; 4],
}

impl Lease {
    pub fn new(lock: File, command: &mut File) -> Result<Self, Error> {
        let meta = lock.metadata().map_err(|_| Error::Aborted)?;
        let owner = Identity(meta.dev(), meta.ino());
        let target = command.metadata().map_err(|_| Error::Aborted)?;
        let command = check(command, true)?;
        if !meta.is_file() || meta.nlink() != 1 || owner == command {
            return Err(Error::InvalidArgs);
        }
        let mut active = ACTIVE.lock().map_err(|_| Error::Aborted)?;
        if active.contains(&owner) || active.contains(&command) {
            return Err(Error::InProgress);
        }
        lock.try_lock().map_err(|error| match error {
            std::fs::TryLockError::WouldBlock => Error::InProgress,
            std::fs::TryLockError::Error(_) => Error::Aborted,
        })?;
        active.extend([owner, command]);
        Ok(Self {
            lock,
            owner,
            command,
            command_owner: (target.uid(), target.gid()),
            regular: target.is_file(),
            targets: [None; 4],
        })
    }

    pub fn ack_target(&mut self, ack: &mut File) -> Result<(), Error> {
        self.pin(Node::Inbox, check(ack, true)?)
    }

    pub fn home_target(&mut self, home: &mut File) -> Result<(), Error> {
        self.profile_fd(home, true)?;
        self.pin(Node::Home, check(home, true)?)
    }

    pub fn secondary_target(&mut self, file: &mut File) -> Result<(), Error> {
        // Same owner, device and 0200 request mode as HOME. This node
        // requires a regular file even for an isolated replay.
        if !self.regular || self.profile_fd(file, true)? & libc::O_NOFOLLOW == 0 {
            return Err(Error::InvalidArgs);
        }
        self.pin(Node::Secondary, check(file, true)?)
    }

    pub fn apn_target(&mut self, file: &mut File, writing: bool) -> Result<(), Error> {
        let target = check(file, writing)?;
        let meta = file.metadata().map_err(|_| Error::Aborted)?;
        // SAFETY: F_GETFL and F_GETFD inspect the borrowed descriptor.
        let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
        let fd_flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFD) };
        let access = if writing {
            libc::O_WRONLY
        } else {
            libc::O_RDONLY
        };
        if flags < 0
            || flags & (libc::O_ACCMODE | libc::O_APPEND | libc::O_NONBLOCK)
                != access | libc::O_NONBLOCK
            || fd_flags < 0
            || fd_flags & libc::FD_CLOEXEC == 0
            || !meta.is_file()
            || meta.dev() != self.command.0
            || (meta.uid(), meta.gid()) != self.command_owner
            || meta.nlink() != 1
            || meta.mode() & 0o7777 != 0o600
        {
            return Err(Error::InvalidArgs);
        }
        self.pin(Node::Apn, target)
    }

    // MM resolves the fixed path and verifies the owner. Match the metadata
    // of its original calls descriptor. Private replay fixtures use 0600
    // nonblocking FIFOs for both writers, with no service path available.
    fn profile_fd(&self, file: &File, request: bool) -> Result<libc::c_int, Error> {
        let meta = file.metadata().map_err(|_| Error::Aborted)?;
        // SAFETY: Both getters read scalar flags on the live borrowed fd.
        let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
        let fd_flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFD) };
        let mode = if request && meta.is_file() {
            0o200
        } else {
            0o600
        };
        if flags < 0
            || flags & libc::O_ACCMODE != libc::O_WRONLY
            || (request && flags & libc::O_NONBLOCK == 0)
            || fd_flags < 0
            || fd_flags & libc::FD_CLOEXEC == 0
            || meta.dev() != self.command.0
            || meta.is_file() != self.regular
            || (meta.uid(), meta.gid()) != self.command_owner
            || meta.mode() & 0o7777 != mode
        {
            return Err(Error::InvalidArgs);
        }
        Ok(flags)
    }

    fn pin(&mut self, node: Node, target: Identity) -> Result<(), Error> {
        let index = node as usize;
        if self.lock.metadata().map_err(|_| Error::Aborted)?.nlink() != 1
            || self.owner == target
            || self.command == target
            || self.targets[index].is_some_and(|prior| prior != target)
            || self
                .targets
                .iter()
                .enumerate()
                .any(|(i, prior)| i != index && *prior == Some(target))
        {
            return Err(Error::Stale);
        }
        if self.targets[index].is_none() {
            let mut active = ACTIVE.lock().map_err(|_| Error::Aborted)?;
            if active.contains(&target) {
                return Err(Error::InProgress);
            }
            active.push(target);
            self.targets[index] = Some(target);
        }
        Ok(())
    }

    pub fn validate(&self, command: &mut File, profile: bool) -> Result<(), Error> {
        if self.lock.metadata().map_err(|_| Error::Aborted)?.nlink() != 1
            || check(command, true)? != self.command
        {
            return Err(Error::Stale);
        }
        if profile {
            self.profile_fd(command, false)?;
        }
        Ok(())
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Ok(mut active) = ACTIVE.lock() {
            let _ = self.lock.unlock();
            active.retain(|&id| {
                id != self.owner && id != self.command && !self.targets.contains(&Some(id))
            });
        }
    }
}

// File::drop discards close errors. A late failure must keep the original
// attempt behind the same barrier as a short or interrupted write.
pub(super) fn close_once(file: File) -> io::Result<()> {
    // SAFETY: consume the owned fd exactly once. Linux can already have
    // recycled the number on error, so never retry close, even on EINTR.
    if unsafe { libc::close(file.into_raw_fd()) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn write_and_close(
    file: File,
    bytes: &[u8],
    close: impl FnOnce(File) -> io::Result<()>,
) -> io::Result<usize> {
    // SAFETY: both borrows live through this single call. Save errno before
    // closing, including when the write failed. Never complete a short write.
    let n = unsafe { libc::write(file.as_raw_fd(), bytes.as_ptr().cast(), bytes.len()) };
    let written = usize::try_from(n).map_err(|_| io::Error::last_os_error());
    close(file)?;
    written
}

pub(super) fn write_once(file: File, bytes: &[u8]) -> io::Result<usize> {
    write_and_close(file, bytes, close_once)
}

pub(super) fn write_keep(file: &File, bytes: &[u8]) -> io::Result<usize> {
    // SAFETY: both borrows live through this single call; never retry or close here.
    let n = unsafe { libc::write(file.as_raw_fd(), bytes.as_ptr().cast(), bytes.len()) };
    usize::try_from(n).map_err(|_| io::Error::last_os_error())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        support::{Files, ONE, TWO},
        Command, Delivery, Frame, Io, Outcome,
    };

    #[test]
    fn late_close_error_keeps_a_fully_written_transaction_uncertain() {
        for (owner, other, command, expected, errno) in [
            (
                TWO,
                ONE,
                Command::VoiceAnswer,
                b"answer1".as_slice(),
                libc::EIO,
            ),
            (ONE, TWO, Command::SmsLookup, b"raw 040a02", libc::EINTR),
            (TWO, ONE, Command::VoiceList, b"raw1 020602", libc::EBUSY),
        ] {
            let files = Files::new();
            let mut io = Io::new(files.file("owner"), files.file("calls")).unwrap();
            io.bind(owner).unwrap();
            io.bind(other).unwrap();
            let frame = Frame::encode(owner.slot, command).unwrap();
            let mut fd = io.first.take().unwrap();
            io.lease.validate(&mut fd, false).unwrap();
            let mut closes = 0;
            let outcome = io.dispatch(owner, 1, 10, frame.bytes(), |bytes| {
                write_and_close(fd, bytes, |fd| {
                    closes += 1;
                    close_once(fd)?;
                    // Report a late failure after the fixture saw every byte.
                    Err(io::Error::from_raw_os_error(errno))
                })
            });
            assert_eq!(files.bytes("calls"), expected);
            assert_eq!((closes, outcome), (1, Delivery::Unknown));
            assert_eq!(io.uncertain(), Some((owner, 1)));
            assert_eq!(
                io.submit_on(other, 2, 11, 12, files.file("calls"), Command::VoiceList),
                Err(Error::InProgress)
            );
            assert_eq!(
                io.reconcile(owner, 1, Outcome::Unknown),
                Err(Error::InProgress)
            );
            io.reconcile(owner, 1, Outcome::Confirmed).unwrap();
            assert_eq!(
                io.submit_on(owner, 1, 11, 12, files.file("calls"), Command::VoiceList),
                Err(Error::Stale)
            );
            assert_eq!(files.bytes("calls"), expected);
        }
    }

    #[test]
    fn failed_write_is_closed_once_without_overwriting_its_error() {
        let files = Files::new();
        let _created = files.file("calls");
        let read_only = File::open(files.0.join("calls")).unwrap();
        let mut closes = 0;
        let frame = Frame::encode(ONE.slot, Command::VoiceList).unwrap();
        let result = write_and_close(read_only, frame.bytes(), |fd| {
            closes += 1;
            close_once(fd)
        });
        assert_eq!(closes, 1);
        assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EBADF));
        assert!(files.bytes("calls").is_empty());
    }
}
