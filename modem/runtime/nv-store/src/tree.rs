// SPDX-License-Identifier: GPL-2.0-or-later
//! Read one directory tree into the store, and write one back. Only regular
//! files with one link are read, through descriptors of their directories,
//! so a link cannot lead anywhere else.
use crate::{relative_ok, Drive, Error, Result, Store, MAX_FILE};
use std::ffi::{CStr, CString, OsStr};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

const DEPTH: usize = 6;

fn io<T>(_: T) -> Error {
    Error::Io
}

pub fn open_dir(path: &Path) -> Result<File> {
    let name = CString::new(path.as_os_str().as_bytes()).map_err(|_| Error::Invalid)?;
    open_at(libc::AT_FDCWD, &name, libc::O_DIRECTORY)
}

fn open_at(dir: libc::c_int, name: &CStr, kind: libc::c_int) -> Result<File> {
    let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK | kind;
    // SAFETY: the name is a valid C string and the result is checked.
    let fd = unsafe { libc::openat(dir, name.as_ptr(), flags) };
    if fd < 0 {
        return Err(match std::io::Error::last_os_error().raw_os_error() {
            Some(libc::ENOENT) => Error::Missing,
            Some(libc::ELOOP | libc::ENOTDIR) => Error::Invalid,
            _ => Error::Io,
        });
    }
    // SAFETY: a fresh descriptor owned by nobody else.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Names in one directory, sorted, without the two dot entries.
fn names(dir: &File) -> Result<Vec<CString>> {
    // A second descriptor, since closedir() closes the one it was given.
    let copy = dir.try_clone().map_err(io)?;
    // SAFETY: the descriptor is valid. On success the stream owns it.
    let stream = unsafe { libc::fdopendir(copy.as_raw_fd()) };
    if stream.is_null() {
        return Err(Error::Io);
    }
    std::mem::forget(copy);
    let mut out = Vec::new();
    loop {
        // SAFETY: the stream is valid until closedir below.
        let entry = unsafe { libc::readdir(stream) };
        if entry.is_null() {
            break;
        }
        // SAFETY: d_name is a NUL-terminated string inside the entry.
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        if name.to_bytes() != b"." && name.to_bytes() != b".." {
            out.push(name.to_owned());
        }
    }
    // SAFETY: the stream came from fdopendir above and is closed once.
    unsafe { libc::closedir(stream) };
    out.sort();
    Ok(out)
}

fn walk(dir: &File, drive: Drive, below: &str, depth: usize, store: &mut Store) -> Result<()> {
    if depth > DEPTH {
        return Err(Error::Invalid);
    }
    for name in names(dir)? {
        let Ok(text) = std::str::from_utf8(name.to_bytes()) else {
            continue;
        };
        let rest = if below.is_empty() {
            text.to_owned()
        } else {
            format!("{below}/{text}")
        };
        // A name the modem could never ask for is no file of the modem.
        if !relative_ok(&rest) {
            continue;
        }
        let entry = match open_at(dir.as_raw_fd(), &name, 0) {
            Ok(file) => file,
            // A link or a special file: not ours.
            Err(Error::Invalid) => continue,
            Err(e) => return Err(e),
        };
        let info = entry.metadata().map_err(io)?;
        if info.is_dir() {
            store.put_dir(&format!("{}{rest}", drive.prefix()))?;
            walk(&entry, drive, &rest, depth + 1, store)?;
        } else if info.is_file() && info.nlink() == 1 {
            if info.len() > MAX_FILE as u64 {
                return Err(Error::TooMany);
            }
            let mut data = Vec::with_capacity(info.len() as usize);
            (&entry)
                .take(MAX_FILE as u64 + 1)
                .read_to_end(&mut data)
                .map_err(io)?;
            if data.len() as u64 != info.len() {
                return Err(Error::Io);
            }
            store.put(&format!("{}{rest}", drive.prefix()), data)?;
        }
    }
    Ok(())
}

/// Add every file below `dir` as a file of `drive`.
pub fn read(dir: &File, drive: Drive, store: &mut Store) -> Result<()> {
    walk(dir, drive, "", 0, store)
}

/// Write one file below `root`, making its directories. Private to root.
pub fn write(root: &Path, rest: &str, data: &[u8]) -> Result<()> {
    if !relative_ok(rest) {
        return Err(Error::Invalid);
    }
    let path = root.join(rest);
    let parent = path.parent().ok_or(Error::Invalid)?;
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .map_err(io)?;
    }
    let mut temporary = path.clone().into_os_string();
    temporary.push(OsStr::new(".new"));
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&temporary)
            .map_err(io)?;
        file.write_all(data).map_err(io)?;
        file.sync_all().map_err(io)?;
    }
    std::fs::rename(&temporary, &path).map_err(io)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn scratch(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("nv-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn only_plain_files_below_the_directory_are_read() {
        let dir = scratch("tree");
        write(&dir, "NVRAM/NVD_DATA/AB12_000", b"abc").unwrap();
        write(&dir, "CK47_000", b"").unwrap();
        std::fs::write(dir.join("with space"), b"x").unwrap();
        std::os::unix::fs::symlink("/etc/passwd", dir.join("LINK")).unwrap();
        std::os::unix::fs::symlink("/etc", dir.join("DIRLINK")).unwrap();
        std::fs::hard_link(dir.join("CK47_000"), dir.join("NVRAM/TWICE")).unwrap();
        let mut store = Store::default();
        read(&open_dir(&dir).unwrap(), Drive::Z, &mut store).unwrap();
        let found: Vec<_> = store
            .files()
            .map(|(p, d)| (p.to_owned(), d.len()))
            .collect();
        assert_eq!(
            found,
            [(
                "/mnt/vendor/nvdata/md/NVRAM/NVD_DATA/AB12_000".to_owned(),
                3
            )]
        );
        let dirs: Vec<_> = store.dirs().map(str::to_owned).collect();
        assert_eq!(
            dirs,
            [
                "/mnt/vendor/nvdata/md/NVRAM",
                "/mnt/vendor/nvdata/md/NVRAM/NVD_DATA"
            ]
        );
        assert_eq!(open_dir(&dir.join("missing")).err(), Some(Error::Missing));
        assert_eq!(open_dir(&dir.join("DIRLINK")).err(), Some(Error::Invalid));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
