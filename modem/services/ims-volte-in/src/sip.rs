//! SIP details specific to incoming calls. The transport supplies complete,
//! already framed messages. No SIP identifiers are returned in diagnostics.
use crate::Error;
use a22x_ims_core::{headers_with_compact as fields, MAX_BODY, MAX_HEADER};
use std::fmt::Write as _;
use std::net::Ipv6Addr;
use std::sync::Arc;

pub(crate) fn valid_field(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_HEADER
        && value.bytes().all(|b| b == b'\t' || (b >= 32 && b != 127))
}

pub(crate) fn token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".!%*_+~'-\x60".contains(&b))
}

pub(crate) fn one<'a>(message: &'a str, key: &'static str) -> Option<&'a str> {
    let mut values = fields(message, key);
    let value = values.next()?;
    (values.next().is_none() && valid_field(value)).then_some(value)
}

/// The end of the first complete, unquoted part. An unfinished final
/// quoted value must not create a header parameter or a reason code.
fn part_end(value: &str, delimiter: char) -> Option<usize> {
    let mut quoted = false;
    let mut escaped = false;
    for (i, c) in value.char_indices() {
        if escaped {
            escaped = false;
        } else if quoted && c == '\\' {
            escaped = true;
        } else if c == '"' {
            quoted = !quoted;
        } else if !quoted && c == delimiter {
            return Some(i);
        }
    }
    (!quoted).then_some(value.len())
}

fn unquoted_split(value: &str, delimiter: char) -> Option<(&str, &str)> {
    let end = part_end(value, delimiter)?;
    (end != value.len()).then(|| (&value[..end], &value[end + delimiter.len_utf8()..]))
}

pub(crate) fn unquoted_parts(value: &str, delimiter: char) -> impl Iterator<Item = &str> {
    let mut rest = Some(value);
    std::iter::from_fn(move || {
        let value = rest.take()?;
        let end = part_end(value, delimiter)?;
        if end != value.len() {
            rest = Some(&value[end + delimiter.len_utf8()..]);
        }
        Some(value[..end].trim())
    })
}

pub(crate) fn tag(value: &str) -> Option<&str> {
    let tail = value.rsplit('>').next()?;
    let mut tags = tail.split(';').skip(1).filter_map(|field| {
        let (key, value) = field.split_once('=')?;
        key.trim().eq_ignore_ascii_case("tag").then(|| value.trim())
    });
    let tag = tags.next()?;
    (tags.next().is_none() && token(tag)).then_some(tag)
}

pub(crate) fn supports(message: &str, feature: &str) -> bool {
    ["Supported", "Require"].into_iter().any(|key| {
        fields(message, key).any(|line| {
            line.split(',')
                .any(|item| item.trim().eq_ignore_ascii_case(feature))
        })
    })
}

pub(crate) struct Request<'a> {
    pub text: &'a str,
    pub method: &'a str,
    pub target: &'a str,
    pub from: &'a str,
    pub to: &'a str,
    pub cid: &'a str,
    pub seq: &'a str,
    pub body: &'a str,
}

impl<'a> Request<'a> {
    pub fn parse(text: &'a str) -> Result<Self, Error> {
        if text.len() > MAX_HEADER + MAX_BODY + 4 {
            return Err(Error::Protocol);
        }
        let (head, body) = text.split_once("\r\n\r\n").ok_or(Error::Protocol)?;
        if head.len() > MAX_HEADER || body.len() > MAX_BODY || !head.split("\r\n").all(valid_field)
        {
            return Err(Error::Protocol);
        }
        let mut line = head
            .lines()
            .next()
            .ok_or(Error::Protocol)?
            .split_ascii_whitespace();
        let method = line.next().filter(|v| token(v)).ok_or(Error::Protocol)?;
        let target = line.next().ok_or(Error::Protocol)?;
        if line.next() != Some("SIP/2.0")
            || line.next().is_some()
            || fields(text, "Via").next().is_none_or(|v| !valid_field(v))
        {
            return Err(Error::Protocol);
        }
        if fields(text, "Content-Length").next().is_some() {
            let length = one(text, "Content-Length").ok_or(Error::Protocol)?;
            if !length.bytes().all(|c| c.is_ascii_digit()) || length.parse() != Ok(body.len()) {
                return Err(Error::Protocol);
            }
        }
        let mut cseq = one(text, "CSeq")
            .ok_or(Error::Protocol)?
            .split_ascii_whitespace();
        let seq = cseq.next().ok_or(Error::Protocol)?;
        if seq.len() > 10
            || !seq.bytes().all(|c| c.is_ascii_digit())
            || !seq.parse::<u32>().is_ok_and(|n| n < 1 << 31)
            || cseq.next() != Some(method)
            || cseq.next().is_some()
        {
            return Err(Error::Protocol);
        }
        Ok(Self {
            text,
            method,
            target,
            seq,
            body,
            from: one(text, "From").ok_or(Error::Protocol)?,
            to: one(text, "To").ok_or(Error::Protocol)?,
            cid: one(text, "Call-ID").ok_or(Error::Protocol)?,
        })
    }

    pub fn local_identity(&self) -> &str {
        let mut values = fields(self.text, "P-Called-Party-ID");
        let Some(value) = values.next() else {
            return self.target;
        };
        if values.next().is_some() {
            return "";
        }
        let uri = match unquoted_split(value, '<') {
            Some((name, address)) => {
                let name = name.trim();
                let quoted = name.strip_prefix('"').and_then(|v| v.strip_suffix('"'));
                let valid = if let Some(text) = quoted {
                    let mut chars = text.chars();
                    let mut ok = true;
                    while let Some(c) = chars.next() {
                        if c == '"' || (c == '\\' && chars.next().is_none()) {
                            ok = false;
                            break;
                        }
                    }
                    ok
                } else {
                    name.chars()
                        .all(|c| c.is_alphanumeric() || " _.-".contains(c))
                };
                if !valid {
                    return "";
                }
                address.strip_suffix('>').unwrap_or_default()
            }
            None => value,
        };
        if uri.contains(['<', '>', ',']) || uri.contains(char::is_whitespace) {
            ""
        } else {
            uri
        }
    }

    pub fn display_number(&self) -> &str {
        // Match the multi-call privacy and length policy before producing any
        // UI or modem intent. Never take a number from a quoted display name.
        if fields(self.text, "Privacy")
            .flat_map(|v| v.split(';'))
            .any(|v| {
                ["id", "user", "header"]
                    .iter()
                    .any(|p| v.trim().eq_ignore_ascii_case(p))
            })
        {
            return "";
        }
        let value = fields(self.text, "P-Asserted-Identity")
            .next()
            .unwrap_or(self.from);
        let uri = unquoted_split(value, '<').map_or(value, |(_, uri)| uri);
        if !uri
            .get(..4)
            .is_some_and(|s| s.eq_ignore_ascii_case("sip:") || s.eq_ignore_ascii_case("tel:"))
        {
            return "";
        }
        let number = uri[4..].split(['@', '>', ';']).next().unwrap_or_default();
        let digits = number.strip_prefix('+').unwrap_or(number);
        if (1..=32).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit()) {
            number
        } else {
            ""
        }
    }

    pub fn has_sdp(&self) -> bool {
        one(self.text, "Content-Type").is_some_and(|v| {
            v.split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .eq_ignore_ascii_case("application/sdp")
        })
    }
}

pub(crate) type Status = (u16, &'static str);
pub(crate) const OK: Status = (200, "OK");
pub(crate) const TRYING: Status = (100, "Trying");
pub(crate) const RINGING: Status = (180, "Ringing");
pub(crate) const PROGRESS: Status = (183, "Session Progress");
pub(crate) const UNAVAILABLE: Status = (480, "Temporarily Unavailable");
pub(crate) const UNMATCHED: Status = (481, "Call/Transaction Does Not Exist");
pub(crate) const BUSY: Status = (486, "Busy Here");
pub(crate) const TERMINATED: Status = (487, "Request Terminated");
pub(crate) const UNACCEPTABLE: Status = (488, "Not Acceptable Here");
pub(crate) const LOOP: Status = (482, "Loop Detected");
pub(crate) const PENDING: Status = (491, "Request Pending");
pub(crate) const NOT_NOW: Status = (500, "Server Internal Error");
pub(crate) const DECLINE: Status = (603, "Decline");

pub(crate) fn reply(
    request: &str,
    (code, reason): Status,
    local_tag: Option<&str>,
    extra: &str,
    body: &str,
) -> Arc<str> {
    let mut text = String::with_capacity(256 + extra.len() + body.len());
    write!(text, "SIP/2.0 {code} {reason}\r\n").unwrap();
    for key in ["Via", "Record-Route", "From", "To", "Call-ID", "CSeq"] {
        for value in fields(request, key) {
            write!(text, "{key}: {value}").unwrap();
            if key == "To" && code != 100 && tag(value).is_none() {
                if let Some(t) = local_tag {
                    write!(text, ";tag={t}").unwrap();
                }
            }
            text.push_str("\r\n");
        }
    }
    text.push_str(extra);
    if !body.is_empty() {
        text.push_str("Content-Type: application/sdp\r\n");
    }
    write!(text, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    text.into()
}

/// Accept the session timer of an update when the peer refreshes it. This
/// side never does, so a timer that asks for that is left out: the session
/// then has no expiry here (RFC 4028 section 9).
pub(crate) fn session_timer(request: &str) -> String {
    let Some(value) = one(request, "Session-Expires") else {
        return String::new();
    };
    let refresher = value.split(';').skip(1).find_map(|part| {
        let (key, value) = part.split_once('=')?;
        key.trim()
            .eq_ignore_ascii_case("refresher")
            .then(|| value.trim())
    });
    match refresher {
        None => format!("Require: timer\r\nSession-Expires: {value};refresher=uac\r\n"),
        Some(v) if v.eq_ignore_ascii_case("uac") => {
            format!("Require: timer\r\nSession-Expires: {value}\r\n")
        }
        Some(_) => String::new(),
    }
}

/// Local termination after answering. The worker supplies the current
/// transport parameters and a fresh branch/CSeq at dispatch time.
pub struct Bye {
    pub(crate) invite: Arc<str>,
    pub(crate) tag: String,
    pub(crate) local: Ipv6Addr,
    /// Contact of the peer's last accepted update (RFC 3261 section 12.2.2).
    pub(crate) contact: Option<Arc<str>>,
}

impl Bye {
    pub const TIMEOUT_NS: u64 = 2_000_000_000;

    pub fn render(
        &self,
        port: u16,
        branch: u64,
        cseq: u32,
        security_verify: &str,
    ) -> Result<String, Error> {
        self.request("BYE", port, branch, cseq, security_verify)
    }

    /// One in-dialog request without a body, sent like the local BYE.
    fn request(
        &self,
        method: &str,
        port: u16,
        branch: u64,
        cseq: u32,
        security_verify: &str,
    ) -> Result<String, Error> {
        if port == 0 || branch >= 1 << 48 || cseq >= 1 << 31 || !valid_field(security_verify) {
            return Err(Error::InvalidArgs);
        }
        let r = Request::parse(&self.invite)?;
        let target = [
            self.contact.as_deref(),
            one(&self.invite, "Contact"),
            Some(r.from),
        ]
        .into_iter()
        .flatten()
        .find_map(|value| {
            let (_, tail) = unquoted_split(value, '<')?;
            let (uri, _) = tail.split_once('>')?;
            (!uri.is_empty() && !uri.contains(char::is_whitespace) && !uri.contains('<'))
                .then_some(uri)
        })
        .ok_or(Error::Protocol)?;
        let mut text = format!(
            "{method} {target} SIP/2.0\r\nVia: SIP/2.0/UDP {}:{port};branch=z9hG4bK{branch:x};rport\r\nMax-Forwards: 70\r\n",
            a22x_ims_core::address::host(self.local),
        );
        for value in fields(&self.invite, "Record-Route") {
            let mut quoted = false;
            let mut escaped = false;
            let mut start = 0;
            for (i, c) in value.char_indices() {
                if escaped {
                    escaped = false;
                } else if quoted && c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    quoted = !quoted;
                } else if !quoted && c == ',' {
                    write!(text, "Route: {}\r\n", value[start..i].trim()).unwrap();
                    start = i + 1;
                }
            }
            if quoted {
                return Err(Error::Protocol);
            }
            write!(text, "Route: {}\r\n", value[start..].trim()).unwrap();
        }
        let local = r.to.split_once(";tag=").map_or(r.to, |(prefix, _)| prefix);
        write!(
            text,
            "From: {local};tag={}\r\nTo: {}\r\nCall-ID: {}\r\nCSeq: {cseq} {method}\r\n\
             Security-Verify: {security_verify}\r\nProxy-Require: sec-agree\r\nRequire: sec-agree\r\n\
             Content-Length: 0\r\n\r\n",
            self.tag, r.from, r.cid,
        ).unwrap();
        Ok(text)
    }
}

/// RFC 5057 probe of an answered call: one in-dialog OPTIONS, routed like
/// the local BYE, without a body or session timer lines. The worker supplies
/// the transport parameters and a fresh branch; the call owns the CSeq.
pub struct Probe {
    pub(crate) dialog: Bye,
    pub(crate) cseq: u32,
}

impl Probe {
    pub fn cseq(&self) -> u32 {
        self.cseq
    }

    pub fn render(&self, port: u16, branch: u64, security_verify: &str) -> Result<String, Error> {
        self.dialog
            .request("OPTIONS", port, branch, self.cseq, security_verify)
    }
}

/// Status, CSeq number and method of a final or provisional response.
pub(crate) fn response(text: &str) -> Option<(u16, u32, &str)> {
    let line = text.split("\r\n").next()?;
    let mut parts = line.strip_prefix("SIP/2.0 ")?.split(' ');
    let code = parts.next().filter(|c| c.len() == 3)?.parse().ok()?;
    let mut cseq = one(text, "CSeq")?.split_ascii_whitespace();
    let seq = cseq.next()?.parse().ok()?;
    let method = cseq.next()?;
    cseq.next().is_none().then_some((code, seq, method))
}
