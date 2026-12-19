// SPDX-License-Identifier: GPL-2.0-or-later
//! What the modem has written since the phone left Android. The partitions
//! stay as they are; the changes live in one directory per phone:
//!
//! ```text
//! <layers>/<file system id of the settings partition>/X|Y|Z/<name>
//! <layers>/<id>/deleted          one full name on each line
//! ```
//! The directory is named after the partition it belongs to, so a root file
//! system moved to another phone starts there with that phone's own files.
use crate::{tree, Drive, Error, Result, Store};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

const DELETED: &str = "deleted";

/// What the system decides anew at every start, so the modem's memory of it
/// is not carried over: its radio switch (flight mode and the like, IP36)
/// and its choice of the card for mobile data (IP01: one byte followed the
/// card which carried the data, and a start with the second card stored
/// left the data on neither, 2026-12-18). Everything else is kept.
const NOT_KEPT: [&str; 2] = [
    "/mnt/vendor/nvdata/md/NVRAM/NVD_DATA/IP36_",
    "/mnt/vendor/nvdata/md/NVRAM/NVD_DATA/IP01_",
];

fn kept(path: &str) -> bool {
    !NOT_KEPT.iter().any(|prefix| path.starts_with(prefix))
}

pub fn directory(layers: &Path, id: &str) -> Result<PathBuf> {
    let plain = id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit());
    plain.then(|| layers.join(id)).ok_or(Error::Invalid)
}

fn deleted(layer: &Path) -> Result<BTreeSet<String>> {
    match std::fs::read_to_string(layer.join(DELETED)) {
        Ok(text) => Ok(text.lines().map(str::to_owned).collect()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeSet::new()),
        Err(_) => Err(Error::Io),
    }
}

/// Put the layer over the files read from the partitions.
pub fn apply(layer: &Path, store: &mut Store) -> Result<()> {
    for path in deleted(layer)? {
        store.remove(&path);
    }
    for drive in Drive::ALL {
        let mut changed = Store::default();
        match tree::open_dir(&layer.join(drive.letter().to_string())) {
            Ok(dir) => tree::read(&dir, drive, &mut changed)?,
            Err(Error::Missing) => {}
            Err(e) => return Err(e),
        }
        // Also a layer written before this rule existed.
        for (path, data) in changed.files().filter(|(path, _)| kept(path)) {
            store.put(path, data.to_vec())?;
        }
    }
    Ok(())
}

/// Keep the difference between what the partitions hold and what the modem
/// has now. Returns how many files were written and how many names removed.
pub fn save(layer: &Path, base: &Store, now: &Store) -> Result<(usize, usize)> {
    let mut gone = BTreeSet::new();
    let mut written = 0;
    for (path, data) in now.files().filter(|(path, _)| kept(path)) {
        let (drive, rest) = Drive::of(path).ok_or(Error::Invalid)?;
        let target = layer.join(drive.letter().to_string());
        if base.get(path) == Some(data) {
            // Back to the partition's content: the layer has nothing to say.
            match std::fs::remove_file(target.join(rest)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(Error::Io),
                _ => {}
            }
        } else {
            tree::write(&target, rest, data)?;
            written += 1;
        }
    }
    for (path, _) in base.files() {
        if now.get(path).is_none() {
            gone.insert(path.to_owned());
        }
    }
    // A file of an earlier layer which the modem has deleted since.
    for drive in Drive::ALL {
        let mut old = Store::default();
        if let Ok(dir) = tree::open_dir(&layer.join(drive.letter().to_string())) {
            tree::read(&dir, drive, &mut old)?;
        }
        for (path, _) in old.files() {
            if now.get(path).is_none() {
                let (_, rest) = Drive::of(path).ok_or(Error::Invalid)?;
                std::fs::remove_file(layer.join(drive.letter().to_string()).join(rest))
                    .map_err(|_| Error::Io)?;
            }
        }
    }
    let text: String = gone.iter().map(|p| format!("{p}\n")).collect();
    std::fs::create_dir_all(layer).map_err(|_| Error::Io)?;
    let temporary = layer.join(format!("{DELETED}.new"));
    std::fs::write(&temporary, text).map_err(|_| Error::Io)?;
    std::fs::rename(&temporary, layer.join(DELETED)).map_err(|_| Error::Io)?;
    Ok((written, gone.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(drive: Drive, rest: &str) -> String {
        format!("{}{rest}", drive.prefix())
    }

    #[test]
    fn a_layer_holds_exactly_the_changes_and_gives_them_back() {
        let dir = std::env::temp_dir().join(format!("nv-layer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let layer = directory(&dir, "0123456789abcdef0123456789abcdef").unwrap();
        let mut base = Store::default();
        base.put(&name(Drive::Z, "NVRAM/A"), vec![1]).unwrap();
        base.put(&name(Drive::Z, "NVRAM/B"), vec![2]).unwrap();
        base.put(&name(Drive::X, "C"), vec![3]).unwrap();
        let mut now = base.clone();
        now.put(&name(Drive::Z, "NVRAM/A"), vec![9, 9]).unwrap();
        now.put(&name(Drive::Y, "NEW"), vec![4]).unwrap();
        now.remove(&name(Drive::X, "C"));
        assert_eq!(save(&layer, &base, &now), Ok((2, 1)));
        assert!(!layer.join("Z/NVRAM/B").exists());

        let mut again = base.clone();
        apply(&layer, &mut again).unwrap();
        assert!(again.files().eq(now.files()));

        // The modem puts A back and deletes its new file.
        let mut later = now.clone();
        later.put(&name(Drive::Z, "NVRAM/A"), vec![1]).unwrap();
        later.remove(&name(Drive::Y, "NEW"));
        assert_eq!(save(&layer, &base, &later), Ok((0, 1)));
        assert!(!layer.join("Z/NVRAM/A").exists() && !layer.join("Y/NEW").exists());
        let mut again = base.clone();
        apply(&layer, &mut again).unwrap();
        assert!(again.files().eq(later.files()));

        // No layer at all is the partitions' own state.
        let mut plain = base.clone();
        apply(&dir.join("ffffffffffffffffffffffffffffffff"), &mut plain).unwrap();
        assert!(plain.files().eq(base.files()));
        assert!(directory(&dir, "../x").is_err());

        // The radio switch is the one thing which is not carried over.
        let radio = name(Drive::Z, "NVRAM/NVD_DATA/IP36_003");
        let mut on = base.clone();
        on.put(&radio, vec![0; 104]).unwrap();
        let other = directory(&dir, "00000000000000000000000000000001").unwrap();
        assert_eq!(save(&other, &base, &on), Ok((0, 0)));
        assert!(!other.join("Z/NVRAM/NVD_DATA/IP36_003").exists());
        let data = name(Drive::Z, "NVRAM/NVD_DATA/IP01_026");
        let mut second = base.clone();
        second.put(&data, vec![2; 16]).unwrap();
        assert_eq!(save(&other, &base, &second), Ok((0, 0)));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
