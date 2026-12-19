//! All Linux calls use a live owned socket. No bind, connect, accept,
//! descriptor duplication, flag change, blocking wait or retry loop.
use crate::{Error, Outcome};
use std::fs::File;
use std::io;
use std::mem::{size_of, MaybeUninit};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::fs::MetadataExt;

pub(super) struct Socket {
    file: File,
    identity: (u64, u64),
}

impl Socket {
    pub fn connected(fd: OwnedFd, stream: bool) -> Result<Self, Error> {
        Self::checked(fd, stream, false)
    }

    /// The inbound bridge accepts only the owner's connected local sockets.
    /// Never connect, create, discover, or duplicate an endpoint here.
    pub fn local(fd: OwnedFd, stream: bool) -> Result<Self, Error> {
        Self::checked(fd, stream, true)
    }

    fn checked(fd: OwnedFd, stream: bool, local: bool) -> Result<Self, Error> {
        let file = File::from(fd);
        let stat = file.metadata().map_err(|_| Error::InvalidArgs)?;
        let mut ty: libc::c_int = 0;
        let mut len = size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: ty and len are live writable objects of the option's exact types.
        let rc = unsafe {
            libc::getsockopt(
                file.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_TYPE,
                (&mut ty as *mut libc::c_int).cast(),
                &mut len,
            )
        };
        let expected = if stream {
            libc::SOCK_STREAM
        } else {
            libc::SOCK_DGRAM
        };
        if rc != 0 || len as usize != size_of::<libc::c_int>() || ty != expected {
            return Err(Error::InvalidArgs);
        }
        let mut addr = MaybeUninit::<libc::sockaddr_storage>::uninit();
        len = size_of::<libc::sockaddr_storage>() as libc::socklen_t;
        // SAFETY: the kernel gets an aligned output buffer of length len.
        // No address is read, retained or used to select a different peer.
        if unsafe { libc::getpeername(file.as_raw_fd(), addr.as_mut_ptr().cast(), &mut len) } != 0 {
            return Err(Error::InvalidArgs);
        }
        if local {
            if (len as usize) < size_of::<libc::sa_family_t>() {
                return Err(Error::InvalidArgs);
            }
            // SAFETY: getpeername supplied at least the family field. Do not
            // read the uninitialized tail of an unnamed socket address.
            let family = unsafe { std::ptr::addr_of!((*addr.as_ptr()).ss_family).read() };
            if libc::c_int::from(family) != libc::AF_UNIX {
                return Err(Error::InvalidArgs);
            }
        }
        Ok(Self {
            file,
            identity: (stat.dev(), stat.ino()),
        })
    }

    pub fn same(&self, other: &Self) -> bool {
        self.identity == other.identity
    }
    pub fn id(&self) -> RawFd {
        self.file.as_raw_fd()
    }
    pub fn release(self) -> OwnedFd {
        self.file.into()
    }

    pub fn recv(&self, buffer: &mut [u8], stream: bool) -> Result<Option<usize>, Error> {
        let n = self.receive(buffer, stream)?;
        if stream && n == Some(0) {
            return Err(Error::Aborted);
        }
        Ok(n)
    }

    /// The inbound state machine handles stream EOF separately from an I/O
    /// failure so it can retain the independently owned local link.
    pub fn receive(&self, buffer: &mut [u8], stream: bool) -> Result<Option<usize>, Error> {
        let flags = libc::MSG_DONTWAIT | if stream { 0 } else { libc::MSG_TRUNC };
        // SAFETY: recv can write at most buffer.len() bytes. MSG_TRUNC can
        // report a larger original packet, checked before making a slice.
        let n = unsafe { libc::recv(self.id(), buffer.as_mut_ptr().cast(), buffer.len(), flags) };
        if n < 0 {
            return if io::Error::last_os_error().kind() == io::ErrorKind::WouldBlock {
                Ok(None)
            } else {
                Err(Error::Aborted)
            };
        }
        let n = n as usize;
        if n > buffer.len() {
            return Err(Error::Protocol);
        }
        Ok(Some(n))
    }

    pub fn send_once(&self, bytes: &[u8]) -> Outcome {
        match self.try_send(bytes) {
            Ok(n) if n == bytes.len() => Outcome::Confirmed,
            _ => Outcome::Unknown,
        }
    }

    pub fn try_send(&self, bytes: &[u8]) -> io::Result<usize> {
        // SAFETY: the borrowed input lives through this single call. Avoid
        // std::io::Write helpers that can retry EINTR or complete a short write.
        let n = unsafe {
            libc::send(
                self.id(),
                bytes.as_ptr().cast(),
                bytes.len(),
                libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
            )
        };
        if n < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(n as usize)
        }
    }
}

pub(super) fn ready(ids: &[RawFd]) -> Result<Vec<RawFd>, Error> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut list = ids
        .iter()
        .map(|&fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        })
        .collect::<Vec<_>>();
    // SAFETY: all entries are initialized and the allocation covers nfds.
    // Always use zero, even when called with a nonzero reader budget.
    let rc = unsafe { libc::poll(list.as_mut_ptr(), list.len() as libc::nfds_t, 0) };
    if rc < 0 || list.iter().any(|p| p.revents & libc::POLLNVAL != 0) {
        return Err(Error::Aborted);
    }
    Ok(list
        .into_iter()
        .filter(|p| p.revents != 0)
        .map(|p| p.fd)
        .collect())
}
