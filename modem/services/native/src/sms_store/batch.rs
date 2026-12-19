//! n084 q1_runtime.inc emits at most 16 lines. A slot in the kernel
//! table can be reused before an older slot is released, so sequence
//! numbers are unique but not necessarily sorted. u32 can wrap to zero.
use super::{Layout, StoreError};
use crate::subscription::Slot;
use std::fmt::Write as _;

const CAPACITY: usize = 16;
pub(super) const MAX_HEX: usize = 261 * 2;
pub const MAX_SNAPSHOT: usize = CAPACITY * (10 + 3 + MAX_HEX + 1);

pub(super) struct Row<'a> {
    pub seq: u32,
    pub slot: Option<Slot>,
    pub hex: &'a str,
}

pub(super) fn suffix(slot: Option<Slot>) -> &'static str {
    match slot {
        None => "",
        Some(Slot::One) => ".sim1",
        Some(Slot::Two) => ".sim2",
    }
}

fn valid(hex: &str) -> bool {
    (16..=MAX_HEX).contains(&hex.len())
        && hex
            .as_bytes()
            .iter()
            .all(|c| matches!(c,b'0'..=b'9'|b'a'..=b'f'))
        && hex.starts_with("02")
        && u8::from_str_radix(&hex[10..12], 16)
            .is_ok_and(|n| n >= 2 && (usize::from(n) + 6) * 2 == hex.len())
}

/// Expected basename for a validated IPC record as stored, without its LF.
/// The hash alone never proves that two records have identical contents.
pub fn file_name(slot: Option<Slot>, hex: &str) -> Result<String, StoreError> {
    if !valid(hex) {
        return Err(StoreError::Snapshot);
    }
    Ok(Row { seq: 0, slot, hex }.file_name())
}

#[test]
fn shared_name_validation_uses_the_exact_spool_contract() {
    let digest = "f0dbb10948d13c532d2e83f761e5f0b3";
    for (slot, suffix) in [
        (None, ""),
        (Some(Slot::One), ".sim1"),
        (Some(Slot::Two), ".sim2"),
    ] {
        for hex in ["020000000002aabb", "0200abcdef02aabb"] {
            assert_eq!(
                file_name(slot, hex).unwrap(),
                format!("{digest}{suffix}.hex")
            );
        }
    }
    for bad in [
        "",
        "020000000002aabb\n",
        "020000000002AABB",
        "020000000003aabb",
        "0200000000🍩bb",
    ] {
        assert_eq!(file_name(None, bad), Err(StoreError::Snapshot));
    }
}

impl Row<'_> {
    pub fn same(&self, bytes: &[u8]) -> bool {
        let Some(stored) = bytes
            .strip_suffix(b"\n")
            .and_then(|b| std::str::from_utf8(b).ok())
        else {
            return false;
        };
        valid(stored) && self.hex[..4] == stored[..4] && self.hex[10..] == stored[10..]
    }
    pub fn file_name(&self) -> String {
        let mut name = String::with_capacity(41);
        for word in hash_name(self.hex.as_bytes()) {
            write!(&mut name, "{word:08x}").expect("write to string");
        }
        name.push_str(suffix(self.slot));
        name.push_str(".hex");
        name
    }
}

pub(super) fn parse(input: &[u8], layout: Layout) -> Result<Vec<Row<'_>>, StoreError> {
    let bad = StoreError::Snapshot;
    if input.len() > MAX_SNAPSHOT || (!input.is_empty() && !input.ends_with(b"\n")) {
        return Err(bad);
    }
    let text = std::str::from_utf8(input).map_err(|_| bad)?;
    let mut rows: Vec<Row<'_>> = Vec::new();
    for line in text.split_terminator('\n') {
        if rows.len() == CAPACITY {
            return Err(bad);
        }
        let mut fields = line.split(' ');
        let digits = fields.next().ok_or(bad)?;
        if digits.len() > 10
            || (digits.starts_with('0') && digits.len() > 1)
            || !digits.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(bad);
        }
        let seq = digits.parse().map_err(|_| bad)?;
        let slot = match layout {
            Layout::Inbox2 => Some(match fields.next() {
                Some("0") => Slot::One,
                Some("1") => Slot::Two,
                _ => return Err(bad),
            }),
            Layout::Legacy => None,
        };
        let hex = fields.next().ok_or(bad)?;
        if fields.next().is_some() || !valid(hex) || rows.iter().any(|r| r.seq == seq) {
            return Err(bad);
        }
        rows.push(Row { seq, slot, hex });
    }
    Ok(rows)
}

// First half of SHA-256 over the bounded ASCII string used by sms_store.sh.
// This routine is local to spool filenames. The content is also compared
// byte-for-byte, with only IPC bytes 3..=5 omitted on both sides.
fn hash_name(hex: &[u8]) -> [u32; 4] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut state = [
        0x6a09e667u32,
        0xbb67ae85,
        0x3c6ef372,
        0xa54ff53a,
        0x510e527f,
        0x9b05688c,
        0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut padded = [0u8; 576];
    let size = hex.len() - 6;
    let end = (size + 9).div_ceil(64) * 64;
    padded[..4].copy_from_slice(&hex[..4]);
    padded[4..size].copy_from_slice(&hex[10..]);
    padded[size] = 0x80;
    padded[end - 8..end].copy_from_slice(&(8 * size as u64).to_be_bytes());
    for block in padded[..end].chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, p) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([p[0], p[1], p[2], p[3]]);
        }
        for i in 16..64 {
            let x = w[i - 15];
            let y = w[i - 2];
            let s0 = x.rotate_right(7) ^ x.rotate_right(18) ^ (x >> 3);
            let s1 = y.rotate_right(17) ^ y.rotate_right(19) ^ (y >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for i in 0..64 {
            let choose = (e & f) ^ (!e & g);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            let sum1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let sum0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let t = h
                .wrapping_add(sum1)
                .wrapping_add(choose)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let z = sum0.wrapping_add(majority);
            [a, b, c, d, e, f, g, h] = [t.wrapping_add(z), a, b, c, d.wrapping_add(t), e, f, g];
        }
        for (s, value) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *s = s.wrapping_add(value);
        }
    }
    [state[0], state[1], state[2], state[3]]
}

#[cfg(test)]
mod tests {
    use super::*;
    fn frame(size: u8, id: u8) -> String {
        let mut result = format!("0201{id:02x}{id:02x}{id:02x}{size:02x}");
        for n in 0..size {
            write!(&mut result, "{:02x}", 1u8.wrapping_add(n.wrapping_mul(19))).unwrap();
        }
        result
    }

    #[test]
    fn published_names_match_shell_at_sha_padding_boundaries() {
        for (size, expected) in [
            (2, "dff3f0a668b08c952ca4a07b87539e8b"),
            (25, "2bcf5ac7624b58b9229a3b217546ed4e"),
            (26, "02affb4678ea757aab85927dc7d93cbb"),
            (27, "e47dcf92e7f786312fe59f6b55293074"),
            (54, "0bd588922a0ee941880959b66d46b31d"),
            (55, "ae677968b70797ce76520406ea4709c6"),
            (255, "4769830b47b14f3162452f98e25c5c19"),
        ] {
            let original = frame(size, 0);
            let modified = frame(size, 7);
            let mut row = Row {
                seq: 0,
                slot: None,
                hex: &original,
            };
            assert_eq!(row.file_name(), format!("{expected}.hex"));
            assert!(row.same(format!("{modified}\n").as_bytes()));
            assert!(!row.same(modified.as_bytes()));
            row.slot = Some(Slot::Two);
            row.hex = &modified;
            assert_eq!(row.file_name(), format!("{expected}.sim2.hex"));
        }
    }

    #[test]
    fn no_layout_inference_or_reordering() {
        let hex = frame(2, 0);
        let full = format!("4294967295 1 {hex}\n0 0 {hex}\n");
        let rows = parse(full.as_bytes(), Layout::Inbox2).unwrap();
        assert_eq!((rows[0].seq, rows[1].seq), (u32::MAX, 0));
        assert_eq!(rows[0].slot, Some(Slot::Two));
        assert_eq!(rows[1].slot, Some(Slot::One));
        assert!(parse(full.as_bytes(), Layout::Legacy).is_err());
        let old = format!("1 {hex}\n");
        assert!(parse(old.as_bytes(), Layout::Inbox2).is_err());
        assert_eq!(parse(old.as_bytes(), Layout::Legacy).unwrap()[0].slot, None);
        assert!(parse(full.repeat(2).as_bytes(), Layout::Inbox2).is_err());
    }

    #[test]
    fn incomplete_snapshot_never_yields_a_valid_prefix() {
        let row = format!("1 1 {}\n", frame(255, 1));
        for n in 1..row.len() {
            assert!(parse(&row.as_bytes()[..n], Layout::Inbox2).is_err());
        }
        let mut batch = String::new();
        for n in 0..16 {
            writeln!(&mut batch, "{} 0 {}", u32::MAX - n, frame(255, 2)).unwrap();
        }
        assert_eq!(batch.len(), MAX_SNAPSHOT);
        assert_eq!(parse(batch.as_bytes(), Layout::Inbox2).unwrap().len(), 16);
        batch.push('\n');
        assert!(parse(batch.as_bytes(), Layout::Inbox2).is_err());
    }
}
