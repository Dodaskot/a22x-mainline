// SPDX-License-Identifier: GPL-2.0-or-later
use crate::controls::CARD;
use crate::protocol::{ringback, RATE};
use crate::{invalid, Result};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[path = "stop.rs"]
mod stop;
pub(crate) use stop::Stop;

pub fn now() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: ts is initialized and writable. CLOCK_MONOTONIC is the
    // kernel clock used in the control file's generation tokens.
    let ok = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    assert_eq!(ok, 0, "clock unavailable");
    (ts.tv_sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(ts.tv_nsec as u64)
}

pub fn parent() -> u32 {
    // SAFETY: getppid has no arguments.
    unsafe { libc::getppid() as u32 }
}

pub fn poll(fds: &mut [libc::pollfd], ms: u64) -> Result<()> {
    let count = fds.len() as libc::nfds_t;
    // SAFETY: fds is a live exclusive slice with exactly count entries.
    let rc = unsafe { libc::poll(fds.as_mut_ptr(), count, ms.min(i32::MAX as u64) as i32) };
    if rc < 0 {
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
        for fd in fds {
            fd.revents = 0;
        }
    }
    Ok(())
}
pub fn ready(fd: RawFd, ms: u64) -> Result<i16> {
    let mut p = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    poll(std::slice::from_mut(&mut p), ms)?;
    Ok(p.revents)
}

pub fn nonblocking(fd: RawFd) -> Result<()> {
    // SAFETY: No pointer argument for either fcntl command. Existing flags
    // are preserved and invalid descriptors are reported by the kernel.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

pub fn command(exe: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut c = Command::new(exe);
    c.env_clear()
        .env("PATH", "/bin:/usr/bin")
        .env("LANG", "C")
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    c
}

/// A child must not outlive the audio owner. Install after any UID changes,
/// since Linux clears a death signal across a credential change.
pub fn watch_parent(c: &mut Command) {
    let pid = std::process::id();
    // SAFETY: Only direct async-signal-safe kernel operations in the forked child.
    unsafe {
        c.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) < 0 || parent() != pid {
                return Err(io::Error::from_raw_os_error(libc::ESRCH));
            }
            Ok(())
        });
    }
}

fn wait_child(child: &mut Child, ms: u64) -> Result<bool> {
    let deadline = Instant::now() + Duration::from_millis(ms);
    while child.try_wait()?.is_none() {
        if Instant::now() >= deadline {
            return Ok(false);
        }
        thread::sleep(Duration::from_millis(5));
    }
    Ok(true)
}

impl stop::Target for Child {
    fn exited(&mut self) -> Result<bool> {
        Ok(self.try_wait()?.is_some())
    }
    fn wait_for(&mut self, ms: u64) -> Result<bool> {
        wait_child(self, ms)
    }
    fn terminate(&mut self) -> Result<()> {
        let pid = stop::child_pid(self.id())?;
        // SAFETY: this exact unreaped Child is exclusively owned here. A
        // positive child ID cannot address a process group or be reused.
        if unsafe { libc::kill(pid, libc::SIGTERM) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    fn force(&mut self) -> Result<()> {
        self.kill()
    }
}

pub fn bounded_output(c: Command, ms: u64, cap: usize) -> Result<Vec<u8>> {
    bounded_output_with(c, ms, cap, None)
}

/// Like bounded_output, optionally feeding a small script to stdin. The input
/// must fit the pipe buffer, so the write cannot block on a stuck helper.
pub fn bounded_output_with(
    mut c: Command,
    ms: u64,
    cap: usize,
    input: Option<&[u8]>,
) -> Result<Vec<u8>> {
    watch_parent(&mut c);
    if input.is_some() {
        c.stdin(Stdio::piped());
    }
    let mut child = c.stdout(Stdio::piped()).spawn()?;
    let result = (|| {
        if let Some(data) = input {
            if data.len() > 4096 {
                return Err(invalid("helper input too large"));
            }
            let mut pipe = child.stdin.take().ok_or_else(|| invalid("missing input"))?;
            pipe.write_all(data)?;
        }
        let mut output = child
            .stdout
            .take()
            .ok_or_else(|| invalid("missing output"))?;
        let fd = output.as_raw_fd();
        nonblocking(fd)?;
        let deadline = Instant::now() + Duration::from_millis(ms);
        let mut data = Vec::new();
        let mut buf = [0; 8192];
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(invalid("helper timeout"));
            }
            let flags = ready(fd, (left.as_millis() as u64).max(1))?;
            if flags == 0 {
                continue;
            }
            match output.read(&mut buf) {
                Ok(0) => break,
                Ok(n) if data.len() + n <= cap => data.extend_from_slice(&buf[..n]),
                Ok(_) => return Err(invalid("unexpected helper output")),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(e) => return Err(e),
            }
        }
        if wait_child(
            &mut child,
            deadline
                .saturating_duration_since(Instant::now())
                .as_millis() as u64,
        )? && child.wait()?.success()
        {
            return Ok(data);
        }
        Err(invalid("helper refused operation"))
    })();
    if result.is_err() {
        let _ = Stop::default().close(&mut child, 60, None);
    }
    result
}

/// One amixer process for all rows (`amixer -s`), instead of one process per
/// row. Rows that cannot be expressed exactly fall back to the caller.
fn amixer_batch(exe: &str, rows: &[(&str, &str)]) -> Result<()> {
    let script = crate::controls::mixer_script(rows).ok_or_else(|| invalid("mixer script"))?;
    let mut c = command(exe);
    c.args(["-c", CARD, "-q", "-s"]);
    bounded_output_with(c, 450, 4096, Some(script.as_bytes())).map(|_| ())
}

/// Apply rows in order. A quiet call first tries one batch; if that fails at
/// any point (even after some rows were applied) every row is applied again one
/// by one, so the final mixer equals the per-row result. Setting a control twice
/// to the same value is harmless. A strict call never batches.
pub fn mixer_rows(exe: &str, rows: &[(&str, &str)], strict: bool) -> Result<()> {
    if !strict && rows.len() > 1 && amixer_batch(exe, rows).is_ok() {
        return Ok(());
    }
    for (key, value) in rows {
        let mut c = command(exe);
        c.args(["-c", CARD, "-q", "cset", &format!("name='{key}'"), value]);
        if let Err(e) = bounded_output(c, 450, 4 * 1024 * 1024) {
            if strict {
                return Err(e);
            }
            crate::note("mixer operation unavailable");
        }
    }
    Ok(())
}

pub fn amixer(args: &[&str]) -> Result<String> {
    let mut c = command("/usr/bin/amixer");
    c.args(["-c", CARD]).args(args);
    let raw = bounded_output(c, 450, 4 * 1024 * 1024)?;
    String::from_utf8(raw).map_err(|_| invalid("mixer encoding"))
}

#[derive(Default)]
struct Stream {
    proc: Option<Child>,
    stopping: Stop,
    writer: Option<JoinHandle<()>>,
}
impl Stream {
    fn stop(&mut self) -> Result<()> {
        if let Some(p) = self.proc.as_mut() {
            self.stopping.close(p, 150, None)?;
        }
        self.proc = None;
        self.stopping = Stop::default();
        if let Some(t) = self.writer.take() {
            let _ = t.join();
        }
        Ok(())
    }
    fn alive(&mut self) -> Result<bool> {
        if self.stopping.attempted() {
            // Only observation of this same child's exit permits reuse.
            self.stop()?;
            return Ok(false);
        }
        match self.proc.as_mut() {
            Some(p) => Ok(p.try_wait()?.is_none()),
            None => Ok(false),
        }
    }
    fn start(&mut self, capture: bool, tone: bool) -> Result<()> {
        self.stop()?;
        let (exec, device, env, default) = if capture {
            ("/usr/bin/arecord", "3", "A22X_VOICE_REC", "/dev/null")
        } else {
            ("/usr/bin/aplay", "0", "A22X_VOICE_PLAY", "/dev/zero")
        };
        let mut c = command(exec);
        c.args([
            "-q",
            "-D",
            &format!("hw:{CARD},{device}"),
            "-f",
            "S16_LE",
            "-r",
            "48000",
            "-c",
            "2",
            "-t",
            "raw",
        ]);
        if tone {
            c.arg("-").stdin(Stdio::piped());
        } else {
            c.arg(std::env::var_os(env).unwrap_or_else(|| default.into()));
        }
        watch_parent(&mut c);
        let mut child = c.spawn()?;
        let input = child.stdin.take();
        self.proc = Some(child);
        if let Some(mut out) = input {
            self.writer = Some(thread::Builder::new().name("ringback".to_owned()).spawn(
                move || {
                    let waveform = ringback();
                    let silence = [0u8; 4096];
                    loop {
                        if out.write_all(&waveform).is_err() {
                            break;
                        }
                        let mut rest = 4 * 4 * RATE as usize;
                        while rest > 0 {
                            let n = rest.min(silence.len());
                            if out.write_all(&silence[..n]).is_err() {
                                return;
                            }
                            rest -= n;
                        }
                    }
                },
            )?);
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct Streams {
    output: Stream,
    input: Stream,
    tone: bool,
    last: Option<Instant>,
}
impl Streams {
    pub fn keep(&mut self) -> Result<()> {
        if !self.output.alive()? {
            self.output.start(false, false)?;
        }
        if !self.input.alive()? {
            self.input.start(true, false)?;
        }
        Ok(())
    }
    pub fn tone(&mut self, want: bool) -> Result<()> {
        let running = self.output.writer.is_some() && self.output.alive()?;
        if want
            && !running
            && self
                .last
                .map_or(true, |at| at.elapsed() >= Duration::from_secs(2))
        {
            self.last = Some(Instant::now());
            self.output.start(false, true)?;
            self.tone = true;
        } else if !want && self.tone {
            if self.output.writer.is_some() {
                self.output.stop()?;
            }
            self.tone = false;
            self.keep()?;
        }
        Ok(())
    }
    pub fn close(&mut self) -> Result<()> {
        // Attempt both independent cleanups even if the first is disputed.
        self.output.stop().and(self.input.stop())
    }
}
impl Drop for Streams {
    fn drop(&mut self) {
        let _ = self.close();
    }
}
