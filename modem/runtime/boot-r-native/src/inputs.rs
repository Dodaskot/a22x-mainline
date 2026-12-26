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
/// The table of access points of the release and where its data come from.
/// Both or none: a set without them gives the same image as before.
const TABLES: [&str; 2] = ["NOTICE.access-points", "access-points"];
/// The table of carrier profiles of the release. It may come with the two
/// above; the service has a profile for everyone without it.
const PROFILES: &str = "carrier-profiles";
/// The power service, instead of the one of the base image.
pub(super) const POWER: &str = "t2-powerd";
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
    keys.extend(TABLES);
    keys.insert(PROFILES);
    keys.insert(POWER);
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
    need(complete(keys), "input-count")?;
    Ok(result)
}

/// What is still missing is optional: all tables, or the profiles alone, and
/// the power service.
fn complete(mut missing: BTreeSet<&str>) -> bool {
    missing.remove(POWER);
    let profiles = missing.remove(PROFILES);
    let tables = TABLES.iter().filter(|key| missing.remove(**key)).count();
    missing.is_empty() && (tables == 0 || profiles && tables == TABLES.len())
}

/// The last line is `end` and the digest of everything in front of it. The
/// service checks the same before it uses a row.
fn table(data: &[u8]) -> Result<()> {
    let text = std::str::from_utf8(data)?;
    let at = text
        .strip_suffix('\n')
        .and_then(|t| t.rfind('\n'))
        .ok_or("input-table")?
        + 1;
    let sum = base::digest(&data[..at]);
    need(
        data.len() <= 256 << 10 && text[at..] == format!("end {sum}\n"),
        "input-table",
    )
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
        (64..=6 << 20).contains(&data.len())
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
        allowed.extend(TABLES);
        allowed.insert(PROFILES);
        allowed.insert(POWER);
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
        need(complete(allowed), "input-missing")?;
        let raw = read_base(&root.join("SHA256SUMS"), pin)?;
        let mut files = BTreeMap::new();
        for (name, sha) in parse(&raw)? {
            let data = read_base(&root.join(name), sha)?;
            if name == "access-points" || name == PROFILES {
                table(&data)?;
            } else if name.ends_with(".build")
                || name.ends_with(".in")
                || name == "NOTICE.access-points"
            {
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
    pub(super) fn power(&self) -> Option<&[u8]> {
        self.0.get(POWER).map(Vec::as_slice)
    }
    pub(super) fn tables(&self) -> impl Iterator<Item = (&'static str, &[u8])> {
        TABLES
            .into_iter()
            .chain([PROFILES])
            .filter_map(|key| Some((key, self.0.get(key)?.as_slice())))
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
        // The table and its notice come together and in the same order.
        let rows = |extra: &[&'static str]| {
            let all: BTreeSet<_> = keys.iter().chain(extra).copied().collect();
            all.iter()
                .map(|name| format!("{}  {name}\n", "1".repeat(64)))
                .collect::<String>()
        };
        assert_eq!(parse(rows(&TABLES).as_bytes()).unwrap().len(), 24);
        for one in TABLES {
            assert!(parse(rows(&[one]).as_bytes()).is_err());
        }
        // The profiles come only with both of them.
        assert_eq!(
            parse(rows(&[TABLES[0], TABLES[1], PROFILES]).as_bytes())
                .unwrap()
                .len(),
            25
        );
        assert!(parse(rows(&[PROFILES]).as_bytes()).is_err());
        assert!(parse(rows(&[TABLES[1], PROFILES]).as_bytes()).is_err());
        assert!(parse(rows(&["carrier-profile"]).as_bytes()).is_err());
        // The power service does not depend on them.
        assert_eq!(parse(rows(&[POWER]).as_bytes()).unwrap().len(), 23);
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
    fn a_table_carries_its_own_digest() {
        let rows = "a22x-access-points 1\nrow\n";
        let good = format!("{rows}end {}\n", base::digest(rows.as_bytes()));
        table(good.as_bytes()).unwrap();
        for bad in [
            good.replacen("row", "raw", 1),
            good.trim_end().to_owned(),
            format!("{good}\n"),
            format!("{good}{good}"),
            rows.to_owned(),
            String::new(),
        ] {
            assert!(table(bad.as_bytes()).is_err());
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
        // The same limit as in every program on the phone which reads it.
        let mut long = data.to_vec();
        long.resize(6 << 20, 0);
        arm(&long).unwrap();
        long.push(0);
        assert!(arm(&long).is_err());
    }
}
