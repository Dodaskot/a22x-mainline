// SPDX-License-Identifier: GPL-2.0-or-later
use crate::graph::{Error, Graph, Serials};
use crate::json::MAX_BYTES;
use std::io::{self, ErrorKind, Read};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdout, Command, ExitCode, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

const DUMP_TIMEOUT: Duration = Duration::from_secs(2);
const SWITCH_TIMEOUT: Duration = Duration::from_secs(3);
const POLL_INTERVAL: Duration = Duration::from_millis(200);

/// Reap helpers even on early return. A successful exec instead leaves the
/// holder alive for the lifetime of the bridge, with the same parent PID.
struct Helper(Child);

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn helper(path: &Path) -> Command {
    let mut command = Command::new(path);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let parent = std::process::id();
    // SAFETY: this pre-exec hook makes only direct Linux calls, without
    // allocations or locks. Check for a parent exit before prctl took effect.
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(
                libc::PR_SET_PDEATHSIG,
                libc::SIGTERM as libc::c_ulong,
                0_u64,
                0_u64,
                0_u64,
            ) != 0
            {
                return Err(io::Error::last_os_error());
            }
            if libc::getppid() as u32 != parent {
                return Err(io::Error::from_raw_os_error(libc::ESRCH));
            }
            Ok(())
        });
    }
    command
}

fn read_snapshot(mut pipe: ChildStdout, deadline: Instant) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    let mut buf = [0; 16384];
    let mut fd = libc::pollfd {
        fd: pipe.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        let left = deadline
            .checked_duration_since(Instant::now())
            .ok_or(ErrorKind::TimedOut)?;
        // SAFETY: fd is a single writable pollfd and the pipe lives throughout.
        let ready = unsafe { libc::poll(&mut fd, 1, left.as_millis() as i32 + 1) };
        if ready == 0 {
            return Err(ErrorKind::TimedOut.into());
        }
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        // The only reader. A short read is possible and HUP can carry tail data.
        match pipe.read(&mut buf) {
            Ok(0) => return Ok(data),
            Ok(n) if data.len() + n <= MAX_BYTES => data.extend_from_slice(&buf[..n]),
            Ok(_) => return Err(ErrorKind::InvalidData.into()),
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

fn snapshot(dump: &Path, timeout: Duration) -> io::Result<Vec<u8>> {
    let mut child = Helper(helper(dump).stdout(Stdio::piped()).spawn()?);
    let deadline = Instant::now() + timeout;
    let pipe = child.0.stdout.take().ok_or(ErrorKind::BrokenPipe)?;
    let bytes = read_snapshot(pipe, deadline)?;
    // EOF alone does not imply a successful pw-dump exit.
    loop {
        if let Some(status) = child.0.try_wait()? {
            return if status.success() {
                Ok(bytes)
            } else {
                Err(ErrorKind::Other.into())
            };
        }
        let left = deadline
            .checked_duration_since(Instant::now())
            .ok_or(ErrorKind::TimedOut)?;
        sleep(left.min(Duration::from_millis(1)));
    }
}

fn hold(record: &Path, name: &str) -> io::Result<Helper> {
    helper(record)
        .args([
            "--target",
            name,
            "--rate",
            "16000",
            "--channels",
            "1",
            "--media-role",
            "Communication",
            "/dev/null",
        ])
        .spawn()
        .map(Helper)
}

struct Selection {
    serials: Serials,
    _holder: Option<Helper>,
}

fn select(dump: &Path, record: &Path) -> io::Result<Selection> {
    let holder = {
        let bytes = snapshot(dump, DUMP_TIMEOUT)?;
        let graph = Graph::parse(&bytes).map_err(|_| ErrorKind::InvalidData)?;
        match graph.pair() {
            Ok(serials) => {
                return Ok(Selection {
                    serials,
                    _holder: None,
                })
            }
            Err(Error::Invalid) => return Err(ErrorKind::InvalidData.into()),
            Err(Error::NoPair) => {
                let name = graph.headset_input().map_err(|_| ErrorKind::InvalidData)?;
                hold(record, name)?
            }
        }
    };
    let deadline = Instant::now() + SWITCH_TIMEOUT;
    loop {
        sleep(POLL_INTERVAL);
        let bytes = snapshot(dump, DUMP_TIMEOUT)?;
        match Graph::parse(&bytes).and_then(|g| g.pair()) {
            Ok(serials) => {
                return Ok(Selection {
                    serials,
                    _holder: Some(holder),
                })
            }
            Err(Error::Invalid) => return Err(ErrorKind::InvalidData.into()),
            Err(Error::NoPair) if Instant::now() > deadline => {
                return Err(ErrorKind::TimedOut.into())
            }
            Err(Error::NoPair) => (),
        }
    }
}

/// Keep descriptors other than the controller's standard streams out of
/// both helpers and the bridge. Run once before starting any children.
fn isolate_descriptors() -> io::Result<()> {
    // SAFETY: Linux close_range(CLOEXEC) changes descriptor flags only.
    let result = unsafe {
        libc::syscall(
            libc::SYS_close_range,
            3u32,
            u32::MAX,
            libc::CLOSE_RANGE_CLOEXEC,
        )
    };
    if result == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if !matches!(error.raw_os_error(), Some(libc::ENOSYS | libc::EINVAL)) {
        return Err(error);
    }

    // Older kernels have no close_range or lack its CLOEXEC flag.
    // SAFETY: sysconf has no pointer arguments.
    let limit = unsafe { libc::sysconf(libc::_SC_OPEN_MAX) };
    let end = i32::try_from(limit)
        .ok()
        .filter(|n| *n >= 3)
        .ok_or(ErrorKind::Other)?;
    for fd in 3..end {
        // SAFETY: F_SETFD marks an existing descriptor or reports EBADF.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::EBADF) {
                return Err(error);
            }
        }
    }
    Ok(())
}

pub fn run(uid: u32, argc: usize, dump: &Path, record: &Path, bridge: &Path) -> ExitCode {
    if uid == 0 || argc != 1 {
        return ExitCode::from(2);
    }
    if isolate_descriptors().is_err() {
        return ExitCode::FAILURE;
    }
    let Ok(selected) = select(dump, record) else {
        return ExitCode::FAILURE;
    };
    // Preserve the PID: the caller checks the PCM owner and continues the
    // single-byte protocol over the original stdin/stdout.
    let _ = Command::new(bridge)
        .args(selected.serials.map(|s| s.to_string()))
        .exec();
    // Successful exec never returns. Keep all diagnostics off the pipes.
    ExitCode::FAILURE
}
