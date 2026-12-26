// SPDX-License-Identifier: GPL-2.0-or-later
//! IPC SS (main 0x0c) as the stock RIL of this phone builds and reads it:
//! `IpcProtocol41Ss` of libsec-ril, `IpcTxSs{Get,Set}Call{Waiting,Forward}`,
//! `IpcTxSsGetClir`, `IpcTxSsGetClip` and their `IpcRxSs*` readers.
//! Only the body after the seven byte header is described here.
use crate::{Change, Reason, Rule, Service, State};

pub const MAIN: u8 = 0x0c;
pub const WAITING: u8 = 0x01;
pub const CALLER: u8 = 0x02;
pub const FORWARD: u8 = 0x05;
/// Mode, reason, class, seconds, length, type, 82 bytes of number.
pub const FORWARD_SET: usize = 88;

/// Class "voice". Data, fax, video and message rows never answer for calls.
const VOICE: u8 = 0x11;
const ACTIVATE: u8 = 3;
const DEACTIVATE: u8 = 4;
const REGISTER: u8 = 1;
const ACTIVE: u8 = 2;
const CLIP: u8 = 1;
const CLIR: u8 = 2;
/// Class, status, seconds, length, type, 82 bytes of number.
const ROW: usize = 87;
const NUMBER: usize = 82;
/// The stock reader accepts at most this many rows.
const ROWS: u8 = 13;

/// Exact bytes for the port. The kind is GET (2) or SET (3).
#[derive(Clone, PartialEq, Eq)]
pub struct Request {
    pub sub: u8,
    pub set: bool,
    body: [u8; FORWARD_SET],
    size: usize,
}

impl Drop for Request {
    fn drop(&mut self) {
        self.body.fill(0);
        std::hint::black_box(&self.body);
    }
}

impl Request {
    fn new(sub: u8, set: bool, body: &[u8]) -> Self {
        let mut out = Self {
            sub,
            set,
            body: [0; FORWARD_SET],
            size: body.len(),
        };
        out.body[..body.len()].copy_from_slice(body);
        out
    }

    pub fn body(&self) -> &[u8] {
        &self.body[..self.size]
    }

    pub fn read(service: Service) -> Self {
        match service {
            Service::Waiting => Self::new(WAITING, false, &[VOICE]),
            Service::Forward(reason) => Self::new(FORWARD, false, &[reason as u8, VOICE]),
            Service::HideNumber => Self::new(CALLER, false, &[CLIR]),
            Service::CallerId => Self::new(CALLER, false, &[CLIP]),
        }
    }

    /// None if the wish does not describe a rule the network can hold.
    pub fn change(wish: &Change) -> Option<Self> {
        let forward = matches!(wish.service, Service::Forward(_));
        if !(forward && wish.on) && (!wish.number.is_empty() || wish.seconds != 0) {
            return None;
        }
        Some(match wish.service {
            // The stock RIL sets hiding only in the modem, for the next
            // calls. No reading confirms it, so it is not offered here.
            Service::CallerId | Service::HideNumber => return None,
            Service::Waiting => {
                let mode = if wish.on { ACTIVATE } else { DEACTIVATE };
                Self::new(WAITING, true, &[VOICE, mode])
            }
            Service::Forward(reason) => {
                let mut body = [0; FORWARD_SET];
                body[1] = reason as u8;
                body[2] = VOICE;
                if wish.on {
                    let number = wish.number.as_bytes();
                    if !dialable(number) || !seconds_allowed(reason, wish.seconds) {
                        return None;
                    }
                    body[0] = REGISTER;
                    body[3] = wish.seconds;
                    body[4] = u8::try_from(number.len()).ok()?;
                    body[5] = if number[0] == b'+' { 0x91 } else { 0x81 };
                    body[6..6 + number.len()].copy_from_slice(number);
                } else {
                    body[0] = DEACTIVATE;
                }
                Self::new(FORWARD, true, &body)
            }
        })
    }
}

/// 3GPP TS 22.082: 5 to 30 seconds in steps of five, for no reply only.
fn seconds_allowed(reason: Reason, seconds: u8) -> bool {
    if reason == Reason::NoReply {
        (5..=30).contains(&seconds) && seconds.is_multiple_of(5)
    } else {
        seconds == 0
    }
}

fn dialable(number: &[u8]) -> bool {
    let digits = number.strip_prefix(b"+").unwrap_or(number);
    (3..=20).contains(&digits.len()) && digits.iter().all(u8::is_ascii_digit)
}

/// Classes which contain ordinary voice calls: all teleservices, voice, and
/// voice with fax. 0xff stands for every class.
fn voice(class: u8) -> bool {
    matches!(class, 0x10 | VOICE | 0x19 | 0xff)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// For another rule. The asked one can still be answered.
    Other,
    /// Truncated, contradictory or without a meaning.
    Unclear,
}

/// The answer to `Request::read(service)`, type RESP.
pub fn answer(service: Service, data: &[u8]) -> Result<Rule, Fault> {
    match service {
        Service::Waiting => waiting(data),
        Service::Forward(reason) => forward(reason, data),
        Service::HideNumber | Service::CallerId => caller(service, data),
    }
}

fn waiting(data: &[u8]) -> Result<Rule, Fault> {
    let (&count, rows) = data.split_first().ok_or(Fault::Unclear)?;
    let rows = rows
        .get(..2 * usize::from(count))
        .ok_or(Fault::Unclear)?
        .as_chunks::<2>()
        .0;
    let mut found = None;
    for &[class, status] in rows {
        if voice(class) {
            let on = status == ACTIVE;
            if found.is_some_and(|before| before != on) {
                return Err(Fault::Unclear);
            }
            found = Some(on);
        }
    }
    Ok(Rule::plain(match found {
        None => State::Absent,
        Some(true) => State::On,
        Some(false) => State::Off,
    }))
}

fn forward(reason: Reason, data: &[u8]) -> Result<Rule, Fault> {
    let [answered, count, rows @ ..] = data else {
        return Err(Fault::Unclear);
    };
    if *answered != reason as u8 {
        return Err(Fault::Other);
    }
    if *count > ROWS {
        return Err(Fault::Unclear);
    }
    let rows = rows
        .get(..ROW * usize::from(*count))
        .ok_or(Fault::Unclear)?
        .as_chunks::<ROW>()
        .0;
    let mut found: Option<Rule> = None;
    for row in rows.iter().filter(|row| voice(row[0])) {
        let rule = Rule {
            state: if row[1] == ACTIVE {
                State::On
            } else {
                State::Off
            },
            number: number(row[3], row[4], &row[5..]),
            // Zero is a missing value, not an immediate forwarding.
            seconds: (reason == Reason::NoReply && row[2] != 0).then_some(row[2]),
        };
        match &found {
            Some(before) if *before != rule => return Err(Fault::Unclear),
            _ => found = Some(rule),
        }
    }
    Ok(found.unwrap_or(Rule::plain(State::Absent)))
}

/// A number which cannot be shown exactly is left out, never repaired.
pub(crate) fn number(length: u8, kind: u8, digits: &[u8]) -> Option<String> {
    let length = usize::from(length);
    if length == 0 || length > NUMBER {
        return None;
    }
    let raw = digits.get(..length)?;
    let plain = raw.strip_prefix(b"+").unwrap_or(raw);
    if plain.is_empty()
        || !plain
            .iter()
            .all(|b| b.is_ascii_digit() || matches!(b, b'*' | b'#'))
    {
        return None;
    }
    let mut text = String::with_capacity(length + 1);
    if raw.len() != plain.len() || matches!(kind, 0x11 | 0x91) {
        text.push('+');
    }
    text.extend(plain.iter().copied().map(char::from));
    Some(text)
}

fn caller(service: Service, data: &[u8]) -> Result<Rule, Fault> {
    let &[kind, status, ..] = data else {
        return Err(Fault::Unclear);
    };
    let expected = if service == Service::HideNumber {
        CLIR
    } else {
        CLIP
    };
    if kind != expected {
        return Err(Fault::Other);
    }
    // The stock reader: CLIP 1 not provided, 2 and 3 provided. CLIR 1 not
    // provided, 2, 3 and 5 hidden, 6 shown. Everything else is unknown.
    Ok(Rule::plain(match (service, status) {
        (_, 1) => State::Absent,
        (Service::CallerId, 2 | 3) | (Service::HideNumber, 2 | 3 | 5) => State::On,
        (Service::HideNumber, 6) => State::Off,
        _ => return Err(Fault::Unclear),
    }))
}

/// Whether the second reading shows what was asked for. A network may return
/// a national number in its international form.
pub(crate) fn matches(wish: &Change, rule: &Rule) -> bool {
    if !wish.on {
        return rule.state != State::On;
    }
    if rule.state != State::On {
        return false;
    }
    if !matches!(wish.service, Service::Forward(_)) {
        return true;
    }
    let same = rule
        .number
        .as_deref()
        .is_some_and(|n| same_number(&wish.number, n));
    same && (wish.seconds == 0 || rule.seconds.is_none_or(|s| s == wish.seconds))
}

fn same_number(asked: &str, shown: &str) -> bool {
    if asked == shown {
        return true;
    }
    if asked.starts_with('+') == shown.starts_with('+') {
        return false;
    }
    let (national, full) = if asked.starts_with('+') {
        (shown, asked)
    } else {
        (asked, shown)
    };
    let subscriber = national
        .strip_prefix("00")
        .or_else(|| national.strip_prefix('0'))
        .unwrap_or(national);
    subscriber.len() >= 6 && full[1..].ends_with(subscriber)
}
