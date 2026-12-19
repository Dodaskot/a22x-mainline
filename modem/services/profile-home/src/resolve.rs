// SPDX-License-Identifier: MIT
use super::{need, Error, Home, Result, Slot};

/// Examine only the matching reply. Never turn its subscriber suffix into a string.
pub fn resolve(
    raw: &[u8],
    slot: Slot,
    lower: u32,
    upper: u32,
    index: u32,
    known: impl Fn(&str) -> bool,
) -> Result<Home> {
    need(lower < index && index <= upper && upper - lower <= 8)?;
    need(raw.len() < 11000 && raw.ends_with(b"\n"))?;
    let mut last = lower;
    let mut home = None;
    for row in raw[..raw.len() - 1].split(|b| *b == b'\n') {
        let sep = row.iter().position(|b| *b == b' ').ok_or(Error::Invalid)?;
        need((1..=10).contains(&sep) && row[0] != b'0')?;
        let sequence = decimal(&row[..sep])?;
        if sequence <= lower {
            continue;
        }
        need(last.checked_add(1) == Some(sequence) && sequence <= upper)?;
        last = sequence;
        if sequence != index {
            continue;
        }
        let mut words = row[sep + 1..].splitn(4, |b| *b == b' ');
        // The reference rejects decimal conversions beyond 4300 bytes,
        // including leading zeroes, even if the value would fit a u32.
        let timestamp = words.next().ok_or(Error::Invalid)?;
        need(timestamp.len() <= 4300)?;
        decimal(timestamp)?;
        let label = match slot {
            Slot::One => b"ipc0",
            Slot::Two => b"ipc1",
        };
        need(words.next() == Some(label.as_slice()) && words.next() == Some(b"0a02/2".as_slice()))?;
        let body = words.next().ok_or(Error::Invalid)?;
        need(
            (14..=1200).contains(&body.len())
                && body.len() % 2 == 0
                && body
                    .iter()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')),
        )?;
        // 6..15 encoded digits. Observe only the five or six network digits.
        need(body[0] == b'0')?;
        let count = match body[1] {
            b'6'..=b'9' => usize::from(body[1] - b'0'),
            b'a'..=b'f' => usize::from(body[1] - b'a' + 10),
            _ => return Err(Error::Invalid),
        };
        let digits = body.get(2..2 + count * 2).ok_or(Error::Invalid)?;
        let mut prefix = [0; 6];
        for (i, pair) in digits.as_chunks::<2>().0.iter().enumerate() {
            need(pair[0] == b'3' && pair[1].is_ascii_digit())?;
            if let Some(b) = prefix.get_mut(i) {
                *b = pair[1];
            }
        }
        let key = std::str::from_utf8(&prefix).map_err(|_| Error::Invalid)?;
        let matched = match (known(&key[..5]), known(key)) {
            (true, false) => &key[..5],
            (false, true) => key,
            _ => return Err(Error::Unavailable),
        };
        home = Some(Home::new(matched).map_err(|_| Error::Invalid)?);
    }
    need(last == upper)?;
    home.ok_or(Error::Unavailable)
}

fn decimal(bytes: &[u8]) -> Result<u32> {
    need(!bytes.is_empty())?;
    bytes.iter().try_fold(0_u32, |n, b| {
        need(b.is_ascii_digit())?;
        n.checked_mul(10)
            .and_then(|v| v.checked_add(u32::from(*b - b'0')))
            .ok_or(Error::Invalid)
    })
}
