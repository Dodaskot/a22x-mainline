// SPDX-License-Identifier: GPL-2.0-or-later
//! Userspace checks for the mounted connectivity view. The service
//! entry points are start and post only. No fallback or setup operations.
#![forbid(unsafe_code)]

mod bringup;
mod profile;
use a22x_admission_native::sha256;
pub use bringup::{start as bring_up, Setup};
use profile::*;
pub use profile::{BASE, WMT};
use std::ffi::OsString;

pub const PROGRAM: &str = "/run/a22x/conn/a22x-conn-select";
pub const MODE: u32 = 0o755;
const MAX_NOTES: usize = 65_536;
const DIRECTORY: u32 = 0o040000;
const REGULAR: u32 = 0o100000;
const TYPE: u32 = 0o170000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Denied;
pub type Result<T> = std::result::Result<T, Denied>;

fn require(condition: bool) -> Result<()> {
    condition.then_some(()).ok_or(Denied)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Metadata {
    pub device: u64,
    pub inode: u64,
    pub mode: u32,
    pub links: u64,
    pub uid: u32,
    pub gid: u32,
    pub size: u64,
    pub access_seconds: i64,
    pub modified_ns: i128,
    pub changed_ns: i128,
}
type Identity = (u64, u64);
impl Metadata {
    fn identity(self) -> Identity {
        (self.device, self.inode)
    }

    fn stable(self, after: Self) -> bool {
        // A read under relatime may change access time.
        Self {
            access_seconds: after.access_seconds,
            ..self
        } == after
    }

    fn trusted(self, kind: u32) -> bool {
        self.mode & TYPE == kind && self.uid == 0 && self.gid == 0
    }
}

pub struct Kernel {
    pub machine: String,
    pub release: String,
    pub version: String,
}

/// Implementations must not follow final symlinks. read must fail on an
/// empty, oversized or nonregular input. start is the one effect: bring_up
/// with the admitted files, and never a second time.
pub trait Io {
    fn uname(&mut self) -> Result<Kernel>;
    fn meta(&mut self, path: &str) -> Result<Option<Metadata>>;
    fn entries(&mut self, path: &str) -> Result<Vec<String>>;
    fn readonly(&mut self, path: &str) -> Result<bool>;
    fn read(&mut self, path: &str, limit: usize) -> Result<Vec<u8>>;
    fn start(&mut self) -> Result<()>;
}

fn word(bytes: &[u8]) -> Result<usize> {
    Ok(u32::from_le_bytes(bytes.try_into().map_err(|_| Denied)?) as usize)
}

/// The kernel note stream contains 4-byte aligned little-endian records.
/// Require exactly one GNU type 3 descriptor of 20 bytes.
pub fn build_id(mut notes: &[u8]) -> Result<[u8; 20]> {
    require((1..=MAX_NOTES).contains(&notes.len()))?;
    let mut found = None;
    while !notes.is_empty() {
        let header = notes.get(..12).ok_or(Denied)?;
        let namesz = word(&header[..4])?;
        let descsz = word(&header[4..8])?;
        let kind = word(&header[8..])?;
        require((1..=128).contains(&namesz) && descsz <= MAX_NOTES)?;
        let descriptor = 12 + namesz.next_multiple_of(4);
        let end = descriptor + descsz.next_multiple_of(4);
        require(end <= notes.len())?;
        let name = &notes[12..12 + namesz];
        require(name.ends_with(&[0]) && !name[..namesz - 1].contains(&0))?;
        if name == b"GNU\0" && kind == 3 {
            require(found.is_none() && descsz == 20)?;
            found = Some(
                notes[descriptor..descriptor + 20]
                    .try_into()
                    .map_err(|_| Denied)?,
            );
        }
        notes = &notes[end..];
    }
    found.ok_or(Denied)
}

fn resolve(io: &mut impl Io, _facts: &Facts) -> Result<()> {
    let identity = io.uname()?;
    require(identity.machine == "aarch64")?;
    // The release only (W07): the Wi-Fi and Bluetooth modules carry it in
    // their vermagic. Another build of the same release is accepted.
    require(identity.release == RELEASE)
}

fn directory(io: &mut impl Io, path: &str, perm: Option<u32>) -> Result<()> {
    let info = io.meta(path)?.ok_or(Denied)?;
    require(
        info.trusted(DIRECTORY)
            && info.mode & 0o7022 == 0
            && perm.is_none_or(|bits| info.mode & 0o7777 == bits),
    )
}

fn checked_file(
    io: &mut impl Io,
    path: &str,
    fact: FileFact,
    perm: u32,
    read: bool,
) -> Result<Identity> {
    let before = io.meta(path)?.ok_or(Denied)?;
    require(
        before.trusted(REGULAR)
            && before.mode & 0o7777 == perm
            && before.links == 1
            && before.size == fact.size as u64,
    )?;
    if read {
        let data = io.read(path, fact.size)?;
        require(data.len() == fact.size && sha256(data) == fact.digest)?;
        require(before.stable(io.meta(path)?.ok_or(Denied)?))?;
    }
    Ok(before.identity())
}

fn files(io: &mut impl Io, facts: &Facts) -> Result<()> {
    directory(io, "/", None)?;
    directory(io, "/run", Some(0o755))?;
    directory(io, "/run/a22x", Some(0o755))?;
    directory(io, BASE, Some(0o700))?;
    checked_file(io, WMT, facts.tool, MODE, true)?;
    let source = format!("{MUX}/{RELEASE}");
    directory(io, MUX, Some(0o700))?;
    directory(io, &source, Some(0o700))?;
    let mut expected = NAMES.map(|name| format!("{name}.ko"));
    expected.sort_unstable();
    require(io.entries(&source)? == expected)?;

    let mut keys = [(0, 0); 5];
    for (i, name) in NAMES.into_iter().enumerate() {
        let visible = format!("{BASE}/{name}.ko");
        let provided = format!("{source}/{name}.ko");
        let fact = facts.items[i].file;
        let key = checked_file(io, &visible, fact, 0o644, true)?;
        require(io.readonly(&visible)?)?;
        require(checked_file(io, &provided, fact, 0o644, false)? == key)?;
        keys[i] = key;
    }
    keys.sort_unstable();
    require(keys.windows(2).all(|pair| pair[0] != pair[1]))
}

fn live(io: &mut impl Io, facts: &Facts) -> Result<Option<[Identity; 5]>> {
    let mut state = [(0, 0); 5];
    let mut found = 0;
    for (i, name) in NAMES.into_iter().enumerate() {
        let node = format!("/sys/module/{name}");
        let Some(before) = io.meta(&node)? else {
            continue;
        };
        let status = format!("{node}/initstate");
        require(before.mode & TYPE == DIRECTORY)?;
        require(io.read(&status, 24)? == b"live\n")?;
        let note = io.read(&format!("{node}/notes/.note.gnu.build-id"), 36)?;
        require(note.len() == 36 && sha256(note) == facts.items[i].note)?;
        require(io.read(&status, 24)? == b"live\n" && io.meta(&node)? == Some(before))?;
        state[i] = before.identity();
        found += 1;
    }
    match found {
        0 => Ok(None),
        5 => Ok(Some(state)),
        _ => Err(Denied),
    }
}

#[derive(Clone, Copy)]
enum Phase {
    Start,
    Post,
}

fn arguments(args: &[OsString], euid: u32) -> Result<Phase> {
    let [path, phase] = args else {
        return Err(Denied);
    };
    require(euid == 0 && path == PROGRAM)?;
    match phase.as_encoded_bytes() {
        b"start" => Ok(Phase::Start),
        b"post" => Ok(Phase::Post),
        _ => Err(Denied),
    }
}

fn check(io: &mut impl Io, phase: Phase, facts: &Facts) -> Result<()> {
    resolve(io, facts)?;
    match phase {
        Phase::Start => {
            files(io, facts)?;
            let before = live(io, facts)?;
            require(live(io, facts)? == before)?;
            resolve(io, facts)?;
            io.start()
        }
        Phase::Post => {
            // The post audit resolves again before taking its first snapshot.
            resolve(io, facts)?;
            let before = live(io, facts)?.ok_or(Denied)?;
            require(live(io, facts)? == Some(before))?;
            resolve(io, facts)
        }
    }
}

/// All admission facts are fixed at build time. The only possible effect on
/// success is one connectivity start. Post only inspects state.
pub fn run(io: &mut impl Io, args: &[OsString], euid: u32) -> Result<()> {
    check(io, arguments(args, euid)?, &CURRENT)
}

#[cfg(test)]
mod tests;
