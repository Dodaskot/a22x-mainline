// SPDX-License-Identifier: GPL-2.0-or-later
//! Pass the wrapper's admission in a single sealed record. No command, secret
//! material, pathname, bus address or process handle is accepted in the record.
use crate::{Dir, Result, Selector, choice::Choice, digest_bytes, hex, manifest::MEDIA, require};
use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::fs::{FileExt, MetadataExt};

const MAGIC: &[u8; 8] = b"A22XSL1\0";
const SIZE: usize = 160;
const SEALS: i32 = libc::F_SEAL_WRITE | libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL;
const OFONO_UNITS: u8 = 1;
const V2_DISPATCH: u8 = 2;
const MM_DISPATCH: u8 = 4;
const INBOX_DISPATCH: u8 = 8;
const ALL_FLAGS: u8 = OFONO_UNITS | V2_DISPATCH | MM_DISPATCH | INBOX_DISPATCH;

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Action {
    Select = 1,
    Verify = 2,
}

struct Admission {
    flags: u8,
    dev: u64,
    ino: u64,
    boot: [u8; 32],
    preference: [u8; 32],
    profiles: [[u8; 32]; 2],
}

impl Admission {
    fn parse(raw: &[u8; SIZE], action: Action) -> Result<Self> {
        require(
            &raw[..8] == MAGIC
                && raw[8] == action as u8
                && raw[9] & !ALL_FLAGS == 0
                && raw[10..16] == [0; 6],
            "admission-format",
        )?;
        let word = |at| {
            let mut field = [0; 8];
            field.copy_from_slice(&raw[at..at + 8]);
            u64::from_le_bytes(field)
        };
        let pin = |at| {
            let mut field = [0; 32];
            field.copy_from_slice(&raw[at..at + 32]);
            field
        };
        let row = Self {
            flags: raw[9],
            dev: word(16),
            ino: word(24),
            boot: pin(32),
            preference: pin(64),
            profiles: [pin(96), pin(128)],
        };
        require(
            row.boot != [0; 32]
                && row.profiles.iter().all(|v| *v != [0; 32])
                && (row.preference == [0; 32]) == (action == Action::Verify),
            "admission-digest",
        )?;
        Ok(row)
    }

    fn from_file(file: &File, uid: u32, action: Action) -> Result<Self> {
        // SAFETY: F_GET_SEALS only queries the supplied live descriptor.
        let seals = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GET_SEALS) };
        require(seals >= 0 && seals & SEALS == SEALS, "unsealed-admission")?;
        let st = file.metadata().map_err(|_| "admission-file")?;
        require(
            st.is_file()
                && st.uid() == uid
                && st.nlink() == 0
                && st.mode() & 0o7777 == 0o400
                && st.len() == SIZE as u64,
            "admission-file",
        )?;
        let mut raw = [0; SIZE];
        file.read_exact_at(&mut raw, 0)
            .map_err(|_| "admission-file")?;
        Self::parse(&raw, action)
    }
}

fn readonly(fd: RawFd) -> Result<File> {
    require(fd > 2, "descriptor")?;
    // SAFETY: no borrowed Rust descriptor is constructed from caller-controlled
    // input. The kernel checks the source integer and creates a new owned fd.
    let duplicate = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
    require(duplicate >= 0, "descriptor")?;
    // SAFETY: fcntl returned one fresh descriptor, transferred exactly once.
    let file = unsafe { File::from_raw_fd(duplicate) };
    // SAFETY: F_GETFL only queries the supplied live descriptor.
    let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
    require(
        flags >= 0 && flags & (libc::O_ACCMODE | libc::O_PATH) == libc::O_RDONLY,
        "descriptor-access",
    )?;
    Ok(file)
}

/// Execute the action against the trusted wrapper's already opened root.
/// The caller is responsible for system admission and the identity of this ELF.
pub fn execute(action: Action, root_fd: RawFd, admission_fd: RawFd) -> Result<Vec<u8>> {
    require(root_fd != admission_fd, "descriptor")?;
    // SAFETY: these four credential getters take no pointers and cannot fail.
    let (uid, real, gid, group) = unsafe {
        (
            libc::geteuid(),
            libc::getuid(),
            libc::getegid(),
            libc::getgid(),
        )
    };
    require(uid == real && gid == group, "unexpected-credentials")?;
    let directory = readonly(root_fd)?;
    let proof = Admission::from_file(&readonly(admission_fd)?, uid, action)?;
    let identity = directory.metadata().map_err(|_| "root-descriptor")?;
    require(
        (identity.dev(), identity.ino()) == (proof.dev, proof.ino),
        "wrong-root",
    )?;
    let root = Dir::from_open(directory, uid)?;
    let boot = root.provider_dir("run/a22x")?;
    let read = |i: usize| {
        let bytes = boot.read(MEDIA[i], 4 << 20, Some(0o600))?;
        require(
            digest_bytes(&bytes)? == proof.profiles[i],
            "profile-admission",
        )?;
        Ok(bytes)
    };
    let first = read(0)?;
    let second = read(1)?;
    let manager = action == Action::Select
        && Choice::load(&root, Some(&proof.preference))?
            .manager
            .is_some();
    let selector = Selector {
        root: &root,
        boot_pin: &hex(&proof.boot)?,
        media: [&first, &second],
        native_units_verified: proof.flags & OFONO_UNITS != 0,
        v2_dispatch_verified: proof.flags & V2_DISPATCH != 0,
        mm_dispatch_verified: proof.flags & MM_DISPATCH != 0,
        inbox_dispatch_verified: proof.flags & INBOX_DISPATCH != 0,
        mm_idle: &|| {
            root.mm_idle()?;
            if manager {
                root.ofono_idle()?;
            }
            Ok(())
        },
    };
    match action {
        Action::Select => selector.select_bound(Some(&proof.preference)),
        Action::Verify => selector.verify(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_header_action_and_reserved_bits() {
        let mut raw = [1; SIZE];
        raw[..8].copy_from_slice(MAGIC);
        raw[9] = ALL_FLAGS;
        raw[10..16].fill(0);
        assert!(Admission::parse(&raw, Action::Select).is_ok());
        assert!(Admission::parse(&raw, Action::Verify).is_err());
        for pos in 0..16 {
            let mut incorrect = raw;
            incorrect[pos] ^= 0x80;
            assert!(Admission::parse(&incorrect, Action::Select).is_err());
        }
        raw[8] = 2;
        assert!(Admission::parse(&raw, Action::Verify).is_err());
        raw[64..96].fill(0);
        assert!(Admission::parse(&raw, Action::Verify).is_ok());
        for offset in [32, 96, 128] {
            let mut incorrect = raw;
            incorrect[offset..offset + 32].fill(0);
            assert!(Admission::parse(&incorrect, Action::Verify).is_err());
        }
    }
}
