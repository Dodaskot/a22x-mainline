//! Encode one outgoing text message into SMS-SUBMIT TPDUs, without SMSC.
//! This module does not choose a SIM, store payloads, or access a transport.
use crate::{backend::SmsOptions, gsm, Error};

const MAX_PARTS: usize = 255;
pub const MAX_CHARACTERS: usize = MAX_PARTS * 153;

/// No Debug implementation. A TPDU contains the destination and user text.
pub struct Submission {
    units: Vec<Vec<u8>>,
}
impl Submission {
    pub fn units(&self) -> &[Vec<u8>] {
        &self.units
    }
}

/// A draft may contain familiar visual separators, never other characters.
pub fn normalize(number: &str) -> Result<String, Error> {
    if number.is_empty() || number.len() > 64 {
        return Err(Error::InvalidArgs);
    }
    let trimmed: String = number
        .chars()
        .filter(|c| !matches!(c, ' ' | '.' | '(' | ')' | '-'))
        .collect();
    destination(&trimmed)?;
    Ok(trimmed)
}

fn destination(number: &str) -> Result<&[u8], Error> {
    let digits = number.strip_prefix('+').unwrap_or(number).as_bytes();
    if !(1..=20).contains(&digits.len()) || !digits.iter().all(u8::is_ascii_digit) {
        return Err(Error::InvalidArgs);
    }
    Ok(digits)
}

/// TS 23.040 relative TP-VP. Round up to the nearest representable interval.
pub fn relative_validity(minutes: u32) -> Result<u8, Error> {
    let code = match minutes {
        1..=720 => (minutes - 1) / 5,
        721..=1440 => 144 + (minutes - 721) / 30,
        1441..=43200 => 167 + (minutes - 1) / 1440,
        43201..=635040 => 193 + (minutes - 1) / 10080,
        _ => return Err(Error::InvalidArgs),
    };
    u8::try_from(code).map_err(|_| Error::InvalidArgs)
}

fn alphabet(text: &str) -> Result<(Vec<u8>, bool), Error> {
    if text.is_empty() || text.len() > 4 * MAX_CHARACTERS || text.chars().count() > MAX_CHARACTERS {
        return Err(Error::InvalidArgs);
    }
    let mut body = Vec::with_capacity(text.len().min(MAX_CHARACTERS));
    for c in text.chars() {
        let Some((first, second)) = gsm::character(c) else {
            body.clear();
            for w in text.encode_utf16() {
                body.extend(w.to_be_bytes());
                if body.len() > 134 * MAX_PARTS {
                    return Err(Error::InvalidArgs);
                }
            }
            return Ok((body, false));
        };
        body.push(first);
        if let Some(extra) = second {
            body.push(extra);
        }
        // More than this many septets also exceeds the UTF-16 limit
        // if a non-GSM character appears later in the same string.
        if body.len() > MAX_CHARACTERS {
            return Err(Error::InvalidArgs);
        }
    }
    Ok((body, true))
}

fn pack7(target: &mut Vec<u8>, source: &[u8], udh: bool) {
    // A six-byte concatenation header uses seven septets. Its one fill
    // bit precedes the first payload septet in the next octet.
    let mut used = u32::from(udh);
    let mut bits = 0_u16;
    for &code in source {
        bits |= u16::from(code) << used;
        used += 7;
        if used >= 8 {
            target.push(bits as u8);
            bits >>= 8;
            used -= 8;
        }
    }
    if used != 0 {
        target.push(bits as u8);
    }
}

fn chunks(mut rest: &[u8], gsm: bool) -> Result<Vec<&[u8]>, Error> {
    if rest.len() <= if gsm { 160 } else { 140 } {
        return Ok(vec![rest]);
    }
    let mut parts = Vec::new();
    while !rest.is_empty() {
        if parts.len() >= MAX_PARTS {
            return Err(Error::InvalidArgs);
        }
        let mut size = rest.len().min(if gsm { 153 } else { 134 });
        // A GSM extension pair and a UTF-16 surrogate pair must each
        // stay in a single part, even at the boundary.
        if gsm && rest[size - 1] == 0x1b {
            size -= 1;
        } else if !gsm && (0xd8..=0xdb).contains(&rest[size - 2]) {
            size -= 2;
        }
        let (part, tail) = rest.split_at(size);
        parts.push(part);
        rest = tail;
    }
    Ok(parts)
}

pub fn encode(
    number: &str,
    text: &str,
    reference: u8,
    options: SmsOptions,
) -> Result<Submission, Error> {
    let digits = destination(number)?;
    let validity = options.validity().map(relative_validity).transpose()?;
    let (body, gsm) = alphabet(text)?;
    let parts = chunks(&body, gsm)?;
    let total = parts.len() as u8;
    let combined = total > 1;
    let mut header = Vec::with_capacity(17);
    let flags = 1
        | (u8::from(validity.is_some()) << 4)
        | (u8::from(options.delivery_report_request) << 5)
        | (u8::from(combined) << 6);
    header.extend([
        flags,
        0,
        digits.len() as u8,
        if number.starts_with('+') { 0x91 } else { 0x81 },
    ]);
    for pair in digits.chunks(2) {
        let high = pair.get(1).map_or(0x0f, |c| c - b'0');
        header.push((high << 4) | (pair[0] - b'0'));
    }
    header.extend([0, if gsm { 0 } else { 8 }]);
    if let Some(interval) = validity {
        header.push(interval);
    }
    let mut units = Vec::with_capacity(parts.len());
    for (index, part) in parts.iter().enumerate() {
        let mut unit = Vec::with_capacity(header.len() + 1 + 140);
        unit.extend_from_slice(&header);
        let overhead = match (combined, gsm) {
            (true, true) => 7,
            (true, false) => 6,
            _ => 0,
        };
        unit.push((part.len() + overhead) as u8);
        if combined {
            unit.extend([5, 0, 3, reference, total, (index + 1) as u8]);
        }
        if gsm {
            pack7(&mut unit, part, combined);
        } else {
            unit.extend_from_slice(part);
        }
        debug_assert!(unit.len() <= header.len() + 1 + 140);
        units.push(unit);
    }
    Ok(Submission { units })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn address_and_hello() {
        let info = encode("+123", "hellohello", 0, SmsOptions::default()).unwrap();
        assert_eq!(
            info.units(),
            [vec![
                1, 0, 3, 0x91, 0x21, 0xf3, 0, 0, 10, 0xe8, 0x32, 0x9b, 0xfd, 0x46, 0x97, 0xd9,
                0xec, 0x37
            ]]
        );
        assert_eq!(normalize("+1 (2) 3-4.5").unwrap(), "+12345");
        for bad in [
            "",
            "+",
            "++12",
            "a1",
            "1\t2",
            "*12",
            "１２",
            "123456789012345678901",
        ] {
            assert!(normalize(bad).is_err());
        }
    }
    #[test]
    fn exact_intervals() {
        assert_eq!(relative_validity(0), Err(Error::InvalidArgs));
        assert_eq!(relative_validity(635041), Err(Error::InvalidArgs));
        let mut previous = 0;
        for code in 0..=255_u8 {
            let last = match u32::from(code) {
                c @ 0..=143 => (c + 1) * 5,
                c @ 144..=167 => 720 + (c - 143) * 30,
                c @ 168..=196 => (c - 166) * 1440,
                c => (c - 192) * 10080,
            };
            for n in previous + 1..=last {
                assert_eq!(relative_validity(n), Ok(code));
            }
            previous = last;
        }
        assert_eq!(previous, 635040);
    }
    #[test]
    fn gsm_and_ucs_boundaries() {
        let options = SmsOptions::new(Some(635040), true).unwrap();
        let short = encode("00", &"€".repeat(80), 1, options).unwrap();
        assert_eq!(short.units()[0][0], 0x31);
        assert_eq!(&short.units()[0][7..9], &[255, 160]);
        let extended = encode("00", &"€".repeat(81), 255, options).unwrap();
        let p = extended.units();
        assert_eq!(p.len(), 2);
        assert_eq!(p[0][0], 0x71);
        assert_eq!(&p[0][7..15], &[255, 159, 5, 0, 3, 255, 2, 1]);
        assert_eq!(p[1][8], 17);
        let unicode = encode("00", &("ї".repeat(66) + "😀" + "код"), 0, options).unwrap();
        let p = unicode.units();
        assert_eq!(p.len(), 2);
        assert_eq!(p[0][6], 8);
        assert_eq!(p[0][8], 138);
        assert_eq!(&p[1][15..19], &[0xd8, 0x3d, 0xde, 0]);
    }
    #[test]
    fn bounded_payload() {
        let n = SmsOptions::default();
        for (c, max) in [("a", 153), ("€", 76), ("ї", 67), ("😀", 33)] {
            assert_eq!(
                encode("1", &c.repeat(255 * max), 0, n)
                    .unwrap()
                    .units()
                    .len(),
                255
            );
            assert!(encode("1", &c.repeat(255 * max + 1), 0, n).is_err());
        }
        assert!(encode("1", "", 0, n).is_err());
    }
}
