// SPDX-License-Identifier: GPL-2.0-or-later
//! The negotiated functions of an IKE SA: HMAC with SHA-1 or SHA-2 as PRF
//! and for integrity, prf+ (RFC 7296 §2.13), and one protected body.
use crate::{
    aes::{Aes, BLOCK},
    hash::{hmac, Sha1},
    secret::{wipe, Sensitive},
    Entropy, Error, Result,
};

/// FIPS 180-4 §4.2.3. The constants of SHA-256 are the upper halves of the
/// first 64 (§4.2.2), as its start is of the one of SHA-512.
const K: [u64; 80] = [
    0x428a2f98d728ae22,
    0x7137449123ef65cd,
    0xb5c0fbcfec4d3b2f,
    0xe9b5dba58189dbbc,
    0x3956c25bf348b538,
    0x59f111f1b605d019,
    0x923f82a4af194f9b,
    0xab1c5ed5da6d8118,
    0xd807aa98a3030242,
    0x12835b0145706fbe,
    0x243185be4ee4b28c,
    0x550c7dc3d5ffb4e2,
    0x72be5d74f27b896f,
    0x80deb1fe3b1696b1,
    0x9bdc06a725c71235,
    0xc19bf174cf692694,
    0xe49b69c19ef14ad2,
    0xefbe4786384f25e3,
    0x0fc19dc68b8cd5b5,
    0x240ca1cc77ac9c65,
    0x2de92c6f592b0275,
    0x4a7484aa6ea6e483,
    0x5cb0a9dcbd41fbd4,
    0x76f988da831153b5,
    0x983e5152ee66dfab,
    0xa831c66d2db43210,
    0xb00327c898fb213f,
    0xbf597fc7beef0ee4,
    0xc6e00bf33da88fc2,
    0xd5a79147930aa725,
    0x06ca6351e003826f,
    0x142929670a0e6e70,
    0x27b70a8546d22ffc,
    0x2e1b21385c26c926,
    0x4d2c6dfc5ac42aed,
    0x53380d139d95b3df,
    0x650a73548baf63de,
    0x766a0abb3c77b2a8,
    0x81c2c92e47edaee6,
    0x92722c851482353b,
    0xa2bfe8a14cf10364,
    0xa81a664bbc423001,
    0xc24b8b70d0f89791,
    0xc76c51a30654be30,
    0xd192e819d6ef5218,
    0xd69906245565a910,
    0xf40e35855771202a,
    0x106aa07032bbd1b8,
    0x19a4c116b8d2d0c8,
    0x1e376c085141ab53,
    0x2748774cdf8eeb99,
    0x34b0bcb5e19b48a8,
    0x391c0cb3c5c95a63,
    0x4ed8aa4ae3418acb,
    0x5b9cca4f7763e373,
    0x682e6ff3d6b2b8a3,
    0x748f82ee5defb2fc,
    0x78a5636f43172f60,
    0x84c87814a1f0ab72,
    0x8cc702081a6439ec,
    0x90befffa23631e28,
    0xa4506cebde82bde9,
    0xbef9a3f7b2c67915,
    0xc67178f2e372532b,
    0xca273eceea26619c,
    0xd186b8c721c0c207,
    0xeada7dd6cde0eb1e,
    0xf57d4f7fee6ed178,
    0x06f067aa72176fba,
    0x0a637dc5a2c898a6,
    0x113f9804bef90dae,
    0x1b710b35131c471b,
    0x28db77f523047d84,
    0x32caab7b40c72493,
    0x3c9ebe0a15c9bebc,
    0x431d67c49c100d4c,
    0x4cc5d4becb3e42b6,
    0x597f299cfc657e2a,
    0x5fcb6fab3ad6faec,
    0x6c44198c4a475817,
];
const START_512: [u64; 8] = [
    0x6a09e667f3bcc908,
    0xbb67ae8584caa73b,
    0x3c6ef372fe94f82b,
    0xa54ff53a5f1d36f1,
    0x510e527fade682d1,
    0x9b05688c2b3e6c1f,
    0x1f83d9abfb41bd6b,
    0x5be0cd19137e2179,
];
const START_384: [u64; 8] = [
    0xcbbb9d5dc1059ed8,
    0x629a292a367cd507,
    0x9159015a3070dd17,
    0x152fecd8f70e5939,
    0x67332667ffc00b31,
    0x8eb44a8768581511,
    0xdb0c2e0d64f98fa7,
    0x47b5481dbefa4fa4,
];

fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
    let mut w = [0u32; 64];
    for (word, bytes) in w.iter_mut().zip(block.as_chunks::<4>().0) {
        *word = u32::from_be_bytes(*bytes);
    }
    for i in 16..64 {
        let (a, b) = (w[i - 15], w[i - 2]);
        w[i] = w[i - 16]
            .wrapping_add(a.rotate_right(7) ^ a.rotate_right(18) ^ a >> 3)
            .wrapping_add(w[i - 7])
            .wrapping_add(b.rotate_right(17) ^ b.rotate_right(19) ^ b >> 10);
    }
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for i in 0..64 {
        let x = h
            .wrapping_add(e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25))
            .wrapping_add((e & f) ^ (!e & g))
            .wrapping_add((K[i] >> 32) as u32)
            .wrapping_add(w[i]);
        let y = (a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22))
            .wrapping_add((a & b) ^ (a & c) ^ (b & c));
        (h, g, f, e, d, c, b, a) = (g, f, e, d.wrapping_add(x), c, b, a, x.wrapping_add(y));
    }
    for (s, v) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
        *s = s.wrapping_add(v);
    }
}

pub(super) fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut state = START_512.map(|x| (x >> 32) as u32);
    let mut block = [0u8; 64];
    let (mut used, mut total) = (0, 0u64);
    for &b in parts.iter().copied().flatten() {
        block[used] = b;
        used += 1;
        total += 8;
        if used == 64 {
            compress(&mut state, &block);
            used = 0;
        }
    }
    block[used..].fill(0);
    block[used] = 0x80;
    if used >= 56 {
        compress(&mut state, &block);
        block.fill(0);
    }
    block[56..].copy_from_slice(&total.to_be_bytes());
    compress(&mut state, &block);
    wipe(&mut block);
    let mut out = [0; 32];
    for (bytes, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        *bytes = word.to_be_bytes();
    }
    out
}

fn compress_long(state: &mut [u64; 8], block: &[u8; 128]) {
    let mut w = [0u64; 80];
    for (word, bytes) in w.iter_mut().zip(block.as_chunks::<8>().0) {
        *word = u64::from_be_bytes(*bytes);
    }
    for i in 16..80 {
        let (a, b) = (w[i - 15], w[i - 2]);
        w[i] = w[i - 16]
            .wrapping_add(a.rotate_right(1) ^ a.rotate_right(8) ^ a >> 7)
            .wrapping_add(w[i - 7])
            .wrapping_add(b.rotate_right(19) ^ b.rotate_right(61) ^ b >> 6);
    }
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for i in 0..80 {
        let x = h
            .wrapping_add(e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41))
            .wrapping_add((e & f) ^ (!e & g))
            .wrapping_add(K[i])
            .wrapping_add(w[i]);
        let y = (a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39))
            .wrapping_add((a & b) ^ (a & c) ^ (b & c));
        (h, g, f, e, d, c, b, a) = (g, f, e, d.wrapping_add(x), c, b, a, x.wrapping_add(y));
    }
    for (s, v) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
        *s = s.wrapping_add(v);
    }
}

/// SHA-512, or SHA-384 before its truncation.
pub(super) fn sha512(start: &[u64; 8], parts: &[&[u8]]) -> [u8; 64] {
    let mut state = *start;
    let mut block = [0u8; 128];
    let (mut used, mut total) = (0, 0u128);
    for &b in parts.iter().copied().flatten() {
        block[used] = b;
        used += 1;
        total += 8;
        if used == 128 {
            compress_long(&mut state, &block);
            used = 0;
        }
    }
    block[used..].fill(0);
    block[used] = 0x80;
    if used >= 112 {
        compress_long(&mut state, &block);
        block.fill(0);
    }
    block[112..].copy_from_slice(&total.to_be_bytes());
    compress_long(&mut state, &block);
    wipe(&mut block);
    let mut out = [0; 64];
    for (bytes, word) in out.as_chunks_mut::<8>().0.iter_mut().zip(state) {
        *bytes = word.to_be_bytes();
    }
    out
}

/// RFC 2104 over a hash with this block size and output size.
fn keyed<const B: usize, const N: usize>(
    hash: impl Fn(&[&[u8]]) -> [u8; N],
    size: usize,
    key: &[u8],
    data: &[&[u8]],
) -> Vec<u8> {
    let mut pad = [0x36u8; B];
    let mut short = [0; N];
    let key = if key.len() > B {
        short = hash(&[key]);
        &short[..size]
    } else {
        key
    };
    for (p, k) in pad.iter_mut().zip(key) {
        *p ^= k;
    }
    let mut inner = hash(&[&[&pad[..]], data].concat());
    for p in &mut pad {
        *p ^= 0x36 ^ 0x5c;
    }
    let out = hash(&[&pad, &inner[..size]])[..size].to_vec();
    wipe(&mut pad);
    wipe(&mut short);
    wipe(&mut inner);
    out
}

/// Constant time for equal lengths, which are public.
pub(super) fn same(a: &[u8], b: &[u8]) -> bool {
    let differs = a.iter().zip(b).fold(0, |d, (a, b)| d | a ^ b);
    a.len() == b.len() && std::hint::black_box(differs) == 0
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Hmac {
    Sha1,
    Sha256,
    Sha384,
    Sha512,
}

impl Hmac {
    pub(super) fn size(self) -> usize {
        match self {
            Self::Sha1 => 20,
            Self::Sha256 => 32,
            Self::Sha384 => 48,
            Self::Sha512 => 64,
        }
    }
    pub(super) fn mac(self, key: &[u8], data: &[&[u8]]) -> Sensitive {
        Sensitive::new(match self {
            Self::Sha1 => hmac::<Sha1>(key, data).to_vec(),
            Self::Sha256 => keyed::<64, 32>(sha256, 32, key, data),
            Self::Sha384 => keyed::<128, 64>(|p| sha512(&START_384, p), 48, key, data),
            Self::Sha512 => keyed::<128, 64>(|p| sha512(&START_512, p), 64, key, data),
        })
    }
    /// prf+ (K, S), at most 255 blocks by definition.
    pub(super) fn plus(self, key: &[u8], seed: &[&[u8]], size: usize) -> Sensitive {
        let mut out = Vec::with_capacity(size + self.size());
        let mut last = Sensitive::new(Vec::new());
        for n in 1..=u8::MAX {
            if out.len() >= size {
                break;
            }
            last = self.mac(key, &[&[&last[..]], seed, &[&[n]]].concat());
            out.extend_from_slice(&last);
        }
        assert!(out.len() >= size);
        wipe(&mut out[size..]);
        out.truncate(size);
        Sensitive::new(out)
    }
}

/// What protects one direction. As a PRF only HMAC is in use.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Integrity {
    /// HMAC-SHA1-96 (RFC 2404), or half of the longer ones (RFC 4868).
    Hmac(Hmac),
    /// AES-XCBC-MAC-96 (RFC 3566), for ESP only.
    Xcbc,
}

impl Integrity {
    /// Key octets.
    pub(super) fn size(self) -> usize {
        match self {
            Self::Hmac(hmac) => hmac.size(),
            Self::Xcbc => BLOCK,
        }
    }
    pub(super) fn tag(self) -> usize {
        match self {
            Self::Hmac(Hmac::Sha1) | Self::Xcbc => 12,
            Self::Hmac(hmac) => hmac.size() / 2,
        }
    }
    /// At least tag() octets. None: a key of another size.
    fn mac(self, key: &[u8], data: &[u8]) -> Option<Sensitive> {
        match self {
            Self::Hmac(hmac) => Some(hmac.mac(key, &[data])),
            Self::Xcbc => {
                let mac = Aes::xcbc(key.try_into().ok()?, data)?;
                Some(Sensitive::new(mac.to_vec()))
            }
        }
    }
}

/// One direction of AES-CBC with a separate integrity check, for IKE and for
/// ESP.
pub(super) struct Lock {
    cipher: Aes,
    integrity: Integrity,
    key: Sensitive,
}

impl Lock {
    pub(super) fn new(cipher: &[u8], integrity: Integrity, key: &[u8]) -> Result<Self> {
        if key.len() != integrity.size() {
            return Err(Error::Agreement);
        }
        Ok(Self {
            cipher: Aes::new(cipher).ok_or(Error::Agreement)?,
            integrity,
            key: Sensitive::new(key.to_vec()),
        })
    }

    /// Octets after the padded plaintext.
    pub(super) fn tag(&self) -> usize {
        self.integrity.tag()
    }

    /// Append IV, ciphertext and tag. The tag covers all of out. body has
    /// the padding of its protocol already.
    pub(super) fn seal(
        &self,
        out: &mut Vec<u8>,
        mut body: Sensitive,
        entropy: &mut dyn Entropy,
    ) -> Result<()> {
        let mut iv = [0; BLOCK];
        for part in iv.as_chunks_mut::<8>().0 {
            *part = entropy.word()?.to_ne_bytes();
        }
        self.cipher.seal(&iv, body.bytes_mut());
        out.extend_from_slice(&iv);
        out.extend_from_slice(&body);
        let tag = self.integrity.mac(&self.key, out).ok_or(Error::Agreement)?;
        out.extend_from_slice(&tag[..self.integrity.tag()]);
        Ok(())
    }

    /// packet[at..] is IV, ciphertext and tag. Nothing is decrypted unless
    /// the tag over the complete packet is right.
    pub(super) fn open(&self, packet: &[u8], at: usize) -> Option<Sensitive> {
        let end = packet.len().checked_sub(self.integrity.tag())?;
        let body = packet.get(at..end)?;
        if body.len() < 2 * BLOCK || !body.len().is_multiple_of(BLOCK) {
            return None;
        }
        let tag = self.integrity.mac(&self.key, &packet[..end])?;
        if !same(&tag[..self.integrity.tag()], &packet[end..]) {
            return None;
        }
        let (iv, data) = body.split_first_chunk()?;
        let mut plain = Sensitive::new(data.to_vec());
        self.cipher.open(iv, plain.bytes_mut());
        Some(plain)
    }
}
