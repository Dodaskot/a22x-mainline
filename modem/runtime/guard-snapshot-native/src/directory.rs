// SPDX-License-Identifier: GPL-2.0-or-later
//! Resolve fixed basenames under verified directory descriptors. The only
//! list operations are on the two private MM journal directories.
use a22x_admission_native::Result;
use std::{
    ffi::CStr,
    fs::{File, OpenOptions},
    io,
    mem::{MaybeUninit, offset_of},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::Path,
};

const DIR_FLAGS: i32 = libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
const UNKNOWN: &str = "guard-metadata-unknown";
const CHANGED: &str = "guard-tree-changed";

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    dev: u64,
    ino: u64,
    uid: u32,
    mode: u32,
    ctime: (i64, i64),
}

impl Stamp {
    fn opened(file: &File) -> Result<Self> {
        let m = file.metadata().map_err(|_| UNKNOWN)?;
        Ok(Self {
            dev: m.dev(),
            ino: m.ino(),
            uid: m.uid(),
            mode: m.mode(),
            ctime: (m.ctime(), m.ctime_nsec()),
        })
    }

    fn trusted(self, uid: u32, journal: bool) -> Result<()> {
        if self.mode & libc::S_IFMT != libc::S_IFDIR
            || self.uid != uid
            || self.mode & 0o6022 != 0
            || self.ino == 0
            || self.ctime.0 < 0
            || self.ctime == (0, 0)
            || !(0..1_000_000_000).contains(&self.ctime.1)
        {
            return Err("untrusted-directory");
        }
        if journal && self.mode & 0o7777 != 0o700 {
            return Err("mm-state-mode");
        }
        Ok(())
    }
}

pub(super) struct Dir {
    file: File,
    stamp: Stamp,
}

fn lookup_failure(error: io::Error) -> Result<Option<Stamp>> {
    match error.raw_os_error() {
        Some(libc::ENOENT) => Ok(None),
        _ => Err(UNKNOWN),
    }
}

impl Dir {
    pub(super) fn root(path: &Path, uid: u32) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(DIR_FLAGS | libc::O_PATH)
            .open(path)
            .map_err(|_| UNKNOWN)?;
        let stamp = Stamp::opened(&file)?;
        stamp.trusted(uid, false)?;
        Ok(Self { file, stamp })
    }

    // Only ENOENT on one fixed component under this pinned, trusted parent
    // is a negative observation. Do not follow links or open marker files.
    fn named(&self, name: &CStr) -> Result<Option<Stamp>> {
        let mut raw = MaybeUninit::<libc::stat>::uninit();
        // SAFETY: name is NUL terminated, self keeps the descriptor live,
        // and raw points to writable storage for one stat.
        let rc = unsafe {
            libc::fstatat(
                self.file.as_raw_fd(),
                name.as_ptr(),
                raw.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW | libc::AT_NO_AUTOMOUNT,
            )
        };
        if rc != 0 {
            return lookup_failure(io::Error::last_os_error());
        }
        // SAFETY: successful fstatat initialized the result.
        let m = unsafe { raw.assume_init() };
        Ok(Some(Stamp {
            dev: m.st_dev,
            ino: m.st_ino,
            uid: m.st_uid,
            mode: m.st_mode,
            ctime: (m.st_ctime, m.st_ctime_nsec),
        }))
    }

    pub(super) fn child(parent: Option<&Self>, name: &CStr, journal: bool) -> Result<Option<Self>> {
        let Some(parent) = parent else {
            return Ok(None);
        };
        let Some(stamp) = parent.named(name)? else {
            return Ok(None);
        };
        stamp.trusted(parent.stamp.uid, journal)?;
        let flags = DIR_FLAGS
            | if journal {
                libc::O_RDONLY
            } else {
                libc::O_PATH
            };
        // SAFETY: parent and name outlive the call. O_CREAT is never used.
        let fd = unsafe { libc::openat(parent.file.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            // Even ENOENT here contradicts the preceding positive lookup.
            return Err(UNKNOWN);
        }
        // SAFETY: a successful openat returned a new descriptor owned here.
        let file = unsafe { File::from_raw_fd(fd) };
        if Stamp::opened(&file)? != stamp {
            return Err(CHANGED);
        }
        Ok(Some(Self { file, stamp }))
    }

    pub(super) fn present(parent: Option<&Self>, name: &CStr) -> Result<bool> {
        match parent {
            Some(p) => Ok(p.named(name)?.is_some()),
            None => Ok(false),
        }
    }

    pub(super) fn same_inode(&self, other: &Self) -> bool {
        self.stamp.dev == other.stamp.dev && self.stamp.ino == other.stamp.ino
    }

    pub(super) fn confirm(&self, other: &Self) -> Result<()> {
        if self.stamp != other.stamp
            || Stamp::opened(&self.file)? != self.stamp
            || Stamp::opened(&other.file)? != other.stamp
        {
            return Err(CHANGED);
        }
        Ok(())
    }

    pub(super) fn entries(dir: Option<&Self>) -> Result<Names> {
        let mut names = Names::default();
        let Some(dir) = dir else { return Ok(names) };
        let mut bytes = [0u8; 4096];
        loop {
            // SAFETY: the held fd is a directory. Linux getdents64 writes at
            // most the supplied capacity. Only the returned prefix is parsed.
            let n = unsafe {
                libc::syscall(
                    libc::SYS_getdents64,
                    dir.file.as_raw_fd(),
                    bytes.as_mut_ptr(),
                    bytes.len(),
                )
            };
            if n == 0 {
                return Ok(names);
            }
            let n = usize::try_from(n).map_err(|_| UNKNOWN)?;
            names.consume(bytes.get(..n).ok_or(UNKNOWN)?)?;
        }
    }
}

#[derive(Default)]
pub(super) struct Names {
    pub(super) any: bool,
    pub(super) pending: bool,
    pub(super) inbox: bool,
}

impl Names {
    // Walk the Linux dirent64 stream without alignment assumptions, UTF-8
    // conversion, retaining names, or allocating per record.
    fn consume(&mut self, mut batch: &[u8]) -> Result<()> {
        const LEN: usize = offset_of!(libc::dirent64, d_reclen);
        const NAME: usize = offset_of!(libc::dirent64, d_name);
        while !batch.is_empty() {
            let header = batch.get(..NAME).ok_or(UNKNOWN)?;
            let size = usize::from(u16::from_ne_bytes([header[LEN], header[LEN + 1]]));
            if size <= NAME || size % 8 != 0 || size > batch.len() {
                return Err(UNKNOWN);
            }
            let (entry, rest) = batch.split_at(size);
            batch = rest;
            let name = CStr::from_bytes_until_nul(&entry[NAME..])
                .map_err(|_| UNKNOWN)?
                .to_bytes();
            if name.is_empty() || name.len() > 255 || name.contains(&b'/') {
                return Err(UNKNOWN);
            }
            if matches!(name, b"." | b"..") {
                continue;
            }
            self.any = true;
            self.pending |= name.starts_with(b"pending.");
            self.inbox |= name == b"inbox.v1";
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_kernel_enoent_proves_a_negative_lookup() {
        assert!(matches!(
            lookup_failure(io::Error::from_raw_os_error(libc::ENOENT)),
            Ok(None)
        ));
        for error in [
            libc::EACCES,
            libc::EIO,
            libc::EINTR,
            libc::ENOTDIR,
            libc::ESTALE,
            libc::EOVERFLOW,
            libc::ELOOP,
            libc::EBADF,
            libc::EPERM,
        ] {
            assert!(matches!(
                lookup_failure(io::Error::from_raw_os_error(error)),
                Err(UNKNOWN)
            ));
        }
        assert!(matches!(
            lookup_failure(io::ErrorKind::NotFound.into()),
            Err(UNKNOWN)
        ));
    }

    fn record(name: &[u8]) -> Vec<u8> {
        let start = offset_of!(libc::dirent64, d_name);
        let len = offset_of!(libc::dirent64, d_reclen);
        let size = (start + name.len() + 1).next_multiple_of(8);
        let mut bytes = vec![0; size];
        bytes[len..len + 2].copy_from_slice(&(size as u16).to_ne_bytes());
        bytes[start..start + name.len()].copy_from_slice(name);
        bytes
    }

    #[test]
    fn short_corrupt_and_unterminated_entries_cannot_prove_absence() {
        let valid = record(b"ordinary");
        for end in 1..valid.len() {
            assert_eq!(Names::default().consume(&valid[..end]), Err(UNKNOWN));
        }
        let len = offset_of!(libc::dirent64, d_reclen);
        for size in [0u16, 8, 19, 20, 23, 31, 40, u16::MAX] {
            let mut bad = valid.clone();
            bad[len..len + 2].copy_from_slice(&size.to_ne_bytes());
            assert_eq!(Names::default().consume(&bad), Err(UNKNOWN));
        }
        let mut no_nul = valid;
        no_nul[offset_of!(libc::dirent64, d_name)..].fill(b'x');
        for bad in [no_nul, record(b""), record(b"a/b"), record(&[b'x'; 256])] {
            let mut list = record(b"pending.");
            list.extend_from_slice(&bad);
            assert_eq!(Names::default().consume(&list), Err(UNKNOWN));
        }
    }

    #[test]
    fn all_batches_count_only_real_names_and_do_not_require_utf8() {
        let mut names = Names::default();
        names
            .consume(&[record(b"."), record(b"..")].concat())
            .unwrap();
        assert!(!names.any && !names.pending && !names.inbox);
        names.consume(&record(&[0xff; 255])).unwrap();
        assert!(names.any && !names.pending && !names.inbox);
        names
            .consume(&[record(b"pending.\xff"), record(b"inbox.v1")].concat())
            .unwrap();
        assert!(names.any && names.pending && names.inbox);
    }

    #[test]
    fn zero_or_invalid_identity_and_changed_owner_are_untrusted() {
        let trusted = Stamp {
            dev: 1,
            ino: 2,
            uid: 0,
            mode: libc::S_IFDIR | 0o700,
            ctime: (1, 0),
        };
        assert_eq!(trusted.trusted(0, true), Ok(()));
        for stamp in [
            Stamp { ino: 0, ..trusted },
            Stamp {
                ctime: (0, 0),
                ..trusted
            },
            Stamp {
                ctime: (1, 1_000_000_000),
                ..trusted
            },
            Stamp {
                ctime: (1, -1),
                ..trusted
            },
            Stamp { uid: 1, ..trusted },
        ] {
            assert_eq!(stamp.trusted(0, true), Err("untrusted-directory"));
        }
    }
}
