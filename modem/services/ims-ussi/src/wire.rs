//! Single-line MM ⇄ IMS messages. The enclosing worker owns line framing.
//! Both tokens and cookies are lower-case, 16-character hexadecimal fields.
//! No Debug implementations for types containing private data.

use crate::Error;
use std::fmt::Write;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Online,
    Exempt,
}

impl Mode {
    pub fn parse(mode: &str) -> Option<Self> {
        match mode {
            "online" => Some(Self::Online),
            "exempt" => Some(Self::Exempt),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Online => "online",
            Self::Exempt => "exempt",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reason {
    Busy,
    Cancelled,
    Expired,
    Protocol,
    Failed,
    Unsupported,
    Lost,
    Network(u8),
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Busy => "busy",
            Self::Cancelled => "cancelled",
            Self::Expired => "expired",
            Self::Protocol => "protocol",
            Self::Failed => "failed",
            Self::Unsupported => "unsupported",
            Self::Lost => "lost",
            Self::Network(2) => "network2",
            Self::Network(3) => "network3",
            Self::Network(4) => "network4",
            Self::Network(_) => "network1",
        }
    }
    fn parse(value: &str) -> Self {
        match value {
            "busy" => Self::Busy,
            "cancelled" => Self::Cancelled,
            "expired" => Self::Expired,
            "protocol" => Self::Protocol,
            "unsupported" => Self::Unsupported,
            "lost" => Self::Lost,
            "network1" => Self::Network(1),
            "network2" => Self::Network(2),
            "network3" => Self::Network(3),
            "network4" => Self::Network(4),
            _ => Self::Failed,
        }
    }
}

#[derive(PartialEq, Eq)]
pub enum Event {
    Ready { cookie: u64, mode: Mode },
    Need { token: u64, text: String },
    Result { token: u64, text: String },
    Error { token: u64, reason: Reason },
}

impl Event {
    pub fn encode(&self) -> String {
        match self {
            Self::Ready { cookie, mode } => format!("ussi ready {cookie:016x} {}", mode.as_str()),
            Self::Error { token, reason } => format!("ussi {token:016x} {} -", reason.as_str()),
            Self::Need { token, text } | Self::Result { token, text } => {
                let state = if matches!(self, Self::Need { .. }) {
                    "need"
                } else {
                    "result"
                };
                let mut out = format!("ussi {token:016x} {state} ");
                if text.is_empty() {
                    out.push('-');
                } else {
                    encode_b64(text, &mut out);
                }
                out
            }
        }
    }

    pub fn decode(line: &str) -> Result<Self, Error> {
        let mut words = detail(line).split(' ');
        let first = words.next().ok_or(Error::InvalidEvent)?;
        let state = words.next().ok_or(Error::InvalidEvent)?;
        let payload = words.next().ok_or(Error::InvalidEvent)?;
        if words.next().is_some() || line.contains(['\n', '\r']) {
            return Err(Error::InvalidEvent);
        }
        if first == "ready" {
            return Ok(Self::Ready {
                cookie: id(state).ok_or(Error::InvalidEvent)?,
                mode: Mode::parse(payload).ok_or(Error::InvalidEvent)?,
            });
        }
        let token = id(first).ok_or(Error::InvalidEvent)?;
        if !matches!(state, "need" | "result") {
            return Ok(Self::Error {
                token,
                reason: Reason::parse(state),
            });
        }
        let text = if payload == "-" {
            String::new()
        } else {
            decode_b64(payload, 2732).ok_or(Error::InvalidEvent)?
        };
        if text.contains('\0') || (state == "need" && text.is_empty()) {
            return Err(Error::InvalidEvent);
        }
        if state == "need" {
            Ok(Self::Need { token, text })
        } else {
            Ok(Self::Result { token, text })
        }
    }
}

pub enum Command<'a> {
    Start {
        cookie: u64,
        token: u64,
        deadline_ms: u64,
        text: &'a str,
    },
    Reply {
        cookie: u64,
        token: u64,
        deadline_ms: u64,
        text: &'a str,
    },
    Cancel {
        cookie: u64,
        token: u64,
    },
}

impl Command<'_> {
    pub fn encode(&self) -> Result<String, Error> {
        let (action, cookie, token, deadline_ms, text) = match *self {
            Self::Cancel { cookie, token } => {
                return Ok(format!("ussi cancel {cookie:016x} {token:016x}"));
            }
            Self::Start {
                cookie,
                token,
                deadline_ms,
                text,
            } if valid_dial(text) => ("start", cookie, token, deadline_ms, text),
            Self::Reply {
                cookie,
                token,
                deadline_ms,
                text,
            } if valid_text(text) => ("reply", cookie, token, deadline_ms, text),
            _ => return Err(Error::InvalidText),
        };
        if deadline_ms >= 10_000_000_000_000_000 {
            return Err(Error::InvalidCommand);
        }
        let mut out = String::with_capacity(65 + text.len().div_ceil(3) * 4);
        write!(
            out,
            "ussi {action} {cookie:016x} {token:016x} {deadline_ms} "
        )
        .unwrap();
        encode_b64(text, &mut out);
        Ok(out)
    }
}

/// MM checks character count, whereas the SIP Content-Length counts bytes.
pub fn valid_text(value: &str) -> bool {
    !value.is_empty() && value.len() <= 4 * 182 && value.chars().count() <= 182 &&
        !value.chars().any(|c| matches!(c, '\0'..='\u{8}' | '\u{b}'..='\u{1f}' | '\u{7f}' | '\u{fffe}' | '\u{ffff}'))
}

pub fn valid_dial(value: &str) -> bool {
    (3..=182).contains(&value.len())
        && value.starts_with(['*', '#'])
        && value.ends_with('#')
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || matches!(c, b'*' | b'#'))
}

fn id(value: &str) -> Option<u64> {
    (value.len() == 16
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f')))
    .then(|| u64::from_str_radix(value, 16).ok())
    .flatten()
}

fn detail(line: &str) -> &str {
    line.strip_prefix("ussi ").unwrap_or(line)
}

/// Identify a command even if registration is unavailable or its body is bad.
pub fn token(line: &str) -> Option<u64> {
    id(detail(line).split(' ').nth(2)?)
}

/// Recover the MM operation token on a malformed need/result payload.
/// Ignore other malformed messages exactly as the controller does.
pub fn event_token(line: &str) -> Option<u64> {
    let mut fields = detail(line).split(' ');
    let token = id(fields.next()?)?;
    let state = fields.next()?;
    fields.next()?;
    (fields.next().is_none() && matches!(state, "need" | "result")).then_some(token)
}

/// Respond to an offline batch without interpreting subscriber input.
pub fn offline(commands: &[String], mut emit: impl FnMut(Event)) {
    for token in commands.iter().filter_map(|line| token(line)) {
        emit(Event::Error {
            token,
            reason: Reason::Lost,
        });
    }
}

/// Parse header independently of data. A matching cancellation anywhere in
/// this batch wins before base64 validation or creation of a new INVITE.
pub(crate) struct Envelope<'a> {
    pub(crate) action: &'a str,
    pub(crate) cookie: Option<u64>,
    pub(crate) token: u64,
    rest: Option<&'a str>,
}

impl<'a> Envelope<'a> {
    pub(crate) fn parse(line: &'a str) -> Option<Self> {
        let mut fields = detail(line).splitn(4, ' ');
        Some(Self {
            action: fields.next()?,
            cookie: id(fields.next()?),
            token: id(fields.next()?)?,
            rest: fields.next(),
        })
    }

    pub(crate) fn cancels(&self, cookie: u64) -> bool {
        self.action == "cancel" && self.cookie == Some(cookie) && self.rest.is_none()
    }

    pub(crate) fn data(&self, now: u64) -> Option<(u64, String)> {
        if !matches!(self.action, "start" | "reply") {
            return None;
        }
        let (deadline, payload) = self.rest?.split_once(' ')?;
        if !(1..=16).contains(&deadline.len()) || !deadline.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let deadline = deadline.parse::<u64>().ok()?;
        if deadline <= now || deadline - now > 31_000 {
            return None;
        }
        Some((deadline, decode_b64(payload, 1024)?))
    }
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn encode_b64(s: &str, out: &mut String) {
    out.reserve(s.len().div_ceil(3) * 4);
    for chunk in s.as_bytes().chunks(3) {
        let n = (usize::from(chunk[0]) << 16)
            | (usize::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | usize::from(*chunk.get(2).unwrap_or(&0));
        for i in 0..4 {
            out.push(if i <= chunk.len() {
                B64[(n >> (18 - i * 6)) & 63] as char
            } else {
                '='
            });
        }
    }
}

fn decode_b64(input: &str, limit: usize) -> Option<String> {
    fn sextet(c: u8) -> Option<u32> {
        Some(u32::from(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        }))
    }
    if input.len() > limit || !input.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(input.len() / 4 * 3);
    for (i, chunk) in input.as_bytes().as_chunks::<4>().0.iter().enumerate() {
        let last = (i + 1) * 4 == input.len();
        let a = sextet(chunk[0])?;
        let b = sextet(chunk[1])?;
        out.push(((a << 2) | (b >> 4)) as u8);
        if last && chunk[2..] == *b"==" {
            break;
        }
        let c = sextet(chunk[2])?;
        out.push(((b << 4) | (c >> 2)) as u8);
        if last && chunk[3] == b'=' {
            break;
        }
        out.push(((c << 6) | sextet(chunk[3])?) as u8);
    }
    String::from_utf8(out).ok()
}
