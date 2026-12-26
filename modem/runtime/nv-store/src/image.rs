// SPDX-License-Identifier: GPL-2.0-or-later
//! One flat image of the whole store, as the kernel module reads it.
//!
//! ```text
//! "A22XNVS1"  version  count  length of the whole image  FNV-1a of the rest
//! version 2 only: size of drive Z: in units of 4096 bytes (not 0)
//! count times: path length, size, path, zeros to 4, data, zeros to 4
//! ```
//! All numbers are 32-bit little endian. Files come first, sorted by path.
//! Directories follow, sorted too: their path ends in `/` and their size is 0.
//! Version 1 (no drive size) is written when the size is not known; the
//! module writes version 1 for the files the modem has changed.
use crate::{Error, Result, Store, MAX_FILES, MAX_PATH};

pub const MAGIC: &[u8; 8] = b"A22XNVS1";
pub const VERSION: u32 = 1;
pub const VERSION_DISK: u32 = 2;
const HEAD: usize = 24;

fn fnv(data: &[u8]) -> u32 {
    data.iter().fold(2_166_136_261, |h, b| {
        (h ^ u32::from(*b)).wrapping_mul(16_777_619)
    })
}

fn pad(out: &mut Vec<u8>) {
    out.resize(out.len().next_multiple_of(4), 0);
}

pub fn encode(store: &Store) -> Result<Vec<u8>> {
    let mut out = vec![0; HEAD];
    if let Some(units) = store.disk() {
        out.extend_from_slice(&units.to_le_bytes());
    }
    for (path, data) in store.files() {
        let lengths =
            [path.len(), data.len()].map(|n| u32::try_from(n).map_err(|_| Error::Invalid));
        out.extend_from_slice(&lengths[0]?.to_le_bytes());
        out.extend_from_slice(&lengths[1]?.to_le_bytes());
        out.extend_from_slice(path.as_bytes());
        pad(&mut out);
        out.extend_from_slice(data);
        pad(&mut out);
    }
    let mut dirs = 0;
    for path in store.dirs() {
        let length = u32::try_from(path.len() + 1).map_err(|_| Error::Invalid)?;
        out.extend_from_slice(&length.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(path.as_bytes());
        out.push(b'/');
        pad(&mut out);
        dirs += 1;
    }
    let total = u32::try_from(out.len()).map_err(|_| Error::TooMany)?;
    let count = u32::try_from(store.len() + dirs).map_err(|_| Error::TooMany)?;
    let sum = fnv(&out[HEAD..]);
    out[..8].copy_from_slice(MAGIC);
    let version = if store.disk().is_some() {
        VERSION_DISK
    } else {
        VERSION
    };
    for (at, value) in [(8, version), (12, count), (16, total), (20, sum)] {
        out[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    Ok(out)
}

fn word(raw: &[u8], at: usize) -> Result<usize> {
    let bytes = raw.get(at..at + 4).ok_or(Error::Invalid)?;
    Ok(u32::from_le_bytes(bytes.try_into().map_err(|_| Error::Invalid)?) as usize)
}

/// Strict: one canonical image for one store.
pub fn decode(raw: &[u8]) -> Result<Store> {
    if raw.len() < HEAD
        || &raw[..8] != MAGIC
        || word(raw, 16)? != raw.len()
        || word(raw, 20)? != fnv(&raw[HEAD..]) as usize
    {
        return Err(Error::Invalid);
    }
    let count = word(raw, 12)?;
    if count > MAX_FILES + crate::MAX_DIRS {
        return Err(Error::TooMany);
    }
    let mut in_dirs = false;
    let mut store = Store::default();
    let mut at = HEAD;
    match u32::try_from(word(raw, 8)?) {
        Ok(VERSION) => {}
        Ok(VERSION_DISK) => {
            let units = u32::try_from(word(raw, HEAD)?).map_err(|_| Error::Invalid)?;
            store.set_disk(units)?;
            at += 4;
        }
        _ => return Err(Error::Invalid),
    }
    let mut last: Option<String> = None;
    for _ in 0..count {
        let (path_len, size) = (word(raw, at)?, word(raw, at + 4)?);
        at += 8;
        if path_len == 0 || path_len > MAX_PATH {
            return Err(Error::Invalid);
        }
        let path = raw.get(at..at + path_len).ok_or(Error::Invalid)?;
        let path = std::str::from_utf8(path)
            .map_err(|_| Error::Invalid)?
            .to_owned();
        let data_at = (at + path_len).next_multiple_of(4);
        let end = data_at.checked_add(size).ok_or(Error::Invalid)?;
        let data = raw.get(data_at..end).ok_or(Error::Invalid)?;
        let next = end.next_multiple_of(4);
        let padding = [raw.get(at + path_len..data_at), raw.get(end..next)];
        if padding
            .iter()
            .any(|p| p.is_none_or(|p| p.iter().any(|b| *b != 0)))
        {
            return Err(Error::Invalid);
        }
        let dir = path.ends_with('/');
        // The files are in order, then the directories are in order.
        let ordered = last.as_ref().is_none_or(|l| *l < path) || (dir && !in_dirs);
        if !ordered || (in_dirs && !dir) || (dir && size != 0) {
            return Err(Error::Invalid);
        }
        if dir {
            in_dirs = true;
            store.put_dir(&path[..path.len() - 1])?;
        } else {
            store.put(&path, data.to_vec())?;
        }
        last = Some(path);
        at = next;
    }
    if at != raw.len() {
        return Err(Error::Invalid);
    }
    Ok(store)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Drive;

    fn sample() -> Store {
        let mut s = Store::default();
        s.put(
            &format!("{}NVRAM/NVD_DATA/AB12_000", Drive::Z.prefix()),
            vec![1, 2, 3],
        )
        .unwrap();
        s.put(&format!("{}CK47_000", Drive::X.prefix()), vec![])
            .unwrap();
        s.put(&format!("{}CK47_000", Drive::Y.prefix()), vec![9; 4097])
            .unwrap();
        s.put_dir(&format!("{}NVRAM/BACKUP", Drive::Z.prefix()))
            .unwrap();
        s.put_dir(&format!("{}NVRAM/NVD_CORE", Drive::Z.prefix()))
            .unwrap();
        s
    }

    #[test]
    fn an_image_gives_back_the_same_store() {
        let image = encode(&sample()).unwrap();
        assert_eq!(image.len() % 4, 0);
        assert_eq!(decode(&image).unwrap(), sample());
        assert_eq!(
            decode(&encode(&Store::default()).unwrap()).unwrap().len(),
            0
        );
    }

    #[test]
    fn the_drive_size_goes_after_the_head_in_version_2() {
        let mut with = sample();
        with.set_disk(14842).unwrap();
        let image = encode(&with).unwrap();
        let plain = encode(&sample()).unwrap();
        let word = |b: &[u8], at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
        assert_eq!(&image[..8], MAGIC);
        assert_eq!(word(&image, 8), 2);
        assert_eq!(word(&plain, 8), 1);
        assert_eq!(word(&image, 12), word(&plain, 12));
        assert_eq!(word(&image, 16) as usize, image.len());
        assert_eq!(image.len(), plain.len() + 4);
        assert_eq!(word(&image, 24), 14842);
        // The entries are those of version 1, four bytes further on.
        assert_eq!(&image[28..], &plain[24..]);
        assert_eq!(word(&image, 20), fnv(&image[24..]));
        assert_eq!(decode(&image).unwrap(), with);
        assert_eq!(decode(&image).unwrap().disk(), Some(14842));
        assert_eq!(decode(&plain).unwrap().disk(), None);
        // A size of 0 and an unknown version are refused.
        let mut zero = image.clone();
        zero[24..28].fill(0);
        let sum = fnv(&zero[24..]);
        zero[20..24].copy_from_slice(&sum.to_le_bytes());
        assert!(decode(&zero).is_err());
        let mut three = image.clone();
        three[8] = 3;
        assert!(decode(&three).is_err());
        for at in 0..image.len() {
            let mut changed = image.clone();
            changed[at] ^= 0x40;
            assert!(decode(&changed).is_err(), "byte {at}");
        }
    }

    #[test]
    fn every_changed_byte_and_every_cut_is_refused() {
        let image = encode(&sample()).unwrap();
        for at in 0..image.len() {
            let mut changed = image.clone();
            changed[at] ^= 0x40;
            assert!(decode(&changed).is_err(), "byte {at}");
        }
        for len in 0..image.len() {
            assert!(decode(&image[..len]).is_err(), "length {len}");
        }
        let mut longer = image.clone();
        longer.extend_from_slice(&[0; 4]);
        assert!(decode(&longer).is_err());
    }
}
