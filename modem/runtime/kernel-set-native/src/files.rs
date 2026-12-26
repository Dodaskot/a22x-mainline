// SPDX-License-Identifier: GPL-2.0-or-later
use crate::index::{COLD, DIR, OWNER, POWER, Set};
use a22x_platform_native::{Identity, RELEASE, Result, Root, need};
use std::collections::BTreeSet;
use std::ffi::CStr;
use std::fs::{File, Metadata};
use std::os::fd::{FromRawFd, IntoRawFd};
use std::os::unix::fs::MetadataExt;

pub(crate) trait FileSource {
    fn open(&self, path: &str) -> Result<File>;
    fn open_dir(&self, path: &str) -> Result<File>;
    fn owner(&self) -> (u32, u32);
}

impl FileSource for Root {
    fn open(&self, path: &str) -> Result<File> {
        Root::open(self, path)
    }
    fn open_dir(&self, path: &str) -> Result<File> {
        Root::open_dir(self, path)
    }
    fn owner(&self) -> (u32, u32) {
        (0, 0)
    }
}

pub(crate) fn checked(f: &File, owner: (u32, u32), mode: u32, dir: bool) -> Result<Metadata> {
    let m = f.metadata().map_err(|_| "kernel-stat")?;
    need(
        (m.uid(), m.gid()) == owner
            && m.mode() & 0o7777 == mode
            && if dir {
                m.is_dir()
            } else {
                m.is_file() && m.nlink() == 1
            },
        "kernel-metadata",
    )?;
    Ok(m)
}

struct Listing(*mut libc::DIR);

impl Drop for Listing {
    fn drop(&mut self) {
        // SAFETY: fdopendir succeeded, and Listing owns this DIR exclusively.
        unsafe {
            libc::closedir(self.0);
        }
    }
}

fn exact_names(dir: &File, mut expected: BTreeSet<&str>) -> Result<()> {
    let fd = dir.try_clone().map_err(|_| "kernel-dup")?.into_raw_fd();
    // SAFETY: a new descriptor, readable and checked to be a directory.
    let stream = unsafe { libc::fdopendir(fd) };
    if stream.is_null() {
        // SAFETY: failed fdopendir left ownership with the caller.
        drop(unsafe { File::from_raw_fd(fd) });
        return Err("kernel-dir");
    }
    let stream = Listing(stream);
    loop {
        // SAFETY: thread-local errno and a live, exclusively owned DIR. No
        // directory entry or name reference survives the next readdir call.
        let name = unsafe {
            *libc::__errno_location() = 0;
            let entry = libc::readdir(stream.0);
            if entry.is_null() {
                return need(
                    *libc::__errno_location() == 0 && expected.is_empty(),
                    "kernel-list",
                );
            }
            CStr::from_ptr((*entry).d_name.as_ptr())
        };
        let name = name.to_str().map_err(|_| "kernel-name")?;
        if !matches!(name, "." | "..") {
            need(expected.remove(name), "kernel-entry")?;
        }
    }
}

/// The set of this BOOT: the five modules if the owner's first one is there,
/// else three if the cold initializer is there, else two if the power restore
/// is there, else one.
pub(crate) fn set(source: &impl FileSource) -> Set {
    if source.open(&format!("{DIR}/{}", OWNER[0])).is_ok() {
        Set::Five
    } else if source.open(&format!("{DIR}/{COLD}")).is_ok() {
        Set::Three
    } else if source.open(&format!("{DIR}/{POWER}")).is_ok() {
        Set::Two
    } else {
        Set::One
    }
}

pub(crate) fn directories(source: &impl FileSource, set: Set) -> Result<[Identity; 2]> {
    let scan = |path: &str, names| -> Result<Identity> {
        let dir = source.open_dir(path)?;
        let before = Identity::from(&checked(&dir, source.owner(), 0o700, true)?);
        exact_names(&dir, names)?;
        need(
            before == Identity::from(&checked(&dir, source.owner(), 0o700, true)?),
            "kernel-dir-changed",
        )?;
        Ok(before)
    };
    let names = set.members().into_iter().chain([RELEASE]).collect();
    Ok([
        scan(DIR, names)?,
        scan(&format!("{DIR}/{RELEASE}"), BTreeSet::from(["a22x-modem"]))?,
    ])
}
