// SPDX-License-Identifier: GPL-2.0-or-later
//! All names are relative to a caller-supplied, open directory descriptor.
use crate::{Result, require};
use std::ffi::CString;
use std::fs::{File, Metadata, OpenOptions, Permissions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

const FLAGS: i32 = libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK;

#[cfg(all(
    feature = "next-boot-fixture",
    not(any(feature = "standalone", feature = "legacy-writer"))
))]
#[path = "next_io.rs"]
pub(crate) mod next_io;

#[derive(Debug)]
pub struct Dir {
    fd: File,
    uid: u32,
}

#[cfg(feature = "native-r")]
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Stamp {
    dev: u64,
    ino: u64,
    len: u64,
    mode: u32,
    changed: (i64, i64),
}

fn name(part: &str) -> Result<CString> {
    require(
        !matches!(part, "" | "." | "..") && !part.contains('/'),
        "invalid-path",
    )?;
    CString::new(part).map_err(|_| "invalid-path")
}

fn safe(m: &Metadata, uid: u32, dir: bool) -> Result<()> {
    let kind = if dir { m.is_dir() } else { m.is_file() };
    require(
        kind && m.uid() == uid && m.mode() & 0o6022 == 0,
        if dir {
            "untrusted-directory"
        } else {
            "untrusted-file"
        },
    )?;
    require(dir || m.nlink() == 1, "aliased-file")
}

fn inspect(fd: &File, uid: u32, dir: bool) -> Result<Metadata> {
    let m = fd.metadata().map_err(|_| "unreadable-file")?;
    safe(&m, uid, dir)?;
    Ok(m)
}

fn set_mode(fd: &File, mode: u32) -> Result<()> {
    fd.set_permissions(Permissions::from_mode(mode))
        .map_err(|_| "stage-mode")
}

fn io_reason(e: io::Error) -> &'static str {
    if e.kind() == io::ErrorKind::NotFound {
        "missing-file"
    } else {
        "unreadable-file"
    }
}

impl Dir {
    fn native_gid(&self) -> u32 {
        #[cfg(test)]
        if self.uid != 0 {
            // SAFETY: tests operate as the existing unprivileged user.
            return unsafe { libc::getegid() };
        }
        0
    }

    /// The caller determines which root descriptor and UID are authoritative.
    pub fn from_open(fd: File, uid: u32) -> Result<Self> {
        inspect(&fd, uid, true)?;
        Ok(Self { fd, uid })
    }

    pub fn open(path: &Path, uid: u32) -> Result<Self> {
        let fd = OpenOptions::new()
            .read(true)
            .custom_flags(FLAGS | libc::O_DIRECTORY)
            .open(path)
            .map_err(io_reason)?;
        Self::from_open(fd, uid)
    }

    fn file(&self, part: &str, flags: i32) -> Result<File> {
        let key = name(part)?;
        // SAFETY: key lives across the call, the directory descriptor is held
        // open by self. The mode is used only with O_CREAT.
        let fd = unsafe {
            libc::openat(
                self.fd.as_raw_fd(),
                key.as_ptr(),
                FLAGS | flags,
                0o600 as libc::mode_t,
            )
        };
        if fd < 0 {
            return Err(io_reason(io::Error::last_os_error()));
        }
        // SAFETY: openat returned a new descriptor and we transfer it once.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    pub(crate) fn child(&self, part: &str) -> Result<Self> {
        Self::from_open(
            self.file(part, libc::O_RDONLY | libc::O_DIRECTORY)?,
            self.uid,
        )
    }

    /// Classify each provider component like Python's lstat without opening
    /// a non-directory for I/O. O_PATH plus O_NOFOLLOW pins an encountered
    /// symlink itself, which from_open rejects as an untrusted directory.
    pub(crate) fn provider_dir(&self, path: &str) -> Result<Self> {
        let mut fd = Self::from_open(self.fd.try_clone().map_err(io_reason)?, self.uid)?;
        for part in path.split('/') {
            fd = Self::from_open(fd.file(part, libc::O_PATH)?, self.uid)?;
        }
        Ok(fd)
    }

    fn parent(&self, path: &str, create: bool) -> Result<Self> {
        let mut fd = Self::from_open(self.fd.try_clone().map_err(io_reason)?, self.uid)?;
        if let Some((parent, _)) = path.rsplit_once('/') {
            for part in parent.split('/') {
                fd = match fd.child(part) {
                    Err("missing-file") if create => fd.mkdir(part, 0o755)?,
                    other => other?,
                };
            }
        }
        Ok(fd)
    }

    pub(crate) fn read(&self, path: &str, limit: usize, mode: Option<u32>) -> Result<Vec<u8>> {
        self.bounded(path, limit, mode, false)
    }

    fn bounded(
        &self,
        path: &str,
        limit: usize,
        mode: Option<u32>,
        native: bool,
    ) -> Result<Vec<u8>> {
        let parent = self.parent(path, false)?;
        let fd = parent.file(
            path.rsplit('/').next().ok_or("invalid-path")?,
            libc::O_RDONLY,
        )?;
        let start = inspect(&fd, self.uid, false)?;
        if native {
            require(start.gid() == self.native_gid(), "wrong-group")?;
            if mode.is_none() {
                require(matches!(start.mode() & 0o7777, 0o600 | 0o644), "wrong-mode")?;
            }
        }
        require(start.len() > 0 && start.len() <= limit as u64, "bad-size")?;
        if let Some(expected) = mode {
            require(start.mode() & 0o7777 == expected, "wrong-mode")?;
        }
        let mut data = Vec::with_capacity(start.len() as usize);
        (&fd)
            .take(start.len() + 1)
            .read_to_end(&mut data)
            .map_err(io_reason)?;
        let end = inspect(&fd, self.uid, false)?;
        require(
            data.len() as u64 == start.len()
                && end.len() == start.len()
                && start.ctime() == end.ctime()
                && start.ctime_nsec() == end.ctime_nsec(),
            "changed-file",
        )?;
        Ok(data)
    }

    #[cfg(feature = "native-r")]
    pub(crate) fn native_read(
        &self,
        path: &str,
        limit: usize,
        mode: Option<u32>,
    ) -> Result<Vec<u8>> {
        self.bounded(path, limit, mode, true)
    }

    #[cfg(feature = "native-r")]
    pub(crate) fn native_meta(&self, mode: u32) -> Result<()> {
        let m = inspect(&self.fd, self.uid, true)?;
        require(
            m.gid() == self.native_gid() && m.mode() & 0o7777 == mode,
            "native-directory",
        )
    }

    #[cfg(feature = "native-r")]
    fn stamp(&self, fd: &File, directory: bool) -> Result<Stamp> {
        let m = inspect(fd, self.uid, directory)?;
        require(m.gid() == self.native_gid(), "wrong-group")?;
        Ok(Stamp {
            dev: m.dev(),
            ino: m.ino(),
            len: m.len(),
            mode: m.mode(),
            changed: (m.ctime(), m.ctime_nsec()),
        })
    }

    #[cfg(feature = "native-r")]
    pub(crate) fn native_file_stamp(&self, path: &str) -> Result<Stamp> {
        let parent = self.parent(path, false)?;
        let fd = parent.file(path.rsplit('/').next().ok_or("invalid-path")?, libc::O_PATH)?;
        self.stamp(&fd, false)
    }

    #[cfg(feature = "native-r")]
    pub(crate) fn native_dir_stamp(&self) -> Result<Stamp> {
        self.stamp(&self.fd, true)
    }

    #[cfg(feature = "native-r")]
    pub(crate) fn native_check_lock(&self, name: &str, lock: &File, len: u64) -> Result<()> {
        let held = self.stamp(lock, false)?;
        require(
            held.len == len
                && held.mode & 0o7777 == 0o600
                && held == self.native_file_stamp(name)?,
            "native-lock-changed",
        )
    }

    #[cfg(feature = "native-r")]
    pub(crate) fn native_same(&self, other: &Self) -> Result<()> {
        let a = inspect(&self.fd, self.uid, true)?;
        let b = inspect(&other.fd, self.uid, true)?;
        require(
            a.dev() == b.dev() && a.ino() == b.ino(),
            "native-directory-replaced",
        )
    }

    #[cfg(feature = "native-r")]
    pub(crate) fn native_root(&self) -> Result<()> {
        if cfg!(test) {
            return require(
                self.read(".a22x-native-r-fixture", 32, Some(0o600))? == b"synthetic-r1\n",
                "fixture-required",
            );
        }
        require(
            self.uid == 0 && inspect(&self.fd, 0, true)?.gid() == 0,
            "native-root",
        )
    }

    fn mkdir(&self, part: &str, mode: u32) -> Result<Self> {
        let key = name(part)?;
        // SAFETY: the name and directory descriptor are valid for this call.
        if unsafe { libc::mkdirat(self.fd.as_raw_fd(), key.as_ptr(), 0o700) } != 0 {
            return Err("stage-create");
        }
        let dir = self.child(part)?;
        set_mode(&dir.fd, mode)?;
        Ok(dir)
    }

    pub(crate) fn write(&self, path: &str, bytes: &[u8], mode: u32) -> Result<()> {
        let parent = self.parent(path, true)?;
        let mut fd = parent.file(
            path.rsplit('/').next().ok_or("invalid-path")?,
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
        )?;
        fd.write_all(bytes).map_err(|_| "stage-write")?;
        set_mode(&fd, mode)
    }

    pub(crate) fn lock(&self, part: &str) -> Result<File> {
        let fd = self.file(part, libc::O_RDWR | libc::O_CREAT)?;
        let m = inspect(&fd, self.uid, false)?;
        require(m.mode() & 0o7777 == 0o600, "lock-mode")?;
        // SAFETY: descriptor remains owned by the returned file until drop.
        require(
            unsafe { libc::flock(fd.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0,
            "selection-busy",
        )?;
        Ok(fd)
    }

    // Only the pinned directory's own descriptor is resolved via procfs.
    fn pinned(&self) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", self.fd.as_raw_fd()))
    }

    pub(crate) fn absent(&self, part: &str) -> Result<()> {
        name(part)?;
        match self.pinned().join(part).symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            _ => Err("already-selected"),
        }
    }

    #[cfg(any(
        feature = "standalone",
        feature = "native-r",
        all(feature = "next-boot-fixture", not(feature = "legacy-writer"))
    ))]
    pub(crate) fn ofono_idle(&self) -> Result<()> {
        for (parent, name) in [
            ("run/a22x-ofono-native", "prepared.v1"),
            ("var/lib/a22x-ofono-native", "active.v1"),
        ] {
            match self.provider_dir(parent) {
                Err("missing-file") => continue,
                Ok(dir) => dir.absent(name).map_err(|_| "ofono-transition-pending")?,
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }

    #[cfg(any(
        feature = "standalone",
        feature = "native-r",
        all(feature = "next-boot-fixture", not(feature = "legacy-writer"))
    ))]
    pub(crate) fn mm_idle(&self) -> Result<()> {
        match self.provider_dir("var/lib/a22x-sms") {
            Err("missing-file") => (),
            Ok(dir) => {
                for name in ["confirming.v1", "archive-pending.v1"] {
                    dir.absent(name).map_err(|_| "store-transition-pending")?;
                }
            }
            Err(err) => return Err(err),
        }
        self.journal("var/lib/a22x-mm-native", false)?;
        self.journal("var/lib/a22x-mm-native/inbox.v1", true)
    }

    #[cfg(any(
        feature = "standalone",
        feature = "native-r",
        all(feature = "next-boot-fixture", not(feature = "legacy-writer"))
    ))]
    fn journal(&self, path: &str, empty: bool) -> Result<()> {
        let directory = match self.provider_dir(path) {
            Err("missing-file") => return Ok(()),
            other => other?,
        };
        let before = inspect(&directory.fd, self.uid, true)?;
        require(before.mode() & 0o7777 == 0o700, "mm-state-mode")?;
        for item in directory.pinned().read_dir().map_err(io_reason)? {
            require(
                !empty
                    && !item
                        .map_err(io_reason)?
                        .file_name()
                        .as_encoded_bytes()
                        .starts_with(b"pending."),
                "mm-transition-pending",
            )?;
        }
        let after = self.provider_dir(path)?;
        let end = inspect(&after.fd, self.uid, true)?;
        require(
            before.dev() == end.dev()
                && before.ino() == end.ino()
                && before.ctime() == end.ctime()
                && before.ctime_nsec() == end.ctime_nsec(),
            "mm-state-changed",
        )
    }

    /// Check only a bounded set of expected directories. No symlink traversal.
    pub(crate) fn exact(&self, paths: &[&str]) -> Result<()> {
        self.list("", paths)
    }

    fn list(&self, prefix: &str, paths: &[&str]) -> Result<()> {
        for entry in self.pinned().read_dir().map_err(io_reason)? {
            let item = entry.map_err(io_reason)?;
            let child = item
                .file_name()
                .into_string()
                .map_err(|_| "snapshot-extra")?;
            let path = format!("{prefix}{child}");
            let ty = item.file_type().map_err(io_reason)?;
            if ty.is_dir() {
                let next = format!("{path}/");
                require(
                    paths.iter().any(|key| key.starts_with(&next)),
                    "snapshot-extra",
                )?;
                self.child(&child)?.list(&next, paths)?;
            } else {
                require(
                    ty.is_file() && paths.contains(&path.as_str()),
                    "snapshot-extra",
                )?;
            }
        }
        Ok(())
    }

    /// Build a private sibling, validate it, then use an atomic no-replace
    /// rename. Only the newly allocated private staging directory is cleaned.
    pub(crate) fn stage(&self, dest: &str, build: impl FnOnce(&Dir) -> Result<()>) -> Result<()> {
        let target = name(dest)?;
        let mut random = [0_u8; 16];
        // SAFETY: random is a writable 16-byte buffer. We reject short reads.
        let n = unsafe { libc::getrandom(random.as_mut_ptr().cast(), random.len(), 0) };
        require(n == random.len() as isize, "stage-random")?;
        let temp = format!(".a22x-stage-{:032x}", u128::from_ne_bytes(random));
        let key = name(&temp)?;
        let dir = self.mkdir(&temp, 0o700)?;
        let result = build(&dir).and_then(|()| {
            set_mode(&dir.fd, 0o755)?;
            #[cfg(feature = "native-r")]
            dir.native_same(&self.child(&temp)?)?;
            let parent = self.fd.as_raw_fd();
            // SAFETY: both single-component names and the parent live through
            // this one atomic operation. Never replace an existing selection.
            let rc = unsafe {
                libc::syscall(libc::SYS_renameat2, parent,
                    key.as_ptr(),
                    parent,
                    target.as_ptr(),
                    libc::RENAME_NOREPLACE) as libc::c_int
            };
            require(rc == 0, "selection-publish")
        });
        if result.is_err() {
            let path = self.pinned().join(&temp);
            let unchanged = path.symlink_metadata().and_then(|found| {
                let made = dir.fd.metadata()?;
                Ok(found.dev() == made.dev() && found.ino() == made.ino())
            });
            if matches!(unchanged, Ok(true)) {
                std::fs::remove_dir_all(path).map_err(|_| "stage-cleanup")?;
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::DirBuilderExt;

    struct Scratch {
        root: Dir,
        path: PathBuf,
    }

    impl Scratch {
        fn new(tag: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("a22x-selector-{}-{}", std::process::id(), tag));
            // create, never reuse or remove a pre-existing directory.
            fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
            let uid = fs::symlink_metadata(&path).unwrap().uid();
            Self {
                root: Dir::open(&path, uid).unwrap(),
                path,
            }
        }

        fn entries(&self) -> Vec<String> {
            fs::read_dir(&self.path)
                .unwrap()
                .map(|r| r.unwrap().file_name().into_string().unwrap())
                .collect()
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let here = fs::symlink_metadata(&self.path).unwrap();
            let guard = self.root.fd.metadata().unwrap();
            assert_eq!((here.dev(), here.ino()), (guard.dev(), guard.ino()));
            fs::remove_dir_all(&self.path).unwrap();
        }
    }

    #[test]
    #[cfg(feature = "legacy-writer")]
    fn writer_lock_survives_an_open_duplicate_and_rejects_aliases() {
        let tmp = Scratch::new("writer-lock");
        let name = "a22x-sms-writer.lock";
        let held = tmp.root.lock(name).unwrap();
        let inherited = held.try_clone().unwrap();
        drop(held);
        assert!(tmp.root.lock(name).is_err());
        drop(inherited);
        assert_eq!(tmp.root.lock(name).unwrap().metadata().unwrap().len(), 0);
        let lock = tmp.path.join(name);
        fs::hard_link(&lock, tmp.path.join("second")).unwrap();
        assert!(tmp.root.lock(name).is_err());
        fs::remove_file(&lock).unwrap();
        std::os::unix::fs::symlink("second", &lock).unwrap();
        assert!(tmp.root.lock(name).is_err());
    }

    #[test]
    fn only_a_complete_tree_is_visible() {
        let tmp = Scratch::new("publish");
        let target = tmp.path.join("selected");
        tmp.root
            .stage("selected", |stage| {
                assert_eq!(stage.fd.metadata().unwrap().mode() & 0o7777, 0o700);
                stage.write("bin/first", b"first", 0o755)?;
                assert!(!target.exists());
                stage.write("lib/second", b"second", 0o600)?;
                assert!(!target.exists());
                Ok(())
            })
            .unwrap();
        assert_eq!(tmp.entries(), ["selected"]);
        let live = tmp.root.child("selected").unwrap();
        assert_eq!(live.fd.metadata().unwrap().mode() & 0o7777, 0o755);
        assert_eq!(live.read("bin/first", 5, Some(0o755)).unwrap(), b"first");
        assert_eq!(live.read("lib/second", 6, Some(0o600)).unwrap(), b"second");
    }

    #[test]
    fn competing_empty_directory_is_not_replaced() {
        let tmp = Scratch::new("collision");
        let target = tmp.path.join("selected");
        let mut retained = None;
        let result = tmp.root.stage("selected", |stage| {
            stage.write("first", b"synthetic", 0o644)?;
            // A second publisher creates the destination after the initial
            // absence check. Plain rename would replace this empty directory.
            fs::create_dir(&target).unwrap();
            retained = Some(fs::metadata(&target).unwrap().ino());
            Ok(())
        });
        assert_eq!(result, Err("selection-publish"));
        assert_eq!(tmp.entries(), ["selected"]);
        assert_eq!(Some(fs::metadata(&target).unwrap().ino()), retained);
        assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
    }

    #[test]
    fn failed_validation_keeps_the_previous_generation() {
        let tmp = Scratch::new("partial");
        let old = tmp.root.mkdir("selected", 0o755).unwrap();
        old.write("receipt", b"earlier", 0o644).unwrap();
        let result = tmp.root.stage("selected", |stage| {
            stage.write("lib/partial", b"incomplete", 0o600)?;
            Err("invalid-candidate")
        });
        assert_eq!(result, Err("invalid-candidate"));
        assert_eq!(tmp.entries(), ["selected"]);
        let visible = tmp.root.child("selected").unwrap();
        assert_eq!(visible.read("receipt", 7, Some(0o644)).unwrap(), b"earlier");
        assert_eq!(
            visible.fd.metadata().unwrap().ino(),
            old.fd.metadata().unwrap().ino()
        );
    }
}
