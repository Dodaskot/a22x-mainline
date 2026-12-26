// SPDX-License-Identifier: GPL-2.0-or-later
use crate::plan::{Command, Tool};
use crate::{Error, Exit, Port, Sample, Session};
use std::ffi::CStr;
use std::fs::{File, Metadata};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{FileExt, FileTypeExt, MetadataExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command as Process, Stdio};

/// MM verifies provenance and role before transfer. All descriptors need
/// CLOEXEC. Only the null descriptor is opened read-write.
pub struct Config {
    /// The already resolved shared interface directory.
    pub iface: File,
    /// Its IPv6 addr_gen_mode readback.
    pub addr_gen_mode: File,
    /// Trusted ELF descriptors, including multicall binaries.
    pub iptables: File,
    pub ip6tables: File,
    /// A silent /dev/null descriptor for all three standard streams.
    pub null: File,
}

fn io_error(_: io::Error) -> Error {
    Error::Aborted
}

fn descriptor(file: &File, access: i32) -> Result<Metadata, Error> {
    let fd = file.as_raw_fd();
    // SAFETY: fcntl only reads flags on this live borrowed descriptor.
    let (flags, kind) = unsafe {
        (
            libc::fcntl(fd, libc::F_GETFL),
            libc::fcntl(fd, libc::F_GETFD),
        )
    };
    if fd < 3
        || flags < 0
        || kind < 0
        || flags & libc::O_PATH != 0
        || flags & libc::O_ACCMODE != access
        || kind & libc::FD_CLOEXEC == 0
    {
        return Err(Error::InvalidArgs);
    }
    let md = file.metadata().map_err(io_error)?;
    if md.nlink() == 0 {
        return Err(Error::Stale);
    }
    Ok(md)
}

fn trusted(file: &File, directory: bool) -> Result<Metadata, Error> {
    let md = descriptor(file, libc::O_RDONLY)?;
    // SAFETY: geteuid has no arguments.
    let uid = unsafe { libc::geteuid() };
    if (md.uid() != 0 && md.uid() != uid)
        || md.mode() & 0o6022 != 0
        || (directory && !md.is_dir())
        || (!directory && !md.is_file())
    {
        return Err(Error::InvalidArgs);
    }
    Ok(md)
}

type Stamp = (u64, u64, u64, i64, i64);

fn stamp(file: &File) -> Result<Stamp, Error> {
    let md = trusted(file, false)?;
    if md.mode() & 0o100 == 0 {
        return Err(Error::InvalidArgs);
    }
    Ok((md.dev(), md.ino(), md.len(), md.ctime(), md.ctime_nsec()))
}

struct Program {
    file: File,
    identity: Stamp,
    name: &'static str,
}

impl Program {
    fn open(file: File, name: &'static str) -> Result<Self, Error> {
        let identity = stamp(&file)?;
        let mut prefix = [0; 4];
        file.read_exact_at(&mut prefix, 0).map_err(io_error)?;
        if prefix != *b"\x7fELF" {
            return Err(Error::InvalidArgs);
        }
        Ok(Self {
            file,
            identity,
            name,
        })
    }

    fn launch(&self, null: &File, command: Command) -> Result<Child, Error> {
        if stamp(&self.file)? != self.identity {
            return Err(Error::Stale);
        }
        let silent = || null.try_clone().map(Stdio::from).map_err(io_error);
        Process::new(format!("/proc/self/fd/{}", self.file.as_raw_fd()))
            .env_clear()
            .arg0(self.name)
            .args(command.args)
            .stdin(silent()?)
            .stdout(silent()?)
            .stderr(silent()?)
            .spawn()
            .map_err(io_error)
    }
}

/// Read exactly one bounded, terminated ASCII kernel record from offset zero.
/// A short prefix or embedded second record never counts as a valid sample.
fn line<'a>(file: &File, buf: &'a mut [u8]) -> Result<&'a str, Error> {
    trusted(file, false)?;
    let len = file.read_at(buf, 0).map_err(io_error)?;
    if len == buf.len() || len == 0 || buf[len - 1] != b'\n' {
        return Err(Error::Protocol);
    }
    let value = &buf[..len - 1];
    if !value.iter().all(|b| b.is_ascii_graphic() || *b == b' ') {
        return Err(Error::Protocol);
    }
    std::str::from_utf8(value).map_err(|_| Error::Protocol)
}

struct Interface {
    dir: File,
    mode: File,
}

impl Interface {
    /// Write addr_gen_mode through the verified readback descriptor itself:
    /// reopened write-only by its own descriptor, never by a path name, and
    /// only while it is still the same kernel file.
    fn set_mode(&self, value: &[u8]) -> Result<(), Error> {
        use std::io::Write;
        let before = trusted(&self.mode, false)?;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_CLOEXEC)
            .open(format!("/proc/self/fd/{}", self.mode.as_raw_fd()))
            .map_err(io_error)?;
        let after = file.metadata().map_err(io_error)?;
        if (after.dev(), after.ino()) != (before.dev(), before.ino()) {
            return Err(Error::Stale);
        }
        file.write_all(value).map_err(io_error)
    }

    fn field(&self, name: &'static CStr) -> Result<File, Error> {
        let dir = trusted(&self.dir, true)?;
        // SAFETY: name is a fixed single component. The directory is borrowed
        // through openat. No symlink traversal, file creation or write access.
        let fd = unsafe {
            libc::openat(
                self.dir.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(Error::Stale);
        }
        // SAFETY: openat just returned a new descriptor owned by this scope.
        let file = unsafe { File::from_raw_fd(fd) };
        if file.metadata().map_err(io_error)?.dev() != dir.dev() {
            return Err(Error::Stale);
        }
        Ok(file)
    }

    fn index(&self) -> Result<u32, Error> {
        let mut buf = [0; 16];
        let value = line(&self.field(c"ifindex")?, &mut buf)?;
        if value.starts_with('0') || !value.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Error::Protocol);
        }
        value
            .parse()
            .ok()
            .filter(|n| *n <= i32::MAX as u32)
            .ok_or(Error::Protocol)
    }

    fn sample(&self) -> Result<Sample, Error> {
        let index = self.index()?;
        let mut buf = [0; 512];
        let alias = line(&self.field(c"ifalias")?, &mut buf)?;
        let session = Session::parse(alias)?;
        let mut tail = alias.split_ascii_whitespace().skip(2);
        let fast_shape = tail.next().is_some_and(|s| s.starts_with("v4="))
            && tail.next().is_some_and(|s| s.starts_with("dns4="))
            && tail.next().is_none();
        let none = match line(&self.mode, &mut [0; 8])? {
            "1" => true,
            "0" | "2" | "3" => false,
            _ => return Err(Error::Protocol),
        };
        if self.index()? != index {
            return Err(Error::Stale);
        }
        Ok(Sample {
            index,
            session,
            fast_shape,
            none,
        })
    }
}

pub(super) struct Files {
    iface: Interface,
    v4: Program,
    v6: Program,
    null: File,
    child: Option<Child>,
    /// The exit code of a step done in this process (addr_gen_mode).
    done: Option<i32>,
    stopped: bool,
}

impl Files {
    pub fn open(config: Config) -> Result<Self, Error> {
        trusted(&config.iface, true)?;
        trusted(&config.addr_gen_mode, false)?;
        let md = descriptor(&config.null, libc::O_RDWR)?;
        if !md.file_type().is_char_device() || md.rdev() != libc::makedev(1, 3) {
            return Err(Error::InvalidArgs);
        }
        Ok(Self {
            iface: Interface {
                dir: config.iface,
                mode: config.addr_gen_mode,
            },
            v4: Program::open(config.iptables, "iptables")?,
            v6: Program::open(config.ip6tables, "ip6tables")?,
            null: config.null,
            child: None,
            done: None,
            stopped: false,
        })
    }
}

impl Port for Files {
    fn sample(&self) -> Result<Sample, Error> {
        self.iface.sample()
    }

    fn start(&mut self, command: Command) -> Result<(), Error> {
        if self.child.is_some() || self.done.is_some() {
            return Err(Error::InProgress);
        }
        let program = match command.tool {
            Tool::Mode => {
                // As the `ip` call it replaces, a failure is only reported:
                // the kernel's readback decides.
                let [_, value] = command.args else {
                    return Err(Error::InvalidArgs);
                };
                let mut line = value.as_bytes().to_vec();
                line.push(b'\n');
                self.done = Some(if self.iface.set_mode(&line).is_ok() { 0 } else { 1 });
                self.stopped = false;
                return Ok(());
            }
            Tool::V4 => &self.v4,
            Tool::V6 => &self.v6,
        };
        self.child = Some(program.launch(&self.null, command)?);
        self.stopped = false;
        Ok(())
    }

    fn ready_inline(&self) -> bool {
        self.child.is_none() && self.done.is_some()
    }

    fn ready_probe(&mut self) -> bool {
        // Child caches a completed exit for the ordinary status() call.
        // Leave the handle in place, including after any nonzero exit.
        self.child
            .as_mut()
            .is_some_and(|child| matches!(child.try_wait(), Ok(Some(exit)) if exit.success()))
    }

    fn status(&mut self) -> Result<Exit, Error> {
        if let Some(code) = self.done.take() {
            return Ok(Exit::Code(code));
        }
        let child = self.child.as_mut().ok_or(Error::WrongState)?;
        let exit = match child.try_wait() {
            Ok(Some(status)) => status.code().map_or(Exit::Lost, Exit::Code),
            Ok(None) => return Ok(Exit::Running),
            // Never signal a PID when the reaper no longer owns it.
            Err(e) if e.raw_os_error() == Some(libc::ECHILD) => Exit::Lost,
            Err(_) => return Err(Error::Aborted),
        };
        self.child = None;
        Ok(exit)
    }

    fn stop(&mut self) {
        if !self.stopped {
            if let Some(child) = self.child.as_mut() {
                if matches!(child.try_wait(), Ok(None)) {
                    let _ = child.kill();
                }
            }
            self.stopped = true;
        }
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        // Normal polling never blocks. On final teardown reap our own child.
        self.stop();
        if let Some(child) = self.child.as_mut() {
            let _ = child.wait();
        }
    }
}

#[cfg(test)]
#[path = "../tests/internal/files.rs"]
mod tests;
