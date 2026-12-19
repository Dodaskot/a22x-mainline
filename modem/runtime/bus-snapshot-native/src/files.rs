// SPDX-License-Identifier: GPL-2.0-or-later
//! Only the kernel's proc/PID/exe link may be followed. No path, owner,
//! executable, bus address or alternate proc root is a runtime option.
use crate::{need, wire::Wire, Result, BAD};
use a22x_admission_native::FileId;
use dbus::channel::Channel;
use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

pub(super) trait Host {
    type Link: Wire;
    fn socket(&self) -> Result<Node>;
    fn connect(&self) -> Result<Self::Link>;
    fn process(&self, pid: u32) -> Result<Process>;
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Node {
    pub id: FileId,
    pub uid: u32,
    pub mode: u32,
    pub links: u64,
    pub size: u64,
    pub stamp: u64,
}
impl Node {
    fn read(fd: &File) -> Result<Self> {
        let info = fd.metadata().map_err(|_| BAD)?;
        Ok(Self {
            id: FileId {
                dev: info.dev(),
                ino: info.ino(),
            },
            uid: info.uid(),
            mode: info.mode(),
            links: info.nlink(),
            size: info.len(),
            stamp: stamp(info.ctime(), info.ctime_nsec())?,
        })
    }
    fn kind(&self, kind: u32) -> bool {
        self.mode & libc::S_IFMT == kind && self.id.ino != 0
    }
    fn protected(&self) -> bool {
        self.uid == 0 && self.mode & 0o6022 == 0
    }
    pub fn trusted(&self) -> bool {
        self.kind(libc::S_IFREG)
            && self.protected()
            && self.mode & 0o111 != 0
            && self.links == 1
            && self.stamp > 0
            && self.size > 0
    }
    pub fn socket(&self) -> bool {
        // A system socket can be connectable by ordinary clients. Its
        // directory and ownership, not the socket's write bits, pin the name.
        self.kind(libc::S_IFSOCK) && self.uid == 0 && self.links == 1 && self.stamp > 0
    }
    fn directory(&self) -> bool {
        self.kind(libc::S_IFDIR) && self.protected()
    }
}

fn stamp(seconds: i64, ns: i64) -> Result<u64> {
    need((0..1_000_000_000).contains(&ns), BAD)?;
    u64::try_from(i128::from(seconds) * 1_000_000_000 + i128::from(ns)).map_err(|_| BAD)
}

#[derive(PartialEq, Eq)]
pub(super) struct Process {
    pub pid_dir: FileId,
    pub exe: FileId,
    pub binary: Node,
    pub argv: Vec<u8>,
    /// The parent process: with dbus-broker the unit's main process is its
    /// launcher, and the bus itself is the launcher's child.
    pub parent: u32,
    /// /usr/bin/dbus-broker rather than /usr/bin/dbus-daemon.
    pub broker: bool,
}

/// The two system bus implementations, both read from /usr/bin only.
/// dbus-broker's driver reports its launcher's PID (the unit's main process).
pub(super) const DAEMONS: [&str; 3] = ["dbus-daemon", "dbus-broker", "dbus-broker-launch"];

/// The fourth field of /proc/PID/stat; the name in brackets may hold spaces.
pub(super) fn parent_of(stat: &[u8]) -> Option<u32> {
    let close = stat.iter().rposition(|b| *b == b')')?;
    let rest = std::str::from_utf8(stat.get(close + 1..)?).ok()?;
    let mut fields = rest.split_ascii_whitespace();
    fields.next()?;
    fields.next()?.parse().ok()
}
impl Process {
    pub fn verify(&self) -> Result<()> {
        need(
            self.pid_dir.ino != 0 && self.binary.trusted() && self.exe == self.binary.id,
            BAD,
        )?;
        need(self.argv.len() <= 1024, BAD)?;
        let mut args = self.argv.strip_suffix(&[0]).ok_or(BAD)?.split(|b| *b == 0);
        if self.broker {
            // Its launcher passes its own options; the unit is checked instead.
            return need(
                matches!(
                    args.next(),
                    Some(
                        b"/usr/bin/dbus-broker"
                            | b"dbus-broker"
                            | b"/usr/bin/dbus-broker-launch"
                            | b"dbus-broker-launch"
                    )
                ),
                BAD,
            );
        }
        // The program is the verified /usr/bin/dbus-daemon (exe above);
        // argv[0] is only its name: Ubuntu's unit passes "@dbus-daemon".
        need(
            matches!(
                args.next(),
                Some(b"/usr/bin/dbus-daemon" | b"dbus-daemon" | b"@dbus-daemon")
            ),
            BAD,
        )?;
        let mut flags = 0u8;
        for arg in args {
            let bit = match arg {
                b"--system" => 1,
                b"--address=systemd:" => 2,
                b"--systemd-activation" => 4,
                b"--nofork" => 8,
                b"--nopidfile" => 16,
                b"--syslog-only" => 32,
                _ => return Err(BAD),
            };
            need(flags & bit == 0, BAD)?;
            flags |= bit;
        }
        need(flags & 7 == 7, BAD)
    }
}

const DIR: i32 = libc::O_DIRECTORY | libc::O_PATH | libc::O_NOFOLLOW;
/// A refused open names the place that asked for the file.
#[track_caller]
fn open(parent: &File, name: &str, flags: i32) -> Result<File> {
    let file = try_open(parent, name, flags);
    need(file.is_some(), BAD)?;
    file.ok_or(BAD)
}
/// Without a journal line: for files that may be absent, such as the
/// daemon of the other bus implementation (no dbus-daemon on Fedora).
fn try_open(parent: &File, name: &str, flags: i32) -> Option<File> {
    // All components are static basenames or the canonical decimal PID.
    let name = CString::new(name).ok()?;
    // SAFETY: parent is live, name is NUL terminated, no O_CREAT is used.
    let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags | libc::O_CLOEXEC) };
    // SAFETY: openat returned a fresh descriptor owned by the caller.
    (fd >= 0).then(|| unsafe { File::from_raw_fd(fd) })
}
fn root() -> Result<File> {
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(DIR)
        .open("/")
        .map_err(|_| BAD)?;
    need(Node::read(&dir)?.directory(), BAD)?;
    Ok(dir)
}
fn dir(parent: &File, name: &str) -> Result<File> {
    let d = open(parent, name, DIR)?;
    need(Node::read(&d)?.directory(), BAD)?;
    Ok(d)
}
fn procfs(fd: &File) -> Result<()> {
    let mut f = MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: the live fd and the writable statfs have the required lifetimes.
    let ok = unsafe { libc::fstatfs(fd.as_raw_fd(), f.as_mut_ptr()) };
    need(ok == 0, BAD)?;
    // SAFETY: successful fstatfs initialized the structure.
    need(
        // f_type is i64 in glibc and u64 in musl: compare the bits (W10).
        unsafe { f.assume_init() }.f_type as u64 == libc::PROC_SUPER_MAGIC as u64,
        BAD,
    )
}

pub(super) struct Linux;
impl Host for Linux {
    type Link = Channel;
    fn socket(&self) -> Result<Node> {
        let dbus = dir(&dir(&root()?, "run")?, "dbus")?;
        Node::read(&open(
            &dbus,
            "system_bus_socket",
            libc::O_PATH | libc::O_NOFOLLOW,
        )?)
    }
    fn connect(&self) -> Result<Channel> {
        Channel::open_private("unix:path=/run/dbus/system_bus_socket").map_err(|_| BAD)
    }
    fn process(&self, pid: u32) -> Result<Process> {
        need(pid > 1, BAD)?;
        let root = root()?;
        let proc = dir(&root, "proc")?;
        procfs(&proc)?;
        let pid = pid.to_string();
        let process = open(&proc, &pid, DIR)?;
        procfs(&process)?;
        let pid_dir = Node::read(&process)?.id;
        let bin = dir(&dir(&root, "usr")?, "bin")?;
        let exe = open(&process, "exe", libc::O_PATH)?;
        let running = Node::read(&exe)?;
        let mut found = None;
        for (i, name) in DAEMONS.iter().enumerate() {
            let Some(file) = try_open(&bin, name, libc::O_PATH | libc::O_NOFOLLOW) else {
                continue;
            };
            let node = Node::read(&file)?;
            if node == running {
                found = Some((i, file, node));
                break;
            }
        }
        let (kind, trusted, binary) = found.ok_or(BAD)?;
        need(binary.trusted(), BAD)?;
        let cmdline = open(
            &process,
            "cmdline",
            libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW,
        )?;
        procfs(&cmdline)?;
        let cmd = Node::read(&cmdline)?;
        need(cmd.kind(libc::S_IFREG) && cmd.id.dev == pid_dir.dev, BAD)?;
        let mut argv = Vec::with_capacity(1025);
        cmdline.take(1025).read_to_end(&mut argv).map_err(|_| BAD)?;
        let stat = open(
            &process,
            "stat",
            libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW,
        )?;
        procfs(&stat)?;
        let mut text = Vec::with_capacity(1025);
        stat.take(1024).read_to_end(&mut text).map_err(|_| BAD)?;
        let parent = parent_of(&text).ok_or(BAD)?;
        need(
            Node::read(&open(&proc, &pid, DIR)?)?.id == pid_dir
                && Node::read(&open(&process, "exe", libc::O_PATH)?)? == binary
                && Node::read(&trusted)? == binary,
            BAD,
        )?;
        Ok(Process {
            pid_dir,
            exe: Node::read(&exe)?.id,
            binary,
            argv,
            parent,
            broker: kind >= 1,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_broker_names_itself_and_any_options() {
        let p = |argv: &[u8], broker| Process {
            pid_dir: FileId { dev: 1, ino: 2 },
            exe: FileId { dev: 1, ino: 3 },
            binary: Node {
                id: FileId { dev: 1, ino: 3 },
                mode: libc::S_IFREG | 0o755,
                uid: 0,
                size: 10,
                stamp: 1,
                links: 1,
            },
            argv: argv.to_vec(),
            parent: 19,
            broker,
        };
        assert!(p(
            b"/usr/bin/dbus-broker\0--log\x004\0--controller\x009\0",
            true
        )
        .verify()
        .is_ok());
        assert!(p(b"dbus-broker\0", true).verify().is_ok());
        assert!(p(b"/tmp/dbus-broker\0", true).verify().is_err());
        assert!(p(b"/usr/bin/dbus-broker\0", false).verify().is_err());
        assert!(p(
            b"/usr/bin/dbus-daemon\0--system\0--address=systemd:\0--systemd-activation\0",
            false
        )
        .verify()
        .is_ok());
        // Ubuntu's unit: ExecStart=@/usr/bin/dbus-daemon @dbus-daemon --system ...
        for name in [&b"dbus-daemon"[..], b"@dbus-daemon"] {
            let argv = [name, b"\0--system\0--address=systemd:\0--systemd-activation\0"].concat();
            assert!(p(&argv, false).verify().is_ok());
        }
        for name in [&b"/tmp/dbus-daemon"[..], b"@other", b"dbus-daemon.real"] {
            let argv = [name, b"\0--system\0--address=systemd:\0--systemd-activation\0"].concat();
            assert!(p(&argv, false).verify().is_err());
        }
        assert!(crate::wire::vendor(
            "/usr/lib/systemd/system/dbus-broker.service"
        ));
        assert!(crate::wire::vendor(
            "/lib/systemd/system/dbus.service.d/x.conf"
        ));
        assert!(!crate::wire::vendor("/etc/systemd/system/dbus.service"));
        assert!(!crate::wire::vendor(
            "/usr/lib/systemd/system/../../../etc/x"
        ));
    }

    #[test]
    fn require_trusted_parents_and_exact_nanosecond_stamps() {
        let d = Node {
            id: FileId { dev: 1, ino: 2 },
            mode: libc::S_IFDIR | 0o755,
            uid: 0,
            size: 4096,
            stamp: 1,
            links: 2,
        };
        assert!(d.directory());
        for mode in [
            libc::S_IFDIR | 0o775,
            libc::S_IFDIR | 0o757,
            libc::S_IFLNK | 0o755,
            libc::S_IFREG | 0o755,
        ] {
            assert!(!Node { mode, ..d }.directory());
        }
        assert!(!Node { uid: 1, ..d }.directory());
        assert_eq!(parent_of(b"20 (dbus-broker) S 19 20 20 0"), Some(19));
        assert_eq!(parent_of(b"20 (a) b) c) S 7 1"), Some(7));
        assert_eq!(parent_of(b"20 dbus S"), None);
        assert_eq!(stamp(2, 34), Ok(2_000_000_034));
        for (sec, ns) in [
            (0, -1),
            (-1, 500_000_000),
            (1, 1_000_000_000),
            (i64::MAX, 0),
        ] {
            assert_eq!(stamp(sec, ns), Err(BAD));
        }
    }
}
