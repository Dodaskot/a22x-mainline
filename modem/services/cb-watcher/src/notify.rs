//! One pinned helper, with no inherited message channels or caller arguments.
use crate::{Binding, Error, Key, Outcome, Result};
use a22x_cb_service::Alert;
use std::ffi::CString;
use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, FileTypeExt, MetadataExt};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};

const TIMEOUT_NS: u64 = 15_000_000_000;

pub(super) fn check_fd(file: &File, access: i32) -> Result<()> {
    let fd = file.as_raw_fd();
    // SAFETY: fcntl only inspects the live descriptor.
    let (flags, mode) = unsafe {
        (
            libc::fcntl(fd, libc::F_GETFD),
            libc::fcntl(fd, libc::F_GETFL),
        )
    };
    if fd < 3
        || flags < 0
        || flags & libc::FD_CLOEXEC == 0
        || mode < 0
        || mode & (libc::O_PATH | libc::O_ACCMODE) != access
    {
        return Err(Error::Protocol);
    }
    Ok(())
}

#[derive(PartialEq, Eq)]
struct Stamp {
    dev: u64,
    ino: u64,
    len: u64,
    change: (i64, i64),
}

fn stamp(file: &File, uid: u32) -> Result<Stamp> {
    let m = file.metadata().map_err(|_| Error::Aborted)?;
    if !m.is_file()
        || m.nlink() != 1
        || m.uid() != uid
        || m.mode() & 0o7022 != 0
        || m.mode() & 0o100 == 0
    {
        return Err(Error::Protocol);
    }
    Ok(Stamp {
        dev: m.dev(),
        ino: m.ino(),
        len: m.len(),
        change: (m.ctime(), m.ctime_nsec()),
    })
}

fn silent(file: &File) -> Result<()> {
    check_fd(file, libc::O_RDWR)?;
    let m = file.metadata().map_err(|_| Error::Aborted)?;
    #[cfg(test)]
    if m.is_file() && m.nlink() == 0 && m.mode() & 0o7777 == 0o600 {
        // Unit tests exclusively use an unlinked, empty scratch descriptor.
        return Ok(());
    }
    if !m.file_type().is_char_device() || m.rdev() != libc::makedev(1, 3) {
        return Err(Error::Protocol);
    }
    Ok(())
}

// Older Android kernels lack close_range. Prepare the numeric fallback
// before fork. MM must also create new concurrent descriptors with CLOEXEC.
fn inherited_fds() -> Result<Vec<i32>> {
    let mut fds = Vec::new();
    for entry in std::fs::read_dir("/proc/self/fd").map_err(|_| Error::Aborted)? {
        let fd: i32 = entry
            .map_err(|_| Error::Aborted)?
            .file_name()
            .to_str()
            .and_then(|s| s.parse().ok())
            .ok_or(Error::Protocol)?;
        if fd >= 3 {
            fds.push(fd);
        }
    }
    Ok(fds)
}

pub(super) struct Helper {
    program: File,
    uid: u32,
    stamp: Stamp,
    null: File,
}

/// One unidirectional handoff. A missing command or an invalid argument
/// settles just this reservation. The owner never waits here and never
/// attempts a second launch after an ambiguous result.
pub(super) fn notify_user<C, P>(
    arguments: [&str; 3],
    prepare: impl FnOnce([CString; 3]) -> Result<C>,
    launch: impl FnOnce(C) -> std::io::Result<P>,
) -> std::result::Result<P, Outcome> {
    let [Ok(kind), Ok(title), Ok(body)] = arguments.map(CString::new) else {
        return Err(Outcome::Rejected);
    };
    let command = prepare([kind, title, body]).map_err(|_| Outcome::Rejected)?;
    launch(command).map_err(|_| Outcome::Unknown)
}

impl Helper {
    pub fn open(program: File, null: File, uid: u32) -> Result<Self> {
        silent(&null)?;
        check_fd(&program, libc::O_RDONLY)?;
        let stamp = stamp(&program, uid)?;
        let mut magic = [0; 64];
        program
            .read_exact_at(&mut magic, 0)
            .map_err(|_| Error::Protocol)?;
        // MM checks the executable's provenance. Reject a short header,
        // anything other than ELF64 little-endian v1 and non-executables.
        if &magic[..7] != b"\x7fELF\x02\x01\x01"
            || !matches!(u16::from_le_bytes([magic[16], magic[17]]), 2 | 3)
        {
            return Err(Error::Protocol);
        }
        Ok(Self {
            program,
            uid,
            stamp,
            null,
        })
    }

    pub(super) fn arguments(alert: &Alert) -> [&str; 3] {
        ["cell-broadcast", alert.title, &alert.body]
    }

    fn command(&self, [kind, title, body]: [CString; 3]) -> Result<Command> {
        check_fd(&self.program, libc::O_RDONLY)?;
        silent(&self.null)?;
        if stamp(&self.program, self.uid)? != self.stamp {
            return Err(Error::Stale);
        }
        let quiet = || {
            self.null
                .try_clone()
                .map(Stdio::from)
                .map_err(|_| Error::Aborted)
        };
        let path = format!("/proc/self/fd/{}", self.program.as_raw_fd());
        let mut command = Command::new(&path);
        command
            .env_clear()
            .current_dir("/")
            .process_group(0)
            .stdin(quiet()?)
            .stdout(quiet()?)
            .stderr(quiet()?);
        let path = CString::new(path).map_err(|_| Error::Protocol)?;
        let fds = inherited_fds()?;
        // SAFETY: all allocations and conversions happen before fork. Mark
        // descriptors using only integer arguments and async-signal-safe
        // calls. execve receives live NUL-terminated constants and
        // captured CStrings. On failure it returns the OS error, never falls
        // through to PATH search or an execvp shell fallback on ENOEXEC.
        unsafe {
            command.pre_exec(move || {
                if libc::syscall(
                    libc::SYS_close_range,
                    3u32,
                    u32::MAX,
                    libc::CLOSE_RANGE_CLOEXEC,
                ) != 0
                {
                    for &fd in &fds {
                        if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) < 0 {
                            let err = std::io::Error::last_os_error();
                            if err.raw_os_error() != Some(libc::EBADF) {
                                return Err(err);
                            }
                        }
                    }
                }
                let args = [
                    c"a22x-notify".as_ptr(),
                    kind.as_ptr(),
                    title.as_ptr(),
                    body.as_ptr(),
                    std::ptr::null(),
                ];
                let env = [c"PATH=/usr/bin:/bin".as_ptr(), std::ptr::null()];
                libc::execve(path.as_ptr(), args.as_ptr(), env.as_ptr());
                Err(std::io::Error::last_os_error())
            });
        }
        Ok(command)
    }

    pub fn spawn(&self, alert: &Alert, now_ns: u64) -> std::result::Result<Running, Outcome> {
        let child = notify_user(
            Self::arguments(alert),
            |args| self.command(args),
            |mut command| command.spawn(),
        )?;
        Ok(Running {
            key: Key::from(alert),
            end: now_ns.saturating_add(TIMEOUT_NS),
            child,
            stopped: false,
            reaped: false,
        })
    }
}

/// A child retains only its receipt key. All argument buffers are dropped
/// after spawn, including when the child outlives its originating generation.
pub(super) struct Running {
    pub key: Key,
    end: u64,
    child: Child,
    stopped: bool,
    reaped: bool,
}

impl Running {
    pub fn deadline(&self) -> Option<u64> {
        (!self.stopped).then_some(self.end)
    }

    fn stop(&mut self) {
        if self.stopped || self.reaped {
            return;
        }
        self.stopped = true;
        let Ok(pid @ 2..) = i32::try_from(self.child.id()) else {
            return;
        };
        // SAFETY: the still-owned child is the process group leader. This
        // is the only reaper. Its private group includes its delivery child.
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }

    pub fn interrupt(&mut self, owner: Binding) {
        if self.key.owner == owner {
            self.stop();
        }
    }

    pub fn poll(&mut self, now_ns: u64) -> Option<Outcome> {
        match self.child.try_wait() {
            Ok(Some(status)) => {
                self.reaped = true;
                Some(if !self.stopped && status.success() {
                    Outcome::Confirmed
                } else {
                    // notify exit 1 can mean a timeout after Notify succeeded.
                    Outcome::Unknown
                })
            }
            Ok(None) => {
                if now_ns >= self.end {
                    self.stop();
                }
                None
            }
            Err(e) if e.raw_os_error() == Some(libc::ECHILD) => {
                // No longer the owner. Never signal a potentially reused PID.
                self.reaped = true;
                Some(Outcome::Unknown)
            }
            Err(_) => {
                self.stop();
                None
            }
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // MM normally drains via poll. Only destruction with a live child
        // reaches this last-resort cleanup.
        if !self.reaped {
            self.stop();
            let _ = self.child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absent_helper_and_invalid_arguments_never_launch() {
        let missing: std::result::Result<(), Outcome> = notify_user(
            ["cell-broadcast", "test", "synthetic"],
            |_| Err::<(), _>(Error::NotFound),
            |_| panic!("unexpected handoff"),
        );
        assert_eq!(missing, Err(Outcome::Rejected));
        for args in [
            ["cell-broadcast", "test\0", "synthetic"],
            ["cell-broadcast", "test", "synthetic\0"],
        ] {
            let invalid: std::result::Result<(), Outcome> = notify_user(
                args,
                |_| panic!("invalid command"),
                |_: ()| panic!("unexpected handoff"),
            );
            assert_eq!(invalid, Err(Outcome::Rejected));
        }
    }

    #[test]
    fn exact_arguments_are_handed_off_once_even_on_uncertain_result() {
        let args = ["cell-broadcast", "Екстрене сповіщення (тест)", "α\nβ"];
        for failed in [false, true] {
            let mut attempts = 0;
            let result = notify_user(args, Ok, |command| {
                attempts += 1;
                for (field, expected) in command.iter().zip(args) {
                    assert_eq!(field.to_bytes(), expected.as_bytes());
                }
                if failed {
                    Err(std::io::ErrorKind::Interrupted.into())
                } else {
                    Ok(7)
                }
            });
            assert_eq!(attempts, 1);
            assert_eq!(result, if failed { Err(Outcome::Unknown) } else { Ok(7) });
        }
    }
}
