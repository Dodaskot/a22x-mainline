// SPDX-License-Identifier: GPL-2.0-or-later
//! Six metadata observations for R1 admission. No record body, path supplied
//! by a client, system bus, writer or service operation is involved.
#![deny(unsafe_op_in_unsafe_fn)]

use a22x_admission_native::{Guards, Mark, Result};
use std::path::Path;

mod directory;
use directory::Dir;

fn mark(present: bool) -> Mark {
    if present { Mark::Present } else { Mark::Absent }
}

/// Retain the entire first chain until the second walk has finished. This
/// also pins parent inodes covering paths for which lookup returned ENOENT.
struct Walk {
    directories: [Option<Dir>; 9],
    guards: Guards,
}

impl Walk {
    fn read(path: &Path, uid: u32) -> Result<Self> {
        let root = Dir::root(path, uid)?;
        let run = Dir::child(Some(&root), c"run", false)?;
        let var = Dir::child(Some(&root), c"var", false)?;
        let lib = Dir::child(var.as_ref(), c"lib", false)?;
        let mm = Dir::child(lib.as_ref(), c"a22x-mm-native", true)?;
        let inbox = Dir::child(mm.as_ref(), c"inbox.v1", true)?;
        let sms = Dir::child(lib.as_ref(), c"a22x-sms", false)?;
        let runtime = Dir::child(run.as_ref(), c"a22x-ofono-native", false)?;
        let persistent = Dir::child(lib.as_ref(), c"a22x-ofono-native", false)?;

        let names = Dir::entries(mm.as_ref())?;
        if names.inbox != inbox.is_some()
            || matches!((&mm, &inbox), (Some(a), Some(b)) if a.same_inode(b))
        {
            return Err("guard-tree-changed");
        }
        let guards = Guards {
            mm_pending: mark(names.pending),
            inbox_entry: mark(Dir::entries(inbox.as_ref())?.any),
            confirming: mark(Dir::present(sms.as_ref(), c"confirming.v1")?),
            archive_pending: mark(Dir::present(sms.as_ref(), c"archive-pending.v1")?),
            prepared: mark(Dir::present(runtime.as_ref(), c"prepared.v1")?),
            active: mark(Dir::present(persistent.as_ref(), c"active.v1")?),
        };
        Ok(Self {
            directories: [
                Some(root),
                run,
                var,
                lib,
                mm,
                inbox,
                sms,
                runtime,
                persistent,
            ],
            guards,
        })
    }

    fn confirm(self, other: Self) -> Result<Guards> {
        if self.guards != other.guards {
            return Err("guard-tree-changed");
        }
        // Check the leaves first, then the parents through the open root.
        for (first, last) in self.directories.iter().zip(&other.directories).rev() {
            match (first, last) {
                (Some(a), Some(b)) => a.confirm(b)?,
                (None, None) => {}
                _ => return Err("guard-tree-changed"),
            }
        }
        Ok(self.guards)
    }
}

fn capture_at(path: &Path, uid: u32) -> Result<Guards> {
    let first = Walk::read(path, uid)?;
    first.confirm(Walk::read(path, uid)?)
}

/// Collect a fresh R1 guard set. Only confirmed absence yields Mark::Absent.
/// Any existing marker (even a dangling link) yields Mark::Present. The
/// caller must propagate errors, and must pass all six marks to R1Host for
/// each selection or launch boundary. This snapshot acquires no lock.
pub fn capture() -> Result<Guards> {
    capture_at(Path::new("/"), 0)
}

#[cfg(test)]
#[allow(dead_code)]
#[path = "../../admission-native/tests/support/mod.rs"]
mod support;
#[cfg(test)]
mod tests;
