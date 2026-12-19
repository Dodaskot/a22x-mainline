// SPDX-License-Identifier: GPL-2.0-or-later
//! A missing entry requires a verified negative, never an I/O failure.
use crate::{require, FileId, Result};

pub const STATE_DIR: &str = "/var/lib/a22x-mm-native";
pub const INBOX_DIR: &str = "/var/lib/a22x-mm-native/inbox.v1";
pub const DIR_FLAGS: i32 = libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_RDONLY | libc::O_CLOEXEC;

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Stamp {
    pub id: FileId,
    pub ctime_ns: u64,
}
impl Stamp {
    pub(crate) fn valid(self) -> bool {
        self.id.ino != 0 && self.ctime_ns != 0
    }
}

/// Facts from the owner of the verified directory. Entries are just names,
/// never file contents. A changed parent chain must yield Unknown.
pub enum Directory<'a> {
    Unknown,
    Absent,
    Present {
        path: &'a str,
        flags: i32,
        uid: u32,
        mode: u32,
        named: Stamp,
        opened: Stamp,
        after: Stamp,
        names: &'a [&'a [u8]],
    },
}

impl Directory<'_> {
    fn verify(&self, inbox: bool) -> Result<Option<Stamp>> {
        match self {
            Directory::Unknown => Err("mm-state-unknown"),
            Directory::Absent => Ok(None),
            Directory::Present {
                path,
                flags,
                uid,
                mode,
                named,
                opened,
                after,
                names,
            } => {
                require(
                    *flags == DIR_FLAGS && *path == if inbox { INBOX_DIR } else { STATE_DIR },
                    "mm-state-source",
                )?;
                require(*uid == 0 && *mode == libc::S_IFDIR | 0o700, "mm-state-mode")?;
                require(
                    named.valid() && named == opened && opened == after,
                    "mm-state-changed",
                )?;
                for name in *names {
                    require(
                        !inbox && !name.starts_with(b"pending."),
                        "mm-transition-pending",
                    )?;
                    require(
                        !name.is_empty()
                            && name.len() <= 255
                            && !name.contains(&0)
                            && !name.contains(&b'/')
                            && *name != b"."
                            && *name != b"..",
                        "mm-state-unknown",
                    )?;
                }
                Ok(Some(*named))
            }
        }
    }
}

pub struct Journal<'a> {
    pub parent_chain_verified: bool,
    pub root: Directory<'a>,
    pub inbox: Directory<'a>,
}
impl Journal<'_> {
    pub(crate) fn verify(&self) -> Result<[Option<Stamp>; 2]> {
        require(self.parent_chain_verified, "mm-state-unknown")?;
        let root = self.root.verify(false)?;
        let inbox = self.inbox.verify(true)?;
        let has_inbox = match self.root {
            Directory::Present { names, .. } => names.contains(&b"inbox.v1".as_slice()),
            _ => false,
        };
        require(
            has_inbox == inbox.is_some()
                && (inbox.is_none() || root.map(|r| r.id) != inbox.map(|d| d.id)),
            "mm-state-changed",
        )?;
        Ok([root, inbox])
    }
}
