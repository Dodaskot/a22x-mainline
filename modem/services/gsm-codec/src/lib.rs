//! GSM default and extension alphabets shared by SMS, CB and USSD.
//! Callers decide the coding scheme, language prefix, padding and limits.
//! No I/O, subscriber state or transport dependencies.
#![forbid(unsafe_code)]

fn default_char(code: u8) -> char {
    const LOW: &[char; 32] = &[
        '@', '£', '$', '¥', 'è', 'é', 'ù', 'ì', 'ò', 'Ç', '\n', 'Ø', 'ø', '\r', 'Å', 'å', 'Δ', '_',
        'Φ', 'Γ', 'Λ', 'Ω', 'Π', 'Ψ', 'Σ', 'Θ', 'Ξ', '\x1b', 'Æ', 'æ', 'ß', 'É',
    ];
    match code {
        0..=31 => LOW[usize::from(code)],
        0x24 => '¤',
        0x40 => '¡',
        0x5b..=0x60 => ['Ä', 'Ö', 'Ñ', 'Ü', '§', '¿'][usize::from(code - 0x5b)],
        0x7b..=0x7f => ['ä', 'ö', 'ñ', 'ü', 'à'][usize::from(code - 0x7b)],
        _ => char::from(code),
    }
}

fn extension_char(code: u8) -> char {
    match code {
        0x0a => '\x0c',
        0x14 => '^',
        0x28 => '{',
        0x29 => '}',
        0x2f => '\\',
        0x3c => '[',
        0x3d => '~',
        0x3e => ']',
        0x40 => '|',
        0x65 => '€',
        _ => '?',
    }
}

/// Decode unpacked septets. Match the D18 handling of unknown extension
/// pairs ('?') and a standalone trailing ESC (the literal control code).
pub fn decode(codes: impl IntoIterator<Item = u8>) -> Option<String> {
    let codes = codes.into_iter();
    let mut text = String::with_capacity(codes.size_hint().0.min(512));
    let mut escape = false;
    for code in codes {
        if code > 0x7f {
            return None;
        }
        if escape {
            text.push(extension_char(code));
            escape = false;
        } else if code == 0x1b {
            escape = true;
        } else {
            text.push(default_char(code));
        }
    }
    if escape {
        text.push('\x1b');
    }
    Some(text)
}

/// Decode exactly count septets from a little-endian bit stream, starting
/// at any bit offset, including a complete SMS user data header and fill.
/// An incomplete field or arithmetic overflow returns None.
pub fn unpack(data: &[u8], count: usize, skip_bits: usize) -> Option<String> {
    let end = skip_bits.checked_add(count.checked_mul(7)?)?;
    if end.div_ceil(8) > data.len() {
        return None;
    }
    decode((0..count).map(|i| {
        let start = skip_bits + i * 7;
        let byte = start / 8;
        let shift = start % 8;
        let mut code = data[byte] >> shift;
        if shift > 1 {
            code |= data[byte + 1] << (8 - shift);
        }
        code & 0x7f
    }))
}

/// Python-compatible UTF-16BE decoding with replacement. An unfinished
/// high surrogate and one odd trailing byte form a single decoding error.
pub fn unicode(data: &[u8]) -> String {
    let (pairs, tail) = data.as_chunks::<2>();
    let units = pairs.iter().copied().map(u16::from_be_bytes);
    let mut text = String::with_capacity(data.len());
    text.extend(char::decode_utf16(units).map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER)));
    if !tail.is_empty() && !matches!(pairs.last(), Some([0xd8..=0xdb, _])) {
        text.push(char::REPLACEMENT_CHARACTER);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn default_and_extension() {
        let alphabet = concat!(
            "@£$¥èéùìòÇ\nØø\rÅåΔ_ΦΓΛΩΠΨΣΘΞ\x1bÆæßÉ",
            " !\"#¤%&'()*+,-./0123456789:;<=>?¡",
            "ABCDEFGHIJKLMNOPQRSTUVWXYZÄÖÑÜ§¿abcdefghijklmnopqrstuvwxyzäöñüà",
        );
        for (i, c) in alphabet.chars().enumerate() {
            assert_eq!(decode([i as u8]), Some(c.to_string()));
        }
        let codes = [10, 20, 40, 41, 47, 60, 61, 62, 64, 101, 0]
            .into_iter()
            .flat_map(|x| [27, x]);
        assert_eq!(decode(codes).as_deref(), Some("\x0c^{}\\[~]|€?"));
        assert_eq!(decode([27, 255]), None);
    }

    #[test]
    fn arbitrary_offsets_and_bounds() {
        let input = [b'A', 27, 101, b'B'];
        for skip in 0..=96 {
            let mut packed = [0; 16];
            for (i, &code) in input.iter().enumerate() {
                for bit in 0..7 {
                    let pos = skip + i * 7 + bit;
                    packed[pos / 8] |= ((code >> bit) & 1) << (pos % 8);
                }
            }
            assert_eq!(unpack(&packed, 4, skip).as_deref(), Some("A€B"));
        }
        assert_eq!(unpack(&[], 0, 0).as_deref(), Some(""));
        assert_eq!(unpack(&[], 0, 1), None);
        assert_eq!(unpack(&[0], 1, 2), None);
        assert_eq!(unpack(&[0], usize::MAX, 0), None);
        assert_eq!(unpack(&[0], 1, usize::MAX), None);
    }

    #[test]
    fn surrogate_errors() {
        assert_eq!(unicode(&[0xd8, 0, 1]), "�");
        assert_eq!(unicode(&[0xdc, 0, 1]), "��");
        assert_eq!(unicode(&[0, 65, 0xd8, 0x3d, 0xde, 0x00, 1]), "A😀�");
        assert_eq!(unicode(&[0xd8, 0, 0, 65]), "�A");
    }
}
