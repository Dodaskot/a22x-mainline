//! Select complete events from one n084 seq_file snapshot.
//!
//! The owner passes an independent floor for each consumer. No cursor is
//! retained, even across a repeated call on an identical snapshot. Only the
//! original buffer contains the payload. This module never copies it.
pub const MAX_BYTES: usize = 32768;
pub const MAX_ROWS: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Calls,
    Sec,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    TooLarge,
    Boundary,
    Capacity,
}

/// A borrowed, complete line excluding its terminal LF. Offsets in bytes.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(C)]
pub struct Row {
    pub sequence: u32,
    pub millis: u32,
    pub start: u32,
    pub size: u32,
}

fn number(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() || bytes.len() > 10 {
        return None;
    }
    let mut n = 0u32;
    for &byte in bytes {
        let digit = byte.wrapping_sub(b'0');
        if digit > 9 {
            return None;
        }
        n = n.checked_mul(10)?.checked_add(u32::from(digit))?;
    }
    Some(n)
}

fn fields(line: &[u8]) -> impl Iterator<Item = &[u8]> {
    // Match str.split after ASCII decoding with replacement, including
    // ASCII record, file, group and unit separators.
    line.split(|c| matches!(c, b' ' | 9..=13 | 28..=31))
        .filter(|field| !field.is_empty())
}

fn same_fields(a: &[u8], b: &[u8]) -> bool {
    if a == b {
        return true;
    }
    let mut left = fields(a);
    let mut right = fields(b);
    loop {
        match (left.next(), right.next()) {
            (None, None) => return true,
            (Some(x), Some(y))
                if x.len() == y.len()
                    && x.iter()
                        .zip(y)
                        .all(|(&c, &d)| c == d || (c >= 128 && d >= 128)) => {}
            _ => return false,
        }
    }
}

fn nibble(c: u8) -> u8 {
    if c.is_ascii_digit() {
        c - b'0'
    } else {
        (c | 0x20) - b'a' + 10
    }
}

fn valid(line: &[u8], seen: u32, kind: Kind) -> Option<(u32, u32)> {
    let mut words = fields(line);
    let sequence = number(words.next()?)?;
    if sequence <= seen {
        return None;
    }
    let millis = number(words.next()?)?;
    let (hex, ussd) = match kind {
        Kind::Calls => {
            let payload = words.next()?;
            if payload.len() < 6 {
                return None;
            }
            (payload, false)
        }
        Kind::Sec => {
            words.next()?;
            let command = words.next()?;
            (words.next().unwrap_or_default(), command == b"0c08/3")
        }
    };
    if words.next().is_some() || hex.len() % 2 != 0 || !hex.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    if ussd {
        // A complete indication can include padding. Its declared body
        // must fit in the line. Only this one length byte is interpreted.
        if hex.len() < 6
            || (hex.len() / 2 - 3) < usize::from((nibble(hex[4]) << 4) | nibble(hex[5]))
        {
            return None;
        }
    }
    Some((sequence, millis))
}

/// Returns the number of usable spans. Consumers must discard all spans
/// on error. The C wrapper stages output privately until this returns Ok.
pub fn select(
    input: &[u8],
    seen: u32,
    kind: Kind,
    boundary: bool,
    out: &mut [Row],
) -> Result<usize, Error> {
    if input.len() > MAX_BYTES {
        return Err(Error::TooLarge);
    }
    if boundary && !input.is_empty() && input.last() != Some(&b'\n') {
        return Err(Error::Boundary);
    }
    let mut cursor = seen;
    let mut pos = 0usize;
    let mut count = 0usize;
    let mut previous = None;
    while let Some(end) = input[pos..].iter().position(|&b| b == b'\n') {
        let line = &input[pos..pos + end];
        if let Some((sequence, millis)) = valid(line, cursor, kind) {
            if count >= MAX_ROWS || count >= out.len() {
                return Err(Error::Capacity);
            }
            out[count] = Row {
                sequence,
                millis,
                start: pos as u32,
                size: end as u32,
            };
            count += 1;
            cursor = sequence;
            previous = Some(line);
        } else if boundary
            && pos + end + 1 == input.len()
            && !previous.is_some_and(|prior| same_fields(prior, line))
        {
            // The Python boundary contract tolerates a trailing duplicate
            // of exactly the previously accepted, tokenized row.
            return Err(Error::Boundary);
        }
        pos += end + 1;
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cursor_and_u32() {
        let mut rows = [Row::default(); 4];
        let raw =
            b"1 0 010203\n2 0 bad\n2 4294967296 020304\n2 4294967295 ab23FA\n4294967295 3 000102\n";
        let n = select(raw, 1, Kind::Calls, true, &mut rows).unwrap();
        assert_eq!(n, 2);
        assert_eq!(rows[0].millis, u32::MAX);
        assert_eq!(rows[1].sequence, u32::MAX);
        let row = rows[0];
        assert_eq!(
            &raw[row.start as usize..(row.start + row.size) as usize],
            b"2 4294967295 ab23FA"
        );
        assert_eq!(select(raw, u32::MAX, Kind::Calls, false, &mut rows), Ok(0));
        assert_eq!(
            select(raw, u32::MAX, Kind::Calls, true, &mut rows),
            Err(Error::Boundary)
        );
    }
    #[test]
    fn incomplete_payload_or_tail() {
        let mut rows = [Row::default(); 2];
        for raw in [
            b"9 2 x 0c08/3 000001\n" as &[u8],
            b"1 2 x 0c08/3 ff\n",
            b"2 3 x 0101/2 zz\n",
            b"3 4 x y 00",
        ] {
            assert_eq!(
                select(raw, 0, Kind::Sec, true, &mut rows),
                Err(Error::Boundary)
            );
            assert_eq!(select(raw, 0, Kind::Sec, false, &mut rows), Ok(0));
        }
        let raw = b"9 2 ipc1 0c08/3 ffff012344\n9\t2 ipc1 0c08/3 ffff012344  \n";
        assert_eq!(select(raw, 0, Kind::Sec, true, &mut rows), Ok(1));
        assert_eq!(
            select(b"11 1 \xff x\n11 1 \xfe x\n", 0, Kind::Sec, true, &mut rows),
            Ok(1)
        );
        assert_eq!(select(b"", 0, Kind::Sec, true, &mut rows), Ok(0));
    }
    #[test]
    fn capacity_is_an_error_not_an_implicit_drop() {
        let mut rows = [Row::default(); 1];
        assert_eq!(
            select(b"1 1 x t\n2 2 x t\n", 0, Kind::Sec, false, &mut rows),
            Err(Error::Capacity)
        );
        assert_eq!(
            select(&[0; MAX_BYTES + 1], 0, Kind::Sec, false, &mut rows),
            Err(Error::TooLarge)
        );
    }
}
