// SPDX-License-Identifier: GPL-2.0-or-later
//! Files of the SIM, read through the modem as the stock RIL does it (IPC
//! SEC RSIM ACCESS). The home network, the group identifiers, the service
//! provider name and the phone book are read, all once per card. Their
//! contents are subscriber data: nothing here writes them to a log, and the
//! D-Bus answer is their only way out.
use a22x_n084_io::SIM_READ;

pub const READ_BINARY: u8 = 0xb0;
pub const READ_RECORD: u8 = 0xb2;
pub const GET_RESPONSE: u8 = 0xc0;

pub(crate) const MF: &[u16] = &[0x3f00];
const TELECOM: &[u16] = &[0x3f00, 0x7f10];
const TELECOM_BOOK: &[u16] = &[0x3f00, 0x7f10, 0x5f3a];
pub(crate) const GSM: &[u16] = &[0x3f00, 0x7f20];
pub(crate) const USIM: &[u16] = &[0x3f00, 0x7fff];
const USIM_BOOK: &[u16] = &[0x3f00, 0x7fff, 0x5f3a];
pub(crate) const EF_DIR: u16 = 0x2f00;
const EF_SPN: u16 = 0x6f46;
/// EF_GID1 and EF_GID2 (TS 31.102 4.2.10 and 4.2.11).
const EF_GID: [u16; 2] = [0x6f3e, 0x6f3f];
/// No operator is told apart by more bytes than this.
const MAX_GROUP: u8 = 20;
const USUAL_GROUP: u8 = 8;
const EF_IMSI: u16 = 0x6f07;
const EF_AD: u16 = 0x6fad;
const EF_ADN: u16 = 0x6f3a;
const EF_PBR: u16 = 0x4f30;
/// EF_MSISDN: the number of this SIM, if its operator has written it.
const EF_MSISDN: u16 = 0x6f40;
/// More numbers of its own than any card has.
const MAX_OWN: u16 = 4;
/// EF_ECC (TS 31.102 4.2.21; on a 2G SIM TS 51.011 10.3.27).
const EF_ECC: u16 = 0x6fb7;
const MAX_ECC_RECORDS: u16 = 16;
/// The file of a 2G SIM: numbers of three bytes, one after the other.
const MAX_ECC_BYTES: u8 = 48;
/// Android asks for this many bytes of a GET RESPONSE.
const INFO_BYTES: u8 = 15;
/// A phone book of a SIM has at most 254 records per file.
const MAX_RECORDS: u16 = 254;
pub(crate) const MAX_DIR_RECORDS: u8 = 8;
/// The USIM application: RID of 3GPP and the USIM application code.
const USIM_AID: [u8; 7] = [0xa0, 0x00, 0x00, 0x00, 0x87, 0x10, 0x02];

/// One read. `path` names the directories from the master file down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    pub command: u8,
    pub file: u16,
    pub path: &'static [u16],
    pub p1: u8,
    pub p2: u8,
    pub p3: u8,
}

impl Request {
    pub(crate) fn info(file: u16, path: &'static [u16]) -> Self {
        Self {
            command: GET_RESPONSE,
            file,
            path,
            p1: 0,
            p2: 0,
            p3: INFO_BYTES,
        }
    }

    pub(crate) fn record(file: u16, path: &'static [u16], number: u16, size: u8) -> Self {
        Self {
            command: READ_RECORD,
            file,
            path,
            p1: number as u8,
            // Absolute record number.
            p2: 4,
            p3: size,
        }
    }

    /// The body of the modem command, with the AID of the USIM once known.
    pub fn frame(&self, aid: Option<&[u8]>) -> [u8; SIM_READ] {
        let mut body = [0; SIM_READ];
        body[0] = self.command;
        if let Some(aid) = aid.filter(|a| a.len() <= 16) {
            body[2] = aid.len() as u8;
            body[3..3 + aid.len()].copy_from_slice(aid);
        }
        body[19..21].copy_from_slice(&self.file.to_le_bytes());
        body[21] = self.path.len().min(6) as u8;
        for (i, id) in self.path.iter().take(6).enumerate() {
            body[22 + 2 * i..24 + 2 * i].copy_from_slice(&id.to_le_bytes());
        }
        body[34..37].copy_from_slice(&[self.p1, self.p2, self.p3]);
        body
    }
}

/// The modem's answer: SW1, SW2, length, data. None if malformed.
pub fn answer(reply: &[u8]) -> Option<(u16, &[u8])> {
    let [sw1, sw2, size, rest @ ..] = reply else {
        return None;
    };
    let data = rest.get(..usize::from(*size))?;
    Some((u16::from_be_bytes([*sw1, *sw2]), data))
}

pub(crate) fn success(status: u16) -> bool {
    // 91xx and 92xx are a success with a note from the card.
    status == 0x9000 || status >> 8 == 0x91 || status >> 8 == 0x92
}

/// What a GET RESPONSE says about a record file: record size and count.
/// Both the USIM FCP template and the 2G layout which the RIL may give.
pub fn records(info: &[u8]) -> Option<(u8, u16)> {
    if info.first() == Some(&0x62) {
        let mut rest = info.get(2..)?;
        while let [tag, len, tail @ ..] = rest {
            let value = tail.get(..usize::from(*len)).unwrap_or(tail);
            if *tag == 0x82 && value.len() >= 5 && matches!(value[0] & 7, 2 | 6) {
                let size = u16::from_be_bytes([value[2], value[3]]);
                return (1..=255)
                    .contains(&size)
                    .then(|| (size as u8, u16::from(value[4]).min(MAX_RECORDS)));
            }
            rest = tail.get(usize::from(*len)..)?;
        }
        return None;
    }
    let total = u16::from_be_bytes([*info.get(2)?, *info.get(3)?]);
    let (structure, size) = (*info.get(13)?, *info.get(14)?);
    (matches!(structure, 1 | 3) && size != 0)
        .then(|| (size, (total / u16::from(size)).min(MAX_RECORDS)))
}

/// The size of a transparent file from a GET RESPONSE, at most `limit`.
fn size(info: &[u8], limit: u8) -> Option<u8> {
    let bytes = if info.first() == Some(&0x62) {
        let (mut rest, mut transparent, mut bytes) = (info.get(2..)?, false, None);
        while let [tag, len, tail @ ..] = rest {
            let value = tail.get(..usize::from(*len)).unwrap_or(tail);
            match (*tag, value) {
                (0x82, [kind, ..]) => transparent = kind & 7 == 1,
                (0x80, [high, low]) => bytes = Some(u16::from_be_bytes([*high, *low])),
                _ => {}
            }
            rest = tail.get(usize::from(*len)..).unwrap_or(&[]);
        }
        bytes.filter(|_| transparent)?
    } else {
        // The 2G layout: type EF, then a transparent structure.
        (*info.get(6)? == 4 && *info.get(13)? == 0)
            .then_some(u16::from_be_bytes([*info.get(2)?, *info.get(3)?]))?
    };
    (bytes != 0).then_some(bytes.min(u16::from(limit)) as u8)
}

/// The USIM application in a record of EF_DIR.
pub(crate) fn usim_aid(record: &[u8]) -> Option<Vec<u8>> {
    let [0x61, len, rest @ ..] = record else {
        return None;
    };
    let mut rest = rest.get(..usize::from(*len))?;
    while let [tag, len, tail @ ..] = rest {
        let value = tail.get(..usize::from(*len))?;
        if *tag == 0x4f {
            return (value.len() <= 16 && value.starts_with(&USIM_AID)).then(|| value.to_vec());
        }
        rest = &tail[usize::from(*len)..];
    }
    None
}

fn gsm(code: u8) -> Option<String> {
    a22x_gsm_codec::decode([code])
}

/// An alpha identifier of the SIM (TS 31.102 annex A): GSM default
/// alphabet, or one of the three UCS2 forms 0x80, 0x81 and 0x82.
pub fn alpha(raw: &[u8]) -> String {
    let text = match raw {
        [0x80, rest @ ..] => {
            let end = rest
                .as_chunks::<2>()
                .0
                .iter()
                .position(|p| *p == [0xff, 0xff])
                .map_or(rest.len() & !1, |i| 2 * i);
            a22x_gsm_codec::unicode(&rest[..end])
        }
        [0x81, count, base, rest @ ..] => shifted(rest, usize::from(*count), u32::from(*base) << 7),
        [0x82, count, high, low, rest @ ..] => shifted(
            rest,
            usize::from(*count),
            u32::from(u16::from_be_bytes([*high, *low])),
        ),
        _ => {
            let end = raw.iter().position(|&b| b == 0xff).unwrap_or(raw.len());
            if raw[..end].iter().any(|&b| b > 0x7f) {
                return String::new();
            }
            a22x_gsm_codec::decode(raw[..end].iter().copied()).unwrap_or_default()
        }
    };
    text.chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_owned()
}

fn shifted(raw: &[u8], count: usize, base: u32) -> String {
    raw.iter()
        .take(count)
        .filter_map(|&c| {
            if c < 0x80 {
                gsm(c)
            } else {
                char::from_u32(base + u32::from(c & 0x7f)).map(String::from)
            }
        })
        .collect()
}

/// EF_SPN: display condition, then the name. An unused file is empty.
pub fn spn(data: &[u8]) -> String {
    data.get(1..).map(alpha).unwrap_or_default()
}

/// The first digits of an EF_IMSI (TS 31.102 4.2.2): length, then BCD digits
/// after a parity nibble. MCC and the next three digits have to be there;
/// the five after them, which tell some virtual operators apart, may be
/// missing (F). The rest of the IMSI is never copied out of the reply, and
/// these leave the reader only as the answer to a match.
fn imsi_digits(data: &[u8]) -> Option<[u8; 11]> {
    let [len, first, rest @ ..] = data else {
        return None;
    };
    if !(4..=8).contains(len) || rest.len() + 1 < usize::from(*len) {
        return None;
    }
    let mut out = [0xf; 11];
    let nibbles = std::iter::once(first >> 4).chain(
        rest[..usize::from(len - 1)]
            .iter()
            .flat_map(|b| [b & 15, b >> 4]),
    );
    for (slot, d) in out.iter_mut().zip(nibbles.take_while(|d| *d < 10)) {
        *slot = d;
    }
    (out[5] < 10).then_some(out)
}

/// The dialling number of an ADN record, with "+" for an international
/// number. Pauses and wild cards as Android shows them.
pub(crate) fn number(raw: &[u8]) -> String {
    let [len, ton, digits @ ..] = raw else {
        return String::new();
    };
    if *len < 2 || *len > 11 {
        return String::new();
    }
    let digits = digits.get(..usize::from(len - 1)).unwrap_or(digits);
    let mut out = String::new();
    if ton & 0x70 == 0x10 {
        out.push('+');
    }
    'bytes: for &b in digits {
        for nibble in [b & 15, b >> 4] {
            out.push(match nibble {
                0..=9 => char::from(b'0' + nibble),
                10 => '*',
                11 => '#',
                12 => ',',
                13 => 'N',
                14 => continue,
                _ => break 'bytes,
            });
        }
    }
    if out == "+" {
        out.clear();
    }
    out
}

/// One ADN record (TS 31.102 4.4.2.3): name, then 14 bytes of number.
pub fn contact(record: &[u8]) -> Option<(String, String)> {
    let split = record.len().checked_sub(14)?;
    let number = number(&record[split..split + 12]);
    (!number.is_empty()).then(|| (alpha(&record[..split]), number))
}

/// An emergency number: three bytes of BCD digits, the rest filled with F.
/// Anything else in them, or fewer than two digits, is no number.
fn ecc(raw: &[u8]) -> Option<String> {
    let digits = raw.get(..3)?.iter().flat_map(|b| [b & 15, b >> 4]);
    let mut digits = digits.collect::<Vec<_>>();
    let end = digits.iter().position(|d| *d == 15).unwrap_or(digits.len());
    let filled = digits.split_off(end);
    (end >= 2 && filled.iter().all(|d| *d == 15) && digits.iter().all(|d| *d < 10))
        .then(|| digits.iter().map(|d| char::from(b'0' + d)).collect())
}

/// The ADN file of a USIM phone book, from the first record of EF_PBR.
pub fn pbr_adn(record: &[u8]) -> Option<u16> {
    let mut rest = record;
    while let [tag, len, tail @ ..] = rest {
        let value = tail.get(..usize::from(*len))?;
        if *tag == 0xa8 {
            let mut inner = value;
            while let [tag, len, tail @ ..] = inner {
                let file = tail.get(..usize::from(*len))?;
                if *tag == 0xc0 && file.len() >= 2 {
                    return Some(u16::from_be_bytes([file[0], file[1]]));
                }
                inner = &tail[usize::from(*len)..];
            }
        }
        rest = &tail[usize::from(*len)..];
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Dir,
    /// The ADN file of DF_TELECOM, or of a USIM phone book.
    Adn,
    Pbr,
    /// The numbers of the card itself.
    Own,
    /// Emergency numbers, one in each record.
    Ecc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Info {
        file: u16,
        path: &'static [u16],
        kind: Kind,
    },
    Records {
        file: u16,
        path: &'static [u16],
        kind: Kind,
        size: u8,
        next: u16,
        count: u16,
    },
    /// EF_IMSI, only for the home network code; the IMSI never stays.
    Imsi,
    /// EF_AD, for the length of the MNC.
    Ad,
    Spn,
    /// EF_GID1 or EF_GID2: its size, then its bytes.
    GroupSize(usize),
    Group(usize, u8),
    /// The emergency numbers of a 2G SIM, all in one transparent file.
    PlainEcc(u8),
    Done,
}

/// Everything read from one card, in a fixed order: EF_DIR for the USIM
/// application, EF_IMSI and EF_AD for HOME, EF_SPN, EF_GID1, EF_GID2, EF_ECC, the
/// ADN of DF_TELECOM and, if empty, the ADN of the USIM phone book (DF_TELECOM, then
/// the ADF).
pub struct Reader {
    step: Step,
    aid: Option<Vec<u8>>,
    spn: Option<String>,
    groups: [Vec<u8>; 2],
    ecc: Vec<String>,
    /// MCC and the digits after it (up to eight), from EF_IMSI.
    imsi: Option<[u8; 11]>,
    /// The MNC length of EF_AD, when the card names it.
    mnc_len: Option<u8>,
    book: Vec<(String, String)>,
    own: Vec<String>,
    books_left: &'static [&'static [u16]],
}

impl Default for Reader {
    fn default() -> Self {
        Self {
            step: Step::Info {
                file: EF_DIR,
                path: MF,
                kind: Kind::Dir,
            },
            aid: None,
            spn: None,
            groups: Default::default(),
            ecc: Vec::new(),
            imsi: None,
            mnc_len: None,
            book: Vec::new(),
            own: Vec::new(),
            books_left: &[TELECOM_BOOK, USIM_BOOK],
        }
    }
}

impl Reader {
    /// The next read, or None when the card has been read.
    pub fn request(&self) -> Option<(Request, Option<&[u8]>)> {
        let aid = self.aid.as_deref();
        let request = match self.step {
            Step::Done => return None,
            Step::Imsi | Step::Ad => Request {
                command: READ_BINARY,
                file: if self.step == Step::Imsi {
                    EF_IMSI
                } else {
                    EF_AD
                },
                path: if aid.is_some() { USIM } else { GSM },
                p1: 0,
                p2: 0,
                p3: if self.step == Step::Imsi { 9 } else { 4 },
            },
            Step::Spn => Request {
                command: READ_BINARY,
                file: EF_SPN,
                path: if aid.is_some() { USIM } else { GSM },
                p1: 0,
                p2: 0,
                p3: 17,
            },
            Step::GroupSize(i) => Request::info(EF_GID[i], if aid.is_some() { USIM } else { GSM }),
            Step::Group(i, size) => Request {
                command: READ_BINARY,
                file: EF_GID[i],
                path: if aid.is_some() { USIM } else { GSM },
                p1: 0,
                p2: 0,
                p3: size,
            },
            Step::PlainEcc(size) => Request {
                command: READ_BINARY,
                file: EF_ECC,
                path: GSM,
                p1: 0,
                p2: 0,
                p3: size,
            },
            Step::Info { file, path, .. } => Request::info(file, path),
            Step::Records {
                file,
                path,
                size,
                next,
                ..
            } => Request::record(file, path, next, size),
        };
        // EF_DIR is read before any application is chosen.
        let aid = aid.filter(|_| request.file != EF_DIR);
        Some((request, aid))
    }

    /// HOME is final when this step ends, including an exhausted read.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn awaiting_home_length(&self) -> bool {
        self.step == Step::Ad
    }

    pub fn done(&self) -> bool {
        self.step == Step::Done
    }

    /// The service provider name; empty when the card has none.
    pub fn spn(&self) -> Option<&str> {
        self.spn.as_deref()
    }

    /// The home network code of the card (MCC + MNC), as Android derives
    /// it: the MNC length from EF_AD, else the one of the two lengths the
    /// provider catalogue knows. Check both lengths against one snapshot.
    /// None if neither or both are known.
    pub fn home(&self, known: impl FnOnce([&str; 2]) -> [bool; 2]) -> Option<String> {
        let digits = self.imsi?;
        let code = |len: usize| {
            digits[..3 + len]
                .iter()
                .map(|d| char::from(b'0' + d))
                .collect::<String>()
        };
        match self.mnc_len {
            Some(len) => Some(code(usize::from(len))),
            None => {
                let (two, three) = (code(2), code(3));
                match known([&two, &three]) {
                    [true, false] => Some(two),
                    [false, true] => Some(three),
                    _ => None,
                }
            }
        }
    }

    /// The same for a card without the length whose two possible codes the
    /// catalogue knows both or not at all: the length which Android assumes
    /// (IccRecords, MccTable). The last resort, a card without a home network
    /// gets neither internet in slot 2 nor calls over LTE.
    pub fn assumed_home(&self) -> Option<String> {
        let digits = self.imsi.filter(|_| self.mnc_len.is_none())?;
        let number = |n: &[u8]| n.iter().fold(0, |sum, d| sum * 10 + u32::from(*d));
        let (mcc, mnc) = (number(&digits[..3]), number(&digits[3..6]));
        let three = match mcc {
            302 | 310..=316 | 334 | 338 | 342 | 344 | 346 | 348 | 365 | 708 | 722 | 732 => true,
            // Both lengths are in use in India and Malaysia.
            405 => matches!(mnc, 25..=47 | 750..=756 | 799..=886 | 908..=932),
            502 => matches!(mnc, 142 | 143 | 145..=148),
            _ => false,
        };
        let digits = digits[..if three { 6 } else { 5 }].iter();
        Some(digits.map(|d| char::from(b'0' + d)).collect())
    }

    /// EF_GID1 and EF_GID2 as the card has them, empty without the file.
    pub fn groups(&self) -> &[Vec<u8>; 2] {
        &self.groups
    }

    /// The few digits after a network code of `home` length. Only for the
    /// comparison with the rows of a carrier table.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn after_home(&self, home: usize) -> String {
        self.imsi
            .iter()
            .flat_map(|digits| digits.iter().skip(home))
            .take_while(|d| **d < 10)
            .map(|d| char::from(b'0' + d))
            .collect()
    }

    /// Everything that tells the operator of the card has been read.
    pub(crate) fn identified(&self) -> bool {
        !matches!(
            self.step,
            Step::Info {
                kind: Kind::Dir,
                ..
            } | Step::Records {
                kind: Kind::Dir,
                ..
            } | Step::Imsi
                | Step::Ad
                | Step::Spn
                | Step::GroupSize(_)
                | Step::Group(..)
        )
    }

    /// The emergency numbers of the card, once their file has been read.
    pub(crate) fn emergency(&self) -> Option<&[String]> {
        let open = matches!(
            self.step,
            Step::PlainEcc(_)
                | Step::Info {
                    kind: Kind::Ecc,
                    ..
                }
                | Step::Records {
                    kind: Kind::Ecc,
                    ..
                }
        );
        (self.identified() && !open).then_some(self.ecc.as_slice())
    }

    /// The digits after the network code have served their purpose.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn forget_subscriber(&mut self) {
        if let Some(digits) = &mut self.imsi {
            digits[6..].fill(0xf);
        }
    }

    /// The numbers which the card gives as its own. Most cards have none,
    /// and one which moved to another operator can keep an old one.
    pub fn own_numbers(&self) -> &[String] {
        &self.own
    }

    pub fn into_book(self) -> Vec<(String, String)> {
        self.book
    }

    /// The modem's answer to the last request. None: it gave none.
    pub fn answer(&mut self, reply: Option<&[u8]>) {
        // 6Cxx: the file has xx bytes. Asked again with that length once.
        let length = match reply.and_then(answer).map(|(s, _)| s.to_be_bytes()) {
            Some([0x6c, size]) if size != 0 => Some(size.min(MAX_GROUP)),
            _ => None,
        };
        let data = reply
            .and_then(answer)
            .filter(|(status, _)| success(*status))
            .map(|(_, data)| data);
        self.step = match (self.step, data) {
            (Step::Done, _) => Step::Done,
            (Step::Imsi, data) => {
                self.imsi = data.and_then(imsi_digits);
                Step::Ad
            }
            (Step::Ad, data) => {
                self.mnc_len = data
                    .and_then(|d| d.get(3))
                    .map(|b| b & 0x0f)
                    .filter(|n| matches!(n, 2 | 3));
                Step::Spn
            }
            (Step::Spn, data) => {
                self.spn = Some(data.map(spn).unwrap_or_default());
                Step::GroupSize(0)
            }
            // A long template can end before the size: then try the length
            // which group files commonly have.
            (Step::GroupSize(i), Some(info)) => {
                Step::Group(i, size(info, MAX_GROUP).unwrap_or(USUAL_GROUP))
            }
            (Step::GroupSize(i), None) => self.after_group(i),
            (Step::Group(i, asked), None) if length.is_some_and(|n| n < asked) => {
                Step::Group(i, length.unwrap_or(asked))
            }
            (Step::Group(i, _), data) => {
                self.groups[i] = data.map(<[u8]>::to_vec).unwrap_or_default();
                self.after_group(i)
            }
            (Step::PlainEcc(_), data) => {
                let (entries, _) = data.unwrap_or_default().as_chunks::<3>();
                self.ecc.extend(entries.iter().filter_map(|e| ecc(e)));
                self.after(Kind::Ecc)
            }
            (Step::Info { file, path, kind }, Some(info)) => match records(info) {
                Some((size, count)) if count > 0 => Step::Records {
                    file,
                    path,
                    kind,
                    size,
                    next: 1,
                    count: match kind {
                        Kind::Dir => count.min(u16::from(MAX_DIR_RECORDS)),
                        Kind::Pbr => 1,
                        Kind::Adn => count,
                        Kind::Own => count.min(MAX_OWN),
                        Kind::Ecc => count.min(MAX_ECC_RECORDS),
                    },
                },
                None if kind == Kind::Ecc && path == GSM => match size(info, MAX_ECC_BYTES) {
                    Some(bytes) => Step::PlainEcc(bytes),
                    None => self.after(kind),
                },
                _ => self.after(kind),
            },
            (Step::Info { kind, .. }, None) => self.after(kind),
            (
                Step::Records {
                    file,
                    path,
                    kind,
                    size,
                    next,
                    count,
                },
                data,
            ) => {
                let mut found = None;
                if let Some(record) = data {
                    match kind {
                        Kind::Dir => {
                            if let Some(aid) = usim_aid(record) {
                                self.aid = Some(aid);
                                found = Some(Step::Imsi);
                            }
                        }
                        Kind::Adn => self.book.extend(contact(record)),
                        // The same layout as a contact.
                        Kind::Own => {
                            if let Some((_, number)) = contact(record) {
                                if !self.own.contains(&number) {
                                    self.own.push(number);
                                }
                            }
                        }
                        Kind::Ecc => self.ecc.extend(ecc(record)),
                        Kind::Pbr => {
                            found = Some(match pbr_adn(record) {
                                Some(adn) => Step::Info {
                                    file: adn,
                                    path,
                                    kind: Kind::Adn,
                                },
                                None => self.after(Kind::Pbr),
                            })
                        }
                    }
                }
                // A missing answer ends only this file.
                match found {
                    Some(step) => step,
                    None if data.is_some() && next < count => Step::Records {
                        file,
                        path,
                        kind,
                        size,
                        next: next + 1,
                        count,
                    },
                    None => self.after(kind),
                }
            }
        };
    }

    fn after_group(&self, done: usize) -> Step {
        if done == 0 {
            return Step::GroupSize(1);
        }
        Step::Info {
            file: EF_ECC,
            path: if self.aid.is_some() { USIM } else { GSM },
            kind: Kind::Ecc,
        }
    }

    fn after(&mut self, kind: Kind) -> Step {
        match kind {
            Kind::Dir => Step::Imsi,
            Kind::Own => Step::Done,
            Kind::Ecc => Step::Info {
                file: EF_ADN,
                path: TELECOM,
                kind: Kind::Adn,
            },
            _ if !self.book.is_empty() => self.after_books(),
            _ => match self.books_left.split_first() {
                // The USIM phone book of the ADF needs the USIM application.
                Some((&path, rest)) if path != USIM_BOOK || self.aid.is_some() => {
                    self.books_left = rest;
                    Step::Info {
                        file: EF_PBR,
                        path,
                        kind: Kind::Pbr,
                    }
                }
                _ => self.after_books(),
            },
        }
    }

    fn after_books(&self) -> Step {
        Step::Info {
            file: EF_MSISDN,
            path: if self.aid.is_some() { USIM } else { TELECOM },
            kind: Kind::Own,
        }
    }
}

#[cfg(test)]
#[path = "sim_files_tests.rs"]
mod tests;
