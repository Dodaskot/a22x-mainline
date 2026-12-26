// SPDX-License-Identifier: GPL-2.0-or-later
//! The modem keeps its settings, calibration and identity in files. On this
//! phone they live in three partitions which Android mounts for its file
//! service. Nothing of them is compiled into any program here: every start
//! reads them from the phone it runs on, read-only, and hands one image to
//! the kernel module. What the modem changes afterwards is kept in a
//! separate layer in the root file system. The partitions are never written.
//!
//! File contents are private (they hold the identity of the phone). Nothing
//! in this crate prints, logs or formats them.
#![deny(unsafe_op_in_unsafe_fn)]

pub mod device;
pub mod image;
pub mod layer;
pub mod tree;

use std::collections::{BTreeMap, BTreeSet};

/// Limits of the store in the kernel module.
pub const MAX_FILES: usize = 1024;
pub const MAX_FILE: usize = 2 << 20;
pub const MAX_TOTAL: usize = 48 << 20;
pub const MAX_PATH: usize = 160;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    /// A partition, directory or file of the expected kind is not there.
    Missing,
    /// Present, but not of a form that may be used.
    Invalid,
    TooMany,
    Io,
}
pub type Result<T> = std::result::Result<T, Error>;

/// One of the modem's drive letters and where Android keeps it.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Drive {
    /// `X:` first protected copy.
    X,
    /// `Y:` second protected copy.
    Y,
    /// `Z:` settings, calibration and identity.
    Z,
}

impl Drive {
    pub const ALL: [Self; 3] = [Self::X, Self::Y, Self::Z];

    /// The name in the partition table. Numbers differ between layouts.
    pub fn partition(self) -> &'static str {
        match self {
            Self::X => "protect1",
            Self::Y => "protect2",
            Self::Z => "nvdata",
        }
    }

    /// The directory of the modem inside that partition.
    pub const SUBDIR: &'static str = "md";

    /// The name under which the module's protocol core knows the drive.
    pub fn prefix(self) -> &'static str {
        match self {
            Self::X => "/mnt/vendor/protect_f/md/",
            Self::Y => "/mnt/vendor/protect_s/md/",
            Self::Z => "/mnt/vendor/nvdata/md/",
        }
    }

    pub fn letter(self) -> char {
        match self {
            Self::X => 'X',
            Self::Y => 'Y',
            Self::Z => 'Z',
        }
    }

    /// Split a full name into its drive and the part below it.
    pub fn of(path: &str) -> Option<(Self, &str)> {
        Self::ALL
            .into_iter()
            .find_map(|d| path.strip_prefix(d.prefix()).map(|rest| (d, rest)))
    }
}

/// A name below a drive: plain printable components, nothing that could
/// leave the directory.
pub fn relative_ok(rest: &str) -> bool {
    !rest.is_empty()
        && rest.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && part.bytes().all(|c| (33..=126).contains(&c) && c != b'\\')
        })
}

/// All files of the modem by their full name, and the size of drive `Z:`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Store(BTreeMap<String, Vec<u8>>, BTreeSet<String>, Option<u32>);

/// The unit in which the modem is told the size of a drive: 8 sectors of 512.
pub const DISK_UNIT: u64 = 4096;

/// At most this many directories, which may be empty.
pub const MAX_DIRS: usize = 48;

impl Store {
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn bytes(&self) -> usize {
        self.0.values().map(Vec::len).sum()
    }
    pub fn get(&self, path: &str) -> Option<&[u8]> {
        self.0.get(path).map(Vec::as_slice)
    }
    pub fn files(&self) -> impl Iterator<Item = (&str, &[u8])> {
        self.0.iter().map(|(k, v)| (k.as_str(), v.as_slice()))
    }
    /// Directories which exist on the phone, also the empty ones: the modem
    /// asks for some of them by name before it reads any file.
    pub fn dirs(&self) -> impl Iterator<Item = &str> {
        self.1.iter().map(String::as_str)
    }

    pub fn put_dir(&mut self, path: &str) -> Result<()> {
        let known = Drive::of(path).is_some_and(|(_, rest)| relative_ok(rest));
        if !known || path.len() >= MAX_PATH {
            return Err(Error::Invalid);
        }
        if !self.1.contains(path) && self.1.len() >= MAX_DIRS {
            return Err(Error::TooMany);
        }
        self.1.insert(path.to_owned());
        Ok(())
    }

    /// Size of drive `Z:` in units of `DISK_UNIT`, as `statfs` gives it for
    /// the mounted settings partition. The modem asks for it (DISKINFO).
    pub fn disk(&self) -> Option<u32> {
        self.2
    }

    pub fn set_disk(&mut self, units: u32) -> Result<()> {
        if units == 0 {
            return Err(Error::Invalid);
        }
        self.2 = Some(units);
        Ok(())
    }

    pub fn remove(&mut self, path: &str) -> bool {
        self.0.remove(path).is_some()
    }

    /// Add or replace one file. The whole store stays within the limits.
    pub fn put(&mut self, path: &str, data: Vec<u8>) -> Result<()> {
        let known = Drive::of(path).is_some_and(|(_, rest)| relative_ok(rest));
        if !known || path.len() > MAX_PATH || data.len() > MAX_FILE {
            return Err(Error::Invalid);
        }
        let old = self.0.get(path).map_or(0, Vec::len);
        if (old == 0 && !self.0.contains_key(path) && self.0.len() >= MAX_FILES)
            || self.bytes() - old + data.len() > MAX_TOTAL
        {
            return Err(Error::TooMany);
        }
        self.0.insert(path.to_owned(), data);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_stay_inside_their_drive() {
        for good in ["NVRAM/NVD_DATA/AB12_000", "CK47_000", "a/b/c.d"] {
            assert!(relative_ok(good), "{good}");
        }
        for bad in [
            "", "/a", "a/", "a//b", "..", "a/../b", "./a", "a b", "a\\b", "ї",
        ] {
            assert!(!relative_ok(bad), "{bad}");
        }
        let (drive, rest) = Drive::of("/mnt/vendor/nvdata/md/NVRAM/X").unwrap();
        assert_eq!((drive, rest), (Drive::Z, "NVRAM/X"));
        assert!(Drive::of("/mnt/vendor/nvdata/other").is_none());
    }

    #[test]
    fn the_store_refuses_foreign_names_and_too_much() {
        let mut s = Store::default();
        assert_eq!(s.put("/etc/passwd", vec![1]), Err(Error::Invalid));
        assert_eq!(
            s.put("/mnt/vendor/nvdata/md/../x", vec![1]),
            Err(Error::Invalid)
        );
        let name = |n: usize| format!("{}F{n}", Drive::X.prefix());
        assert_eq!(s.put(&name(0), vec![0; MAX_FILE + 1]), Err(Error::Invalid));
        for n in 0..MAX_FILES {
            s.put(&name(n), vec![7]).unwrap();
        }
        assert_eq!(s.put(&name(MAX_FILES), vec![7]), Err(Error::TooMany));
        // Replacing an existing file is no new file.
        s.put(&name(3), vec![8, 9]).unwrap();
        assert_eq!((s.len(), s.bytes()), (MAX_FILES, MAX_FILES + 1));
        assert!(s.remove(&name(3)) && !s.remove(&name(3)));
    }
}
