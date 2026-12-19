//! Compatibility surface for the pure D18 SMS helpers. Production SMS
//! submission and reception stay in their respective native owners.
#![forbid(unsafe_code)]
pub use a22x_gsm_codec::decode as gsm;
pub use a22x_inbox_core::{decode, Decoded, Group};
use a22x_telephony::gsm::character;
pub use a22x_telephony::{
    backend::SmsOptions,
    sms_submit::{encode, relative_validity, Submission},
    Error,
};

/// Raw unpacking for D18's two little-endian widths. The low-level septet
/// helper zero-extends its input, unlike strict inbound frame validation.
fn read<const WIDTH: usize>(data: &[u8], bit: usize) -> u8 {
    let i = bit / 8;
    let Some(&lo) = data.get(i) else { return 0 };
    let hi = data.get(i + 1).copied().unwrap_or_default();
    (u16::from_le_bytes([lo, hi]) >> (bit % 8)) as u8 & ((1 << WIDTH) - 1)
}

pub fn septets(data: &[u8], count: usize, skip: usize) -> impl ExactSizeIterator<Item = u8> + '_ {
    (0..count).map(move |i| read::<7>(data, skip.saturating_add(i.saturating_mul(7))))
}

/// Convert a whole string using the existing native alphabet. Unlike
/// SMS-SUBMIT, this helper can return an empty sequence.
pub fn to7(text: &str) -> Option<Vec<u8>> {
    let mut codes = Vec::with_capacity(text.len());
    for c in text.chars() {
        let (first, extension) = character(c)?;
        codes.push(first);
        codes.extend(extension);
    }
    Some(codes)
}

pub fn number(digits: u8, toa: u8, data: &[u8]) -> Result<String, Error> {
    let n = usize::from(digits);
    if toa & 0x70 == 0x50 {
        return gsm(septets(data, n * 4 / 7, 0)).ok_or(Error::InvalidArgs);
    }
    let mut address = String::with_capacity(n + 1);
    if toa & 0x70 == 0x10 {
        address.push('+');
    }
    for i in 0..n.min(data.len().saturating_mul(2)) {
        address.push(b"0123456789abcdef"[usize::from(read::<4>(data, i * 4))] as char);
    }
    Ok(address)
}

// This raw adapter accepts arbitrary septets, including standalone escape
// codes and nonstandard fill widths. It makes no DCS or chunking decisions.
pub fn pack7(codes: &[u8], fill: u8) -> Result<Vec<u8>, Error> {
    let bits = codes
        .len()
        .checked_mul(7)
        .and_then(|n| n.checked_add(usize::from(fill)))
        .ok_or(Error::TooMany)?;
    let mut packed = vec![0; bits.div_ceil(8)];
    for (i, &code) in codes.iter().enumerate() {
        if code > 127 {
            return Err(Error::InvalidArgs);
        }
        let bit = usize::from(fill) + 7 * i;
        let [lo, hi] = (u16::from(code) << (bit % 8)).to_le_bytes();
        packed[bit / 8] |= lo;
        if hi != 0 {
            packed[bit / 8 + 1] |= hi;
        }
    }
    Ok(packed)
}

/// D18's raw BCD utility accepts hexadecimal nibbles. Destination validation
/// stays inside the production encoder, which accepts decimal numbers only.
pub fn bcd(input: &str) -> Result<Vec<u8>, Error> {
    let digits = input.trim_start_matches('+').as_bytes();
    digits
        .chunks(2)
        .map(|pair| {
            // Match int(swapped_pair, 16) for ASCII pairs, including signed
            // zero. The raw utility must never stand in for address validation.
            let swapped = [pair.get(1).copied().unwrap_or(b'f'), pair[0]];
            let hex = std::str::from_utf8(&swapped).map_err(|_| Error::InvalidArgs)?;
            i16::from_str_radix(hex.trim(), 16)
                .ok()
                .and_then(|v| u8::try_from(v).ok())
                .ok_or(Error::InvalidArgs)
        })
        .collect()
}
