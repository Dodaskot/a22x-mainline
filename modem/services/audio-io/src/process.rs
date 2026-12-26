//! The adapter only starts the two preselected ELF descriptors. No pathname
//! or argv supplied by a client can select a different program.
use super::{Error, Result};
use a22x_audio_core::{Helper, Session};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStdout, Command, Stdio};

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

    /// `left`: the last helper has not cleaned up. This one does it first, and
    /// answers for the headset request which is still open, 0 for none.
    pub fn start(
        &self,
        session: Session,
        sink: &File,
        prepare: bool,
        left: Option<u64>,
    ) -> Result<Process> {
        self.launch(
            session,
            sink,
            if prepare { Job::Prepare } else { Job::Run },
            left,
        )
    }

    /// Without a call: only undo what the killed helper has left, and end.
    pub fn clean(&self, session: Session, sink: &File, token: u64) -> Result<Process> {
        self.launch(session, sink, Job::Clean, Some(token))
    }

    fn launch(
        &self,
        session: Session,
        sink: &File,
        job: Job,
        left: Option<u64>,
    ) -> Result<Process> {
        if job != Job::Run && session.helper != Helper::Voice {
            return Err(Error::WrongState);
        }
        let prepare = job == Job::Prepare;
        if stamp(&self.file, self.uid)? != self.stamp {
            return Err(Error::Stale);
        }
        let mut cmd = Command::new(format!("/proc/self/fd/{}", self.file.as_raw_fd()));
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(match session.helper {
                Helper::Voice => Stdio::piped(),
                Helper::Inhibit => Stdio::from(sink.try_clone()?),
            })
            .stderr(Stdio::from(sink.try_clone()?));
        if let Some(runtime) = self.runtime {
            cmd.env("A22X_RUNTIME", runtime);
        }
        if let Some(token) = left {
            cmd.env(LEFT, token.to_string());
        }
        match session.helper {
            Helper::Voice if prepare => cmd.arg0("a22x-voice").arg("--ims-receive"),
            Helper::Voice if job == Job::Clean => cmd.arg0("a22x-voice").arg("off"),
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
        if !prepare {
            drop(child.stdin.take());
        }
        let report = child.stdout.take().filter(nonblocking);
        Ok(Process {
            child,
            report,
            ready: false,
            may_activate: prepare,
            session,
            token: None,
            left: left.filter(|token| *token != 0),
            clean: false,
            disputed: None,
            reaped: false,
            forced: false,
        })
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Job {
    Run,
    Prepare,
    Clean,
}

/// Read by a22x-voice.
const LEFT: &str = "A22X_VOICE_LEFT";

fn nonblocking(pipe: &ChildStdout) -> bool {
    // SAFETY: F_GETFL and F_SETFL only change the flags of this live pipe.
    unsafe {
        let flags = libc::fcntl(pipe.as_raw_fd(), libc::F_GETFL);
        flags >= 0 && libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) == 0
    }
}

pub(crate) struct Process {
    child: Child,
    /// One byte comes here once the modem has confirmed the speech channel.
    report: Option<ChildStdout>,
    ready: bool,
    may_activate: bool,
    pub session: Session,
    pub token: Option<u64>,
    /// The open request of an earlier helper.
    pub left: Option<u64>,
    /// It has ended as it should, so nothing of it stays behind.
    pub clean: bool,
    pub disputed: Option<u64>,
    reaped: bool,
    forced: bool,
}

impl Process {
    pub fn may_report(&self) -> bool {
        self.report.is_some()
    }

    pub fn ready(&self) -> bool {
        self.ready && !self.reaped
    }

    /// Nonblocking. Anything but the one expected byte is no confirmation.
    pub fn listen(&mut self) {
        let Some(pipe) = self.report.as_mut() else {
            return;
        };
        let mut word = [0; 1];
        match pipe.read(&mut word) {
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) => {}
            result => {
                self.ready = matches!(result, Ok(1)) && word == *b"R";
                self.report = None;
            }
        }
    }

    /// Keep the writer for the full lifetime of the helper. A dead parent
    /// must revoke the audio lease even after successful activation.
    pub fn activate(&mut self) -> Result<()> {
        if !std::mem::take(&mut self.may_activate)
            || self.forced
            || self.disputed.is_some()
            || self.token.is_some()
            || self.exited()?
        {
            return Err(Error::Stale);
        }
        let pipe = self.child.stdin.as_mut().ok_or(Error::Stale)?;
        if pipe.write(b"A")? != 1 {
            return Err(Error::Uncertain);
        }
        Ok(())
    }

    pub fn exited(&mut self) -> Result<bool> {
        if !self.reaped {
            let status = self.child.try_wait()?;
            self.reaped = status.is_some();
            self.clean = status.is_some_and(|s| s.success());
        }
        Ok(self.reaped)
    }

    /// One orderly stop of the exact voice child on terminal exit. No HFP
    /// token, prepared receiver, repeated signal or forced success is valid.
    pub fn finish_voice(&mut self, mut check: impl FnMut() -> Result<()>) -> Result<()> {
        use std::time::{Duration, Instant};
        if self.session.helper != Helper::Voice
            || self.may_activate
            || self.forced
            || self.token.is_some()
            || self.disputed.is_some()
        {
            return Err(Error::Stale);
        }
        check()?;
        if self.exited()? {
            return Err(Error::Stale);
        }
        self.terminate()?;
        let limit = Instant::now() + Duration::from_millis(u64::from(super::VOICE_STOP_MS));
        while Instant::now() < limit {
            check()?;
            if Instant::now() >= limit {
                break;
            }
            if let Some(status) = self.child.try_wait()? {
                self.reaped = true;
                return status.success().then_some(()).ok_or(Error::Uncertain);
            }
            std::thread::sleep(
                limit
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_nanos(super::STOP_POLL_NS)),
            );
        }
        Err(Error::Uncertain)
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
