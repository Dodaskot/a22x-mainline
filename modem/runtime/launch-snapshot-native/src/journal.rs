// SPDX-License-Identifier: GPL-2.0-or-later
//! Inspect names through the held descriptors. Do not open journal entries.
//! Report only the inbox marker. Other names stay entirely inside the scan.
use crate::{fs::Folder, require, Result};
use a22x_mm_launch_native::{Directory, Journal, Stamp, DIR_FLAGS, INBOX_DIR, STATE_DIR};

const STATE: &str = "a22x-mm-native";
const INBOX: &str = "inbox.v1";

pub(crate) struct Scan {
    root: Option<Folder>,
    inbox: Option<Folder>,
}
pub(crate) struct Proof {
    root: Option<Stamp>,
    inbox: Option<Stamp>,
}

impl Scan {
    pub fn new(parent: &Folder) -> Result<Self> {
        let root = parent.optional(STATE, Some(0o700))?;
        let inbox = if let Some(dir) = &root {
            dir.optional(INBOX, Some(0o700))?
        } else {
            None
        };
        let scan = Self { root, inbox };
        scan.verify(parent)?;
        Ok(scan)
    }

    pub fn verify(&self, parent: &Folder) -> Result<Proof> {
        if let Some(dir) = &self.root {
            let names = dir.list(256)?;
            require(
                !names.iter().any(|name| name.starts_with(b"pending.")),
                "mm-transition-pending",
            )?;
            require(
                names.iter().any(|key| key == INBOX.as_bytes()) == self.inbox.is_some(),
                "mm-state-changed",
            )?;
            if let Some(inbox) = &self.inbox {
                require(dir.meta.stamp.id != inbox.meta.stamp.id, "mm-state-alias")?;
                require(inbox.list(1)?.is_empty(), "mm-transition-pending")?;
                inbox.recheck(dir, INBOX, true)?;
            } else {
                require(dir.named(INBOX)?.is_none(), "mm-state-changed")?;
            }
            dir.recheck(parent, STATE, true)?;
        } else {
            require(parent.named(STATE)?.is_none(), "mm-state-changed")?;
        }
        Ok(Proof {
            root: self.root.as_ref().map(|d| d.meta.stamp),
            inbox: self.inbox.as_ref().map(|d| d.meta.stamp),
        })
    }
}
impl Proof {
    pub fn journal(&self) -> Journal<'_> {
        fn report(stamp: Option<Stamp>, path: &'static str, has_inbox: bool) -> Directory<'static> {
            let Some(s) = stamp else {
                return Directory::Absent;
            };
            Directory::Present {
                path,
                flags: DIR_FLAGS,
                uid: 0,
                mode: libc::S_IFDIR | 0o700,
                named: s,
                opened: s,
                after: s,
                names: if has_inbox { &[b"inbox.v1"] } else { &[] },
            }
        }
        Journal {
            parent_chain_verified: true,
            root: report(self.root, STATE_DIR, self.inbox.is_some()),
            inbox: report(self.inbox, INBOX_DIR, false),
        }
    }
}
