// SPDX-License-Identifier: GPL-2.0-or-later
use crate::{CONDITION, CONDITIONAL, DIRECTORY};

/// Paths in the BOOT archive have no leading slash.
pub const LAYOUT: &str = "run/a22x/libexec/a22x-layout";
pub const DROPIN: &[u8] = b"[Service]\nExecCondition=/run/a22x/libexec/a22x-layout %n\n";

/// A newc entry. Mode includes the file type. Bytes are borrowed from the
/// supplied build artifact or static drop-in, with no second ELF allocation.
pub struct Entry<'a> {
    pub path: String,
    pub mode: u32,
    pub data: &'a [u8],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InstallError {
    MissingCompanion(&'static str),
    InvalidElf,
}

/// Prepare a complete set of entries off-tree. The build owner authenticates
/// its ELF and target ABI and applies this set before sealing the inventory.
pub fn install_conditions<'a>(
    mut contains: impl FnMut(&str) -> bool,
    layout_elf: &'a [u8],
) -> Result<Vec<Entry<'a>>, InstallError> {
    let mut entries = Vec::with_capacity(2 * CONDITIONAL.len() + 1);
    for name in CONDITIONAL {
        let unit = format!("{DIRECTORY}{name}");
        if !contains(&unit) {
            return Err(InstallError::MissingCompanion(name));
        }
        let folder = format!("{unit}.d");
        let path = format!("{folder}/{CONDITION}");
        entries.push(Entry {
            path: folder,
            mode: 0o040755,
            data: b"",
        });
        entries.push(Entry {
            path,
            mode: 0o100644,
            data: DROPIN,
        });
    }
    // A shell script or incomplete header cannot be installed for direct exec.
    // This structural guard does not replace the build owner's digest check.
    if !executable_elf(layout_elf) {
        return Err(InstallError::InvalidElf);
    }
    entries.push(Entry {
        path: LAYOUT.into(),
        mode: 0o100755,
        data: layout_elf,
    });
    Ok(entries)
}

fn executable_elf(data: &[u8]) -> bool {
    // ELF64 little-endian ET_EXEC or PIE, with complete program headers.
    if data.len() < 64
        || !data.starts_with(b"\x7fELF\x02\x01\x01")
        || !matches!(data[16..18], [2 | 3, 0])
        || data[20..24] != [1, 0, 0, 0]
        || data[52..56] != [64, 0, 56, 0]
        || data[24..32] == [0; 8]
    {
        return false;
    }
    // All reads below are in the complete file header or a complete phdr.
    let word = |bytes: &[u8]| u64::from_le_bytes(bytes.try_into().unwrap());
    let entry = word(&data[24..32]);
    let count = u16::from_le_bytes([data[56], data[57]]);
    let offset = word(&data[32..40]);
    let Some(end) = offset.checked_add(u64::from(count) * 56) else {
        return false;
    };
    if offset < 64 || end > data.len() as u64 {
        return false;
    }
    let mut executable = false;
    for header in data[offset as usize..end as usize].as_chunks::<56>().0 {
        if header[..4] != [1, 0, 0, 0] {
            // PT_LOAD
            continue;
        }
        let address = word(&header[16..24]);
        let size = word(&header[32..40]);
        if size > word(&header[40..48])
            || word(&header[8..16])
                .checked_add(size)
                .is_none_or(|last| last > data.len() as u64)
        {
            return false;
        }
        if header[4] & 1 != 0 && entry.checked_sub(address).is_some_and(|at| at < size) {
            executable = true;
        }
    }
    executable
}
