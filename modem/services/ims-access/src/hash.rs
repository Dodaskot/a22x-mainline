// SPDX-License-Identifier: GPL-2.0-or-later
//! MD5 (RFC 1321), SHA-1 (RFC 3174) and HMAC (RFC 2104). Only what Digest
//! AKAv1-MD5 and the two 96-bit ESP integrity algorithms of TS 33.203 need.
use crate::secret::wipe;

pub(crate) trait Hash {
    const SIZE: usize;
    const START: [u32; 5];
    /// The message length is little-endian in MD5, big-endian in SHA-1.
    const LITTLE: bool;
    fn compress(state: &mut [u32; 5], block: &[u8; 64]);
}

pub(crate) struct Md5;
pub(crate) struct Sha1;

const MD5_K: [u32; 64] = [
    0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
    0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
    0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
    0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
    0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
    0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
    0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
    0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
];
const MD5_R: [[u32; 4]; 4] = [
    [7, 12, 17, 22],
    [5, 9, 14, 20],
    [4, 11, 16, 23],
    [6, 10, 15, 21],
];

impl Hash for Md5 {
    const SIZE: usize = 16;
    const START: [u32; 5] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0];
    const LITTLE: bool = true;

    fn compress(state: &mut [u32; 5], block: &[u8; 64]) {
        let mut m = [0u32; 16];
        for (word, bytes) in m.iter_mut().zip(block.as_chunks::<4>().0) {
            *word = u32::from_le_bytes(*bytes);
        }
        let [mut a, mut b, mut c, mut d, _] = *state;
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let sum = a
                .wrapping_add(f)
                .wrapping_add(MD5_K[i])
                .wrapping_add(m[g])
                .rotate_left(MD5_R[i / 16][i % 4]);
            (a, d, c, b) = (d, c, b, b.wrapping_add(sum));
        }
        for (s, v) in state.iter_mut().zip([a, b, c, d]) {
            *s = s.wrapping_add(v);
        }
    }
}

impl Hash for Sha1 {
    const SIZE: usize = 20;
    const START: [u32; 5] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0];
    const LITTLE: bool = false;

    fn compress(state: &mut [u32; 5], block: &[u8; 64]) {
        let mut w = [0u32; 80];
        for (word, bytes) in w.iter_mut().zip(block.as_chunks::<4>().0) {
            *word = u32::from_be_bytes(*bytes);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = *state;
        for (i, word) in w.into_iter().enumerate() {
            let (f, k) = match i / 20 {
                0 => ((b & c) | (!b & d), 0x5a827999),
                1 => (b ^ c ^ d, 0x6ed9eba1),
                2 => ((b & c) | (b & d) | (c & d), 0x8f1bbcdc),
                _ => (b ^ c ^ d, 0xca62c1d6),
            };
            let t = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(word);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, t);
        }
        for (s, v) in state.iter_mut().zip([a, b, c, d, e]) {
            *s = s.wrapping_add(v);
        }
    }
}

/// Hash the concatenation of the parts. A shorter digest leaves the rest of
/// the output zero. The working block never outlives the call.
pub(crate) fn digest<H: Hash>(parts: &[&[u8]]) -> [u8; 20] {
    let mut state = H::START;
    let mut block = [0u8; 64];
    let (mut used, mut total) = (0usize, 0u64);
    for part in parts {
        total = total.wrapping_add(part.len() as u64);
        let mut rest = *part;
        while !rest.is_empty() {
            let n = rest.len().min(64 - used);
            block[used..used + n].copy_from_slice(&rest[..n]);
            rest = &rest[n..];
            used += n;
            if used == 64 {
                H::compress(&mut state, &block);
                used = 0;
            }
        }
    }
    block[used..].fill(0);
    block[used] = 0x80;
    if used >= 56 {
        H::compress(&mut state, &block);
        block.fill(0);
    }
    let bits = total.wrapping_mul(8);
    block[56..].copy_from_slice(&if H::LITTLE {
        bits.to_le_bytes()
    } else {
        bits.to_be_bytes()
    });
    H::compress(&mut state, &block);
    wipe(&mut block);
    let mut out = [0; 20];
    for (bytes, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        *bytes = if H::LITTLE {
            word.to_le_bytes()
        } else {
            word.to_be_bytes()
        };
    }
    out[H::SIZE..].fill(0);
    out
}

/// G of FIPS 186-2: one compression of a zero-padded block, without any
/// length. Only the key derivation of EAP-AKA uses it.
#[cfg(feature = "swu")]
pub(crate) fn sha1_block(input: &[u8; 20]) -> [u8; 20] {
    let (mut state, mut block) = (Sha1::START, [0u8; 64]);
    block[..20].copy_from_slice(input);
    Sha1::compress(&mut state, &block);
    wipe(&mut block);
    let mut out = [0; 20];
    for (bytes, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        *bytes = word.to_be_bytes();
    }
    out
}

pub(crate) fn hmac<H: Hash>(key: &[u8], data: &[&[u8]]) -> [u8; 20] {
    let mut pad = [0u8; 64];
    if key.len() > 64 {
        pad[..20].copy_from_slice(&digest::<H>(&[key]));
    } else {
        pad[..key.len()].copy_from_slice(key);
    }
    for b in &mut pad {
        *b ^= 0x36;
    }
    let mut parts = Vec::with_capacity(data.len() + 1);
    parts.push(&pad[..]);
    parts.extend_from_slice(data);
    let mut inner = digest::<H>(&parts);
    drop(parts);
    for b in &mut pad {
        *b ^= 0x36 ^ 0x5c;
    }
    let out = digest::<H>(&[&pad, &inner[..H::SIZE]]);
    wipe(&mut pad);
    wipe(&mut inner);
    out
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, b| {
        for n in [b >> 4, b & 15] {
            out.push(char::from(b"0123456789abcdef"[usize::from(n)]));
        }
        out
    })
}

pub(crate) fn md5_hex(parts: &[&[u8]]) -> String {
    hex(&digest::<Md5>(parts)[..16])
}

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Strict RFC 4648 with padding, like Python's b64decode(validate=True). The
/// unused low bits of a last group are ignored there too.
pub(crate) fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let data = text.trim_end_matches('=').as_bytes();
    if bytes.len() - data.len() > 2 {
        return None;
    }
    let mut out = Vec::with_capacity(data.len() * 3 / 4);
    for group in data.chunks(4) {
        let mut word = 0u32;
        for &b in group {
            word = word << 6 | BASE64.iter().position(|&c| c == b)? as u32;
        }
        if group.len() == 1 {
            return None;
        }
        word <<= 6 * (4 - group.len());
        out.extend_from_slice(&word.to_be_bytes()[1..group.len()]);
    }
    Some(out)
}

pub(crate) fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for group in data.chunks(3) {
        let mut word = [0; 4];
        word[1..=group.len()].copy_from_slice(group);
        let word = u32::from_be_bytes(word);
        for i in 0..4 {
            out.push(if i <= group.len() {
                char::from(BASE64[(word >> (18 - 6 * i)) as usize & 63])
            } else {
                '='
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc1321_suite() {
        for (text, sum) in [
            ("", "d41d8cd98f00b204e9800998ecf8427e"),
            ("a", "0cc175b9c0f1b6a831c399e269772661"),
            ("abc", "900150983cd24fb0d6963f7d28e17f72"),
            ("message digest", "f96b697d7cb7938d525a2f31aaf161d0"),
            (
                "abcdefghijklmnopqrstuvwxyz",
                "c3fcd3d76192e4007dfb496cca67e13b",
            ),
            (
                "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789",
                "d174ab98d277d9f5a5611c2c9f419d9f",
            ),
            (
                "12345678901234567890123456789012345678901234567890123456789012345678901234567890",
                "57edf4a22be3c955ac49da2e2107b67a",
            ),
        ] {
            assert_eq!(md5_hex(&[text.as_bytes()]), sum);
            // The split of the input never changes the digest.
            let (a, b) = text.as_bytes().split_at(text.len() / 3);
            assert_eq!(md5_hex(&[a, &[], b]), sum);
        }
    }

    #[test]
    fn rfc3174_suite() {
        let sha = |parts: &[&[u8]]| hex(&digest::<Sha1>(parts));
        assert_eq!(sha(&[b"abc"]), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            sha(&[b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"]),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
        assert_eq!(
            sha(&[&[b'a'; 1_000_000]]),
            "34aa973cd4c4daa4f61eeb2bdbad27316534016f"
        );
        let eight = b"0123456701234567012345670123456701234567012345670123456701234567";
        assert_eq!(
            sha(&[eight; 10].map(|p| &p[..])),
            "dea356a2cddd90c7a7ecedc5ebb563934f460452"
        );
    }

    #[test]
    fn rfc2202_hmac_vectors() {
        let md = |k: &[u8], d: &[u8]| hex(&hmac::<Md5>(k, &[d])[..16]);
        let sh = |k: &[u8], d: &[u8]| hex(&hmac::<Sha1>(k, &[d]));
        assert_eq!(
            md(&[0x0b; 16], b"Hi There"),
            "9294727a3638bb1c13f48ef8158bfc9d"
        );
        assert_eq!(
            sh(&[0x0b; 20], b"Hi There"),
            "b617318655057264e28bc0b6fb378c8ef146be00"
        );
        let text = b"what do ya want for nothing?";
        assert_eq!(md(b"Jefe", text), "750c783e6ab0b503eaa86e310a5db738");
        assert_eq!(
            sh(b"Jefe", text),
            "effcdf6ae5eb2fa2d27416d5f184df9c259a7c79"
        );
        assert_eq!(
            md(&[0xaa; 16], &[0xdd; 50]),
            "56be34521d144c88dbb8c733f0e8b3f6"
        );
        assert_eq!(
            sh(&[0xaa; 20], &[0xdd; 50]),
            "125d7342b9ac11cd91a39af48aa17b4f63f175d3"
        );
        let key: Vec<u8> = (1..=25).collect();
        assert_eq!(md(&key, &[0xcd; 50]), "697eaf0aca3a3aea3a75164746ffaa79");
        assert_eq!(
            sh(&key, &[0xcd; 50]),
            "4c9007f4026250c6bc8414f9bf50c86c2d7235da"
        );
        // Test case 5 gives the truncated 96-bit values of RFC 2403/2404.
        let trunc = b"Test With Truncation";
        assert_eq!(&md(&[0x0c; 16], trunc)[..24], "56461ef2342edc00f9bab995");
        assert_eq!(&sh(&[0x0c; 20], trunc)[..24], "4c1a03424b55e07fe7f27be1");
        let long = b"Test Using Larger Than Block-Size Key - Hash Key First";
        assert_eq!(md(&[0xaa; 80], long), "6b1ab7fe4bd7bf8f0b62e6ce61b9d0cd");
        assert_eq!(
            sh(&[0xaa; 80], long),
            "aa4ae5e15272d00e95705637ce8a3b55ed402112"
        );
        let more = b"Test Using Larger Than Block-Size Key and Larger Than One Block-Size Data";
        assert_eq!(md(&[0xaa; 80], more), "6f630fad67cda0ee1fb1f562db3aa53e");
        assert_eq!(
            sh(&[0xaa; 80], more),
            "e8e99d0f45237d786d6bbaa7965c7808bbff1a91"
        );
    }

    #[test]
    fn base64_is_strict_and_reversible() {
        for (raw, text) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64_encode(raw.as_bytes()), text);
            assert_eq!(base64_decode(text).unwrap(), raw.as_bytes());
        }
        for bad in [
            "Z", "Zg", "Zg=", "Z===", "====", "Zm9v\n", "Zm 9", "Zm9-", "=Zg=", "Zg==Zg==",
        ] {
            assert!(base64_decode(bad).is_none(), "{bad}");
        }
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(base64_decode(&base64_encode(&all)).unwrap(), all);
    }
}
