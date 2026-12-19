// SPDX-License-Identifier: GPL-2.0-or-later
//! One-shot group admission for the pre-bus provisioner.
use crate::{Group, GroupDeclaration, Result};
use std::ffi::CStr;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const PHONE: &CStr = c"a22x-phone";
const LOOKUP: &str = "group-lookup";
const COMMAND: &str = "group-command";
const TIMEOUT: &str = "group-timeout";
const SPENT: &str = "group-already-checked";

/// Replaces both external effects together. No injected lookup falls through
/// to the system. A successful run must mean a checked zero exit in budget.
pub trait GroupRunner {
    fn lookup(&mut self, name: &CStr) -> Result<bool>;
    fn run(&mut self, request: &GroupDeclaration<'_>) -> Result<()>;
}

enum Runner<'a> {
    System,
    Injected(&'a mut dyn GroupRunner),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Initial,
    Missing,
    Confirm,
    Spent,
}

/// Bind one instance to a single prepare/ensure_group operation. A timeout,
/// lookup failure or other uncertain result spends this instance.
pub struct SystemGroup<'a> {
    runner: Runner<'a>,
    phase: Phase,
}

impl SystemGroup<'static> {
    /// Construction alone performs no lookup or process operation.
    pub fn new() -> Self {
        Self {
            runner: Runner::System,
            phase: Phase::Initial,
        }
    }
}

impl Default for SystemGroup<'static> {
    fn default() -> Self {
        Self::new()
    }
}

impl<'a> SystemGroup<'a> {
    pub fn with_runner(runner: &'a mut dyn GroupRunner) -> Self {
        Self {
            runner: Runner::Injected(runner),
            phase: Phase::Initial,
        }
    }
}

impl Group for SystemGroup<'_> {
    fn present(&mut self) -> Result<bool> {
        let phase = std::mem::replace(&mut self.phase, Phase::Spent);
        if !matches!(phase, Phase::Initial | Phase::Confirm) {
            return Err(SPENT);
        }
        let present = match &mut self.runner {
            Runner::System => lookup()?,
            Runner::Injected(runner) => runner.lookup(PHONE)?,
        };
        if !present && phase == Phase::Initial {
            self.phase = Phase::Missing;
        }
        Ok(present)
    }

    fn declare_checked(&mut self, request: GroupDeclaration<'_>) -> Result<()> {
        if std::mem::replace(&mut self.phase, Phase::Spent) != Phase::Missing {
            return Err("unqualified-group");
        }
        match &mut self.runner {
            Runner::System => invoke(&request)?,
            Runner::Injected(runner) => runner.run(&request)?,
        }
        self.phase = Phase::Confirm;
        Ok(())
    }
}

fn lookup_result(status: i32, found: bool) -> Result<bool> {
    if status == 0 {
        Ok(found)
    } else {
        Err(LOOKUP)
    }
}

fn lookup() -> Result<bool> {
    // A too-small NSS buffer is an error, never evidence of absence. No
    // membership fields are inspected, returned, retained or logged.
    let mut record = std::mem::MaybeUninit::<libc::group>::uninit();
    let mut output = std::ptr::null_mut();
    let mut storage = vec![0u8; 64 * 1024];
    // SAFETY: the name is NUL terminated. The result, pointer and writable
    // buffer are disjoint and live for this call. No field is dereferenced.
    let status = unsafe {
        libc::getgrnam_r(
            PHONE.as_ptr(),
            record.as_mut_ptr(),
            storage.as_mut_ptr().cast(),
            storage.len(),
            &mut output,
        )
    };
    lookup_result(status, !output.is_null())
}

fn command(request: &GroupDeclaration<'_>) -> Command {
    let [program, declaration] = request.argv();
    let mut cmd = Command::new(program);
    cmd.arg(declaration)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

fn invoke(request: &GroupDeclaration<'_>) -> Result<()> {
    let start = Instant::now();
    let child = command(request).spawn().map_err(|_| COMMAND)?;
    let mut active = Running {
        child,
        start,
        exit: None,
        configured: false,
    };
    supervise(&mut active, request.timeout())
}

#[derive(Clone, Copy)]
enum Progress {
    Pending,
    Draining,
    Exit(bool),
}

/// A single nonblocking observation of the child and its two captured pipes.
/// The clock and process are modeled together to test the deadline exactly.
trait Process {
    fn elapsed(&self) -> Duration;
    fn observe(&mut self) -> Result<Progress>;
    fn pause(&mut self, delay: Duration);
    fn stop_and_reap(&mut self);
}

fn supervise(process: &mut impl Process, budget: Duration) -> Result<()> {
    let result = loop {
        if process.elapsed() >= budget {
            break Err(TIMEOUT);
        }
        let progress = match process.observe() {
            Ok(progress) => progress,
            Err(error) => break Err(error),
        };
        let left = budget.saturating_sub(process.elapsed());
        if left.is_zero() {
            break Err(TIMEOUT);
        }
        match progress {
            Progress::Exit(true) => return Ok(()),
            Progress::Exit(false) => return Err(COMMAND),
            Progress::Draining => (),
            Progress::Pending => process.pause(left.min(Duration::from_millis(10))),
        }
    };
    process.stop_and_reap();
    result
}

struct Running {
    child: Child,
    start: Instant,
    exit: Option<bool>,
    configured: bool,
}

fn nonblocking(pipe: &impl AsRawFd) -> Result<()> {
    let fd = pipe.as_raw_fd();
    // SAFETY: pipe owns a live fd for both calls. F_GETFL takes no further
    // argument and F_SETFL takes the integer status flags.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(COMMAND);
    }
    Ok(())
}

fn drain(stream: &mut Option<impl Read>) -> Result<bool> {
    let Some(input) = stream else {
        return Ok(false);
    };
    // Never buffer an unbounded response. Drain each pipe at most once per
    // observation so a noisy child cannot starve the other pipe or deadline.
    let mut scratch = [0u8; 4096];
    match input.read(&mut scratch) {
        Ok(0) => {
            *stream = None;
            Ok(false)
        }
        Ok(_) => Ok(true),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ) =>
        {
            Ok(false)
        }
        Err(_) => Err(COMMAND),
    }
}

impl Process for Running {
    fn elapsed(&self) -> Duration {
        self.start.elapsed()
    }

    fn observe(&mut self) -> Result<Progress> {
        if !self.configured {
            nonblocking(self.child.stdout.as_ref().ok_or(COMMAND)?)?;
            nonblocking(self.child.stderr.as_ref().ok_or(COMMAND)?)?;
            self.configured = true;
        }
        let out = drain(&mut self.child.stdout)?;
        let err = drain(&mut self.child.stderr)?;
        if self.exit.is_none() {
            self.exit = self
                .child
                .try_wait()
                .map_err(|_| COMMAND)?
                .map(|s| s.success());
        }
        if let Some(ok) = self.exit {
            if self.child.stdout.is_none() && self.child.stderr.is_none() {
                return Ok(Progress::Exit(ok));
            }
        }
        Ok(if out || err {
            Progress::Draining
        } else {
            Progress::Pending
        })
    }

    fn pause(&mut self, delay: Duration) {
        std::thread::sleep(delay);
    }

    fn stop_and_reap(&mut self) {
        if self.exit.is_none() {
            // Only our unreaped child. Never repeat the invocation or try an
            // alternate executable if its outcome is unknown.
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[cfg(test)]
mod tests;
