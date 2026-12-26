//! Bounded legacy modemd control channel. These values may be private and do
//! not implement Debug. Only the supervisor's private pipes receive them.
use crate::Error;
use std::{io, io::Write, mem};

pub const MAX_LINE: usize = 4096;
pub const MAX_COMMANDS: usize = 256;

/// One complete Linux PIPE_BUF frame or a terminal failure. A partial
/// submission has no safe continuation on either worker channel.
pub fn send(file: &mut impl Write, text: &str) -> io::Result<()> {
    if text.len() >= MAX_LINE || text.contains(['\n', '\r', '\0']) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut buf = [0u8; MAX_LINE];
    buf[..text.len()].copy_from_slice(text.as_bytes());
    buf[text.len()] = b'\n';
    if file.write(&buf[..=text.len()])? != text.len() + 1 {
        return Err(io::ErrorKind::WriteZero.into());
    }
    file.flush()
}

/// Linux pipe reads may split a message anywhere or combine many lines.
#[derive(Default)]
pub struct Lines {
    pending: Vec<u8>,
}
impl Lines {
    pub fn feed(
        &mut self,
        data: &[u8],
        mut consume: impl FnMut(&str) -> Result<(), Error>,
    ) -> Result<(), Error> {
        for part in data.split_inclusive(|b| *b == b'\n') {
            let tail = part.strip_suffix(b"\n");
            let body = tail.unwrap_or(part);
            if body.len() > MAX_LINE - self.pending.len() {
                return Err(Error::TooMany);
            }
            if self.pending.is_empty() && tail.is_some() {
                consume(valid_line(body)?)?;
            } else {
                self.pending.extend_from_slice(body);
                if tail.is_some() {
                    consume(valid_line(&self.pending)?)?;
                    self.pending.clear();
                }
            }
        }
        Ok(())
    }

    pub fn is_partial(&self) -> bool {
        !self.pending.is_empty()
    }
}

fn valid_line(bytes: &[u8]) -> Result<&str, Error> {
    let bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
    if bytes
        .iter()
        .any(|b| !(0x20..=0x7e).contains(b) && *b != b'\t')
    {
        return Err(Error::Protocol);
    }
    std::str::from_utf8(bytes).map_err(|_| Error::Protocol)
}

pub fn positive(s: &str) -> Option<u64> {
    if s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// The address of a conference server from the settings of the operator.
/// It becomes a request line, so nothing but a plain sip: URI passes.
pub fn address(uri: &str) -> bool {
    let plain = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.+".contains(&b))
    };
    uri.len() <= 160
        && uri
            .strip_prefix("sip:")
            .and_then(|rest| rest.split_once('@'))
            .is_some_and(|(user, host)| plain(user) && plain(host))
}

/// Position 3 is the dialog with a conference server.
pub fn leg_key(key: &str) -> bool {
    key.split_once('-').is_some_and(|(slot, id)| {
        matches!(slot, "1" | "2" | "3") && id.len() <= 18 && positive(id).is_some()
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Control {
    Answer,
    Busy,
    Hangup,
}
impl Control {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Answer => "answer",
            Self::Busy => "busy",
            Self::Hangup => "hangup",
        }
    }
}

pub enum Command {
    Call {
        id: Option<u64>,
        number: String,
    },
    Control(Control),
    EnableMulti,
    /// A rejected extension still occupies its place in the control queue.
    UnsupportedMulti,
    Multi(String),
    Ussi(String),
    Quit,
}

/// Classify a command without copying its potentially private argument.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Word {
    Call,
    Answer,
    Busy,
    Hangup,
    Multi,
    Ussi,
    Quit,
}

impl Command {
    pub fn word(&self) -> Word {
        match self {
            Self::Call { .. } => Word::Call,
            Self::Control(Control::Answer) => Word::Answer,
            Self::Control(Control::Busy) => Word::Busy,
            Self::Control(Control::Hangup) => Word::Hangup,
            Self::EnableMulti | Self::UnsupportedMulti | Self::Multi(_) => Word::Multi,
            Self::Ussi(_) => Word::Ussi,
            Self::Quit => Word::Quit,
        }
    }
}

pub(crate) fn take_word(batch: &mut Vec<Command>, words: &[Word]) -> Option<Command> {
    let index = batch.iter().position(|c| words.contains(&c.word()))?;
    Some(batch.remove(index))
}

pub(crate) fn drop_words(batch: &mut Vec<Command>, words: &[Word]) {
    batch.retain(|c| !words.contains(&c.word()));
}

fn parse(line: &str) -> Result<Option<Command>, Error> {
    let (word, args) = line
        .trim()
        .split_once(' ')
        .map_or((line.trim(), ""), |(w, a)| (w, a.trim()));
    Ok(Some(match word {
        "quit" => Command::Quit,
        "answer" => Command::Control(Control::Answer),
        "busy" => Command::Control(Control::Busy),
        "hangup" => Command::Control(Control::Hangup),
        "multi" if args == "enable" => Command::EnableMulti,
        "multi"
            if args == "drop-all"
                || args.strip_prefix("dial ").is_some_and(number)
                || args.strip_prefix("join ").is_some_and(address)
                || args.split_once(' ').is_some_and(|(op, key)| {
                    matches!(op, "hold" | "accept" | "replace" | "drop") && leg_key(key)
                }) =>
        {
            Command::Multi(args.into())
        }
        "multi" => Command::UnsupportedMulti,
        "ussi" => Command::Ussi(args.into()),
        "call" => {
            let (id, number) = match args.split_once(' ') {
                Some((token, number))
                    if token.starts_with('@')
                        && token[1..].bytes().all(|b| b.is_ascii_digit())
                        && !token[1..].starts_with('0')
                        && token.len() > 1 =>
                {
                    (
                        Some(positive(&token[1..]).ok_or(Error::InvalidArgs)?),
                        number,
                    )
                }
                _ => (None, args),
            };
            Command::Call {
                id,
                number: number.into(),
            }
        }
        _ => return Ok(None),
    }))
}

#[derive(Default)]
pub struct Commands {
    input: Lines,
    commands: Vec<Command>,
    closed: bool,
}
impl Commands {
    pub fn new() -> Self {
        Self::default()
    }

    /// Select the first matching queue entry, independently of word order.
    pub fn take_first(&mut self, words: &[Word]) -> Option<Command> {
        take_word(&mut self.commands, words)
    }

    /// Keep a terminal EOF notification until its owner consumes it.
    pub fn discard(&mut self, words: &[Word]) {
        if !self.closed {
            drop_words(&mut self.commands, words);
        }
    }

    /// One readiness observation consumes at most one bounded chunk.
    /// EOF or a failed read has precedence over any unconsumed action.
    pub fn poll(
        &mut self,
        readable: io::Result<bool>,
        buffer: &mut [u8; MAX_LINE],
        read: impl FnOnce(&mut [u8; MAX_LINE]) -> io::Result<usize>,
    ) -> Result<(), Error> {
        if self.closed || matches!(readable, Ok(false)) {
            return Ok(());
        }
        let count = readable.and_then(|_| read(buffer));
        let result = match count {
            Ok(size @ 1..=MAX_LINE) => self.feed(&buffer[..size]),
            Ok(0) | Err(_) => {
                self.close();
                return Ok(());
            }
            Ok(_) => Err(Error::TooMany),
        };
        if result.is_err() {
            self.close();
        }
        result
    }

    pub fn closed(&self) -> bool {
        self.closed
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Result<(), Error> {
        if self.closed {
            return Err(Error::WrongState);
        }
        self.input.feed(bytes, |line| {
            if let Some(cmd) = parse(line)? {
                if self.commands.len() == MAX_COMMANDS {
                    return Err(Error::TooMany);
                }
                self.commands.push(cmd)
            }
            Ok(())
        })
    }

    /// The incomplete line, if any, has no authority to initiate an operation.
    pub fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.input.pending.clear();
        self.commands.clear();
        self.commands.push(Command::Quit);
    }

    pub fn take(&mut self) -> Vec<Command> {
        mem::take(&mut self.commands)
    }
}

pub fn outgoing(id: Option<u64>, event: &str) -> String {
    match id {
        Some(id) => format!("out {id} {event}"),
        None => event.into(),
    }
}

pub(crate) fn detail(s: &str) -> bool {
    (1..=48).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b':' | b'_' | b'+'))
}

pub(crate) fn number(s: &str) -> bool {
    let digits = s.strip_prefix('+').unwrap_or(s);
    (1..=32).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())
}

fn token(s: &str) -> bool {
    s.len() == 16
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub(crate) fn ussi_token(s: &str) -> Option<&str> {
    s.split(' ').nth(2).filter(|t| token(t))
}

pub(crate) fn ussi_report(s: &str) -> bool {
    let mut fields = s.split(' ');
    let (Some(a), Some(b), Some(c), None) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    else {
        return false;
    };
    if a == "ready" {
        return token(b) && matches!(c, "online" | "exempt");
    }
    if !token(a) {
        return false;
    }
    match b {
        "busy" | "cancelled" | "expired" | "protocol" | "failed" | "unsupported" | "lost"
        | "network1" | "network2" | "network3" | "network4" => c == "-",
        "need" | "result" => {
            (c == "-" && b == "result")
                || ((1..=2732).contains(&c.len())
                    && c.len() % 4 == 0
                    && c.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=')))
        }
        _ => false,
    }
}
