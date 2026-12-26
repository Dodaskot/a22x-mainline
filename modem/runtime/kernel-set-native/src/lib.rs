// SPDX-License-Identifier: GPL-2.0-or-later
//! R1 kernel group inventory and descriptor-based checks. The files come
//! from the BOOT whose archive the init checked; here they are checked by
//! owner, mode, size, ELF type and the launcher bind, not by a list of
//! hashes (W07). Recheck immediately before using the evidence.
//! This library never loads, maps or executes a member.
mod files;
mod index;
#[cfg(test)]
mod tests;

use a22x_platform_native::{Identity, Result, Root, need};
use files::{FileSource, checked, directories};
pub use index::{COLD, OWNER, POWER, Set, paths};
use index::{Kind, entries};
use std::collections::BTreeSet;
use std::fs::File;
use std::os::unix::fs::{FileExt, MetadataExt};

struct Record {
    path: String,
    mode: u32,
    id: Identity,
    member: Option<&'static str>,
    held: Option<File>,
}

impl Record {
    fn check(&self, file: &File, owner: (u32, u32)) -> Result<()> {
        need(
            self.id == Identity::from(&checked(file, owner, self.mode, false)?),
            "kernel-replaced",
        )
    }
}

/// Five (or three, two, one) read-only descriptors plus witnesses for all supporting files.
pub struct Verified {
    owner: (u32, u32),
    set: Set,
    files: Vec<Record>,
    directories: [Identity; 2],
}

impl Verified {
    /// The modules of this BOOT: five, or three with the owner inside runtime.ko.
    pub fn set(&self) -> Set {
        self.set
    }

    /// Accept only the bare basenames of the set. Verification uses positioned
    /// reads so each descriptor starts at offset zero. Consumers sharing a
    /// descriptor should also use positioned reads.
    pub fn get(&self, name: &str) -> Result<&File> {
        let rec = self
            .files
            .iter()
            .find(|r| r.member == Some(name))
            .ok_or("kernel-name")?;
        let file = rec.held.as_ref().ok_or("kernel-descriptor")?;
        rec.check(file, self.owner)?;
        Ok(file)
    }

    pub fn recheck(&self, root: &Root) -> Result<()> {
        self.recheck_from(root)
    }

    fn recheck_from(&self, source: &impl FileSource) -> Result<()> {
        need(self.owner == source.owner(), "kernel-owner")?;
        for r in &self.files {
            if let Some(held) = &r.held {
                r.check(held, self.owner)?;
            }
            r.check(&source.open(&r.path)?, self.owner)?;
        }
        need(
            self.directories == directories(source, self.set)?,
            "kernel-directory-replaced",
        )
    }
}

// ELF identification for the three executable paths.
fn executable(file: &File) -> Result<()> {
    let mut h = [0u8; 64];
    file.read_exact_at(&mut h, 0).map_err(|_| "kernel-elf")?;
    need(
        &h[..7] == b"\x7fELF\x02\x01\x01"
            && matches!(h[16..18], [2 | 3, 0])
            && h[18..20] == [183, 0]
            && h[20..24] == [1, 0, 0, 0]
            && h[24..32] != [0; 8]
            && h[52..54] == [64, 0],
        "kernel-elf",
    )
}

/// Verify the fixed group and retain its member descriptors. No mutable
/// path, mode or cap is selected by data from the group index; the only
/// choice is between the two fixed sets, by the presence of the owner's
/// first module (n103, W06 step 1).
pub fn verify(root: &Root) -> Result<Verified> {
    verify_from(root)
}

fn verify_from(source: &impl FileSource) -> Result<Verified> {
    let owner = source.owner();
    let mut seen = BTreeSet::new();
    let mut launcher = None;
    let set = files::set(source);
    let mut files = Vec::new();
    let dirs = directories(source, set)?;
    for e in entries(set) {
        let f = source.open(&e.path)?;
        let mode = e.mode();
        let m = checked(&f, owner, mode, false)?;
        need(e.accepts(m.len()), "kernel-size")?;
        let key = (m.dev(), m.ino());
        if e.kind == Kind::BoundLauncher {
            need(launcher == Some(key), "kernel-bind")?;
        } else {
            need(seen.insert(key), "kernel-alias")?;
        }
        if e.kind == Kind::Launcher {
            launcher = Some(key);
        }
        if mode == 0o755 {
            executable(&f)?;
        }
        let member = match e.kind {
            Kind::Member(name) => Some(name),
            _ => None,
        };
        let rec = Record {
            path: e.path,
            mode,
            id: Identity::from(&m),
            member,
            held: Some(f),
        };
        rec.check(rec.held.as_ref().ok_or("kernel-descriptor")?, owner)?;
        files.push(rec);
    }
    let mut verified = Verified {
        owner,
        set,
        files,
        directories: dirs,
    };
    verified.recheck_from(source)?;
    for record in &mut verified.files {
        if record.member.is_none() {
            record.held = None;
        }
    }
    Ok(verified)
}
