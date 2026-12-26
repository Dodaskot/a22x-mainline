// SPDX-License-Identifier: GPL-2.0-or-later
use super::policy::{self, Entry, HFP, VOICE};
use crate::{bus::Bus, invalid, Result};
use dbus::blocking::Connection;
use std::ffi::CString;
use std::ffi::OsStr;
use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt};

const FILE: &str = "native selection changed";
const OWNER: &str = "native owner changed";

pub fn system() -> Result<Bus> {
    const SOCKET: &str = "/run/dbus/system_bus_socket";
    let node = fs::symlink_metadata(SOCKET)?;
    if !node.file_type().is_socket() || node.uid() != 0 {
        return Err(invalid(OWNER));
    }
    Connection::new_address(&format!("unix:path={SOCKET}"))
        .map(Bus)
        .map_err(|_| invalid("system bus unavailable"))
}

#[derive(Clone, Copy, Eq, PartialEq, Debug)]
struct Stamp(u64, u64, i64, i64, u64);
fn mark(m: &Metadata) -> Stamp {
    Stamp(m.dev(), m.ino(), m.ctime(), m.ctime_nsec(), m.len())
}

fn regular(entry: Entry, mode: u32, uid: u32, gid: u32, links: u64, length: u64) -> bool {
    mode == libc::S_IFREG | entry.1
        && uid == 0
        && gid == 0
        && links == 1
        && (1..=entry.2 as u64).contains(&length)
}

// Every component, including the final name, is opened relative to its
// checked parent. Never follow a symlink or block opening a substituted FIFO.
fn open(entry: Entry) -> Result<(File, Stamp)> {
    let path = entry.0.strip_prefix('/').ok_or_else(|| invalid(FILE))?;
    let mut current = File::open("/")?;
    let mut names = path.split('/').peekable();
    while let Some(name) = names.next() {
        let dir = current.metadata()?;
        if !dir.is_dir()
            || dir.uid() != 0
            || dir.gid() != 0
            || dir.mode() & 0o022 != 0
            || matches!(name, "" | "." | "..")
        {
            return Err(invalid(FILE));
        }
        let name = CString::new(name).map_err(|_| invalid(FILE))?;
        let mut flags = libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NONBLOCK | libc::O_NOFOLLOW;
        if names.peek().is_some() {
            flags |= libc::O_DIRECTORY;
        }
        // SAFETY: parent and the NUL-terminated single name are both live.
        // No O_CREAT or O_TMPFILE flag needs a variadic mode argument.
        let fd = unsafe { libc::openat(current.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: openat returned a new owned descriptor.
        current = unsafe { File::from_raw_fd(fd) };
    }
    let m = current.metadata()?;
    if !regular(entry, m.mode(), m.uid(), m.gid(), m.nlink(), m.len()) {
        return Err(invalid(FILE));
    }
    Ok((current, mark(&m)))
}

struct Selection(Vec<(Entry, Stamp)>);
impl Selection {
    fn open() -> Result<Self> {
        let mut tracked = Vec::new();
        policy::check(|entry| {
            let (f, stamp) = open(entry)?;
            let mut data = Vec::with_capacity(stamp.4 as usize);
            (&f).take(stamp.4 + 1).read_to_end(&mut data)?;
            if data.len() as u64 != stamp.4 || mark(&f.metadata()?) != stamp {
                return Err(invalid(FILE));
            }
            tracked.push((entry, stamp));
            Ok(data)
        })?;
        let selection = Self(tracked);
        selection.current()?;
        Ok(selection)
    }

    fn image(&self, image: Entry) -> Result<Stamp> {
        self.0
            .iter()
            .find(|(e, _)| *e == image)
            .map(|(_, m)| *m)
            .ok_or_else(|| invalid(FILE))
    }

    fn current(&self) -> Result<()> {
        for (entry, before) in &self.0 {
            if open(*entry)?.1 != *before {
                return Err(invalid(FILE));
            }
        }
        Ok(())
    }
}

fn runtime(root: Option<&OsStr>) -> Result<&'static str> {
    if root.is_some_and(|path| path != "/run/a22x-selected") {
        return Err(invalid(FILE));
    }
    Ok(HFP.0)
}

// The desktop account is selected and dropped to by Graph::start as before.
// Only the privileged voice parent reads BOOT metadata.
pub fn hfp_program() -> Result<&'static str> {
    let program = runtime(std::env::var_os("A22X_RUNTIME").as_deref())?;
    let selected = Selection::open()?;
    if mark(&fs::metadata("/proc/self/exe")?) != selected.image(VOICE)? {
        return Err(invalid(FILE));
    }
    Ok(program)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_regular_file_mode_owner_length_and_links() {
        let entry = Entry("fixture", 0o644, 1152);
        let mode = libc::S_IFREG | 0o644;
        assert!(regular(entry, mode, 0, 0, 1, 1152));
        for other in [libc::S_IFLNK, libc::S_IFIFO, libc::S_IFDIR] {
            assert!(!regular(entry, other | 0o644, 0, 0, 1, 10));
        }
        for args in [
            (mode | 0o002, 0, 0, 1, 1),
            (mode | 0o4000, 0, 0, 1, 1),
            (mode, 1, 0, 1, 1),
            (mode, 0, 1, 1, 1),
            (mode, 0, 0, 2, 1),
            (mode, 0, 0, 1, 0),
            (mode, 0, 0, 1, 1153),
        ] {
            assert!(!regular(entry, args.0, args.1, args.2, args.3, args.4));
        }
    }

    #[test]
    fn hfp_has_only_the_selected_executable() {
        assert_eq!(runtime(None).unwrap(), HFP.0);
        assert_eq!(
            runtime(Some(OsStr::new("/run/a22x-selected"))).unwrap(),
            HFP.0
        );
        for bad in [
            "",
            "/usr/local",
            "/run/a22x-selected/",
            "/run/a22x-selected/../other",
            "relative",
        ] {
            assert!(runtime(Some(OsStr::new(bad))).is_err());
        }
    }
}
