// SPDX-License-Identifier: GPL-2.0-or-later
//! All paths below the caller's root are fixed by the library. Every
//! component is resolved relative to an open, validated directory.
use crate::{Error, Result};
use std::ffi::CString;
use std::fs::{File, Metadata, OpenOptions, Permissions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

const FLAGS: i32 = libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK;
const DIRECTORY: i32 = libc::O_RDONLY | libc::O_DIRECTORY;

#[derive(Debug)]
pub struct Root {
    fd: File,
    pub(crate) owner: u32,
    pub(crate) system: bool,
}

fn io_reason(error: io::Error) -> Error {
    if error.kind() == io::ErrorKind::NotFound {
        "missing-file"
    } else {
        "unreadable-file"
    }
}

fn key(part: &str) -> Result<CString> {
    if matches!(part, "" | "." | "..") || part.contains('/') {
        return Err("invalid-path");
    }
    CString::new(part).map_err(|_| "invalid-path")
}

fn open_at(parent: &File, part: &str, flags: i32) -> Result<File> {
    let name = key(part)?;
    // SAFETY: parent and name remain valid. A creation, if requested,
    // starts private regardless of the process umask.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            FLAGS | flags,
            0o600 as libc::mode_t,
        )
    };
    if fd < 0 {
        return Err(io_reason(io::Error::last_os_error()));
    }
    // SAFETY: openat returned a fresh descriptor transferred exactly once.
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn inspect(fd: &File, owner: u32, directory: bool) -> Result<Metadata> {
    let m = fd.metadata().map_err(io_reason)?;
    let kind = if directory { m.is_dir() } else { m.is_file() };
    if !kind || m.uid() != owner || m.mode() & 0o6022 != 0 {
        return Err(if directory {
            "untrusted-directory"
        } else {
            "untrusted-file"
        });
    }
    if !directory && m.nlink() != 1 {
        return Err("aliased-file");
    }
    Ok(m)
}

fn same(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

fn stable(a: &Metadata, b: &Metadata) -> bool {
    same(a, b) && a.len() == b.len() && a.ctime() == b.ctime() && a.ctime_nsec() == b.ctime_nsec()
}

/// Only compare to exact short masks, the conventional merged-usr link and
/// an alias naming ModemManager.service in a unit directory (at most 50
/// bytes). An overlong target can never match, even if its prefix looks valid.
pub(super) fn target(fd: &File) -> Result<Vec<u8>> {
    let mut buffer = [0u8; 64];
    // SAFETY: readlinkat with an empty name inspects the pinned O_PATH
    // symlink itself. The buffer is writable for exactly the supplied size.
    let n = unsafe {
        libc::readlinkat(
            fd.as_raw_fd(),
            c"".as_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        )
    };
    if n < 0 {
        return Err("unreadable-file");
    }
    Ok(buffer[..n as usize].to_vec())
}

fn mkdir(parent: &File, part: &str) -> Result<()> {
    let name = key(part)?;
    // SAFETY: parent is held across the call, name is one terminated component.
    if unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) } != 0 {
        return Err("policy-mkdir");
    }
    Ok(())
}

fn mode(file: &File, bits: u32) -> Result<()> {
    file.set_permissions(Permissions::from_mode(bits))
        .map_err(|_| "policy-mode")
}

impl Root {
    pub fn from_open(fd: File, owner: u32) -> Result<Self> {
        inspect(&fd, owner, true)?;
        Ok(Self {
            fd,
            owner,
            system: false,
        })
    }

    pub fn open(path: &Path, owner: u32) -> Result<Self> {
        let fd = OpenOptions::new()
            .read(true)
            .custom_flags(FLAGS | DIRECTORY)
            .open(path)
            .map_err(io_reason)?;
        let mut root = Self::from_open(fd, owner)?;
        root.system = path.as_os_str() == "/";
        Ok(root)
    }

    pub(super) fn directory(&self, path: &str, create: bool) -> Result<File> {
        let mut dir = self.fd.try_clone().map_err(io_reason)?;
        inspect(&dir, self.owner, true)?;
        for part in path.split('/') {
            let child = match open_at(&dir, part, DIRECTORY) {
                Err("missing-file") if create => {
                    mkdir(&dir, part)?;
                    let made = open_at(&dir, part, DIRECTORY)?;
                    inspect(&made, self.owner, true)?;
                    mode(&made, 0o755)?;
                    made
                }
                other => other?,
            };
            inspect(&child, self.owner, true)?;
            dir = child;
        }
        Ok(dir)
    }

    fn parent(&self, relative: &str) -> Result<File> {
        let (folder, _) = relative.rsplit_once('/').ok_or("invalid-path")?;
        // Debian's /lib may be a symlink. A descriptor in this alternate
        // directory is always a conflict. Probe only the canonical in-root
        // counterpart, never traverse an arbitrary link or an absolute target.
        if folder == "lib/dbus-1/system-services" {
            let lib = open_at(&self.fd, "lib", libc::O_PATH)?;
            if lib.metadata().map_err(io_reason)?.is_symlink() {
                if !matches!(target(&lib)?.as_slice(), b"usr/lib" | b"/usr/lib") {
                    return Err("untrusted-directory");
                }
                return self.directory("usr/lib/dbus-1/system-services", false);
            }
        }
        self.directory(folder, false)
    }

    /// Keep a dangling last component visible for conflict detection.
    pub(super) fn entry(&self, relative: &str) -> Result<Option<File>> {
        let (_, leaf) = relative.rsplit_once('/').ok_or("invalid-path")?;
        match self
            .parent(relative)
            .and_then(|dir| open_at(&dir, leaf, libc::O_PATH))
        {
            Ok(fd) => Ok(Some(fd)),
            Err("missing-file") => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(super) fn read(&self, relative: &str, limit: u64) -> Result<Vec<u8>> {
        let (_, leaf) = relative.rsplit_once('/').ok_or("invalid-path")?;
        let dir = self.parent(relative)?;
        let named = open_at(&dir, leaf, libc::O_PATH)?;
        let before = inspect(&named, self.owner, false)?;
        if before.len() == 0 || before.len() > limit {
            return Err("bad-size");
        }
        let fd = open_at(&dir, leaf, libc::O_RDONLY)?;
        let opened = inspect(&fd, self.owner, false)?;
        if !stable(&opened, &before) {
            return Err("changed-file");
        }
        let mut data = Vec::with_capacity(before.len() as usize + 1);
        (&fd)
            .take(before.len() + 1)
            .read_to_end(&mut data)
            .map_err(io_reason)?;
        let end = inspect(&fd, self.owner, false)?;
        let final_name = self.entry(relative)?.ok_or("changed-file")?;
        if data.len() as u64 != before.len()
            || !stable(&before, &end)
            || !stable(&end, &inspect(&final_name, self.owner, false)?)
        {
            return Err("changed-file");
        }
        Ok(data)
    }

    /// Use a private staging directory on the destination filesystem. Only
    /// the hard link exposes a policy. Existing destinations are never opened
    /// for writing or chmod'ed. With `replace` an older copy of this stack's
    /// own rule is replaced in one rename (a BOOT update changes it); without
    /// it an existing name is left alone and refused.
    pub(super) fn publish(
        &self,
        folder: &File,
        name: &str,
        bytes: &[u8],
        replace: bool,
    ) -> Result<()> {
        let dest = key(name)?;
        let next = key(&format!(".{name}.a22x-new"))?;
        inspect(folder, self.owner, true)?;
        let mut stage = Stage::create(folder, self.owner)?;
        let file = &mut stage.file;
        inspect(file, self.owner, false)?;
        file.write_all(bytes).map_err(|_| "policy-write")?;
        mode(file, 0o644)?;
        file.sync_all().map_err(|_| "policy-sync")?;
        let source = open_at(&stage.fd, "policy", libc::O_PATH)?;
        let m = inspect(file, self.owner, false)?;
        if !same(&m, &inspect(&source, self.owner, false)?)
            || m.len() != bytes.len() as u64
            || m.mode() & 0o7777 != 0o644
            || !same(
                &folder.metadata().map_err(io_reason)?,
                &self
                    .directory(crate::POLICY_DIR, false)?
                    .metadata()
                    .map_err(io_reason)?,
            )
        {
            return Err("changed-file");
        }
        // SAFETY: the two directory handles and single-component names stay
        // live. linkat never replaces an existing name (including a symlink).
        let target = if replace { &next } else { &dest };
        if unsafe {
            libc::linkat(
                stage.fd.as_raw_fd(),
                c"policy".as_ptr(),
                folder.as_raw_fd(),
                target.as_ptr(),
                0,
            )
        } != 0
        {
            return Err(
                if io::Error::last_os_error().kind() == io::ErrorKind::AlreadyExists {
                    "different-bus-policy"
                } else {
                    "policy-link"
                },
            );
        }
        // SAFETY: both names are single components in the same held folder;
        // rename replaces the old rule at once, never leaving none.
        if replace
            && unsafe {
                libc::renameat(
                    folder.as_raw_fd(),
                    next.as_ptr(),
                    folder.as_raw_fd(),
                    dest.as_ptr(),
                )
            } != 0
        {
            return Err("policy-link");
        }
        stage.finish()?;
        folder.sync_all().map_err(|_| "policy-directory-sync")
    }
}

/// Own only scratch names created by this invocation. No recursive deletion.
struct Stage<'a> {
    parent: &'a File,
    name: CString,
    fd: File,
    file: File,
    active: bool,
}

impl<'a> Stage<'a> {
    fn create(parent: &'a File, owner: u32) -> Result<Self> {
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::time::{SystemTime, UNIX_EPOCH};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "policy-clock")?
            .as_nanos();
        let name = format!(
            ".a22x-stage-{stamp:x}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        mkdir(parent, &name)?;
        let fd = open_at(parent, &name, DIRECTORY)?;
        let info = inspect(&fd, owner, true)?;
        if info.mode() & 0o7777 != 0o700 {
            return Err("policy-mode");
        }
        let file = open_at(&fd, "policy", libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY)?;
        Ok(Stage {
            parent,
            name: key(&name)?,
            fd,
            file,
            active: true,
        })
    }

    fn finish(mut self) -> Result<()> {
        self.active = false;
        self.release()
    }

    fn release(&self) -> Result<()> {
        let named = open_at(&self.fd, "policy", libc::O_PATH)?;
        if !same(
            &named.metadata().map_err(io_reason)?,
            &self.file.metadata().map_err(io_reason)?,
        ) {
            return Err("changed-file");
        }
        // SAFETY: only the created scratch leaf and its empty directory are
        // addressed. No destination name is accepted by this operation.
        if unsafe { libc::unlinkat(self.fd.as_raw_fd(), c"policy".as_ptr(), 0) } != 0 {
            return Err("policy-stage-release");
        }
        let current = open_at(
            self.parent,
            self.name.to_str().map_err(|_| "invalid-path")?,
            DIRECTORY,
        )?;
        if !same(
            &current.metadata().map_err(io_reason)?,
            &self.fd.metadata().map_err(io_reason)?,
        ) {
            return Err("changed-file");
        }
        // SAFETY: the checked name and directory are still borrowed here.
        if unsafe {
            libc::unlinkat(
                self.parent.as_raw_fd(),
                self.name.as_ptr(),
                libc::AT_REMOVEDIR,
            )
        } != 0
        {
            return Err("policy-stage-release");
        }
        Ok(())
    }
}

impl Drop for Stage<'_> {
    fn drop(&mut self) {
        if self.active {
            let _ = self.release();
        }
    }
}
