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
/// A headset which still plays has to stop first. One which does not answer
/// is given up by BlueZ after six seconds, and only then the card can change.
/// The call stays on the phone meanwhile.
const SWITCH_TIMEOUT: Duration = Duration::from_secs(12);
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
        .env_remove("A22X_HEADSET")
        .env_remove("A22X_HFP_SOUND")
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

/// A malformed choice is an error of the caller, never "any headset".
fn chosen(value: Option<std::ffi::OsString>) -> io::Result<Option<String>> {
    let Some(value) = value else { return Ok(None) };
    value
        .into_string()
        .ok()
        .filter(|s| {
            s.len() == 17
                && s.bytes().enumerate().all(|(i, c)| match i % 3 {
                    2 => c == b':',
                    _ => c.is_ascii_hexdigit(),
                })
        })
        .map(Some)
        .ok_or_else(|| ErrorKind::InvalidInput.into())
}

/// Say in the journal why the voice stays on the phone, or how long the way to
/// the headset took. Never an address or a name.
fn note(priority: libc::c_int, text: &str) {
    let Ok(text) = std::ffi::CString::new(text) else {
        return;
    };
    // SAFETY: both format and ident are constant strings of static lifetime,
    // the only argument is a live C string.
    unsafe {
        libc::openlog(c"a22x-hfp-select".as_ptr(), 0, libc::LOG_USER);
        libc::syslog(priority, c"%s".as_ptr(), text.as_ptr());
        libc::closelog();
    }
}

struct Failure {
    step: &'static str,
    error: io::Error,
}

fn at(step: &'static str) -> impl Fn(io::Error) -> Failure {
    move |error| Failure { step, error }
}

/// The nodes of a headset which has just connected are not there yet, and its
/// card plays music until somebody records from it. Wait for both.
fn select(dump: &Path, record: &Path, wanted: Option<&str>) -> Result<Selection, Failure> {
    let start = Instant::now();
    let mut holder: Option<Helper> = None;
    let invalid = || io::Error::from(ErrorKind::InvalidData);
    loop {
        let bytes = match snapshot(dump, DUMP_TIMEOUT) {
            // While the session manager waits for the headset to stop its
            // music, it answers nobody, and the list stays incomplete.
            Err(e)
                if e.kind() == ErrorKind::TimedOut
                    && holder.is_some()
                    && start.elapsed() <= SWITCH_TIMEOUT =>
            {
                continue
            }
            result => result.map_err(at("sound server"))?,
        };
        let graph = Graph::parse(&bytes)
            .map_err(|_| at("sound server list")(invalid()))?
            .choose(wanted);
        match graph.pair() {
            Ok(serials) => {
                note(
                    libc::LOG_INFO,
                    &format!(
                        "headset ready after {} ms{}",
                        start.elapsed().as_millis(),
                        if holder.is_some() {
                            ", card switched"
                        } else {
                            ""
                        }
                    ),
                );
                // The card can be left in its mode for calls by a recorder
                // which has just gone, as after an attempt that failed. The
                // session manager brings the music back two seconds later and
                // takes these nodes away, unless somebody records again.
                if holder.is_none() {
                    if let Ok(name) = graph.headset_input() {
                        holder = Some(hold(record, name).map_err(at("recorder"))?);
                    }
                }
                return Ok(Selection {
                    serials,
                    _holder: holder,
                });
            }
            // Nodes come and go while the card switches.
            Err(Error::Invalid) if holder.is_none() => return Err(at("sound graph")(invalid())),
            Err(_) if start.elapsed() > SWITCH_TIMEOUT => {
                let step = if holder.is_some() {
                    "card did not switch to calls"
                } else {
                    "no headset in the sound server"
                };
                return Err(at(step)(ErrorKind::TimedOut.into()));
            }
            Err(_) => (),
        }
        // The recorder names one node. A new connection has a new node.
        let gone = match holder.as_mut() {
            Some(h) => !matches!(h.0.try_wait(), Ok(None)),
            None => true,
        };
        if gone {
            holder = match graph.headset_input() {
                Ok(name) => Some(hold(record, name).map_err(at("recorder"))?),
                Err(Error::NoPair) => None,
                Err(Error::Invalid) if holder.is_some() => None,
                Err(Error::Invalid) => return Err(at("sound graph")(invalid())),
            };
        }
        sleep(POLL_INTERVAL);
    }
}

/// "FD:RATE", the sound of a call which has no PCM of the modem. The bridge
/// checks it. Here the descriptor only has to survive the exec, and the
/// helpers have started without it.
fn sound_end(value: Option<std::ffi::OsString>) -> io::Result<()> {
    let Some(value) = value else { return Ok(()) };
    let fd = value
        .to_str()
        .and_then(|s| s.split_once(':')?.0.parse::<i32>().ok())
        .filter(|fd| *fd > 2)
        .ok_or(ErrorKind::InvalidInput)?;
    // SAFETY: F_SETFD marks an existing descriptor or reports EBADF.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, 0) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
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
    let wanted = chosen(std::env::var_os("A22X_HEADSET"));
    let selected = wanted
        .map_err(at("chosen address"))
        .and_then(|w| select(dump, record, w.as_deref()));
    let selected = match selected {
        Ok(selected) => selected,
        Err(Failure { step, error }) => {
            note(
                libc::LOG_WARNING,
                &format!("voice stays on the phone: {step}: {error}"),
            );
            return ExitCode::FAILURE;
        }
    };
    if sound_end(std::env::var_os("A22X_HFP_SOUND")).is_err() {
        return ExitCode::FAILURE;
    }
    // Preserve the PID: the caller checks the PCM owner and continues the
    // single-byte protocol over the original stdin/stdout.
    let _ = Command::new(bridge)
        .env_remove("A22X_HEADSET")
        .args(selected.serials.map(|s| s.to_string()))
        .exec();
    // Successful exec never returns. Keep all diagnostics off the pipes.
    ExitCode::FAILURE
}
