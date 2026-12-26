// SPDX-License-Identifier: GPL-2.0-or-later
//! The end of the modem service: who has connected, whole lines, and the
//! sockets which go along with one.
use crate::link::LONGEST;
use std::{
    fs,
    io::{self, ErrorKind},
    mem::{size_of, size_of_val, zeroed},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::{
            ffi::OsStrExt,
            fs::{FileTypeExt, PermissionsExt},
        },
    },
    path::Path,
};

pub struct Listener(OwnedFd);

/// One connected process.
pub struct Link(OwnedFd);

fn check(result: libc::c_int) -> io::Result<()> {
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The user of the other end, as the kernel knows it.
fn user(link: &OwnedFd) -> io::Result<u32> {
    // SAFETY: all zero is a valid ucred, and size names its room.
    unsafe {
        let mut who: libc::ucred = zeroed();
        let mut size = size_of::<libc::ucred>() as libc::socklen_t;
        check(libc::getsockopt(
            link.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut who).cast(),
            &mut size,
        ))?;
        Ok(who.uid)
    }
}

impl Listener {
    /// Everybody may connect, and accept() says who it was.
    pub fn open(path: &Path) -> io::Result<Self> {
        match fs::symlink_metadata(path) {
            // Of an earlier run of the service. Nothing else is removed.
            Ok(m) if m.file_type().is_socket() => fs::remove_file(path)?,
            Ok(_) => return Err(ErrorKind::AlreadyExists.into()),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let name = path.as_os_str().as_bytes();
        // SAFETY: all zero is a valid address.
        let mut address: libc::sockaddr_un = unsafe { zeroed() };
        if name.is_empty() || name.len() >= address.sun_path.len() {
            return Err(ErrorKind::InvalidInput.into());
        }
        address.sun_family = libc::AF_UNIX as _;
        for (to, from) in address.sun_path.iter_mut().zip(name) {
            *to = *from as _;
        }
        let kind = libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK;
        // SAFETY: plain calls, the new descriptor is ours, and the address
        // lives through bind.
        let listener = unsafe {
            let fd = libc::socket(libc::AF_UNIX, kind, 0);
            check(fd)?;
            let fd = OwnedFd::from_raw_fd(fd);
            let size = size_of::<libc::sockaddr_un>() as libc::socklen_t;
            check(libc::bind(
                fd.as_raw_fd(),
                (&raw const address).cast(),
                size,
            ))?;
            check(libc::listen(fd.as_raw_fd(), 2))?;
            fd
        };
        fs::set_permissions(path, fs::Permissions::from_mode(0o666))?;
        Ok(Self(listener))
    }

    pub fn fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }

    /// The next one and its user.
    pub fn accept(&self) -> Option<(Link, u32)> {
        let kind = libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK;
        // SAFETY: a plain call, and the result is ours.
        let link = unsafe {
            let (address, size) = (std::ptr::null_mut(), std::ptr::null_mut());
            let fd = libc::accept4(self.fd(), address, size, kind);
            (fd >= 0).then(|| OwnedFd::from_raw_fd(fd))?
        };
        let user = user(&link).ok()?;
        Some((Link(link), user))
    }
}

impl Link {
    pub fn fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }

    /// None: nothing has come. An end or anything but text is an error.
    pub fn receive(&self) -> io::Result<Option<String>> {
        let mut line = vec![0; LONGEST];
        loop {
            // SAFETY: the buffer has this size.
            let size = unsafe {
                let to = line.as_mut_ptr().cast();
                libc::recv(self.fd(), to, LONGEST, libc::MSG_DONTWAIT)
            };
            if size > 0 {
                line.truncate(size as usize);
                let text = String::from_utf8(line);
                return text.map(Some).map_err(|_| ErrorKind::InvalidData.into());
            }
            if size == 0 {
                return Err(ErrorKind::UnexpectedEof.into());
            }
            let error = io::Error::last_os_error();
            match error.kind() {
                ErrorKind::Interrupted => {}
                ErrorKind::WouldBlock => return Ok(None),
                _ => return Err(error),
            }
        }
    }

    /// One line and at most two descriptors, whole or not at all.
    pub fn send(&self, text: &str, fds: &[RawFd]) -> io::Result<()> {
        if fds.len() > 2 {
            return Err(ErrorKind::InvalidInput.into());
        }
        let mut part = libc::iovec {
            iov_base: text.as_ptr().cast_mut().cast(),
            iov_len: text.len(),
        };
        let mut control = [0u64; 8];
        let bytes = size_of_val(fds);
        // SAFETY: control is aligned and has room for two descriptors, and
        // everything lives through sendmsg, which only reads it.
        let sent = unsafe {
            let mut message: libc::msghdr = zeroed();
            message.msg_iov = &mut part;
            message.msg_iovlen = 1;
            if !fds.is_empty() {
                message.msg_control = control.as_mut_ptr().cast();
                message.msg_controllen = libc::CMSG_SPACE(bytes as u32) as _;
                let head = libc::CMSG_FIRSTHDR(&message);
                (*head).cmsg_level = libc::SOL_SOCKET;
                (*head).cmsg_type = libc::SCM_RIGHTS;
                (*head).cmsg_len = libc::CMSG_LEN(bytes as u32) as _;
                let to = libc::CMSG_DATA(head);
                std::ptr::copy_nonoverlapping(fds.as_ptr().cast::<u8>(), to, bytes);
            }
            let flags = libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT;
            libc::sendmsg(self.fd(), &message, flags)
        };
        if sent < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}
