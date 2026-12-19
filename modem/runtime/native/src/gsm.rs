//! GSM 03.38 default and extension alphabets used by the D18 codecs.
//! The escape code is only valid as part of an extension pair.
const ALPHABET: &str = concat!(
    "@£$¥èéùìòÇ\nØø\rÅåΔ_ΦΓΛΩΠΨΣΘΞ\x1bÆæßÉ",
    " !\"#¤%&'()*+,-./0123456789:;<=>?¡",
    "ABCDEFGHIJKLMNOPQRSTUVWXYZÄÖÑÜ§¿abcdefghijklmnopqrstuvwxyzäöñüà",
);

/// One GSM character, as a default septet or ESC followed by a second septet.
pub fn character(c: char) -> Option<(u8, Option<u8>)> {
    let extra = match c {
        '\x1b' => return None,
        '\x0c' => 0x0a,
        '^' => 0x14,
        '{' => 0x28,
        '}' => 0x29,
        '\\' => 0x2f,
        '[' => 0x3c,
        '~' => 0x3d,
        ']' => 0x3e,
        '|' => 0x40,
        '€' => 0x65,
        ' '..='#' | '%'..='?' | 'A'..='Z' | 'a'..='z' => return Some((c as u8, None)),
        _ => {
            return ALPHABET
                .chars()
                .position(|v| v == c)
                .map(|p| (p as u8, None))
        }
    };
    Some((0x1b, Some(extra)))
}

pub fn ussd_valid(text: &str) -> bool {
    if text.is_empty() || text.len() > 182 * 4 {
        return false;
    }
    let mut count = 0;
    for c in text.chars() {
        let Some((_, second)) = character(c) else {
            return false;
        };
        count += 1 + usize::from(second.is_some());
        if count > 182 {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn alphabet() {
        assert_eq!(ALPHABET.chars().count(), 128);
        for (i, c) in ALPHABET.chars().enumerate() {
            if i == 0x1b {
                assert_eq!(character(c), None);
            } else {
                assert_eq!(character(c), Some((i as u8, None)));
            }
        }
        assert_eq!(character('€'), Some((27, Some(0x65))));
        assert_eq!(character('['), Some((27, Some(0x3c))));
    }
    #[test]
    fn ussd_limit_is_septets() {
        assert!(ussd_valid(&"€".repeat(91)));
        assert!(!ussd_valid(&"€".repeat(92)));
        assert!(ussd_valid(&"a".repeat(182)));
        assert!(!ussd_valid(&"a".repeat(183)));
        assert!(!ussd_valid("ї"));
        assert!(!ussd_valid(""));
    }
}
