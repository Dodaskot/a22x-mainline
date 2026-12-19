// SPDX-License-Identifier: GPL-2.0-or-later
//! Flat, pinned inputs. Staging never executes a candidate, dereferences
//! names from an archive, or reads credentials from a running device.
use super::{Result, base, need, read_base};
use a22x_release_pins as pins;
use a22x_selector::native_r::{HELPERS, Role};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

pub(super) const LOCAL: [&str; 10] = [
    "a22x-runtime",
    "a22x-mm-launch",
    "a22x-ofono-ready",
    "a22x-ims",
    "a22x-ims-net",
    "a22x-layout",
    "a22x-conn-select",
    "a22x-modem",
    "a22x-system",
    // W10: built with this release instead of kept from the base image.
    "a22x-sms-writer",
];
const EXTRA: [&str; 5] = [
    "a22x-modemd",
    "a22x-ofono-owner",
    "mm.build",
    "ofono.build",
    "a22x-modemd-r1.service.in",
];
pub(super) const ROLES: [(Role, &str); 2] =
    [(Role::Manager, "mm.build"), (Role::Adapter, "ofono.build")];

pub(super) struct Inputs(BTreeMap<String, Vec<u8>>);

pub(super) fn leaf(key: &str) -> &str {
    key.rsplit('/').next().unwrap_or("")
}

fn names() -> BTreeSet<&'static str> {
    HELPERS
        .lines()
        .map(leaf)
        .chain(LOCAL)
        .chain(EXTRA)
        .collect()
}

fn parse(raw: &[u8]) -> Result<BTreeMap<&str, &str>> {
    need(
        raw.is_ascii() && raw.len() <= 4096 && raw.ends_with(b"\n"),
        "input-lines",
    )?;
    let mut keys = names();
    let mut result = BTreeMap::new();
    let mut last = "";
    for line in std::str::from_utf8(raw)?.split_terminator('\n') {
        let (pin, key) = line.split_once("  ").ok_or("input-row")?;
        need(
            key > last && keys.remove(key) && pins::digest(pin),
            "input-name-or-pin",
        )?;
        result.insert(key, pin);
        last = key;
    }
    need(keys.is_empty() && result.len() == 22, "input-count")?;
    Ok(result)
}

fn owned(file: &File, owner: u32, mode: u32) -> Result<()> {
    let m = file.metadata()?;
    need(
        m.uid() == owner && m.mode() == mode && (m.is_dir() || m.nlink() == 1),
        "input-file-metadata",
    )
}

pub(super) fn arm(data: &[u8]) -> Result<()> {
    need(
        (64..=4 << 20).contains(&data.len())
            && data.starts_with(b"\x7fELF\x02\x01\x01")
            && matches!(data[16..20], [2 | 3, 0, 183, 0])
            && data[20..24] == [1, 0, 0, 0]
            && data[52..56] == [64, 0, 56, 0]
            && data[56..58] != [0, 0],
        "input-arm64",
    )
}

impl Inputs {
    pub(super) fn load(dir: &Path, pin: &str) -> Result<Self> {
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(dir)?;
        let owner = std::fs::metadata("/proc/self")?.uid();
        owned(&directory, owner, 0o040700)?;
        let root = std::path::PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()));
        let mut allowed = names();
        allowed.insert("SHA256SUMS");
        for entry in std::fs::read_dir(&root)? {
            let item = entry?;
            need(
                item.file_type()?.is_file()
                    && allowed.remove(item.file_name().to_str().ok_or("input-encoding")?),
                "input-directory",
            )?;
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_CLOEXEC | libc::O_NONBLOCK | libc::O_NOFOLLOW)
                .open(item.path())?;
            owned(&file, owner, 0o100600)?;
        }
        need(allowed.is_empty(), "input-missing")?;
        let raw = read_base(&root.join("SHA256SUMS"), pin)?;
        let mut files = BTreeMap::new();
        for (name, sha) in parse(&raw)? {
            let data = read_base(&root.join(name), sha)?;
            if name.ends_with(".build") || name.ends_with(".in") {
                need(
                    !data.is_empty() && data.is_ascii() && data.len() <= 2048,
                    "input-descriptor",
                )?;
            } else {
                arm(&data)?;
            }
            files.insert(name.to_owned(), data);
        }
        Ok(Self(files))
    }
    pub(super) fn get(&self, key: &str) -> Result<&[u8]> {
        Ok(self.0.get(key).ok_or("input-key")?.as_slice())
    }
    pub(super) fn sha(&self, key: &str) -> Result<String> {
        Ok(base::digest(self.get(key)?))
    }
    pub(super) fn component(&self, role: Role, key: &str) -> Result<Vec<u8>> {
        let text = std::str::from_utf8(self.get(key)?)?;
        let (lock, commit) = text
            .strip_suffix('\n')
            .and_then(|row| row.split_once(' '))
            .ok_or("bad-build")?;
        Ok(role.encode(self.get(leaf(role.entry()))?, lock, commit)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_names_no_aliases_or_extra_roles() {
        let keys = names();
        assert_eq!(keys.len(), 22);
        let valid = keys
            .iter()
            .map(|name| format!("{}  {name}\n", "1".repeat(64)))
            .collect::<String>();
        assert_eq!(parse(valid.as_bytes()).unwrap().len(), 22);
        let first = valid.lines().next().unwrap();
        for bad in [
            valid.replacen("  ", " ", 1),
            valid.replacen("  ", "  ../", 1),
            valid.replace("mm.build", "other.build"),
            format!("{valid}{first}\n"),
            valid.replacen("1", "F", 1),
            valid.trim_end().to_owned(),
            valid.replace("a22x-ims\n", "a22x-ims-net\n"),
        ] {
            assert!(parse(bad.as_bytes()).is_err());
        }
    }
    #[test]
    fn arm_excludes_scripts_relocatable_and_other_cpus() {
        assert!(arm(b"#!/bin/sh").is_err());
        let mut data = [0; 64];
        data[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        data[16..21].copy_from_slice(&[3, 0, 183, 0, 1]);
        data[52..57].copy_from_slice(&[64, 0, 56, 0, 1]);
        arm(&data).unwrap();
        for (i, b) in [(16, 1), (18, 62), (4, 1), (56, 0), (20, 2)] {
            let mut bad = data;
            bad[i] = b;
            assert!(arm(&bad).is_err());
        }
    }
}
