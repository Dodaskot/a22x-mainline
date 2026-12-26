//! D18 SMS-DELIVER. No transport, retries or implicit receipt confirmation.
use crate::Error;
use a22x_gsm_codec::{unicode, unpack};
use std::fmt::Write as _;

const MAX_FRAME: usize = 6 + u8::MAX as usize;

/// TS 23.038 section 4 and TS 23.040 section 9.2.3.24.2.
/// A clear indication is Count(0), 255 means "at least 255". The absence
/// of an indication is distinct from a positive indication with no count.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Voicemail {
    Waiting,
    Count(u8),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Indication {
    pub voicemail: Voicemail,
    pub store: bool,
}

#[derive(Default)]
struct Notifications {
    voice: Option<u8>,
    store: bool,
    unsupported: bool,
}

impl Notifications {
    fn special(&mut self, data: &[u8]) {
        // Only the default subscriber profile, ordinary voice. Do not
        // guess how to merge repeated indications, video or fax.
        match data {
            [kind, count] if kind & 0x7f == 0 && self.voice.is_none() => {
                self.store = kind & 0x80 != 0;
                self.voice = Some(*count);
            }
            _ => self.unsupported = true,
        }
    }

    fn indication(
        self,
        message: &Decoded,
        udl: usize,
        n: usize,
        head: usize,
    ) -> Option<Indication> {
        let dcs = message.dcs;
        if self.unsupported
            || message.pid != 0
            || !message.ports.is_empty()
            || message.group.is_some()
            || message.binary.is_some()
        {
            return None;
        }
        // Only a complete, ordinary text SMS can carry this projection.
        // The text decoder keeps its independent historical behavior.
        let exact = match dcs {
            0 | 0xc0 | 0xc8 | 0xd0 | 0xd8 => udl <= 160 && (udl * 7).div_ceil(8) == n,
            8 | 0xe0 | 0xe8 => udl <= 140 && udl == n && (udl - head).is_multiple_of(2),
            _ => false,
        };
        if !exact {
            return None;
        }
        let voicemail = match (self.voice, dcs) {
            (Some(count), _) => Voicemail::Count(count),
            (None, 0xc0 | 0xd0 | 0xe0) => Voicemail::Count(0),
            (None, 0xc8 | 0xd8 | 0xe8) => Voicemail::Waiting,
            _ => return None,
        };
        Some(Indication {
            voicemail,
            store: self.store || matches!(dcs, 0xd0 | 0xd8 | 0xe0 | 0xe8),
        })
    }
}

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
    pub indication: Option<Indication>,
    pub ports: Vec<(u8, Vec<u8>)>,
    /// Preserve octets so two equally long binary records do not collapse
    /// solely because the SMS text uses the same byte-count placeholder.
    pub binary: Option<Box<[u8]>>,
}

pub(crate) fn number(address: &[u8], toa: u8, digits: usize) -> Result<String, Error> {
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
pub(crate) fn timestamp(time: &[u8]) -> String {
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

fn header(
    mut ies: &[u8],
    message: &mut Decoded,
    notifications: &mut Notifications,
) -> Result<(), Error> {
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
            (1, data) => {
                notifications.special(data);
                continue;
            }
            // Enhanced voicemail takes precedence. Do not project partial
            // state or treat an untrusted callback address as a dial target.
            (0x23, _) => {
                notifications.unsupported = true;
                continue;
            }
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
        indication: None,
        ports: Vec::new(),
        binary: None,
    };
    let mut head = 0;
    let mut notifications = Notifications::default();
    if flags & 0x40 != 0 {
        head = 1 + usize::from(*ud.first().ok_or(bad)?);
        header(
            ud.get(1..head).ok_or(bad)?,
            &mut message,
            &mut notifications,
        )?;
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
    message.indication = notifications.indication(&message, udl, ud.len(), head);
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
