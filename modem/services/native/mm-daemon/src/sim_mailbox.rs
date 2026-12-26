// SPDX-License-Identifier: GPL-2.0-or-later
//! The voicemail access number which the card itself names (TS 31.102
//! EF_MBI and EF_MBDN), and the card's identity for a number kept by the
//! user. Read after the phone book, never written. An answer "no such file"
//! means that the card has no number; no answer means that nobody knows.
use crate::sim_files::{
    answer, number, records, success, usim_aid, Request, EF_DIR, GSM, MAX_DIR_RECORDS, MF,
    READ_BINARY, USIM,
};

const EF_ICCID: u16 = 0x2fe2;
const EF_MBI: u16 = 0x6fc9;
const EF_MBDN: u16 = 0x6fc7;
/// File or application not found, in the USIM and in the 2G form.
const NOT_FOUND: [u16; 3] = [0x6a82, 0x6a83, 0x9404];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum CardNumber {
    /// The card did not say, or said something unusable.
    #[default]
    Unknown,
    None,
    Number(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    DirInfo,
    Dir { size: u8, next: u16, count: u16 },
    Iccid,
    MbiInfo,
    Mbi { size: u8 },
    MbdnInfo { record: u8 },
    Mbdn { record: u8, size: u8 },
    Done,
}

pub struct Reader {
    step: Step,
    aid: Option<Vec<u8>>,
    iccid: Option<[u8; 10]>,
    number: CardNumber,
}

impl Default for Reader {
    fn default() -> Self {
        Self {
            step: Step::DirInfo,
            aid: None,
            iccid: None,
            number: CardNumber::Unknown,
        }
    }
}

/// Ten bytes of packed digits which start with the telecom prefix 89.
fn iccid(data: &[u8]) -> Option<[u8; 10]> {
    let raw: [u8; 10] = data.get(..10)?.try_into().ok()?;
    let mut digits = raw.iter().flat_map(|b| [b & 15, b >> 4]);
    let count = digits.by_ref().take_while(|d| *d <= 9).count();
    (raw[0] == 0x98 && count >= 18 && digits.all(|d| d == 15)).then_some(raw)
}

/// A number that a line can call: 3 to 15 digits with an optional plus.
/// No service codes, no pauses with a passcode, no number which is an
/// emergency number of this line, with its card or without one.
pub fn callable(number: &str, card: bool) -> bool {
    let digits = number.strip_prefix('+').unwrap_or(number);
    (3..=15).contains(&digits.len())
        && digits.bytes().all(|b| b.is_ascii_digit())
        && !(number.starts_with('+') && digits.starts_with('0'))
        && !a22x_voice_service::cs::wire::emergency(digits, card)
}

impl Reader {
    pub fn done(&self) -> bool {
        self.step == Step::Done
    }

    /// The one read which tells which card this is, before everything else.
    pub fn serial_request() -> Request {
        Request {
            command: READ_BINARY,
            file: EF_ICCID,
            path: MF,
            p1: 0,
            p2: 0,
            p3: 10,
        }
    }

    pub fn serial_answer(reply: &[u8]) -> Option<[u8; 10]> {
        let (_, data) = answer(reply).filter(|(status, _)| success(*status))?;
        iccid(data)
    }

    /// The serial number of the card, only to know the same card again.
    #[cfg_attr(feature = "guest", allow(dead_code))]
    pub fn serial(&self) -> Option<&[u8; 10]> {
        self.iccid.as_ref()
    }

    pub fn into_parts(self) -> (Option<[u8; 10]>, CardNumber) {
        (self.iccid, self.number)
    }

    /// The next read, or None when the card has been read.
    pub fn request(&self) -> Option<(Request, Option<&[u8]>)> {
        let aid = self.aid.as_deref();
        let home = if aid.is_some() { USIM } else { GSM };
        let request = match self.step {
            Step::Done => return None,
            Step::DirInfo => Request::info(EF_DIR, MF),
            Step::Dir { size, next, .. } => Request::record(EF_DIR, MF, next, size),
            Step::Iccid => Self::serial_request(),
            Step::MbiInfo => Request::info(EF_MBI, home),
            Step::Mbi { size } => Request::record(EF_MBI, home, 1, size),
            Step::MbdnInfo { .. } => Request::info(EF_MBDN, home),
            Step::Mbdn { record, size } => Request::record(EF_MBDN, home, u16::from(record), size),
        };
        // Files of the master file are read before any application.
        let aid = aid.filter(|_| request.path != MF);
        Some((request, aid))
    }

    /// The modem's answer to the last request. None: it gave none.
    pub fn answer(&mut self, reply: Option<&[u8]>) {
        let reply = reply.and_then(answer);
        let data = reply
            .filter(|(status, _)| success(*status))
            .map(|(_, data)| data);
        let absent = reply.is_some_and(|(status, _)| NOT_FOUND.contains(&status));
        self.step = match self.step {
            Step::Done => Step::Done,
            Step::DirInfo => match data.and_then(records) {
                Some((size, count)) if count > 0 => Step::Dir {
                    size,
                    next: 1,
                    count: count.min(u16::from(MAX_DIR_RECORDS)),
                },
                _ => Step::Iccid,
            },
            Step::Dir { size, next, count } => {
                self.aid = data.and_then(usim_aid);
                if self.aid.is_none() && data.is_some() && next < count {
                    Step::Dir {
                        size,
                        next: next + 1,
                        count,
                    }
                } else {
                    Step::Iccid
                }
            }
            Step::Iccid => {
                self.iccid = data.and_then(iccid);
                Step::MbiInfo
            }
            Step::MbiInfo => match data.and_then(records) {
                Some((size, count)) if count > 0 => Step::Mbi { size },
                _ => self.end(absent),
            },
            // The first byte names the voicemail record; zero means none.
            Step::Mbi { .. } => match data.and_then(|d| d.first()) {
                Some(0) => self.end(true),
                Some(&record) => Step::MbdnInfo { record },
                None => self.end(absent),
            },
            Step::MbdnInfo { record } => match data.and_then(records) {
                Some((size, count)) if size >= 14 && u16::from(record) <= count => {
                    Step::Mbdn { record, size }
                }
                _ => self.end(absent),
            },
            Step::Mbdn { .. } => {
                self.number = match data {
                    Some(record) => mailbox(record),
                    None if absent => CardNumber::None,
                    None => CardNumber::Unknown,
                };
                Step::Done
            }
        };
    }

    fn end(&mut self, none: bool) -> Step {
        if none {
            self.number = CardNumber::None;
        }
        Step::Done
    }
}

/// One MBDN record: a name, then 14 bytes of number, like a contact.
fn mailbox(record: &[u8]) -> CardNumber {
    let Some(split) = record.len().checked_sub(14) else {
        return CardNumber::Unknown;
    };
    let field = &record[split..split + 12];
    if matches!(field[0], 0 | 0xff) {
        return CardNumber::None;
    }
    let number = number(field);
    // The record comes from the card itself.
    if callable(&number, true) {
        CardNumber::Number(number)
    } else {
        CardNumber::Unknown
    }
}

#[cfg(test)]
#[path = "sim_mailbox_tests.rs"]
mod tests;
