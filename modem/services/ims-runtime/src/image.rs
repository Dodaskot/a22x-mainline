//! Check a pinned, independently selected ELF through the same file
//! description passed to Client::spawn. No PATH search or shell.
use crate::{service, Error};
use std::fs::{File, Metadata};
use std::os::unix::fs::{FileExt, MetadataExt};

#[rustfmt::skip]
#[path = "../../native/mm-daemon/src/sha.rs"]
mod sha;

pub struct Config {
    pub worker: File,
    /// Expected SHA-256 from the owner's trusted manifest.
    pub digest: [u8; 32],
    pub marker_dir: File,
    pub wake: bool,
}

const MAX_IMAGE: u64 = 4 * 1024 * 1024;

fn stamp(info: &Metadata) -> (u64, u64, u64, i64, i64, u32) {
    (
        info.dev(),
        info.ino(),
        info.len(),
        info.ctime(),
        info.ctime_nsec(),
        info.mode(),
    )
}
fn valid_elf(bytes: &[u8]) -> bool {
    if bytes.len() < 64 || !bytes.starts_with(b"\x7fELF\x02\x01\x01") {
        return false;
    }
    let short = |i: usize| u16::from_le_bytes([bytes[i], bytes[i + 1]]);
    let word = |i: usize| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap());
    let wide = |i: usize| u64::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
    // ELF64 little-endian v1, executable or PIE/ET_DYN. A host worker
    // remains x86_64 when its MM parent runs in AArch64 user emulation.
    if !matches!(short(16), 2 | 3)
        || !matches!(short(18), 62 | 183)
        || word(20) != 1
        || short(52) != 64
        || short(54) != 56
        || !(1..=128).contains(&short(56))
    {
        return false;
    }
    let offset = wide(32);
    let len = bytes.len() as u64;
    let count = u64::from(short(56));
    if offset < 64 || offset > len || count * 56 > len - offset {
        return false;
    }
    let entry = wide(24);
    let mut found = false;
    for i in 0..count {
        let p = (offset + i * 56) as usize;
        let start = wide(p + 8);
        let size = wide(p + 32);
        if start > len || size > len - start {
            return false;
        }
        if word(p) == 1 {
            if size > wide(p + 40) {
                return false;
            }
            let base = wide(p + 16);
            if word(p + 4) & 1 != 0 && entry >= base && entry - base < size {
                found = true;
            }
        }
    }
    found
}

fn matches(bytes: &[u8], digest: [u8; 32]) -> bool {
    let encoded = sha::digest(bytes);
    digest
        .iter()
        .enumerate()
        .all(|(i, b)| u8::from_str_radix(&encoded[2 * i..2 * i + 2], 16) == Ok(*b))
}

impl Config {
    pub(crate) fn verify(self) -> Result<service::Config, Error> {
        let metadata = || self.worker.metadata().map_err(|_| Error::Aborted);
        let before = metadata()?;
        if !before.is_file()
            || before.nlink() == 0
            || before.mode() & 0o6022 != 0
            || before.mode() & 0o111 == 0
            || !(64..=MAX_IMAGE).contains(&before.len())
            || self.digest == [0; 32]
        {
            return Err(Error::Rejected);
        }
        let mut bytes = vec![0; before.len() as usize];
        self.worker
            .read_exact_at(&mut bytes, 0)
            .map_err(|_| Error::Aborted)?;
        if !valid_elf(&bytes)
            || !matches(&bytes, self.digest)
            || stamp(&metadata()?) != stamp(&before)
        {
            return Err(Error::Rejected);
        }
        Ok(service::Config {
            worker: self.worker,
            marker_dir: self.marker_dir,
            wake: self.wake,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_truncated_tables_and_bounds() {
        let mut b = [0u8; 120];
        b[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        for (i, v) in [
            (16, 3),
            (18, 183),
            (20, 1),
            (24, 64),
            (32, 64),
            (52, 64),
            (54, 56),
            (56, 1),
            (64, 1),
            (68, 5),
            (96, 120),
            (104, 120),
        ] {
            b[i] = v;
        }
        assert!(valid_elf(&b));
        for n in 0..b.len() {
            assert!(!valid_elf(&b[..n]));
        }
        for i in [3, 4, 5, 6, 16, 18, 20, 32, 52, 54, 56, 64, 68, 96, 104] {
            let mut bad = b;
            bad[i] = 0;
            assert!(!valid_elf(&bad), "byte {i}");
        }
        for i in [24, 32, 72, 80, 96] {
            let mut bad = b;
            bad[i..i + 8].fill(255);
            assert!(!valid_elf(&bad), "offset {i}");
        }
    }
}
