// SPDX-License-Identifier: GPL-2.0-or-later
//! Linux adapter for the fixed service entry point. No shell, alternate root
//! or retries. A refused check names no device or file; a failed step of the
//! start names itself.
use a22x_conn_selector_native::{
    bring_up, run, Denied, Io, Kernel, Metadata, Result, Setup, BASE, WMT,
};
use std::ffi::{CStr, CString};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::process::{Command, ExitCode, Stdio};
use std::time::Duration;

const LAUNCHER_DEVICE: &str = "/dev/stpwmt";

struct Linux;

fn text(bytes: &[libc::c_char]) -> Result<String> {
    let bytes = bytes.iter().map(|&v| v as u8).collect::<Vec<_>>();
    CStr::from_bytes_until_nul(&bytes)
        .map_err(|_| Denied)?
        .to_str()
        .map(str::to_owned)
        .map_err(|_| Denied)
}

fn timestamp(seconds: i64, nanos: i64) -> i128 {
    i128::from(seconds) * 1_000_000_000 + i128::from(nanos)
}

impl Io for Linux {
    fn uname(&mut self) -> Result<Kernel> {
        // Keep even the unused tail of each fixed-size C string initialized.
        let mut raw = MaybeUninit::<libc::utsname>::zeroed();
        // SAFETY: uname writes the caller-provided structure on success.
        let info = unsafe {
            if libc::uname(raw.as_mut_ptr()) != 0 {
                return Err(Denied);
            }
            raw.assume_init()
        };
        Ok(Kernel {
            machine: text(&info.machine)?,
            release: text(&info.release)?,
            version: text(&info.version)?,
        })
    }

    fn meta(&mut self, path: &str) -> Result<Option<Metadata>> {
        let data = match fs::symlink_metadata(path) {
            Ok(data) => data,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(Denied),
        };
        Ok(Some(Metadata {
            device: data.dev(),
            inode: data.ino(),
            mode: data.mode(),
            links: data.nlink(),
            uid: data.uid(),
            gid: data.gid(),
            size: data.size(),
            access_seconds: data.atime(),
            modified_ns: timestamp(data.mtime(), data.mtime_nsec()),
            changed_ns: timestamp(data.ctime(), data.ctime_nsec()),
        }))
    }

    fn entries(&mut self, path: &str) -> Result<Vec<String>> {
        // A sixth name is already sufficient to reject the view.
        let mut names = fs::read_dir(path)
            .map_err(|_| Denied)?
            .take(6)
            .map(|entry| {
                entry
                    .map_err(|_| Denied)?
                    .file_name()
                    .into_string()
                    .map_err(|_| Denied)
            })
            .collect::<Result<Vec<_>>>()?;
        names.sort_unstable();
        Ok(names)
    }

    fn readonly(&mut self, path: &str) -> Result<bool> {
        let path = CString::new(path).map_err(|_| Denied)?;
        let mut raw = MaybeUninit::<libc::statvfs>::zeroed();
        // SAFETY: path is NUL-terminated, raw is writable and read only if
        // statvfs reports success.
        let flags = unsafe {
            if libc::statvfs(path.as_ptr(), raw.as_mut_ptr()) != 0 {
                return Err(Denied);
            }
            raw.assume_init().f_flag
        };
        Ok(flags & libc::ST_RDONLY != 0)
    }

    fn read(&mut self, path: &str, limit: usize) -> Result<Vec<u8>> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .map_err(|_| Denied)?;
        if !file.metadata().map_err(|_| Denied)?.is_file() {
            return Err(Denied);
        }
        let mut data = Vec::new();
        // Leave room for SHA-256 padding without doubling the largest input.
        data.try_reserve_exact(limit.checked_add(72).ok_or(Denied)?)
            .map_err(|_| Denied)?;
        file.take(limit as u64 + 1)
            .read_to_end(&mut data)
            .map_err(|_| Denied)?;
        if data.is_empty() || data.len() > limit {
            return Err(Denied);
        }
        Ok(data)
    }

    fn start(&mut self) -> Result<()> {
        bring_up(&mut Modules)
    }
}

struct Modules;

fn step<E: std::fmt::Display>(name: &str, result: std::result::Result<(), E>) -> Result<()> {
    result.map_err(|e| {
        eprintln!("a22x-conn-select: {name}: {e}");
        Denied
    })
}

fn program(path: &str, args: &[&str]) -> std::result::Result<(), String> {
    match Command::new(path).args(args).stdin(Stdio::null()).status() {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(status.to_string()),
        Err(e) => Err(e.to_string()),
    }
}

fn insert(module: &str, options: &str) -> std::io::Result<()> {
    let file = fs::File::open(format!("{BASE}/{module}.ko"))?;
    let options = CString::new(options)?;
    // SAFETY: an open descriptor, a NUL-terminated live string and no flags.
    let status = unsafe {
        libc::syscall(
            libc::SYS_finit_module,
            file.as_raw_fd(),
            options.as_ptr(),
            0,
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// The running service holds the device through which it gets requests.
fn launcher_ready() -> bool {
    let main = Command::new("systemctl")
        .args(["show", "-P", "MainPID", "a22x-wmt-launcher.service"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    let Some(pid) = main
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .and_then(|text| text.trim().parse::<u32>().ok())
        .filter(|pid| *pid > 1)
    else {
        return false;
    };
    fs::read_dir(format!("/proc/{pid}/fd")).is_ok_and(|mut list| {
        list.any(|fd| {
            fd.and_then(|fd| fs::read_link(fd.path()))
                .is_ok_and(|target| target.as_os_str() == LAUNCHER_DEVICE)
        })
    })
}

impl Setup for Modules {
    fn loaded(&mut self, module: &str) -> Result<bool> {
        fs::exists(format!("/sys/module/{module}")).map_err(|_| Denied)
    }
    fn insert(&mut self, module: &str, options: &str) -> Result<()> {
        step(module, insert(module, options))
    }
    fn firmware(&mut self) -> Result<()> {
        let jobs = ["load", "hwinit", "soc", "set", "adie", "init"];
        step("firmware", program(WMT, &jobs))
    }
    fn launcher(&mut self) {
        let unit = ["start", "a22x-wmt-launcher.service"];
        let _ = step("launcher", program("systemctl", &unit));
        // It opens its device within some 10 ms. Without it wait as before.
        for _ in 0..50 {
            if launcher_ready() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    fn wifi(&mut self) -> Result<()> {
        let device = OpenOptions::new().write(true).open("/dev/wmtWifi");
        step("Wi-Fi", device.and_then(|mut f| f.write_all(b"1\n")))
    }
    fn address(&mut self) -> Option<String> {
        fs::read_to_string(format!("{BASE}/bt_addr")).ok()
    }
    fn chip(&mut self) -> Option<Vec<u8>> {
        fs::read("/sys/block/mmcblk0/device/cid").ok()
    }
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().take(3).collect();
    // SAFETY: geteuid takes no arguments and cannot fail.
    let uid = unsafe { libc::geteuid() };
    if run(&mut Linux, &args, uid).is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
