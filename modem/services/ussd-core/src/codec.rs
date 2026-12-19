//! D18 USSD EXEC data and CBS coding groups. The common SMS encoder owns
//! the GSM alphabet in the forward direction. No padding beyond the
//! declared length is decoded.
use a22x_gsm_codec::{unicode, unpack};
use a22x_telephony::{gsm, Error};

pub const FRAME_LEN: usize = 185;
pub const MAX_SEPTETS: usize = 182;
pub type Frame = [u8; FRAME_LEN];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Initiate = 1,
    Respond = 2,
    Cancel = 3,
}

/// Encode just the IPC payload. No transport header or destination.
pub fn frame(kind: Kind, text: &str) -> Result<Frame, Error> {
    let mut out = [0; FRAME_LEN];
    out[0] = kind as u8;
    if kind == Kind::Cancel {
        return Ok(out);
    }
    if text.is_empty() || text.len() > MAX_SEPTETS * 4 {
        return Err(Error::InvalidArgs);
    }
    out[1] = 0x0f;
    let mut bits = 0;
    for c in text.chars() {
        let (first, extension) = gsm::character(c).ok_or(Error::InvalidArgs)?;
        for code in std::iter::once(first).chain(extension) {
            if bits == MAX_SEPTETS * 7 {
                return Err(Error::InvalidArgs);
            }
            let byte = 3 + bits / 8;
            let shift = bits % 8;
            out[byte] |= code << shift;
            if shift > 1 {
                out[byte + 1] = code >> (8 - shift);
            }
            bits += 7;
        }
    }
    out[2] = bits.div_ceil(8) as u8;
    Ok(out)
}

/// Decode only a declared USSD string (the on-wire length field is one byte).
/// Preserves NUL for codec parity. The MM state rejects it before publication.
pub fn text(dcs: u8, data: &[u8]) -> Result<String, Error> {
    if data.len() > u8::MAX as usize {
        return Err(Error::InvalidArgs);
    }
    if dcs == 0x11 {
        return Ok(unicode(data.get(2..).unwrap_or_default()));
    }
    let alphabet = match dcs >> 4 {
        4..=7 | 9 => (dcs >> 2) & 3,
        _ => 0,
    };
    Ok(match alphabet {
        1 => data.iter().copied().map(char::from).collect(),
        2 => unicode(data),
        _ => {
            let mut count = data.len() * 8 / 7;
            // Exactly seven spare bits correspond to a CR or zero
            // filling the last seven bits of the final byte.
            if data.len().is_multiple_of(7) && data.last().is_some_and(|b| matches!(b >> 1, 0 | 13))
            {
                count -= 1;
            }
            unpack(data, count, 0).ok_or(Error::Protocol)?
        }
    })
}
