// SPDX-License-Identifier: GPL-2.0-or-later
//! One flat image of the whole store, as the kernel module reads it.
//!
//! ```text
//! "A22XNVS1"  version=1  count  length of the whole image  FNV-1a of the rest
//! count times: path length, size, path, zeros to 4, data, zeros to 4
//! ```
//! All numbers are 32-bit little endian. Files come first, sorted by path.
//! Directories follow, sorted too: their path ends in `/` and their size is 0.
use crate::{Error, Result, Store, MAX_FILES, MAX_PATH};

pub const MAGIC: &[u8; 8] = b"A22XNVS1";
pub const VERSION: u32 = 1;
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
    for (at, value) in [(8, VERSION), (12, count), (16, total), (20, sum)] {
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
        || word(raw, 8)? != VERSION as usize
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
