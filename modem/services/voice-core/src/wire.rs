//! Bounded input validation. Subscriber content is deliberately not Debug.
use a22x_telephony::{backend::Direction, Error};

fn digits(bytes: &[u8]) -> bool {
    !bytes.is_empty()
        && bytes
            .iter()
            .all(|b| b.is_ascii_digit() || matches!(b, b'*' | b'#'))
}

/// Validate before unpacking a dictionary. Use None for a non-string variant.
/// Check duplicates while the original key order is still available.
pub fn destination(fields: &[(&str, Option<&str>)]) -> Result<String, Error> {
    let mut raw = None;
    for (i, &(key, value)) in fields.iter().enumerate() {
        if fields[..i].iter().any(|&(other, _)| key == other) {
            return Err(Error::InvalidArgs);
        }
        if key == "number" {
            raw = Some(value.ok_or(Error::InvalidArgs)?);
        }
    }
    if fields.iter().any(|&(key, _)| key != "number") {
        return Err(Error::Unsupported);
    }
    normalize(raw.ok_or(Error::InvalidArgs)?)
}

/// Accept only common visual separators. No extension, dial suffix or Unicode
/// substitution can be made into part of a different destination.
pub fn normalize(raw: &str) -> Result<String, Error> {
    if !(1..=128).contains(&raw.len()) {
        return Err(Error::InvalidArgs);
    }
    let mut result = String::with_capacity(raw.len().min(81));
    for byte in raw.bytes() {
        match byte {
            b' ' | b'.' | b'(' | b')' | b'-' => continue,
            b'+' if result.is_empty() => (),
            b'0'..=b'9' | b'*' | b'#' => (),
            _ => return Err(Error::InvalidArgs),
        }
        if result.len() >= 80 + usize::from(result.starts_with('+')) {
            return Err(Error::InvalidArgs);
        }
        result.push(char::from(byte));
    }
    if result.is_empty() || result == "+" {
        return Err(Error::InvalidArgs);
    }
    Ok(result)
}

/// Classification for the owner's registration policy, never a fallback
/// authorization. Always use the current binding, even for these numbers.
///
/// The two lists of the stock phone: 112 and 911 always, the others only
/// without a card, when no operator can give them another meaning. 110 is
/// the police in Germany and stays with 112. Numbers which the network
/// (0x0216) or the card (EF_ECC) names are not read yet and belong here.
pub fn emergency(normalized: &str, card: bool) -> bool {
    matches!(normalized, "112" | "911" | "110")
        || !card && matches!(normalized, "999" | "000" | "08" | "118" | "119")
}

/// Borrow the valid digits in a CALL_LIST row. TON can add a leading plus.
/// An invalid or withheld caller ID is represented by the empty string.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Number<'a> {
    body: &'a str,
    plus: bool,
}

impl<'a> Number<'a> {
    fn decode(mut raw: &'a [u8], ton: u8) -> Self {
        while let Some(rest) = raw.strip_suffix(&[0]) {
            raw = rest;
        }
        let bytes = raw.strip_prefix(b"+").unwrap_or(raw);
        if !digits(bytes) {
            return Self::default();
        }
        Self {
            body: std::str::from_utf8(bytes).unwrap_or_default(),
            plus: ton == 0x10 || raw.starts_with(b"+"),
        }
    }

    pub fn is_empty(self) -> bool {
        self.body.is_empty()
    }

    pub fn matches(self, other: &str) -> bool {
        if self.plus {
            other.strip_prefix('+') == Some(self.body)
        } else {
            other == self.body
        }
    }

    pub fn into_string(self) -> String {
        let mut result = String::with_capacity(self.body.len() + usize::from(self.plus));
        if self.plus {
            result.push('+');
        }
        result.push_str(self.body);
        result
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Row<'a> {
    pub ident: u8,
    pub direction: Direction,
    /// Modem state code 1..=7. This is not the MM state value.
    pub state: u8,
    pub number: Number<'a>,
}

pub struct Rows<'a> {
    rows: [Row<'a>; 2],
    len: usize,
}

impl<'a> Rows<'a> {
    pub fn entries(&self) -> &[Row<'a>] {
        &self.rows[..self.len]
    }
}

/// Parse 0206/2 atomically. The stock library reads 1 as MO and every other
/// value as MT, and this modem reports an incoming call as 2. Reject duplicate
/// identities, directions above 2, conferences and truncated or trailing data.
pub fn parse_list(data: &[u8]) -> Result<Rows<'_>, Error> {
    let (&count, mut rest) = data.split_first().ok_or(Error::Protocol)?;
    if count > 2 {
        return Err(Error::Protocol);
    }
    let mut rows = [Row {
        ident: 0,
        direction: Direction::Incoming,
        state: 0,
        number: Number::default(),
    }; 2];
    let len = usize::from(count);
    for i in 0..len {
        let (header, tail) = rest.split_at_checked(8).ok_or(Error::Protocol)?;
        let (ident, raw_dir, state, conference, size, ton) = (
            header[2], header[3], header[4], header[5], header[6], header[7],
        );
        if ident == 0xff
            || conference != 0
            || !(1..=7).contains(&state)
            || rows[..i].iter().any(|r| r.ident == ident)
        {
            return Err(Error::Protocol);
        }
        let direction = match raw_dir {
            0 | 2 => Direction::Incoming,
            1 => Direction::Outgoing,
            _ => return Err(Error::Protocol),
        };
        let (raw, tail) = tail
            .split_at_checked(usize::from(size))
            .ok_or(Error::Protocol)?;
        rows[i] = Row {
            ident,
            direction,
            state,
            number: Number::decode(raw, ton),
        };
        rest = tail;
    }
    if !rest.is_empty() {
        return Err(Error::Protocol);
    }
    Ok(Rows { rows, len })
}

/// Complete decoded CALLS/CALLS1 row with its source sequence.
#[derive(Clone, Copy)]
pub struct Frame<'a> {
    pub sequence: u64,
    pub command: u16,
    pub kind: u8,
    pub data: &'a [u8],
}

impl<'a> Frame<'a> {
    pub fn new(sequence: u64, bytes: &'a [u8]) -> Result<Self, Error> {
        let (head, data) = bytes.split_at_checked(3).ok_or(Error::Protocol)?;
        Ok(Self {
            sequence,
            command: u16::from_be_bytes([head[0], head[1]]),
            kind: head[2],
            data,
        })
    }

    /// The caller can still route unconsumed events to other services.
    pub fn signal(self) -> Result<Signal<'a>, Error> {
        let d = self.data;
        match (self.command, self.kind) {
            (0x0202, _) => Ok(Signal::Incoming),
            (0x0206, 2) => parse_list(d).map(Signal::List),
            (0x0205, _) if d.len() >= 4 => Ok(Signal::Status {
                ident: d[2],
                code: d[3],
            }),
            (0x0200..=0x02ff, 3) if !matches!(self.command, 0x0206 | 0x0216) => Ok(Signal::Refresh),
            (0x8001, _) if d.len() >= 5 => {
                let code = u16::from_le_bytes([d[3], d[4]]);
                Ok(match &d[..3] {
                    [2, 1, _] => Signal::Dial(code),
                    [0x0c, 7, 3] => Signal::Manage(code),
                    [2, 8, _] => Signal::Tone(code),
                    _ => Signal::Other,
                })
            }
            (0x0205 | 0x8001, _) => Err(Error::Protocol),
            _ => Ok(Signal::Other),
        }
    }
}

pub enum Signal<'a> {
    Incoming,
    List(Rows<'a>),
    Status { ident: u8, code: u8 },
    Refresh,
    Dial(u16),
    Manage(u16),
    Tone(u16),
    Other,
}
