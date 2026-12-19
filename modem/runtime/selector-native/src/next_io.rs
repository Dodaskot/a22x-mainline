// SPDX-License-Identifier: GPL-2.0-or-later
//! Filesystem transaction scoped to a previously checked synthetic root.
use super::{Dir, inspect, io_reason, name, set_mode};
use crate::{Result, require};
use std::fs::{File, Metadata};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;

const FILE: &str = "runtime.json";
const LOCKS: [&str; 2] = ["lock-frontend", "lock"];

/// An absent preference is distinct from an empty (invalid) file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Record {
    pub raw: Vec<u8>,
    pub mode: u32,
}

fn same(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}
fn unchanged(a: &Metadata, b: &Metadata) -> bool {
    same(a, b) && a.ctime() == b.ctime() && a.ctime_nsec() == b.ctime_nsec()
}
fn sync(fd: &File) -> Result<()> {
    fd.sync_all().map_err(|_| "preference-sync")
}

impl Dir {
    fn preference(&self) -> Result<Record> {
        let file = match self.file(FILE, libc::O_PATH) {
            Err("missing-file") => return Ok(Record::default()),
            result => result?,
        };
        let before = inspect(&file, self.uid, false)?;
        require(
            before.dev() == inspect(&self.fd, self.uid, true)?.dev()
                && (self.uid != 0 || before.gid() == 0),
            "foreign-preference",
        )?;
        let mode = before.mode() & 0o7777;
        require(matches!(mode, 0o600 | 0o644), "bad-preference-mode")?;
        let raw = self.read(FILE, 1024, Some(mode))?;
        let now = inspect(&self.file(FILE, libc::O_PATH)?, self.uid, false)?;
        require(unchanged(&before, &now), "changed-preference")?;
        Ok(Record { raw, mode })
    }

    fn shared_lock(&self, key: &str) -> Result<File> {
        let file = self.file(key, libc::O_RDONLY)?;
        inspect(&file, self.uid, false)?;
        // SAFETY: all-zero flock contains only integer fields. A whole-file
        // read lock conflicts with the regular POSIX write locks used by dpkg.
        // OFD ownership keeps the guard intact across other opens and closes.
        let mut request: libc::flock = unsafe { std::mem::zeroed() };
        request.l_type = libc::F_RDLCK as _;
        request.l_whence = libc::SEEK_SET as _;
        // SAFETY: descriptor and initialized flock live through this call.
        let rc = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_OFD_SETLK, &request) };
        require(rc == 0, "package-manager-busy")?;
        Ok(file)
    }

    fn identical(&self, other: &Self) -> Result<()> {
        require(
            same(
                &inspect(&self.fd, self.uid, true)?,
                &inspect(&other.fd, self.uid, true)?,
            ),
            "changed-directory",
        )
    }
}

pub(crate) struct Locked<'a> {
    root: &'a Dir,
    etc: Dir,
    dpkg: Dir,
    locks: [File; 2],
}

impl<'a> Locked<'a> {
    pub fn new(root: &'a Dir) -> Result<Self> {
        let etc = root.child("etc")?;
        // SAFETY: the directory and both dpkg locks are held until drop.
        let rc = unsafe { libc::flock(etc.fd.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        require(rc == 0, "selection-busy")?;
        let dpkg = root.provider_dir("var/lib/dpkg")?;
        let locks = [dpkg.shared_lock(LOCKS[0])?, dpkg.shared_lock(LOCKS[1])?];
        Ok(Self {
            root,
            etc,
            dpkg,
            locks,
        })
    }

    fn validate(&self) -> Result<()> {
        self.etc.identical(&self.root.child("etc")?)?;
        self.dpkg
            .identical(&self.root.provider_dir("var/lib/dpkg")?)?;
        for (key, held) in LOCKS.iter().zip(&self.locks) {
            let found = self.dpkg.file(key, libc::O_PATH)?;
            require(
                same(
                    &inspect(held, self.root.uid, false)?,
                    &inspect(&found, self.root.uid, false)?,
                ),
                "dpkg-lock-changed",
            )?;
        }
        Ok(())
    }

    pub fn current(&self) -> Result<Record> {
        self.validate()?;
        let request = match self.etc.child("a22x") {
            Err("missing-file") => Record::default(),
            found => {
                let directory = found?;
                let record = directory.preference()?;
                directory.identical(&self.etc.child("a22x")?)?;
                record
            }
        };
        self.validate()?;
        Ok(request)
    }

    /// The caller verifies the reviewed target and rechecks the handover
    /// after writing private bytes, immediately before the single rename.
    pub fn publish(
        &self,
        before: &Record,
        after: &Record,
        guard: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        require(
            self.current()? == *before && before != after,
            "stale-choice",
        )?;
        let directory = match self.etc.child("a22x") {
            Err("missing-file") if before.raw.is_empty() && !after.raw.is_empty() => {
                self.etc.stage("a22x", |stage| {
                    stage.write(FILE, &after.raw, after.mode)?;
                    sync(&stage.file(FILE, libc::O_RDONLY)?)?;
                    sync(&stage.fd)?;
                    guard()?;
                    require(self.current()? == *before, "stale-choice")
                })?;
                return self.finish(&self.etc, after);
            }
            result => result?,
        };
        let verify = || {
            guard()?;
            require(self.current()? == *before, "stale-choice")?;
            directory.identical(&self.etc.child("a22x")?)
        };
        let key = name(FILE)?;
        let fd = directory.fd.as_raw_fd();
        if after.raw.is_empty() {
            verify()?;
            // SAFETY: single fixed name relative to a pinned directory.
            let rc = unsafe { libc::unlinkat(fd, key.as_ptr(), 0) };
            require(rc == 0, "preference-remove")?;
        } else {
            let mut rng = [0_u8; 16];
            // SAFETY: writable buffer, exact length required.
            let n = unsafe { libc::getrandom(rng.as_mut_ptr().cast(), rng.len(), 0) };
            require(n == rng.len() as isize, "preference-random")?;
            let key_tmp = format!(".next-boot-{:032x}", u128::from_ne_bytes(rng));
            let tmp = name(&key_tmp)?;
            let mut file =
                directory.file(&key_tmp, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL)?;
            let result = (|| {
                file.write_all(&after.raw).map_err(|_| "preference-write")?;
                set_mode(&file, after.mode)?;
                sync(&file)?;
                let saved = inspect(&file, directory.uid, false)?;
                verify()?;
                let real = inspect(
                    &directory.file(&key_tmp, libc::O_PATH)?,
                    directory.uid,
                    false,
                )?;
                require(unchanged(&saved, &real), "changed-temporary")?;
                let flags = if before.raw.is_empty() {
                    libc::RENAME_NOREPLACE
                } else {
                    0
                };
                // SAFETY: nonempty sibling names are held for the one rename.
                let rc = unsafe { libc::syscall(libc::SYS_renameat2, fd, tmp.as_ptr(), fd, key.as_ptr(), flags) as libc::c_int };
                require(rc == 0, "preference-publish")
            })();
            if result.is_err() {
                let own = file.metadata().map_err(io_reason)?;
                if let Ok(found) = directory.file(&key_tmp, libc::O_PATH)
                    && same(&own, &found.metadata().map_err(io_reason)?)
                {
                    // SAFETY: remove only our uncommitted private sibling.
                    require(
                        unsafe { libc::unlinkat(fd, tmp.as_ptr(), 0) } == 0,
                        "preference-cleanup",
                    )?;
                }
                return result;
            }
        }
        self.finish(&directory, after)
    }

    fn finish(&self, directory: &Dir, after: &Record) -> Result<()> {
        // A failure here means inspect before doing anything further.
        if sync(&directory.fd).is_err() || self.current().as_ref() != Ok(after) {
            return Err("inspect-after-commit");
        }
        Ok(())
    }
}
