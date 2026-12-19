//! The adapter only starts the two preselected ELF descriptors. No pathname
//! or argv supplied by a client can select a different program.
use super::{Error, Result};
use a22x_audio_core::{Helper, Session};
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};

/// Do not pass an inherited copy of any input descriptor to the helper.
pub(crate) fn check_fd(file: &File, output: bool) -> Result<()> {
    // SAFETY: F_GETFD and F_GETFL only inspect this live borrowed descriptor.
    let (fd, flags) = unsafe {
        (
            libc::fcntl(file.as_raw_fd(), libc::F_GETFD),
            libc::fcntl(file.as_raw_fd(), libc::F_GETFL),
        )
    };
    if fd < 0
        || flags < 0
        || fd & libc::FD_CLOEXEC == 0
        || flags & libc::O_PATH != 0
        || (output && flags & libc::O_ACCMODE == libc::O_RDONLY)
        || (!output && flags & libc::O_ACCMODE != libc::O_RDONLY)
    {
        return Err(Error::UnsafeFile);
    }
    Ok(())
}

type Stamp = (u64, u64, u64, i64, i64);

fn stamp(file: &File, uid: u32) -> Result<Stamp> {
    let md = file.metadata()?;
    if !md.is_file()
        || md.nlink() != 1
        || md.uid() != uid
        || md.mode() & 0o6022 != 0
        || md.mode() & 0o100 == 0
    {
        return Err(Error::UnsafeFile);
    }
    Ok((md.dev(), md.ino(), md.len(), md.ctime(), md.ctime_nsec()))
}

pub(crate) struct Program {
    file: File,
    uid: u32,
    stamp: Stamp,
    pub runtime: Option<&'static str>,
}

impl Program {
    pub fn new(file: File, uid: u32) -> Result<Self> {
        check_fd(&file, false)?;
        let stamp = stamp(&file, uid)?;
        let mut magic = [0; 4];
        file.read_exact_at(&mut magic, 0)?;
        if magic != *b"\x7fELF" {
            return Err(Error::UnsafeFile);
        }
        Ok(Self {
            file,
            uid,
            stamp,
            runtime: None,
        })
    }

    pub fn start(&self, session: Session, sink: &File) -> Result<Process> {
        if stamp(&self.file, self.uid)? != self.stamp {
            return Err(Error::Stale);
        }
        let mut cmd = Command::new(format!("/proc/self/fd/{}", self.file.as_raw_fd()));
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::from(sink.try_clone()?))
            .stderr(Stdio::from(sink.try_clone()?));
        if let Some(runtime) = self.runtime {
            cmd.env("A22X_RUNTIME", runtime);
        }
        match session.helper {
            Helper::Voice => cmd.arg0("a22x-voice").args(["run", "earpiece"]),
            Helper::Inhibit => cmd.arg0("systemd-inhibit").args([
                "--what=sleep:idle",
                "--who=A22x",
                "--why=call",
                "--mode=block",
                "sleep",
                "infinity",
            ]),
        };
        let mut child = cmd.spawn()?;
        drop(child.stdin.take());
        Ok(Process {
            child,
            session,
            token: None,
            disputed: None,
            reaped: false,
            forced: false,
        })
    }
}

pub(crate) struct Process {
    child: Child,
    pub session: Session,
    pub token: Option<u64>,
    pub disputed: Option<u64>,
    reaped: bool,
    forced: bool,
}

impl Process {
    pub fn exited(&mut self) -> Result<bool> {
        if !self.reaped {
            self.reaped = self.child.try_wait()?.is_some();
        }
        Ok(self.reaped)
    }

    pub fn terminate(&self) -> Result<()> {
        self.signal(libc::SIGTERM)
    }

    pub fn force(&mut self) -> Result<()> {
        if self.forced {
            return Err(Error::Uncertain);
        }
        self.signal(libc::SIGKILL)?;
        self.forced = true;
        Ok(())
    }

    fn signal(&self, signal: libc::c_int) -> Result<()> {
        if self.reaped {
            return Err(Error::Stale);
        }
        let pid = i32::try_from(self.child.id()).map_err(|_| Error::Stale)?;
        if pid <= 1 {
            return Err(Error::Stale);
        }
        // systemd-inhibit owns its sleep process in the private group created
        // above. The voice helper receives SIGTERM itself to finish teardown.
        let target = if self.session.helper == Helper::Inhibit {
            -pid
        } else {
            pid
        };
        // SAFETY: target is exclusively the still-owned child (or its private
        // group). This adapter is the sole reaper. No caller supplies a PID.
        let rc = unsafe { libc::kill(target, signal) };
        if rc != 0 && io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH) {
            return Err(Error::Io);
        }
        Ok(())
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // Last resort for an owner discarded without draining its core. The
        // normal path reaps asynchronously with try_wait and never waits here.
        if self.exited() == Ok(false) && (self.forced || self.force().is_ok()) {
            let _ = self.child.wait();
        }
    }
}
