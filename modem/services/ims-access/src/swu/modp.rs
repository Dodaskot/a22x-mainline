// SPDX-License-Identifier: GPL-2.0-or-later
//! Diffie-Hellman in the MODP groups of RFC 2409 §6.2 and RFC 3526. Every
//! exponentiation in a group has the same sequence of limb operations. A key
//! is used for a single exchange.
use crate::{
    secret::{wipe, Secret, Sensitive},
    Entropy, Error, Result,
};

/// RFC 3526 §8 asks for at least 240 bits with 4096. 320 cover a 160-bit
/// strength.
const SECRET: usize = 40;

/// Its number in IKE.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Group {
    /// 1024 and 1536 bits. Many operators have nothing else. They are only
    /// for the ones whose settings say so: the refusal of a longer group can
    /// be forged, so it must not lead here.
    G2 = 2,
    G5 = 5,
    G14 = 14,
    G15 = 15,
    G16 = 16,
}

impl Group {
    /// The same as [`super::GROUPS`].
    #[cfg(any(test, feature = "lab"))]
    pub(super) const STRONG: &'static [Self] = &[Self::G14, Self::G15, Self::G16];
    const ALL: &'static [Self] = &[Self::G14, Self::G15, Self::G16, Self::G5, Self::G2];

    pub(super) fn known(id: u16) -> Option<Self> {
        Self::ALL.iter().copied().find(|g| *g as u16 == id)
    }

    /// Octets of a public value, and the second lowest limb of the prime.
    fn shape(self) -> (usize, u64) {
        match self {
            Self::G2 => (128, 0x49286651ece65381),
            Self::G5 => (192, 0xf1746c08ca237327),
            Self::G14 => (256, 0x15728e5a8aacaa68),
            Self::G15 => (384, 0x4b82d120a93ad2ca),
            Self::G16 => (512, 0x4df435c934063199),
        }
    }

    fn power(self, base: &[u8], exponent: &[u8; SECRET]) -> Vec<u8> {
        match self {
            Self::G2 => power::<16>(self, base, exponent),
            Self::G5 => power::<24>(self, base, exponent),
            Self::G14 => power::<32>(self, base, exponent),
            Self::G15 => power::<48>(self, base, exponent),
            Self::G16 => power::<64>(self, base, exponent),
        }
    }

    /// The prime itself.
    fn octets(self) -> Vec<u8> {
        match self {
            Self::G2 => write(&self.prime::<16>()),
            Self::G5 => write(&self.prime::<24>()),
            Self::G14 => write(&self.prime::<32>()),
            Self::G15 => write(&self.prime::<48>()),
            Self::G16 => write(&self.prime::<64>()),
        }
    }

    fn prime<const N: usize>(self) -> [u64; N] {
        let mut out = [u64::MAX; N];
        for (limb, digits) in out.iter_mut().rev().zip(PRIME.as_bytes().chunks(16)) {
            *limb = digits.iter().fold(0, |n, d| {
                n << 4 | u64::from((d & 15) + if *d > b'9' { 9 } else { 0 })
            });
        }
        (out[0], out[1]) = (u64::MAX, self.shape().1);
        out
    }
}

/// The one of group 16. All the others are the first bits of pi as well, and
/// have an end of their own.
const PRIME: &str = "\
FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74\
020BBEA63B139B22514A08798E3404DDEF9519B3CD3A431B302B0A6DF25F1437\
4FE1356D6D51C245E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7ED\
EE386BFB5A899FA5AE9F24117C4B1FE649286651ECE45B3DC2007CB8A163BF05\
98DA48361C55D39A69163FA8FD24CF5F83655D23DCA3AD961C62F356208552BB\
9ED529077096966D670C354E4ABC9804F1746C08CA18217C32905E462E36CE3B\
E39E772C180E86039B2783A2EC07A28FB5C55DF06F4C52C9DE2BCBF695581718\
3995497CEA956AE515D2261898FA051015728E5A8AAAC42DAD33170D04507A33\
A85521ABDF1CBA64ECFB850458DBEF0A8AEA71575D060C7DB3970F85A6E1E4C7\
ABF5AE8CDB0933D71E8C94E04A25619DCEE3D2261AD2EE6BF12FFA06D98A0864\
D87602733EC86A64521F2B18177B200CBBE117577A615D6C770988C0BAD946E2\
08E24FA074E5AB3143DB5BFCE0FD108E4B82D120A92108011A723C12A787E6D7\
88719A10BDBA5B2699C327186AF4E23C1A946834B6150BDA2583E9CA2AD44CE8\
DBBBC2DB04DE8EF92E8EFC141FBECAA6287C59474E6BC05D99B2964FA090C3A2\
233BA186515BE7ED1F612970CEE2D7AFB81BDD762170481CD0069127D5B05AA9\
93B4EA988D8FDDC186FFB7DC90A6C08F4DF435C934063199FFFFFFFFFFFFFFFF\
";

fn read<const N: usize>(bytes: &[u8]) -> [u64; N] {
    let mut out = [0; N];
    for (limb, b) in out.iter_mut().rev().zip(bytes.as_chunks::<8>().0) {
        *limb = u64::from_be_bytes(*b);
    }
    out
}

fn write<const N: usize>(n: &[u64; N]) -> Vec<u8> {
    n.iter().rev().flat_map(|limb| limb.to_be_bytes()).collect()
}

/// a - b and the final borrow.
fn less<const N: usize>(a: &[u64; N], b: &[u64; N]) -> ([u64; N], u64) {
    let (mut out, mut borrow) = ([0; N], 0);
    for i in 0..N {
        let (x, first) = a[i].overflowing_sub(b[i]);
        let (x, second) = x.overflowing_sub(borrow);
        out[i] = x;
        borrow = u64::from(first | second);
    }
    (out, borrow)
}

/// Reduce a value below 2p, with its carry above the top limb.
fn reduce<const N: usize>(a: &[u64; N], carry: u64, p: &[u64; N]) -> [u64; N] {
    let (b, borrow) = less(a, p);
    // Keep a only if the subtraction went below zero.
    let keep = (carry.wrapping_sub(borrow) >> 63).wrapping_neg();
    std::array::from_fn(|i| (a[i] & keep) | (b[i] & !keep))
}

/// t += y * factor, where high is what t has above its limbs.
fn accumulate<const N: usize>(t: &mut [u64; N], high: &mut u128, y: &[u64; N], factor: u64) {
    let mut carry = 0u128;
    for i in 0..N {
        carry += u128::from(t[i]) + u128::from(factor) * u128::from(y[i]);
        t[i] = carry as u64;
        carry >>= 64;
    }
    *high += carry;
}

/// Montgomery product. The low limb of p is 2^64 - 1, so -1/p is 1 and the
/// low limb of the sum is the multiple of p which clears it.
fn product<const N: usize>(a: &[u64; N], b: &[u64; N], p: &[u64; N]) -> [u64; N] {
    let (mut t, mut high) = ([0u64; N], 0u128);
    for &x in a {
        accumulate(&mut t, &mut high, b, x);
        let factor = t[0];
        accumulate(&mut t, &mut high, p, factor);
        t.copy_within(1.., 0);
        t[N - 1] = high as u64;
        high >>= 64;
    }
    reduce(&t, high as u64, p)
}

fn power<const N: usize>(group: Group, base: &[u8], exponent: &[u8; SECRET]) -> Vec<u8> {
    let p = group.prime::<N>();
    // 2^bits mod p, then doubled as often for the conversion factor.
    let one = less(&[0; N], &p).0;
    let mut square = one;
    for _ in 0..N * 64 {
        let carry = square[N - 1] >> 63;
        let twice =
            std::array::from_fn(|i| square[i] << 1 | if i > 0 { square[i - 1] >> 63 } else { 0 });
        square = reduce(&twice, carry, &p);
    }
    let base = product(&read(base), &square, &p);
    let mut table = [one; 16];
    for i in 1..16 {
        table[i] = product(&table[i - 1], &base, &p);
    }
    let mut out = one;
    for byte in exponent {
        for digit in [byte >> 4, byte & 15] {
            for _ in 0..4 {
                out = product(&out, &out, &p);
            }
            let mut pick = [0; N];
            for (i, entry) in table.iter().enumerate() {
                let mask = u64::from(i as u8 == digit).wrapping_neg();
                for (to, from) in pick.iter_mut().zip(entry) {
                    *to |= from & mask;
                }
            }
            out = product(&out, &pick, &p);
        }
    }
    let mut unit = [0; N];
    unit[0] = 1;
    write(&product(&out, &unit, &p))
}

pub(super) struct Private(Secret<SECRET>, Group);

impl Private {
    pub(super) fn new(group: Group, entropy: &mut dyn Entropy) -> Result<Self> {
        let mut bytes = [0; SECRET];
        for part in bytes.as_chunks_mut::<8>().0 {
            *part = entropy.word()?.to_ne_bytes();
        }
        // Never a short exponent, whatever the source returned.
        bytes[0] |= 0x80;
        let this = Self(Secret::new(&bytes), group);
        wipe(&mut bytes);
        Ok(this)
    }

    pub(super) fn group(&self) -> Group {
        self.1
    }

    pub(super) fn public(&self) -> Vec<u8> {
        let mut two = vec![0; self.1.shape().0];
        if let Some(last) = two.last_mut() {
            *last = 2;
        }
        self.1.power(&two, &self.0)
    }

    /// The body of a KE payload.
    pub(super) fn share(&self) -> Vec<u8> {
        [&(self.1 as u32).to_be_bytes()[2..], &[0, 0], &self.public()].concat()
    }

    /// The same of the peer. RFC 6989 §2.1: 1 < y < p - 1. Both ends of the
    /// range leak nothing here, but they would make the shared secret a
    /// public constant.
    pub(super) fn agree(&self, share: &[u8]) -> Result<Sensitive> {
        let &[a, b, _, _, ref y @ ..] = share else {
            return Err(Error::Agreement);
        };
        if u16::from_be_bytes([a, b]) != self.1 as u16 {
            return Err(Error::Agreement);
        }
        // Numbers of one size compare as their octets do.
        let mut top = self.1.octets();
        let mut one = vec![0; top.len()];
        if let (Some(top), Some(one)) = (top.last_mut(), one.last_mut()) {
            (*top, *one) = (*top - 1, 1);
        }
        if y.len() != top.len() || *y <= one[..] || *y >= top[..] {
            return Err(Error::Agreement);
        }
        Ok(Sensitive::new(self.1.power(y, &self.0)))
    }
}

#[cfg(test)]
impl Private {
    pub(super) fn fixed(group: Group, bytes: &[u8; SECRET]) -> Self {
        Self(Secret::new(bytes), group)
    }
}
