//! Root resolves the primary group, then starts the same ELF in a clean
//! process as the selected desktop user. The child opens its own system bus.
use crate::Notice;
use std::{
    fs, io,
    mem::MaybeUninit,
    os::unix::process::CommandExt,
    process::{Child, Command, Stdio},
    ptr, thread,
    time::{Duration, Instant},
};

fn primary_gid(uid: u32) -> Option<u32> {
    let mut buffer = vec![0; 1024];
    loop {
        let mut pwd = MaybeUninit::uninit();
        let mut result = ptr::null_mut();
        // SAFETY: pwd, result, and the exact buffer extent remain valid
        // through the call. Only read the gid on a successful match.
        let error = unsafe {
            libc::getpwuid_r(
                uid,
                pwd.as_mut_ptr(),
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut result,
            )
        };
        match error {
            0 if result == pwd.as_mut_ptr() => {
                // SAFETY: getpwuid_r succeeded and returned the supplied record.
                let pwd = unsafe { pwd.assume_init() };
                return (pwd.pw_uid == uid && pwd.pw_gid != u32::MAX).then_some(pwd.pw_gid);
            }
            libc::ERANGE if buffer.len() < 1 << 20 => buffer.resize(buffer.len() * 2, 0),
            _ => return None,
        }
    }
}

// This process is single-threaded. Mark even non-CLOEXEC descriptors passed
// by the caller before spawning. Stdio is redirected separately below.
fn close_on_exec() -> Option<()> {
    // SAFETY: only numeric fd bounds and flags are passed to the kernel.
    if unsafe {
        libc::syscall(
            libc::SYS_close_range,
            3u32,
            u32::MAX,
            libc::CLOSE_RANGE_CLOEXEC,
        )
    } == 0
    {
        return Some(());
    }
    // Older kernels may not have close_range or its CLOEXEC flag.
    for entry in fs::read_dir("/proc/self/fd").ok()? {
        let fd: i32 = entry.ok()?.file_name().to_str()?.parse().ok()?;
        // SAFETY: F_SETFD takes an integer argument and retains no references.
        if fd >= 3 && unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return None;
        }
    }
    Some(())
}

fn command(session: &str, notice: Notice<'_>) -> Command {
    // /proc/self/exe pins the running binary even when the installation
    // directory is root-only or an update has replaced the directory entry.
    let mut cmd = Command::new("/proc/self/exe");
    cmd.env_clear()
        .env("PATH", "/bin:/usr/bin")
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .args([
            "--deliver",
            session,
            notice.kind.name(),
            notice.title,
            notice.text,
        ]);
    cmd
}

fn wait(mut child: Child, timeout: Duration) -> Option<()> {
    let start = Instant::now();
    let mut delay = Duration::from_millis(1);
    while let Some(left) = timeout.checked_sub(start.elapsed()) {
        match child.try_wait() {
            Ok(Some(status)) => return status.success().then_some(()),
            Ok(None) => thread::sleep(left.min(delay)),
            Err(_) => break,
        }
        delay = (delay * 2).min(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

pub(crate) fn send(uid: u32, session: &str, notice: Notice<'_>) -> Option<()> {
    let gid = primary_gid(uid)?;
    close_on_exec()?;
    let mut cmd = command(session, notice);
    // SAFETY: only async-signal-safe operations between fork and exec.
    // Drop supplementary groups first, then all three group and user IDs.
    // No failure may fall through to exec with the caller's privileges.
    unsafe {
        cmd.pre_exec(move || {
            if libc::setgroups(0, ptr::null()) != 0
                || libc::setresgid(gid, gid, gid) != 0
                || libc::setresuid(uid, uid, uid) != 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    wait(cmd.spawn().ok()?, Duration::from_secs(7))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Kind;
    use std::ffi::OsStr;

    #[test]
    fn clean_self_exec_keeps_the_message_in_separate_arguments() {
        let notice = Notice {
            kind: Kind::Modem,
            title: "Тест",
            text: "two\nlines",
        };
        let cmd = command("active", notice);
        assert_eq!(cmd.get_program(), "/proc/self/exe");
        assert_eq!(cmd.get_current_dir(), Some(std::path::Path::new("/")));
        assert!(cmd
            .get_args()
            .eq(["--deliver", "active", "modem", "Тест", "two\nlines"]));
        assert!(cmd
            .get_envs()
            .eq([(OsStr::new("PATH"), Some(OsStr::new("/bin:/usr/bin")))]));
    }
}
