// SPDX-License-Identifier: GPL-2.0-or-later
//! Set aside the markers of an MM or oFono adapter that no longer exists.
//!
//! A marker names one operation whose outcome its owner never learned. Its
//! owner is gone once the writer lock is free, and no operation is repeated
//! from a marker. Keeping it in place would refuse every later start, so a
//! single crash or a flat battery would leave the phone without a network
//! until someone moved files by hand. The evidence is kept, with a bound.
use super::{Result, need};
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const LOCK: &str = "run/a22x-sms-writer.lock";
const JOURNAL: &str = "var/lib/a22x-mm-native";
const RECEIPTS: &str = "var/lib/a22x-mm-native/inbox.v1";
const SINGLE: [&str; 3] = [
    "var/lib/a22x-sms/confirming.v1",
    "var/lib/a22x-sms/archive-pending.v1",
    "var/lib/a22x-ofono-native/active.v1",
];
const PREPARED: &str = "run/a22x-ofono-native/prepared.v1";
const RETIRED: &str = "var/lib/a22x-mm-retired";
const KEEP: usize = 64;

fn private(dir: &Path, uid: u32) -> Result<bool> {
    match dir.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(_) => Err("leftover-state"),
        Ok(m) => {
            need(
                m.is_dir() && m.uid() == uid && m.mode() & 0o7777 == 0o700,
                "leftover-directory",
            )?;
            Ok(true)
        }
    }
}

fn entries(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut list = dir
        .read_dir()
        .and_then(|d| {
            d.map(|e| e.map(|e| e.path()))
                .collect::<std::io::Result<Vec<_>>>()
        })
        .map_err(|_| "leftover-list")?;
    list.sort();
    Ok(list)
}

/// Returns the number of markers moved. A live owner keeps all of its own.
pub fn retire(root: &Path, uid: u32) -> Result<usize> {
    // The same lock an MM holds for its whole life. A missing file means no
    // MM has started since boot.
    let lock = match OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(root.join(LOCK))
    {
        Ok(file) => {
            if file.try_lock().is_err() {
                return Ok(0);
            }
            Some(file)
        }
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(_) => return Err("leftover-lock"),
    };
    let mut left = Vec::new();
    let journal = root.join(JOURNAL);
    if private(&journal, uid)? {
        left.extend(entries(&journal)?.into_iter().filter(|p| {
            p.file_name()
                .is_some_and(|n| n.as_encoded_bytes().starts_with(b"pending."))
        }));
        let receipts = root.join(RECEIPTS);
        if private(&receipts, uid)? {
            left.extend(entries(&receipts)?);
        }
    }
    left.extend(
        SINGLE
            .map(|name| root.join(name))
            .into_iter()
            .filter(|p| p.symlink_metadata().is_ok()),
    );
    if !left.is_empty() {
        let dir = root.join(RETIRED);
        if !private(&dir, uid)? {
            DirBuilder::new()
                .mode(0o700)
                .create(&dir)
                .map_err(|_| "leftover-store")?;
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| "leftover-clock")?
            .as_nanos();
        for path in &left {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or("leftover-name")?;
            let target = dir.join(format!("{now:020}-{name}"));
            need(target.symlink_metadata().is_err(), "leftover-target")?;
            fs::rename(path, target).map_err(|_| "leftover-move")?;
        }
        let kept = entries(&dir)?;
        for old in kept.iter().take(kept.len().saturating_sub(KEEP)) {
            let _ = fs::remove_file(old).or_else(|_| fs::remove_dir(old));
        }
    }
    let _ = fs::remove_file(root.join(PREPARED));
    drop(lock);
    Ok(left.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;

    fn fixture(tag: &str) -> (PathBuf, u32) {
        let root = std::env::temp_dir().join(format!("a22x-left-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let mk = |p: &str| {
            DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(root.join(p))
                .unwrap()
        };
        for dir in [
            "run/a22x-ofono-native",
            RECEIPTS,
            "var/lib/a22x-sms/inbox",
            "var/lib/a22x-ofono-native",
        ] {
            mk(dir);
        }
        for file in [
            "var/lib/a22x-mm-native/pending.0000001d00000008",
            "var/lib/a22x-mm-native/n084.lock",
            "var/lib/a22x-mm-native/inbox.v1/7",
            "var/lib/a22x-sms/inbox/message",
            SINGLE[0],
            SINGLE[2],
            PREPARED,
            LOCK,
        ] {
            File::create(root.join(file)).unwrap();
        }
        let uid = root.metadata().unwrap().uid();
        (root, uid)
    }

    #[test]
    fn a_gone_owner_never_blocks_the_next_start_and_messages_stay() {
        let (root, uid) = fixture("gone");
        assert_eq!(retire(&root, uid), Ok(4));
        assert_eq!(retire(&root, uid), Ok(0));
        assert_eq!(entries(&root.join(RETIRED)).unwrap().len(), 4);
        assert!(root.join("var/lib/a22x-sms/inbox/message").exists());
        assert!(root.join("var/lib/a22x-mm-native/n084.lock").exists());
        assert!(!root.join(PREPARED).exists());
        for n in 0..90 {
            File::create(root.join(format!("{JOURNAL}/pending.{n:016x}"))).unwrap();
        }
        assert_eq!(retire(&root, uid), Ok(90));
        assert_eq!(entries(&root.join(RETIRED)).unwrap().len(), KEEP);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_live_owner_keeps_its_markers() {
        let (root, uid) = fixture("live");
        let held = File::open(root.join(LOCK)).unwrap();
        held.try_lock().unwrap();
        assert_eq!(retire(&root, uid), Ok(0));
        assert!(root.join(SINGLE[2]).exists() && root.join(PREPARED).exists());
        drop(held);
        assert_eq!(retire(&root, uid), Ok(4));
        fs::remove_dir_all(root).unwrap();
    }
}
