use crate::sip::{digits, long_name, single, token, unfold, valid_method};
use crate::{headers_with_compact, Error, MAX_BODY, MAX_HEADER};

const DELIMITER: &[u8] = b"\r\n\r\n";
pub const MAX_RECORDS: usize = 32;

#[derive(Clone, Copy, Default)]
enum Kind {
    #[default]
    Requests,
    Responses,
    Both,
}

/// Incremental framing in one SIP stream direction. Byte counts precede
/// lossy text decoding. On framing error the owner must close that stream.
#[derive(Default)]
pub struct SipRecords {
    kind: Kind,
    header: Vec<u8>,
    body: Vec<u8>,
    start: String,
    remaining: usize,
    failed: bool,
}

impl SipRecords {
    pub fn new() -> Self {
        Self::default()
    }

    /// Responses only, on a connection the UE opened.
    pub fn responses() -> Self {
        Self {
            kind: Kind::Responses,
            ..Self::default()
        }
    }

    /// Both directions of such a connection. A proxy can send its requests on
    /// it instead of opening another one to the port of our Contact.
    pub fn both() -> Self {
        Self {
            kind: Kind::Both,
            ..Self::default()
        }
    }

    pub fn is_empty(&self) -> bool {
        self.header.is_empty() && self.remaining == 0
    }

    pub fn feed(&mut self, chunk: &[u8]) -> Result<Vec<String>, Error> {
        if self.failed {
            return Err(Error::InvalidContext);
        }
        let result = self.parse(chunk);
        if result.is_err() {
            self.failed = true;
        }
        result
    }

    fn parse(&mut self, mut chunk: &[u8]) -> Result<Vec<String>, Error> {
        let mut result = Vec::new();
        while !chunk.is_empty() {
            if self.remaining == 0 {
                // Buffer each header byte once, even with one-byte chunks.
                self.header.push(chunk[0]);
                chunk = &chunk[1..];
                if self.header == b"\r\n" {
                    self.header.clear();
                    continue;
                }
                if !self.header.ends_with(DELIMITER) {
                    if self.header.len() > MAX_HEADER + 3 {
                        return Err(Error::TooLarge);
                    }
                    continue;
                }
                let end = self.header.len() - DELIMITER.len();
                let text = String::from_utf8_lossy(&self.header[..end]);
                self.remaining = normalize(&text, &mut self.start, self.kind)?;
                self.header.clear();
            }
            if self.remaining != 0 {
                let take = self.remaining.min(chunk.len());
                self.body.extend_from_slice(&chunk[..take]);
                self.remaining -= take;
                chunk = &chunk[take..];
                if self.remaining > 0 {
                    break;
                }
            }
            if result.len() >= MAX_RECORDS {
                return Err(Error::TooMany);
            }
            let message = std::mem::take(&mut self.start);
            if self.body.is_empty() {
                result.push(message);
            } else {
                let mut whole = message.into_bytes();
                whole.append(&mut self.body);
                result.push(crate::body::from_network(&whole));
            }
        }
        Ok(result)
    }
}

fn normalize(raw: &str, output: &mut String, kind: Kind) -> Result<usize, Error> {
    let h = unfold(raw);
    let mut lines = h.split("\r\n");
    let start = lines.next().ok_or(Error::InvalidRequest)?;
    let response = match kind {
        Kind::Requests => false,
        Kind::Responses => true,
        Kind::Both => start.starts_with("SIP/2.0 "),
    };
    if response {
        let (status, reason) = start
            .strip_prefix("SIP/2.0 ")
            .and_then(|s| s.split_once(' '))
            .ok_or(Error::InvalidRequest)?;
        if status.len() != 3
            || !digits(status)
            || !matches!(status.as_bytes()[0], b'1'..=b'6')
            || reason.contains(['\r', '\n', '\0'])
        {
            return Err(Error::InvalidRequest);
        }
    } else {
        let (method, tail) = start.split_once(' ').ok_or(Error::InvalidRequest)?;
        let uri = tail.strip_suffix(" SIP/2.0").ok_or(Error::InvalidRequest)?;
        if !valid_method(method)
            || uri.is_empty()
            || uri.bytes().any(|b| b.is_ascii_whitespace() || b == 0)
        {
            return Err(Error::InvalidRequest);
        }
    }
    output.reserve(h.len() + 4);
    output.push_str(start);
    output.push_str("\r\n");
    let mut size = None;
    for (n, line) in lines.enumerate() {
        if n >= 159 {
            return Err(Error::TooMany);
        }
        let (key, value) = line.split_once(':').ok_or(Error::InvalidHeader)?;
        let key = key.trim_end_matches([' ', '\t']);
        if !token(key) || value.contains(['\n', '\r', '\0']) {
            return Err(Error::InvalidHeader);
        }
        let key = long_name(key);
        if key.eq_ignore_ascii_case("Content-Length") {
            let v = value.trim_matches([' ', '\t']);
            if size.is_some() || v.len() > 8 || !digits(v) {
                return Err(Error::InvalidLength);
            }
            size = Some(v.parse::<usize>().map_err(|_| Error::InvalidLength)?);
        }
        output.push_str(key);
        output.push(':');
        output.push_str(value);
        output.push_str("\r\n");
    }
    output.push_str("\r\n");
    let size = size
        .filter(|v| *v <= MAX_BODY)
        .ok_or(Error::InvalidLength)?;
    for key in ["Call-ID", "CSeq", "From", "To"] {
        single(output, key)?;
    }
    if headers_with_compact(output, "Via")
        .next()
        .is_none_or(str::is_empty)
    {
        return Err(Error::Incomplete);
    }
    Ok(size)
}
