// SPDX-License-Identifier: GPL-2.0-or-later
//! Read existing, root-controlled selection and journal files. No writes or locks.
use std::{
    fs::{self, Metadata, OpenOptions},
    io::{ErrorKind, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

use super::{pid, unique};

const ENABLED: &str = "run/a22x-selected/ofono.enabled";
const NATIVE: &str = "run/a22x-selected/ofono.native";
const PROGRAM: &str = "run/a22x-selected/libexec/a22x-ofono/a22x-ofono-owner";
const PREPARED: &str = "run/a22x-ofono-native/prepared.v1";
const ACTIVE: &str = "var/lib/a22x-ofono-native/active.v1";
const LIMIT: u64 = 320;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Stamp(u64, u64, i64, i64, u64);

fn stamp(meta: &Metadata, uid: u32, mode: u32) -> Option<Stamp> {
    (meta.is_file()
        && meta.uid() == uid
        && meta.nlink() == 1
        && meta.mode() & 0o7777 == mode
        && meta.len() > 0)
        .then(|| {
            Stamp(
                meta.dev(),
                meta.ino(),
                meta.ctime(),
                meta.ctime_nsec(),
                meta.len(),
            )
        })
}

pub(super) struct Files<'a> {
    pub root: &'a Path,
    pub uid: u32,
}

impl Files<'_> {
    fn directory(&self, name: &str, private: bool) -> Option<()> {
        let m = self.root.join(name).symlink_metadata().ok()?;
        (m.is_dir()
            && m.uid() == self.uid
            && m.mode() & 0o022 == 0
            && (!private || m.mode() & 0o7777 == 0o700))
            .then_some(())
    }

    fn regular(&self, name: &str, mode: u32) -> Option<Stamp> {
        stamp(
            &self.root.join(name).symlink_metadata().ok()?,
            self.uid,
            mode,
        )
    }

    fn read(&self, name: &str, mode: u32, limit: u64) -> Option<(Stamp, String)> {
        let before = self.regular(name, mode)?;
        if before.4 > limit {
            return None;
        }
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.root.join(name))
            .ok()?;
        let opened = || stamp(&file.metadata().ok()?, self.uid, mode);
        if opened()? != before {
            return None;
        }
        let mut data = String::new();
        (&file).take(limit + 1).read_to_string(&mut data).ok()?;
        (data.len() as u64 == before.4
            && opened()? == before
            && self.regular(name, mode)? == before)
            .then_some((before, data))
    }

    pub fn selected(&self) -> Option<[Stamp; 3]> {
        for dir in [
            "run",
            "run/a22x-selected",
            "run/a22x-selected/libexec",
            "run/a22x-selected/libexec/a22x-ofono",
        ] {
            self.directory(dir, false)?;
        }
        let marker = |name| {
            let (id, value) = self.read(name, 0o644, 2)?;
            (value == "1\n").then_some(id)
        };
        Some([
            marker(ENABLED)?,
            marker(NATIVE)?,
            self.regular(PROGRAM, 0o755)?,
        ])
    }

    pub fn committed(&self) -> Option<(Stamp, String)> {
        self.directory("run", false)?;
        self.directory("run/a22x-ofono-native", true)?;
        self.directory("var", false)?;
        self.directory("var/lib", false)?;
        self.directory("var/lib/a22x-ofono-native", true)?;
        match fs::symlink_metadata(self.root.join(PREPARED)) {
            Err(e) if e.kind() == ErrorKind::NotFound => self.read(ACTIVE, 0o600, LIMIT),
            _ => None,
        }
    }
}

pub(super) struct Record<'a> {
    pub bus: &'a str,
    pub owner: &'a str,
    pub pid: u32,
    pub daemon: Option<u32>,
}

fn number(field: &str) -> Option<u64> {
    let n: u64 = field.parse().ok()?;
    (n.to_string() == field).then_some(n)
}

// The active record is emitted by ofono_owner::service::Selection::encode.
// The owner and MM validate generations and the daemon's file identities.
// This reader only confirms the public bus and peer identities.
pub(super) fn record(text: &str) -> Option<Record<'_>> {
    let mut fields = text.strip_suffix('\n')?.split(' ');
    let version = fields.next()?;
    let bus = fields.next()?;
    let owner = fields.next()?;
    let mm = pid(fields.next()?)?;
    let client = number(fields.next()?)?;
    let generation = [number(fields.next()?)?, number(fields.next()?)?];
    if bus.len() != 32
        || !bus.bytes().all(|c| c.is_ascii_hexdigit())
        || !unique(owner)
        || !(1..u32::MAX as u64).contains(&client)
        || generation == [0, 0]
    {
        return None;
    }
    let daemon = match version {
        "1" => None,
        "2" => {
            let daemon = pid(fields.next()?)?;
            for _ in 0..6 {
                number(fields.next()?)?;
            }
            Some(daemon)
        }
        _ => return None,
    };
    fields.next().is_none().then_some(Record {
        bus,
        owner,
        pid: mm,
        daemon,
    })
}
