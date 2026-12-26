// SPDX-License-Identifier: GPL-2.0-or-later
//! AES-CBC (FIPS 197, RFC 3602) with 128 and 256-bit keys, for ESP of
//! a registration and for the way over Wi-Fi, which also has AES-XCBC-MAC. Data
//! is always authenticated before it is decrypted.
use crate::secret::wipe;

pub(crate) const BLOCK: usize = 16;
type Block = [u8; BLOCK];

const fn double(b: u8) -> u8 {
    (b << 1) ^ ((b >> 7) * 0x1b)
}

const fn times(mut a: u8, mut b: u8) -> u8 {
    let mut out = 0;
    while b != 0 {
        out ^= (b & 1) * a;
        a = double(a);
        b >>= 1;
    }
    out
}

const fn tables() -> ([u8; 256], [u8; 256]) {
    let (mut forward, mut back) = ([0; 256], [0; 256]);
    // p walks all nonzero elements as powers of 3, q as powers of 1/3.
    let (mut p, mut q) = (1u8, 1u8);
    loop {
        p ^= double(p);
        q = times(q, 0xf6);
        let s =
            q ^ q.rotate_left(1) ^ q.rotate_left(2) ^ q.rotate_left(3) ^ q.rotate_left(4) ^ 0x63;
        forward[p as usize] = s;
        back[s as usize] = p;
        if p == 1 {
            break;
        }
    }
    forward[0] = 0x63;
    back[0x63] = 0;
    (forward, back)
}

const TABLES: ([u8; 256], [u8; 256]) = tables();
static S: [u8; 256] = TABLES.0;
static INVERSE: [u8; 256] = TABLES.1;

pub(crate) struct Aes {
    keys: [Block; 15],
    rounds: usize,
}

impl Drop for Aes {
    fn drop(&mut self) {
        wipe(self.keys.as_flattened_mut());
    }
}

#[cfg(feature = "swu")]
fn xor(state: &mut Block, data: &[u8]) {
    for (b, x) in state.iter_mut().zip(data) {
        *b ^= x;
    }
}

fn mix(state: &mut Block, [a, b, c, d]: [u8; 4]) {
    for column in state.as_chunks_mut::<4>().0 {
        let old = *column;
        for (i, out) in column.iter_mut().enumerate() {
            *out = times(old[i], a)
                ^ times(old[(i + 1) % 4], b)
                ^ times(old[(i + 2) % 4], c)
                ^ times(old[(i + 3) % 4], d);
        }
    }
}

impl Aes {
    /// None unless the key has 16 or 32 bytes.
    pub(crate) fn new(key: &[u8]) -> Option<Self> {
        let words = match key.len() {
            16 | 32 => key.len() / 4,
            _ => return None,
        };
        let rounds = words + 6;
        let mut this = Self {
            keys: [[0; BLOCK]; 15],
            rounds,
        };
        let w = this.keys.as_flattened_mut();
        w[..key.len()].copy_from_slice(key);
        let mut round = 1;
        for i in words..4 * (rounds + 1) {
            let mut t = [0; 4];
            t.copy_from_slice(&w[4 * i - 4..4 * i]);
            if i % words == 0 {
                t.rotate_left(1);
                t = t.map(|b| S[usize::from(b)]);
                t[0] ^= round;
                round = double(round);
            } else if words == 8 && i % 8 == 4 {
                t = t.map(|b| S[usize::from(b)]);
            }
            for (j, b) in t.into_iter().enumerate() {
                w[4 * i + j] = w[4 * (i - words) + j] ^ b;
            }
        }
        Some(this)
    }

    fn add(&self, state: &mut Block, round: usize) {
        for (s, k) in state.iter_mut().zip(self.keys[round]) {
            *s ^= k;
        }
    }

    fn encrypt(&self, state: &mut Block) {
        self.add(state, 0);
        for round in 1..=self.rounds {
            let old = *state;
            for (i, b) in state.iter_mut().enumerate() {
                *b = S[usize::from(old[(i + 4 * (i % 4)) % 16])];
            }
            if round < self.rounds {
                mix(state, [2, 3, 1, 1]);
            }
            self.add(state, round);
        }
    }

    fn decrypt(&self, state: &mut Block) {
        for round in (1..=self.rounds).rev() {
            self.add(state, round);
            if round < self.rounds {
                mix(state, [14, 11, 13, 9]);
            }
            let old = *state;
            for (i, b) in old.into_iter().enumerate() {
                state[(i + 4 * (i % 4)) % 16] = INVERSE[usize::from(b)];
            }
        }
        self.add(state, 0);
    }

    /// AES-XCBC-MAC (RFC 3566) with this key, before its truncation.
    #[cfg(feature = "swu")]
    pub(crate) fn xcbc(key: &Block, data: &[u8]) -> Option<Block> {
        let whole = Self::new(key)?;
        let derive = |n: u8| {
            let mut out = [n; BLOCK];
            whole.encrypt(&mut out);
            out
        };
        let (mut first, last, short) = (derive(1), derive(2), derive(3));
        let cipher = Self::new(&first);
        wipe(&mut first);
        let cipher = cipher?;
        let mut state = [0; BLOCK];
        // An empty message is one block, which only consists of padding.
        let tail = data.len().saturating_sub(1) / BLOCK * BLOCK;
        let (head, tail) = data.split_at(tail);
        for block in head.as_chunks::<BLOCK>().0 {
            xor(&mut state, block);
            cipher.encrypt(&mut state);
        }
        xor(&mut state, tail);
        if let Some(end) = state.get_mut(tail.len()) {
            *end ^= 0x80;
        }
        xor(&mut state, if tail.len() == BLOCK { &last } else { &short });
        cipher.encrypt(&mut state);
        Some(state)
    }

    /// Whole blocks only. The caller has added the padding of its protocol.
    pub(crate) fn seal(&self, iv: &Block, data: &mut [u8]) {
        let mut last = *iv;
        let (blocks, rest) = data.as_chunks_mut::<BLOCK>();
        assert!(rest.is_empty());
        for block in blocks {
            for (b, x) in block.iter_mut().zip(last) {
                *b ^= x;
            }
            self.encrypt(block);
            last = *block;
        }
    }

    pub(crate) fn open(&self, iv: &Block, data: &mut [u8]) {
        let mut last = *iv;
        let (blocks, rest) = data.as_chunks_mut::<BLOCK>();
        assert!(rest.is_empty());
        for block in blocks {
            let next = *block;
            self.decrypt(block);
            for (b, x) in block.iter_mut().zip(last) {
                *b ^= x;
            }
            last = next;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(hex: &str) -> Vec<u8> {
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn fips197_and_rfc3602() {
        let plain: [u8; 16] = std::array::from_fn(|i| i as u8 * 0x11);
        for (size, sum) in [
            (16, "69c4e0d86a7b0430d8cdb78070b4c55a"),
            (32, "8ea2b7ca516745bfeafc49904b496089"),
        ] {
            let aes = Aes::new(&(0..size).collect::<Vec<u8>>()).unwrap();
            let mut block = plain;
            aes.seal(&[0; 16], &mut block);
            assert_eq!(block[..], bytes(sum));
            aes.open(&[0; 16], &mut block);
            assert_eq!(block, plain);
        }
        // RFC 3602 §4, case 2.
        let aes = Aes::new(&bytes("c286696d887c9aa0611bbb3e2025a45a")).unwrap();
        let iv: [u8; 16] = bytes("562e17996d093d28ddb3ba695a2e6f58")
            .try_into()
            .unwrap();
        let mut data: Vec<u8> = (0..32).collect();
        aes.seal(&iv, &mut data);
        assert_eq!(
            data,
            bytes("d296cd94c2cccf8a3a863028b5e1dc0a7586602d253cfff91b8266bea6d61ab1")
        );
        aes.open(&iv, &mut data);
        assert!(data.iter().copied().eq(0..32));
        assert!(Aes::new(&[0; 24]).is_none());
    }
}
