// SPDX-License-Identifier: GPL-2.0-or-later
use crate::{add, align, zeroed, Error, Result, EPOCH};
use std::collections::BTreeMap;

const MAGIC: &[u8; 6] = b"070701";
const HEADER: usize = 110;
const TRAILER: &str = "TRAILER!!!";
const TYPE: u32 = 0o170000;
const DIR: u32 = 0o040000;
const FILE: u32 = 0o100000;
const LINK: u32 = 0o120000;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    pub mode: u32,
    pub data: Vec<u8>,
}

impl Entry {
    /// Directory or zero-length entry, equivalent to Entry(mode) in the source.
    pub fn empty(mode: u32) -> Self {
        Self {
            mode,
            data: Vec::new(),
        }
    }

    pub fn new(mode: u32, data: impl Into<Vec<u8>>) -> Self {
        Self {
            mode,
            data: data.into(),
        }
    }

    pub fn is_dir(&self) -> bool {
        self.mode & TYPE == DIR
    }
}

pub type Entries = BTreeMap<String, Entry>;

pub fn valid_path(path: &str) -> bool {
    !path.contains('\0')
        && path
            .split('/')
            .all(|segment| !matches!(segment, "" | "." | ".."))
}

fn fields(header: &[u8]) -> Result<[u32; 13]> {
    let mut fields = [0; 13];
    for (field, bytes) in fields.iter_mut().zip(header[6..].as_chunks::<8>().0) {
        let mut number = 0;
        for &c in bytes {
            let digit = match c {
                b'0'..=b'9' => c - b'0',
                b'a'..=b'f' => c - b'a' + 10,
                b'A'..=b'F' => c - b'A' + 10,
                _ => return Err(Error::Invalid("cpio-header")),
            };
            number = number << 4 | u32::from(digit);
        }
        *field = number;
    }
    Ok(fields)
}

/// Decode one archive. A directory must precede its children. Symlink values
/// are returned as inert bytes and no filesystem paths are opened.
pub fn unpack_newc(data: &[u8]) -> Result<Entries> {
    let mut entries = Entries::new();
    let mut pos = 0;
    loop {
        let end = add(pos, HEADER)?;
        let header = data.get(pos..end).ok_or(Error::Invalid("cpio-header"))?;
        if entries.len() > 1024 || !header.starts_with(MAGIC) {
            return Err(Error::Invalid("cpio-header"));
        }
        let [_, mode, uid, gid, nlink, _, size, _, _, major, minor, n, chk] = fields(header)?;
        let name_end = add(end, n as usize)?;
        if uid | gid | major | minor | chk != 0
            || !(2..=1024).contains(&n)
            || data.get(name_end - 1) != Some(&0)
        {
            return Err(Error::Invalid("cpio-metadata"));
        }
        let name = &data[end..name_end - 1];
        if !name.is_ascii() {
            return Err(Error::Invalid("cpio-path"));
        }
        let name = std::str::from_utf8(name).map_err(|_| Error::Invalid("cpio-path"))?;
        pos = align(name_end, 4)?;
        if name == TRAILER {
            if size != 0
                || data
                    .get(pos..)
                    .is_some_and(|tail| tail.iter().any(|&v| v != 0))
            {
                return Err(Error::Invalid("cpio-trailer"));
            }
            return Ok(entries);
        }
        let body_end = add(pos, size as usize)?;
        if !valid_path(name) || entries.contains_key(name) || body_end > data.len() {
            return Err(Error::Invalid("cpio-path"));
        }
        match mode & TYPE {
            DIR if size == 0 => {}
            FILE | LINK if nlink == 1 => {}
            _ => return Err(Error::Invalid("cpio-type")),
        }
        if let Some((parent, _)) = name.rsplit_once('/') {
            if !entries.get(parent).is_some_and(Entry::is_dir) {
                return Err(Error::Invalid("cpio-ancestor"));
            }
        }
        entries.insert(name.into(), Entry::new(mode, &data[pos..body_end]));
        pos = align(body_end, 4)?;
    }
}

fn records(entries: &Entries) -> impl Iterator<Item = (&str, u32, &[u8])> {
    let (mode, body) = entries
        .get(TRAILER)
        .map_or((0, &[][..]), |e| (e.mode, e.data.as_slice()));
    entries
        .iter()
        .map(|(name, entry)| (name.as_str(), entry.mode, entry.data.as_slice()))
        .chain([(TRAILER, mode, body)])
}

/// Emit sorted ASCII names, fixed mtime, uppercase fixed-width fields and
/// a zero-padded 512-byte tail. Semantic tree validation is performed by
/// unpack_newc before replacing a ramdisk.
pub fn pack_newc(entries: &Entries) -> Result<Vec<u8>> {
    pack_bounded(entries, usize::MAX)
}

pub(crate) fn pack_bounded(entries: &Entries, limit: usize) -> Result<Vec<u8>> {
    let mut total = 0;
    if entries.len() >= u32::MAX as usize {
        return Err(Error::Overflow);
    }
    for (name, _, body) in records(entries) {
        if !valid_path(name) || !name.is_ascii() {
            return Err(Error::Invalid("bad-output-path"));
        }
        if name.len() >= u32::MAX as usize || body.len() > u32::MAX as usize {
            return Err(Error::Overflow);
        }
        let body_offset = align(add(add(total, HEADER)?, name.len() + 1)?, 4)?;
        total = align(add(body_offset, body.len())?, 4)?;
    }
    let size = align(total, 512)?;
    if size > limit {
        return Err(Error::OutputLimit);
    }
    let mut bytes = zeroed(size)?;
    let mut pos = 0;
    for (index, (name, mode, body)) in records(entries).enumerate() {
        let fields = [
            index as u32 + 1,
            mode,
            0,
            0,
            if mode & TYPE == DIR { 2 } else { 1 },
            EPOCH,
            body.len() as u32,
            0,
            0,
            0,
            0,
            name.len() as u32 + 1,
            0,
        ];
        bytes[pos..pos + 6].copy_from_slice(MAGIC);
        for (mut value, slot) in fields
            .into_iter()
            .zip(bytes[pos + 6..pos + HEADER].as_chunks_mut::<8>().0)
        {
            for digit in slot.iter_mut().rev() {
                *digit = b"0123456789ABCDEF"[(value & 15) as usize];
                value >>= 4;
            }
        }
        pos += HEADER;
        bytes[pos..pos + name.len()].copy_from_slice(name.as_bytes());
        pos = align(pos + name.len() + 1, 4)?;
        bytes[pos..pos + body.len()].copy_from_slice(body);
        pos = align(pos + body.len(), 4)?;
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_bound_includes_the_trailer_and_final_padding() {
        let entries = Entries::from([("dir".into(), Entry::empty(DIR | 0o755))]);
        assert_eq!(pack_bounded(&entries, 511), Err(Error::OutputLimit));
        assert_eq!(pack_bounded(&entries, 512), pack_newc(&entries));
    }
}
