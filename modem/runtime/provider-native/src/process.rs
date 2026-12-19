// SPDX-License-Identifier: GPL-2.0-or-later
use crate::{unit_fields, Result, Units};
use std::ffi::CString;
use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
const INVALID: &str = "unverified-system-bus";

/// The reason, with its place written to the journal (many checks share it).
#[track_caller]
fn invalid() -> &'static str {
    eprintln!(
        "a22x bus check refused ({INVALID}) at {}",
        std::panic::Location::caller()
    );
    INVALID
}
const DIRECTORY: i32 = libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW;
const FIELDS: [&str; 6] = [
    "LoadState",
    "ActiveState",
    "MainPID",
    "Type",
    "FragmentPath",
    "DropInPaths",
];

fn at(root: &File, name: &str, flags: i32) -> io::Result<File> {
    // Every component is a fixed basename or the validated decimal PID.
    let name = CString::new(name).map_err(|_| io::ErrorKind::InvalidInput)?;
    // SAFETY: root stays live, name is NUL terminated, no O_CREAT is used.
    let fd = unsafe { libc::openat(root.as_raw_fd(), name.as_ptr(), flags | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: successful openat returned a new descriptor owned by us.
    Ok(unsafe { File::from_raw_fd(fd) })
}
fn same(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

/// The fourth field of /proc/PID/stat; the name in brackets may hold spaces.
fn parent_of(stat: &[u8]) -> Option<u32> {
    let close = stat.iter().rposition(|b| *b == b')')?;
    let rest = std::str::from_utf8(stat.get(close + 1..)?).ok()?;
    let mut fields = rest.split_ascii_whitespace();
    fields.next()?;
    fields.next()?.parse().ok()
}

/// A unit file of the distribution's packages, not of the administrator.
fn vendor(path: &str) -> bool {
    ["/usr/lib/systemd/system/", "/lib/systemd/system/"]
        .iter()
        .any(|dir| {
            path.strip_prefix(dir)
                .is_some_and(|rest| !rest.is_empty() && !rest.contains(".."))
        })
}

fn valid_argv(raw: &[u8], broker: bool) -> bool {
    if raw.len() > 1024 {
        return false;
    }
    let Some(bytes) = raw.strip_suffix(&[0]) else {
        return false;
    };
    let mut args = bytes.split(|&v| v == 0);
    if broker {
        // Its launcher passes its own options; the unit is checked instead.
        return matches!(
            args.next(),
            Some(
                b"/usr/bin/dbus-broker"
                    | b"dbus-broker"
                    | b"/usr/bin/dbus-broker-launch"
                    | b"dbus-broker-launch"
            )
        );
    }
    // argv[0] is a name only (Ubuntu's unit passes "@dbus-daemon").
    if !matches!(
        args.next(),
        Some(b"/usr/bin/dbus-daemon" | b"dbus-daemon" | b"@dbus-daemon")
    ) {
        return false;
    }
    let mut seen = 0u8;
    for arg in args {
        let bit = match arg {
            b"--system" => 1,
            b"--address=systemd:" => 2,
            b"--systemd-activation" => 4,
            b"--nofork" => 8,
            b"--nopidfile" => 16,
            b"--syslog-only" => 32,
            _ => return false,
        };
        if seen & bit != 0 {
            return false;
        }
        seen |= bit;
    }
    seen & 7 == 7
}
/// Which daemon runs as PID (true: dbus-broker) and its parent.
fn process(root: &Path, owner: u32, pid: &str) -> Result<(bool, u32)> {
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(DIRECTORY)
        .open(root)
        .map_err(|_| invalid())?;
    let directory = |name| at(&dir, name, DIRECTORY).map_err(|_| invalid());
    let pid_dir = || at(&directory("proc")?, pid, DIRECTORY).map_err(|_| invalid());
    let proc = pid_dir()?;
    let before = proc.metadata().map_err(|_| invalid())?;
    let bin = at(&directory("usr")?, "bin", DIRECTORY).map_err(|_| invalid())?;
    // proc/PID/exe is the sole link that must be followed to prove identity.
    let actual = at(&proc, "exe", libc::O_PATH)
        .and_then(|f| f.metadata())
        .map_err(|_| invalid())?;
    // dbus-broker's driver reports its launcher's PID.
    let (broker, trusted) = ["dbus-daemon", "dbus-broker", "dbus-broker-launch"]
        .iter()
        .enumerate()
        .find_map(|(i, name)| {
            let m = at(&bin, name, libc::O_PATH | libc::O_NOFOLLOW)
                .and_then(|f| f.metadata())
                .ok()?;
            same(&actual, &m).then_some((i >= 1, m))
        })
        .ok_or_else(invalid)?;
    if !trusted.is_file() || trusted.uid() != owner || trusted.mode() & 0o6022 != 0 {
        return Err("untrusted-file".into());
    }
    if trusted.nlink() != 1 {
        return Err("aliased-file".into());
    }
    if trusted.mode() & 0o111 == 0 {
        return Err(invalid().into());
    }
    let cmdline = at(
        &proc,
        "cmdline",
        libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW,
    )
    .map_err(|_| invalid())?;
    if !cmdline.metadata().map_err(|_| invalid())?.is_file() {
        return Err(invalid().into());
    }
    let mut bytes = Vec::with_capacity(1025);
    cmdline
        .take(1025)
        .read_to_end(&mut bytes)
        .map_err(|_| invalid())?;
    let mut stat = Vec::with_capacity(1025);
    at(
        &proc,
        "stat",
        libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW,
    )
    .and_then(|f| f.take(1024).read_to_end(&mut stat))
    .map_err(|_| invalid())?;
    let parent = parent_of(&stat).ok_or_else(invalid)?;
    if !valid_argv(&bytes, broker) || !same(&before, &pid_dir()?.metadata().map_err(|_| invalid())?)
    {
        return Err(invalid().into());
    }
    Ok((broker, parent))
}

pub fn system_bus_activation(
    units: &mut impl Units,
    root: &Path,
    owner: u32,
    daemon_pid: u32,
    manager_pid: u32,
) -> Result<()> {
    if daemon_pid <= 1 || manager_pid != 1 {
        return Err(invalid().into());
    }
    let pid = daemon_pid.to_string();
    // dbus.service, or the alias of dbus-broker.service, as its package ships
    // it. Its main process is the bus or (dbus-broker) the bus's parent.
    let mut fields = || -> Result<[String; 6]> {
        let f = unit_fields(units, "dbus.service", &FIELDS)?;
        let fine = f.len() == FIELDS.len()
            && f[0] == "loaded"
            && f[1] == "active"
            && matches!(f[3].as_str(), "notify" | "notify-reload")
            && vendor(&f[4])
            && (f[5].is_empty() || f[5].split(' ').all(vendor));
        if fine {
            Ok(f)
        } else {
            Err(invalid().into())
        }
    };
    let before = fields()?;
    let (broker, parent) = process(root, owner, &pid)?;
    let main = before[2].parse::<u32>().map_err(|_| invalid())?;
    if !(main == daemon_pid || (broker && main == parent && main > 1)) || fields()? != before {
        return Err(invalid().into());
    }
    Ok(())
}
