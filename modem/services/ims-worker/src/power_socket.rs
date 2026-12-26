//! The client side of the local power broker's socket, shared by the IMS
//! worker and the MM owner (a22x-modemd), which includes this file by path.
//! Each request is one nonblocking AF_UNIX connection and one write; the
//! reply is read within the budget given by `wake::request`.
#![allow(unsafe_code)]
use a22x_ims_worker::wake::{PowerPort, SubmitError};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::net::UnixStream;

const SECOND: u64 = 1_000_000_000;

/// One request per connection to the local power broker, t2-powerd.
#[derive(Default)]
pub struct Linux(Option<UnixStream>);

const ENDPOINT: &[u8] = b"/run/t2-powerd.sock\0";

fn now() -> io::Result<u64> {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: ts is initialized, writable, and not aliased.
    if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((ts.tv_sec as u64)
        .saturating_mul(SECOND)
        .saturating_add(ts.tv_nsec as u64))
}

fn remaining(until: u64) -> io::Result<u64> {
    until
        .checked_sub(now()?)
        .filter(|n| *n > 0)
        .ok_or_else(|| io::ErrorKind::TimedOut.into())
}

fn ready(socket: &UnixStream, events: libc::c_short, until: u64) -> io::Result<()> {
    let mut fd = libc::pollfd {
        fd: socket.as_raw_fd(),
        events,
        revents: 0,
    };
    let budget = remaining(until)?;
    let timeout = libc::timespec {
        tv_sec: (budget / SECOND) as _,
        tv_nsec: (budget % SECOND) as _,
    };
    // SAFETY: fd and timeout are initialized, no signal mask change,
    // descriptors and local objects remain valid for this single wait.
    let result = unsafe { libc::ppoll(&mut fd, 1, &timeout, std::ptr::null()) };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    if result == 0 {
        return Err(io::ErrorKind::TimedOut.into());
    }
    // A readable final reply may arrive with POLLHUP.
    if fd.revents & events == 0 || fd.revents & libc::POLLNVAL != 0 {
        return Err(io::ErrorKind::BrokenPipe.into());
    }
    remaining(until).map(|_| ())
}

fn connect(until: u64) -> io::Result<UnixStream> {
    let mut address = libc::sockaddr_un {
        sun_family: libc::AF_UNIX as _,
        sun_path: [0; 108],
    };
    for (dst, src) in address.sun_path.iter_mut().zip(ENDPOINT) {
        *dst = *src as _;
    }
    // SAFETY: AF_UNIX stream creation takes no pointer arguments.
    let raw = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
        )
    };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the successful call returned a new, exclusively owned fd.
    let socket = unsafe { UnixStream::from_raw_fd(raw) };
    let length = std::mem::offset_of!(libc::sockaddr_un, sun_path) + ENDPOINT.len();
    // SAFETY: the address is a fully initialized sockaddr_un containing
    // the fixed NUL-terminated pathname, valid for the duration of connect.
    let connected = unsafe {
        libc::connect(
            raw,
            std::ptr::from_ref(&address).cast(),
            length as libc::socklen_t,
        )
    };
    if connected < 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EINPROGRESS) {
            return Err(error);
        }
        ready(&socket, libc::POLLOUT, until)?;
        if let Some(error) = socket.take_error()? {
            return Err(error);
        }
    }
    remaining(until)?;
    Ok(socket)
}

impl Linux {
    /// Whether a broker listens here at all. Other systems have none.
    /// Only the MM owner asks; the worker is started with --wake.
    #[allow(dead_code)]
    pub fn present() -> bool {
        use std::os::unix::fs::FileTypeExt;
        let path = std::str::from_utf8(&ENDPOINT[..ENDPOINT.len() - 1]).unwrap_or("/");
        std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_socket())
    }

    /// Opaque name of one new, timed hold. No identifier is persisted.
    pub fn name() -> Option<u64> {
        let mut bytes = [0u8; 8];
        // SAFETY: the entire fixed-size destination is writable. Never
        // substitute a constant, an identity, or a partial name.
        let n =
            unsafe { libc::getrandom(bytes.as_mut_ptr().cast(), bytes.len(), libc::GRND_NONBLOCK) };
        (n == bytes.len() as isize).then(|| u64::from_ne_bytes(bytes))
    }

    /// Close the connection of the last request.
    pub fn finish(&mut self) {
        self.0 = None;
    }
}

impl PowerPort for Linux {
    fn now_ns(&self) -> u64 {
        // The fallible clock is checked again by receive. A missing final
        // timestamp cannot turn an acknowledgement into a timely receipt.
        now().unwrap_or(u64::MAX)
    }

    fn submit(&mut self, command: &[u8], timeout_ns: u64) -> Result<(), SubmitError> {
        if self.0.is_some() {
            return Err(SubmitError::Unknown);
        }
        let until = now()
            .map_err(|_| SubmitError::Refused)?
            .saturating_add(timeout_ns);
        let mut socket = connect(until).map_err(|_| SubmitError::Refused)?;
        // Exactly one nonblocking write. A short write or any error after
        // submission leaves ownership uncertain until release or expiry.
        if socket.write(command).ok() != Some(command.len()) || remaining(until).is_err() {
            return Err(SubmitError::Unknown);
        }
        self.0 = Some(socket);
        Ok(())
    }

    fn receive(&mut self, bytes: &mut [u8], timeout_ns: u64) -> io::Result<usize> {
        let until = now()?.saturating_add(timeout_ns);
        let socket = self.0.as_mut().ok_or(io::ErrorKind::NotConnected)?;
        ready(socket, libc::POLLIN, until)?;
        socket.read(bytes)
    }
}
