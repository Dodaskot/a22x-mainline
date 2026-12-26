// SPDX-License-Identifier: GPL-2.0-or-later
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

pub const MODULE_PATH: &str = "sys/module/a22x_ccci_runtime_probe";
/// From module n103 on (W06 step 1) runtime.ko carries the owner of the first
/// start and is named a22x_ccci_modem: power-restore.ko refuses its restore
/// while a module of the old name is loaded, and this one is loaded before.
/// From n105 on (W06 step 3) that restore is a part of this module and is told
/// of the stages, not of module names.
/// Exactly one of the names may be loaded; the pin is the same note.
pub const MERGED_PATH: &str = "sys/module/a22x_ccci_modem";
/// From n106 on (W06 step 4) the one module is named a22x_modem: the platform
/// driver of the node "mediatek,mddriver", with the same stages.
pub const PLATFORM_PATH: &str = "sys/module/a22x_modem";
const HEADER: [u8; 16] = *b"\x04\0\0\0\x14\0\0\0\x03\0\0\0GNU\0";
pub const NOTE_LEN: usize = HEADER.len() + 20;

/// The BOOT build selects exactly one ABI pin. No environment variable or
/// fallback build ID can relax it. SHA-256 covers the entire 36-byte GNU note.
#[derive(Clone, Copy)]
pub enum ModulePin {
    Exact([u8; NOTE_LEN]),
    Sha256 {
        expected: [u8; 32],
        digest: fn(&[u8]) -> [u8; 32],
    },
}

impl ModulePin {
    pub const fn build_id(id: [u8; 20]) -> Self {
        let mut note = [0; NOTE_LEN];
        let mut i = 0;
        while i < HEADER.len() {
            note[i] = HEADER[i];
            i += 1;
        }
        while i < NOTE_LEN {
            note[i] = id[i - HEADER.len()];
            i += 1;
        }
        Self::Exact(note)
    }

    fn accepts(self, bytes: &[u8]) -> bool {
        match self {
            Self::Exact(note) => bytes == note,
            Self::Sha256 { expected, digest } => digest(bytes) == expected,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ModuleError {
    Unavailable,
    NotLive,
    WrongLoadedModule,
    Changed,
}

impl ModuleError {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Unavailable => "module-unavailable",
            Self::NotLive => "module-not-live",
            Self::WrongLoadedModule => "wrong-loaded-module",
            Self::Changed => "module-changed",
        }
    }
}

/// Read-only equivalent of runtime.check_module. The caller supplies its
/// mounted root explicitly. The early ExecCondition never invokes this check.
pub fn check_module(root: &Path, pin: ModulePin) -> Result<(), ModuleError> {
    inspect(root, |bytes| pin.accepts(bytes))
}

fn identity(path: &Path) -> std::io::Result<(u64, u64)> {
    let dir = fs::metadata(path)?;
    Ok((dir.dev(), dir.ino()))
}

fn bytes(path: &Path, max: usize) -> std::io::Result<Vec<u8>> {
    // Read one extra byte to distinguish an exact file from a matching prefix.
    // sysfs st_size is not a reliable measure of attribute length.
    let mut result = Vec::with_capacity(max + 1);
    File::open(path)?
        .take((max + 1) as u64)
        .read_to_end(&mut result)?;
    Ok(result)
}

/// The directory of the loaded modem module, by any of its names, never two.
fn loaded(root: &Path) -> Result<std::path::PathBuf, ModuleError> {
    let mut found = [MODULE_PATH, MERGED_PATH, PLATFORM_PATH]
        .into_iter()
        .filter(|name| fs::symlink_metadata(root.join(name)).is_ok());
    match (found.next(), found.next()) {
        (Some(name), None) => Ok(root.join(name)),
        (None, _) => Err(ModuleError::Unavailable),
        (Some(_), Some(_)) => Err(ModuleError::WrongLoadedModule),
    }
}

fn inspect(root: &Path, accepts: impl FnOnce(&[u8]) -> bool) -> Result<(), ModuleError> {
    const LIVE: &[u8] = b"live\n";
    let path = loaded(root)?;
    let state = path.join("initstate");
    let before = identity(&path).map_err(|_| ModuleError::Unavailable)?;
    if bytes(&state, LIVE.len()).map_err(|_| ModuleError::Unavailable)? != LIVE {
        return Err(ModuleError::NotLive);
    }
    let note = bytes(&path.join("notes/.note.gnu.build-id"), NOTE_LEN)
        .map_err(|_| ModuleError::Unavailable)?;
    if note.len() != NOTE_LEN || !note.starts_with(&HEADER) || !accepts(&note) {
        return Err(ModuleError::WrongLoadedModule);
    }
    if bytes(&state, LIVE.len()).map_err(|_| ModuleError::Changed)? != LIVE
        || identity(&path).map_err(|_| ModuleError::Changed)? != before
    {
        return Err(ModuleError::Changed);
    }
    Ok(())
}

#[cfg(test)]
#[path = "../tests/module/files.rs"]
mod tests;
