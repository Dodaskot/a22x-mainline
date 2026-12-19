// SPDX-License-Identifier: GPL-2.0-or-later
//! BOOT v2 mandates SHA-1 over ordered parts and their little-endian sizes.
//! This is an image consistency field, not a signature.
use crate::{Error, Result};

struct Sha1 {
    state: [u32; 5],
    block: [u8; 64],
    used: usize,
    bytes: u64,
}

impl Sha1 {
    fn new() -> Self {
        Self {
            state: [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0],
            block: [0; 64],
            used: 0,
            bytes: 0,
        }
    }

    fn compress(state: &mut [u32; 5], block: &[u8; 64]) {
        let mut words = [0u32; 80];
        for (word, bytes) in words.iter_mut().zip(block.as_chunks::<4>().0) {
            *word = u32::from_be_bytes(*bytes);
        }
        for i in 16..80 {
            words[i] = (words[i - 3] ^ words[i - 8] ^ words[i - 14] ^ words[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = *state;
        for (i, word) in words.into_iter().enumerate() {
            let (f, k) = match i {
                0..20 => ((b & c) | (!b & d), 0x5a827999),
                20..40 => (b ^ c ^ d, 0x6ed9eba1),
                40..60 => ((b & c) | (b & d) | (c & d), 0x8f1bbcdc),
                _ => (b ^ c ^ d, 0xca62c1d6),
            };
            let next = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(word);
            (a, b, c, d, e) = (next, a, b.rotate_left(30), c, d);
        }
        for (x, y) in state.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }

    fn update(&mut self, mut bytes: &[u8]) {
        self.bytes += bytes.len() as u64;
        if self.used != 0 {
            let n = (64 - self.used).min(bytes.len());
            self.block[self.used..self.used + n].copy_from_slice(&bytes[..n]);
            self.used += n;
            if self.used < 64 {
                return;
            }
            Self::compress(&mut self.state, &self.block);
            self.used = 0;
            bytes = &bytes[n..];
        }
        let (chunks, rest) = bytes.as_chunks::<64>();
        for block in chunks {
            Self::compress(&mut self.state, block);
        }
        self.used = rest.len();
        self.block[..self.used].copy_from_slice(rest);
    }

    fn finish(mut self) -> [u8; 32] {
        let bits = self.bytes * 8;
        self.block[self.used] = 0x80;
        self.block[self.used + 1..].fill(0);
        if self.used >= 56 {
            Self::compress(&mut self.state, &self.block);
            self.block.fill(0);
        }
        self.block[56..].copy_from_slice(&bits.to_be_bytes());
        Self::compress(&mut self.state, &self.block);
        let mut out = [0; 32];
        for (part, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(self.state) {
            *part = word.to_be_bytes();
        }
        out
    }
}

/// Compute the 20-byte BOOT identifier with its 12 zero padding bytes.
pub fn boot_id(kernel: &[u8], ramdisk: &[u8], dtb: &[u8]) -> Result<[u8; 32]> {
    let mut sha = Sha1::new();
    for part in [kernel, ramdisk, &[], &[], dtb] {
        let size = u32::try_from(part.len()).map_err(|_| Error::Overflow)?;
        sha.update(part);
        sha.update(&size.to_le_bytes());
    }
    Ok(sha.finish())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn published_sha1_vectors_all_chunk_boundaries() {
        for (input, digest) in [
            ("", "da39a3ee5e6b4b0d3255bfef95601890afd80709"),
            ("abc", "a9993e364706816aba3e25717850c26c9cd0d89d"),
            (
                "abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
                "84983e441c3bd26ebaae4aa1f95129e5e54670f1",
            ),
        ] {
            for split in 0..=input.len() {
                let mut sha = Sha1::new();
                sha.update(&input.as_bytes()[..split]);
                sha.update(&input.as_bytes()[split..]);
                let raw = sha.finish();
                let actual = raw[..20]
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>();
                assert_eq!(actual, digest);
                assert_eq!(raw[20..], [0; 12]);
            }
        }
    }
}
