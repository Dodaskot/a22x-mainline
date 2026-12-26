// SPDX-License-Identifier: GPL-2.0-or-later
//! The service that owns this call, confirmed without file hashes.
//!
//! The MM name must belong to our own user (this program runs as root only),
//! to the process given by the voice parent, and that process must be the
//! parent of the voice process. Both are held by their /proc directory, so a
//! recycled PID is never taken for the same process.
use crate::{invalid, Result};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

const OWNER: &str = "call owner changed";

fn parent(status: impl Read) -> Result<u32> {
    for line in BufReader::new(status.take(4096)).split(b'\n') {
        if let Some(value) = line?.strip_prefix(b"PPid:\t") {
            return std::str::from_utf8(value)
                .ok()
                .and_then(|v| v.parse::<u32>().ok())
                .filter(|n| *n > 1)
                .ok_or_else(|| invalid(OWNER));
        }
    }
    Err(invalid(OWNER))
}

/// A held proc directory stays tied to that incarnation of the PID.
struct Process {
    directory: File,
    pid: u32,
}
impl Process {
    fn open(pid: u32) -> Result<Self> {
        if pid <= 1 {
            return Err(invalid(OWNER));
        }
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(format!("/proc/{pid}"))?;
        Ok(Self { directory, pid })
    }
    fn is(&self, pid: u32) -> Result<bool> {
        if pid != self.pid {
            return Ok(false);
        }
        let held = self.directory.metadata()?;
        let current = fs::symlink_metadata(format!("/proc/{pid}"))?;
        Ok((held.dev(), held.ino()) == (current.dev(), current.ino()))
    }
    fn parent(&self) -> Result<u32> {
        let node = format!("/proc/self/fd/{}/status", self.directory.as_raw_fd());
        parent(File::open(node)?)
    }
}

pub struct Owner {
    service: Process,
    voice: Process,
}
impl Owner {
    pub fn open(service: u32, voice: u32) -> Result<Self> {
        Ok(Self {
            service: Process::open(service)?,
            voice: Process::open(voice)?,
        })
    }
    /// `uid` and `service` come from the bus for the current unique owner of
    /// the MM name, `voice` is the present parent of this process.
    pub fn verify(&self, uid: u32, service: u32, voice: u32) -> Result<()> {
        // SAFETY: geteuid has no arguments.
        if uid != unsafe { libc::geteuid() }
            || !self.service.is(service)?
            || !self.voice.is(voice)?
            || self.voice.parent()? != self.service.pid
        {
            return Err(invalid(OWNER));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    #[test]
    fn a_real_parent_and_child_are_confirmed_until_the_child_ends() {
        let me = std::process::id();
        // SAFETY: scalar process queries.
        let uid = unsafe { libc::geteuid() };
        let mut child = Command::new("/usr/bin/sleep")
            .arg("60")
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let owner = Owner::open(me, child.id()).unwrap();
        owner.verify(uid, me, child.id()).unwrap();
        assert!(owner.verify(uid + 1, me, child.id()).is_err());
        assert!(owner.verify(uid, me + 1, child.id()).is_err());
        assert!(owner.verify(uid, me, me).is_err());
        // Neither a stranger nor our own parent started this voice process.
        let outer = Owner::open(crate::process::parent(), child.id());
        assert!(outer.map_or(true, |o| o
            .verify(uid, crate::process::parent(), child.id())
            .is_err()));
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(owner.verify(uid, me, child.id()).is_err());
    }

    #[test]
    fn parent_field_is_exact() {
        assert_eq!(parent(&b"Pid:\t13\nPPid:\t12\n"[..]).unwrap(), 12);
        for bad in ["", "PPid:\t1\n", "PPid:\t0\n", "PPid:\t12x\n", "Pid:\t12\n"] {
            assert!(parent(bad.as_bytes()).is_err());
        }
        assert!(Process::open(0).is_err() && Process::open(1).is_err());
    }
}
