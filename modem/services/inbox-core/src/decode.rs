//! D18 SMS-DELIVER. No transport, retries or implicit receipt confirmation.
use crate::Error;
use a22x_gsm_codec::{unicode, unpack};
use std::fmt::Write as _;

const MAX_FRAME: usize = 6 + u8::MAX as usize;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Group {
    /// Bit 16 distinguishes a 16-bit reference from the same 8-bit value.
    pub reference: u32,
    pub total: u8,
    pub index: u8,
}

/// Deliberately no Debug. The decoded fields may contain private content.
#[derive(PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Decoded {
    pub sender: String,
    pub timestamp: String,
    pub text: String,
    pub group: Option<Group>,
    pub pid: u8,
    pub dcs: u8,
    pub ports: Vec<(u8, Vec<u8>)>,
    /// Preserve octets so two equally long binary records do not collapse
    /// solely because the SMS text uses the same byte-count placeholder.
    pub binary: Option<Box<[u8]>>,
}

fn number(address: &[u8], toa: u8, digits: usize) -> Result<String, Error> {
    if toa & 0x70 == 0x50 {
        return unpack(address, digits * 4 / 7, 0).ok_or(Error::Protocol);
    }
    let mut sender = String::with_capacity(digits + 1);
    if toa & 0x70 == 0x10 {
        sender.push('+');
    }
    for i in 0..digits {
        let nibble = address[i / 2] >> ((i % 2) * 4);
        sender.push(b"0123456789abcdef"[usize::from(nibble & 15)] as char);
    }
    Ok(sender)
}

// Preserve the service centre offset, including UTC and quarter hours.
fn timestamp(time: &[u8]) -> String {
    let quarter = time[6];
    let minutes = (u16::from(quarter & 7) * 10 + u16::from(quarter >> 4)) * 15;
    let sign = if quarter & 8 == 0 || minutes == 0 {
        '+'
    } else {
        '-'
    };
    let mut stamp = String::with_capacity(25);
    stamp.push_str("20");
    for (&byte, sep) in time.iter().zip(['-', '-', 'T', ':', ':', sign]) {
        write!(stamp, "{:02x}{sep}", byte.rotate_left(4)).expect("write to string");
    }
    write!(stamp, "{:02}:{:02}", minutes / 60, minutes % 60).expect("write to string");
    stamp
}

fn header(mut ies: &[u8], message: &mut Decoded) -> Result<(), Error> {
    while !ies.is_empty() {
        let [kind, size, rest @ ..] = ies else {
            return Err(Error::Protocol);
        };
        let (value, tail) = rest
            .split_at_checked(*size as usize)
            .ok_or(Error::Protocol)?;
        ies = tail;
        let (reference, total, index) = match (*kind, value) {
            (0, &[r, n, k]) => (u32::from(r), n, k),
            (8, &[a, b, n, k]) => (0x10000 | u32::from(u16::from_be_bytes([a, b])), n, k),
            (0 | 8, _) => return Err(Error::Protocol),
            (4 | 5, _) => {
                message.ports.push((*kind, value.to_vec()));
                continue;
            }
            _ => continue,
        };
        if index == 0 || index > total || message.group.is_some() {
            return Err(Error::Protocol);
        }
        message.group = Some(Group {
            reference,
            total,
            index,
        });
    }
    Ok(())
}

/// Parse one complete D18 frame. Non-DELIVER TPDUs belong to another handler
/// and return Ok(None). Truncation never creates a message with invented text.
pub fn decode(frame: &[u8]) -> Result<Option<Decoded>, Error> {
    let bad = Error::Protocol;
    if !(8..=MAX_FRAME).contains(&frame.len())
        || frame[0] != 2
        || frame.len() != 6 + frame[5] as usize
    {
        return Err(bad);
    }
    let p = frame.get(7 + frame[6] as usize..).ok_or(bad)?;
    let &[flags, length, ..] = p else {
        return Err(bad);
    };
    if flags & 3 != 0 {
        return Ok(None);
    }
    let digits = length as usize;
    let i = 3 + digits.div_ceil(2);
    let ud = p.get(i + 10..).ok_or(bad)?;
    let dcs = p[i + 1];
    let udl = p[i + 9] as usize;
    let mut message = Decoded {
        sender: number(&p[3..i], p[2], digits)?,
        timestamp: timestamp(&p[i + 2..i + 9]),
        text: String::new(),
        group: None,
        pid: p[i],
        dcs,
        ports: Vec::new(),
        binary: None,
    };
    let mut head = 0;
    if flags & 0x40 != 0 {
        head = 1 + usize::from(*ud.first().ok_or(bad)?);
        header(ud.get(1..head).ok_or(bad)?, &mut message)?;
    }
    message.text = if dcs & 0xec == 8 || dcs & 0xf0 == 0xe0 {
        unicode(ud.get(head..udl).ok_or(bad)?)
    } else if dcs & 0xec == 4 || dcs & 0xf4 == 0xf4 {
        let bytes = ud.get(head..udl).ok_or(bad)?;
        let count = bytes.len();
        message.binary = Some(bytes.into());
        format!("[{count} bytes of binary data]")
    } else {
        let skip = (head * 8).div_ceil(7);
        unpack(ud, udl.checked_sub(skip).ok_or(bad)?, skip * 7).ok_or(bad)?
    };
    Ok(Some(message))
}

/// Accept the native store's newline-terminated hexadecimal record and
/// historical byte-separated hex. Reject odd nibbles and oversized records.
pub fn decode_hex(input: &[u8]) -> Result<Option<Decoded>, Error> {
    if input.len() > MAX_FRAME * 4 {
        return Err(Error::Protocol);
    }
    let mut buf = [0; MAX_FRAME];
    let mut n = 0;
    let mut high = None;
    for &byte in input {
        let v = match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            b'A'..=b'F' => byte - b'A' + 10,
            _ if high.is_none() && byte.is_ascii_whitespace() => continue,
            _ => return Err(Error::Protocol),
        };
        if let Some(h) = high.take() {
            *buf.get_mut(n).ok_or(Error::Protocol)? = h | v;
            n += 1;
        } else {
            high = Some(v << 4);
        }
    }
    if high.is_some() {
        return Err(Error::Protocol);
    }
    decode(&buf[..n])
}
