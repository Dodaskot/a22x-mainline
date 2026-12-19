// SPDX-License-Identifier: GPL-2.0-or-later
use crate::{
    account,
    bus::{Link, Port},
    drop_in, need, Result, BAD, DENIED,
};
use dbus::channel::Channel;
use std::ffi::{CStr, CString};
use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::time::Instant;

pub(super) trait Platform {
    type Transport: Port;
    fn local(&self) -> Result<Local>;
    fn socket(&self) -> Result<Stamp>;
    fn open(&self) -> Result<Self::Transport>;
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Stamp(u64, u64, u64, i64, i64);
fn stamp(m: &Metadata) -> Stamp {
    Stamp(m.dev(), m.ino(), m.len(), m.ctime(), m.ctime_nsec())
}
#[derive(PartialEq, Eq)]
pub(super) struct Local {
    pub uid: u32,
    passwd: Stamp,
    groups: Stamp,
    policy: Option<Stamp>,
    socket: Stamp,
}
#[cfg(test)]
impl Stamp {
    pub fn test(epoch: u64) -> Self {
        Stamp(1, epoch, 3, 4, 5)
    }
}
#[cfg(test)]
impl Local {
    pub fn test(uid: u32, epoch: u64) -> Self {
        let token = Stamp(1, 2, 3, 4, 5);
        Self {
            uid,
            passwd: token,
            groups: Stamp(1, epoch, 3, 4, 5),
            policy: None,
            socket: token,
        }
    }
}
const DIR: i32 = libc::O_PATH | libc::O_DIRECTORY;
const MAX: u64 = 1 << 20;
fn at(parent: &File, name: &CStr, flags: i32) -> Result<Option<File>> {
    // SAFETY: parent stays open, name is a fixed NUL-terminated basename.
    // Flags never include O_CREAT and disallow following the final link.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return if io::Error::last_os_error().kind() == io::ErrorKind::NotFound {
            Ok(None)
        } else {
            Err(DENIED)
        };
    }
    // SAFETY: the successful call returned a fresh descriptor.
    Ok(Some(unsafe { File::from_raw_fd(fd) }))
}
fn trusted_dir(mode: u32, uid: u32) -> bool {
    mode & libc::S_IFMT == libc::S_IFDIR && uid == 0 && mode & 0o6022 == 0
}
fn trusted_file(mode: u32, uid: u32, links: u64, len: u64, selector: bool) -> bool {
    mode & libc::S_IFMT == libc::S_IFREG
        && uid == 0
        && links == 1
        && mode & 0o6022 == 0
        && (!selector || matches!(mode & 0o7777, 0o600 | 0o644))
        && len > 0
        && len <= if selector { 256 } else { MAX }
}
fn directory(file: File) -> Result<File> {
    let m = file.metadata().map_err(|_| DENIED)?;
    need(trusted_dir(m.mode(), m.uid()), DENIED)?;
    Ok(file)
}
fn dir(parent: &File, name: &CStr) -> Result<File> {
    directory(at(parent, name, DIR)?.ok_or(DENIED)?)
}
fn read(parent: &File, name: &CStr, selector: bool) -> Result<Option<(String, Stamp)>> {
    let Some(node) = at(parent, name, libc::O_PATH)? else {
        return Ok(None);
    };
    let meta = node.metadata().map_err(|_| DENIED)?;
    let limit = if selector { 256 } else { MAX };
    need(
        trusted_file(meta.mode(), meta.uid(), meta.nlink(), meta.len(), selector),
        DENIED,
    )?;
    let expected = stamp(&meta);
    let mut file = at(parent, name, libc::O_RDONLY | libc::O_NONBLOCK)?.ok_or(DENIED)?;
    let verify = |f: &File| -> Result<()> {
        need(
            stamp(&f.metadata().map_err(|_| DENIED)?) == expected,
            DENIED,
        )
    };
    verify(&file)?;
    let mut bytes = String::new();
    (&mut file)
        .take(limit + 1)
        .read_to_string(&mut bytes)
        .map_err(|_| DENIED)?;
    need(
        bytes.len() as u64 == meta.len() && !bytes.contains('\0'),
        DENIED,
    )?;
    verify(&file)?;
    verify(&at(parent, name, libc::O_PATH)?.ok_or(DENIED)?)?;
    Ok(Some((bytes, expected)))
}
fn root() -> Result<File> {
    // SAFETY: Linux geteuid has no preconditions or failure result.
    need(unsafe { libc::geteuid() } == 0, DENIED)?;
    directory(
        OpenOptions::new()
            .read(true)
            .custom_flags(DIR | libc::O_NOFOLLOW)
            .open("/")
            .map_err(|_| DENIED)?,
    )
}
fn socket_stamp(root: &File) -> Result<Stamp> {
    let dbus = dir(&dir(root, c"run")?, c"dbus")?;
    let socket = at(&dbus, c"system_bus_socket", libc::O_PATH)?
        .ok_or(BAD)?
        .metadata()
        .map_err(|_| BAD)?;
    need(
        socket.file_type().is_socket() && socket.uid() == 0 && socket.nlink() == 1,
        BAD,
    )?;
    Ok(stamp(&socket))
}

/// A type-wide drop-in under the trusted root (drop_in rule): only as root.
pub(super) fn shared_drop_in(path: &str) -> Result<()> {
    shared_at(&root()?, 0, path)
}

/// Every directory from `root` down is the owner's and not writable by
/// group or other; the file is reached without following a link, is a
/// regular file of the owner with one link and no group or other write
/// bit, at most drop_in::MAX_BYTES, and sets only the reviewed keys.
fn shared_at(root: &File, owner: u32, path: &str) -> Result<()> {
    need(drop_in::shared_service(path), BAD)?;
    let (folders, leaf) = path
        .strip_prefix('/')
        .and_then(|p| p.rsplit_once('/'))
        .ok_or(BAD)?;
    let name = |part: &str| CString::new(part).map_err(|_| BAD);
    let owned_dir = |file: &File| -> Result<()> {
        let m = file.metadata().map_err(|_| BAD)?;
        need(m.is_dir() && m.uid() == owner && m.mode() & 0o022 == 0, BAD)
    };
    let mut dir = root.try_clone().map_err(|_| BAD)?;
    owned_dir(&dir)?;
    for part in folders.split('/') {
        dir = at(&dir, &name(part)?, DIR).map_err(|_| BAD)?.ok_or(BAD)?;
        owned_dir(&dir)?;
    }
    let leaf = name(leaf)?;
    let node = at(&dir, &leaf, libc::O_PATH).map_err(|_| BAD)?.ok_or(BAD)?;
    let meta = node.metadata().map_err(|_| BAD)?;
    need(
        meta.mode() & libc::S_IFMT == libc::S_IFREG
            && meta.uid() == owner
            && meta.nlink() == 1
            && meta.mode() & 0o022 == 0
            && meta.len() <= drop_in::MAX_BYTES,
        BAD,
    )?;
    let file = at(
        &dir,
        &leaf,
        libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOCTTY,
    )
    .map_err(|_| BAD)?
    .ok_or(BAD)?;
    need(
        stamp(&file.metadata().map_err(|_| BAD)?) == stamp(&meta),
        BAD,
    )?;
    let mut data = Vec::new();
    (&file)
        .take(drop_in::MAX_BYTES + 1)
        .read_to_end(&mut data)
        .map_err(|_| BAD)?;
    need(
        data.len() as u64 == meta.len() && drop_in::inert_settings(&data),
        BAD,
    )
}

pub(super) struct System;
impl Platform for System {
    type Transport = Link;
    fn socket(&self) -> Result<Stamp> {
        socket_stamp(&root()?)
    }
    fn local(&self) -> Result<Local> {
        let root = root()?;
        let etc = dir(&root, c"etc")?;
        let (passwd, p) = read(&etc, c"passwd", false)?.ok_or(DENIED)?;
        let (groups, g) = read(&etc, c"group", false)?.ok_or(DENIED)?;
        let policy = match at(&etc, c"a22x", DIR)? {
            None => None,
            Some(d) => read(&directory(d)?, c"ofono-client", true)?,
        };
        let uid = account::select(&passwd, &groups, policy.as_ref().map(|(s, _)| s.as_str()))?;
        Ok(Local {
            uid,
            passwd: p,
            groups: g,
            policy: policy.map(|(_, stamp)| stamp),
            socket: socket_stamp(&root)?,
        })
    }
    fn open(&self) -> Result<Link> {
        let start = Instant::now();
        let channel =
            Channel::open_private("unix:path=/run/dbus/system_bus_socket").map_err(|_| BAD)?;
        Ok(Link(start, channel))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn modes_and_sizes_are_checked_before_reading() {
        assert!(trusted_dir(libc::S_IFDIR | 0o755, 0));
        assert!(!trusted_dir(libc::S_IFDIR | 0o755, 1));
        assert!(!trusted_dir(libc::S_IFDIR | 0o775, 0));
        assert!(!trusted_dir(libc::S_IFLNK | 0o755, 0));
        for perm in [0o600, 0o644, 0o666, 0o755, 0o4755, 0o777] {
            assert_eq!(
                trusted_file(libc::S_IFREG | perm, 0, 1, 16, true),
                matches!(perm, 0o600 | 0o644)
            );
        }
        for (mode, uid, nlink, size) in [
            (libc::S_IFLNK | 0o644, 0, 1, 1),
            (libc::S_IFREG | 0o644, 1, 1, 1),
            (libc::S_IFREG | 0o644, 0, 2, 1),
            (libc::S_IFREG | 0o644, 0, 1, 0),
            (libc::S_IFREG | 0o644, 0, 1, 257),
        ] {
            assert!(!trusted_file(mode, uid, nlink, size, true));
        }
        assert!(trusted_file(libc::S_IFREG | 0o644, 0, 1, MAX, false));
        assert!(!trusted_file(libc::S_IFREG | 0o644, 0, 1, MAX + 1, false));
    }

    const FEDORA: &str = "/usr/lib/systemd/system/service.d/10-timeout-abort.conf";
    const TEXT: &[u8] = b"# systemd package\n[Service]\nTimeoutStopFailureMode=abort\n";

    struct Tree(std::path::PathBuf);
    impl Tree {
        fn new() -> Self {
            use std::os::unix::fs::DirBuilderExt;
            use std::sync::atomic::{AtomicUsize, Ordering};
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "a22x-prepare-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::DirBuilder::new()
                .mode(0o755)
                .create(&path)
                .unwrap();
            Self(path)
        }
        fn put(&self, path: &str, data: &[u8], mode: u32) -> std::path::PathBuf {
            use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
            let file = self.0.join(&path[1..]);
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o755)
                .create(file.parent().unwrap())
                .unwrap();
            std::fs::write(&file, data).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
            file
        }
        fn check(&self, path: &str) -> Result<()> {
            let root = File::open(&self.0).unwrap();
            let owner = root.metadata().unwrap().uid();
            shared_at(&root, owner, path)
        }
    }
    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_type_wide_drop_in_is_a_trusted_file_with_reviewed_settings_only() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let t = Tree::new();
        t.put(FEDORA, TEXT, 0o644);
        assert_eq!(t.check(FEDORA), Ok(()));
        t.put("/etc/systemd/system/service.d/x.conf", b"[Unit]\n", 0o444);
        assert_eq!(t.check("/etc/systemd/system/service.d/x.conf"), Ok(()));
        // Other places, even with the same file.
        for path in [
            "/usr/lib/systemd/system/a22x-.service.d/10-timeout-abort.conf",
            "/usr/lib/systemd/system/a22x-modemd.service.d/10-timeout-abort.conf",
            "/opt/service.d/10-timeout-abort.conf",
        ] {
            t.put(path, TEXT, 0o644);
            assert_eq!(t.check(path), Err(BAD), "{path}");
        }
        let mut long = TEXT.to_vec();
        long.resize(4097, b'#');
        for text in [
            &b"[Service]\nExecStartPre=/bin/true\n"[..],
            b"[Service]\nEnvironment=LD_PRELOAD=/x.so\n",
            b"[Service]\nUser=nobody\n",
            b"[Install]\nWantedBy=multi-user.target\n",
            b"[Service]\nTimeoutStopFailureMode=abort \\\nExecStartPre=/bin/true\n",
            b"[Service]\nTimeoutStopFailureMode=ab\xffort\n",
            &long,
        ] {
            let t = Tree::new();
            t.put(FEDORA, text, 0o644);
            assert_eq!(t.check(FEDORA), Err(BAD));
        }
        // Missing, group-writable, a symlink, a hard link, a writable directory.
        let t = Tree::new();
        assert_eq!(t.check(FEDORA), Err(BAD));
        t.put(FEDORA, TEXT, 0o664);
        assert_eq!(t.check(FEDORA), Err(BAD));
        let t = Tree::new();
        let real = t.put("/usr/lib/systemd/system/real.conf", TEXT, 0o644);
        std::fs::create_dir(real.parent().unwrap().join("service.d")).unwrap();
        symlink("../real.conf", t.0.join(&FEDORA[1..])).unwrap();
        assert_eq!(t.check(FEDORA), Err(BAD));
        let t = Tree::new();
        let file = t.put(FEDORA, TEXT, 0o644);
        std::fs::hard_link(&file, t.0.join("copy.conf")).unwrap();
        assert_eq!(t.check(FEDORA), Err(BAD));
        let t = Tree::new();
        let file = t.put(FEDORA, TEXT, 0o644);
        let dir = file.parent().unwrap();
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o775)).unwrap();
        assert_eq!(t.check(FEDORA), Err(BAD));
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(t.check(FEDORA), Ok(()));
        // Another owner.
        let root = File::open(&t.0).unwrap();
        let owner = root.metadata().unwrap().uid();
        assert_eq!(shared_at(&root, owner ^ 1, FEDORA), Err(BAD));
    }
}
