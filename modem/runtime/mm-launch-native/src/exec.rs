// SPDX-License-Identifier: GPL-2.0-or-later
//! One explicit Linux transfer, with no inherited command, address or path.
use crate::{
    image::Identity, require, Boundary, FileId, Invocation, Plan, Result, Stamp, LAUNCHER, ROOT,
};
use a22x_admission_native::sha256;
use std::convert::Infallible;
use std::ffi::{CStr, CString};
use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::ptr;

const ENVIRONMENT: [&CStr; 6] = [
    c"A22X_RUNTIME=/run/a22x-selected",
    c"A22X_SIM2_AUTOMATIC=1",
    c"A22X_SIM2_PROFILES=initial",
    c"A22X_SIM2_SIGNAL=1",
    c"A22X_SIM2_NMDEV=1",
    c"A22X_PERSIM=1",
];

#[derive(Clone, Copy)]
struct Descriptor {
    fd: i32,
    stamp: Stamp,
    size: u64,
    links: u64,
    mode: u32,
    uid: u32,
    gid: u32,
    flags: i32,
    fd_flags: i32,
}

impl Descriptor {
    fn verify(self, id: Stamp, size: u64) -> Result<()> {
        require(
            self.fd > 2
                && self.stamp == id
                && self.size == size
                && self.links == 1
                && self.mode == (libc::S_IFREG | 0o755)
                && self.uid == 0
                && self.gid == 0
                && self.flags >= 0
                && self.flags & (libc::O_ACCMODE | libc::O_PATH | libc::O_NOFOLLOW)
                    == (libc::O_RDONLY | libc::O_NOFOLLOW)
                && self.fd_flags == libc::FD_CLOEXEC,
            "mm-exec-identity",
        )
    }
}

fn verify_fd(file: &File, expected: &Identity) -> Result<()> {
    let descriptor = file.as_raw_fd();
    let m = file.metadata().map_err(|_| "mm-exec-stat")?;
    let timestamp = m
        .ctime()
        .checked_mul(1_000_000_000)
        .and_then(|v| v.checked_add(m.ctime_nsec()))
        .and_then(|v| u64::try_from(v).ok())
        .ok_or("mm-exec-stamp")?;
    let current = Stamp {
        id: FileId {
            dev: m.dev(),
            ino: m.ino(),
        },
        ctime_ns: timestamp,
    };
    // SAFETY: File owns the descriptor. Neither query mutates it nor uses
    // extra arguments, and no ownership is transferred here.
    let (flags, fd_flags) = unsafe {
        (
            libc::fcntl(descriptor, libc::F_GETFL),
            libc::fcntl(descriptor, libc::F_GETFD),
        )
    };
    Descriptor {
        fd: descriptor,
        stamp: current,
        size: m.size(),
        links: m.nlink(),
        mode: m.mode(),
        uid: m.uid(),
        gid: m.gid(),
        flags,
        fd_flags,
    }
    .verify(expected.executable, expected.size)
}

pub(super) fn transfer(
    call: Invocation,
    send: impl FnOnce([&CStr; 4], [&CStr; 6]) -> Result<Infallible>,
) -> Result<Infallible> {
    let [path, service, flag, run] = call.argv().map(CString::new);
    let args = [path, service, flag, run].map(|s| s.expect("fixed argv and decimal run"));
    send(args.each_ref().map(CString::as_c_str), ENVIRONMENT)
}

impl Plan {
    /// Only the dedicated single-threaded BOOT launcher may call this.
    /// The caller retains its verified directory and journal observations
    /// until this call returns. The open ELF must not be writable by any
    /// untrusted actor. A returned error is final. No fork or retry.
    pub fn exec<'s>(
        self,
        file: File,
        final_capture: impl FnOnce() -> Result<Boundary<'s>>,
    ) -> Result<Infallible> {
        require(
            cfg!(all(target_os = "linux", target_arch = "aarch64", not(test))),
            "unsupported-launch",
        )?;
        let image = self.before.checked.tree;
        verify_fd(&file, &image)?;
        let mut bytes = vec![0; image.size as usize];
        file.read_exact_at(&mut bytes, 0)
            .map_err(|_| "mm-exec-read")?;
        require(sha256(bytes) == image.elf, "mm-exec-elf")?;
        verify_fd(&file, &image)?;
        let current = final_capture()?;
        // SAFETY: these are argument-free Linux identity queries.
        let (uid, euid) = unsafe { (libc::getuid(), libc::geteuid()) };
        require(
            uid == 0
                && euid == 0
                && current.context.pid == std::process::id()
                && std::env::args_os().eq([std::ffi::OsString::from(LAUNCHER)])
                && std::env::var_os("A22X_RUNTIME").as_deref() == Some(std::ffi::OsStr::new(ROOT)),
            "wrong-launch-process",
        )?;
        let call = self.check(&current)?;
        transfer(call, |args, env| {
            let mut argv = args.map(CStr::as_ptr).to_vec();
            argv.push(ptr::null());
            let mut envp = env.map(CStr::as_ptr).to_vec();
            envp.push(ptr::null());
            // The final identity comparison is on the very descriptor
            // passed to execveat. There is no pathname fallback.
            verify_fd(&file, &image)?;
            // SAFETY: the owned descriptor and all C strings stay alive
            // through this call. Both pointer arrays have one NULL sentinel.
            // A successful transfer cannot return.
            unsafe {
                libc::syscall(
                    libc::SYS_execveat,
                    file.as_raw_fd(),
                    c"".as_ptr(),
                    argv.as_ptr(),
                    envp.as_ptr(),
                    libc::AT_EMPTY_PATH,
                );
            }
            Err("mm-exec-failed")
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_bound_readonly_regular_file_reaches_transfer() {
        let stamp = Stamp {
            id: FileId { dev: 2, ino: 45 },
            ctime_ns: 300,
        };
        let file = Descriptor {
            fd: 7,
            stamp,
            size: 1024,
            links: 1,
            mode: libc::S_IFREG | 0o755,
            uid: 0,
            gid: 0,
            flags: libc::O_RDONLY | libc::O_NOFOLLOW,
            fd_flags: libc::FD_CLOEXEC,
        };
        assert_eq!(file.verify(stamp, 1024), Ok(()));
        for change in 0..15 {
            let mut observed = file;
            match change {
                0 => observed.fd = 2,
                1 => observed.stamp.id.dev += 1,
                2 => observed.stamp.id.ino += 1,
                3 => observed.stamp.ctime_ns += 1,
                4 => observed.size += 1,
                5 => observed.links += 1,
                6 => observed.mode |= 0o020,
                7 => observed.mode = libc::S_IFDIR | 0o755,
                8 => observed.uid = 1,
                9 => observed.gid = 1,
                10 => observed.flags = libc::O_RDONLY,
                11 => observed.flags |= libc::O_RDWR,
                12 => observed.flags |= libc::O_PATH,
                13 => observed.fd_flags = 0,
                _ => observed.flags = -1,
            }
            assert!(observed.verify(stamp, 1024).is_err(), "descriptor {change}");
        }
    }
}
