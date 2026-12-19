// SPDX-License-Identifier: GPL-2.0-or-later
use super::{Result, Stop};
use std::io::Read;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const UNIT: &str = "a22x-modemd.service";
const READ_TIMEOUT: Duration = Duration::from_secs(2);
const DISPATCH_TIMEOUT: Duration = Duration::from_secs(3);

pub(super) struct Tools<'a> {
    pub systemctl: &'a Path,
    pub journalctl: &'a Path,
}

fn bounded(mut command: Command, timeout: Duration) -> Result<ExitStatus> {
    let mut child = command.stdin(Stdio::null()).spawn()?;
    drop(command);
    let deadline = Instant::now() + timeout;
    let error = loop {
        match child.try_wait() {
            Ok(Some(exit)) => return Ok(exit),
            Ok(None) => {}
            Err(error) => break Stop::from(error),
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break Stop("TimeoutExpired");
        }
        thread::sleep(remaining.min(Duration::from_millis(5)));
    };
    let _ = child.kill();
    let _ = child.wait();
    Err(error)
}

fn checked(status: ExitStatus) -> Result<()> {
    status
        .success()
        .then_some(())
        .ok_or(Stop("CalledProcessError"))
}

// A nonblocking reader avoids waiting on a descendant holding an output fd.
// Only a PID or proof of empty output is needed. Never collect journal text.
fn capture(mut command: Command, merge_stderr: bool) -> Result<(ExitStatus, UnixStream)> {
    let (reader, writer) = UnixStream::pair()?;
    reader.set_nonblocking(true)?;
    let stderr = if merge_stderr {
        Stdio::from(OwnedFd::from(writer.try_clone()?))
    } else {
        Stdio::null()
    };
    command.stdout(OwnedFd::from(writer)).stderr(stderr);
    Ok((bounded(command, READ_TIMEOUT)?, reader))
}

impl Tools<'_> {
    pub fn main_pid(&self) -> Result<u32> {
        let mut show = Command::new(self.systemctl);
        show.args(["show", UNIT, "-p", "MainPID", "--value"]);
        let (status, mut reader) = capture(show, false)?;
        checked(status)?;
        // Read to EOF to avoid comparing a truncated prefix.
        let mut buffer = [0; 64];
        let mut used = 0;
        while used < buffer.len() {
            let count = reader.read(&mut buffer[used..])?;
            if count == 0 {
                return std::str::from_utf8(buffer[..used].trim_ascii())
                    .ok()
                    .and_then(|text| text.parse().ok())
                    .ok_or(Stop("ValueError"));
            }
            used += count;
        }
        Err(Stop("ValueError"))
    }

    pub fn no_submission(&self, pid: u32) -> Result<bool> {
        let mut history = Command::new(self.journalctl);
        history.args([
            "-q",
            "--no-pager",
            "-b",
            &format!("_SYSTEMD_UNIT={UNIT}"),
            &format!("_PID={pid}"),
            "--grep=SIM2 control profile-submitted",
            "-n",
            "1",
        ]);
        let (status, mut reader) = capture(history, true)?;
        Ok(status.code() == Some(1) && reader.read(&mut [0])? == 0)
    }

    pub fn restart(&self) -> Result<()> {
        let mut restart = Command::new(self.systemctl);
        restart.args(["--no-block", "try-restart", UNIT]);
        checked(bounded(restart, DISPATCH_TIMEOUT)?)
    }
}
