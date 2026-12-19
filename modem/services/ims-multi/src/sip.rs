//! Dialog-local SIP checks. Transaction identity does not depend on a display
//! name, an address embedded in a quoted field or a substring of a branch.
use super::{Error, Packet, Result};
use std::fmt::Write;

pub(crate) const MAX_PACKET: usize = 65_535;

pub(crate) fn field(value: &str) -> bool {
    !value.is_empty() && value.len() <= 8192 && !value.contains(['\0', '\r', '\n'])
}

pub(crate) fn packet(value: &str) -> bool {
    let head = value.split_once("\r\n\r\n").map_or(value, |(h, _)| h);
    !value.is_empty()
        && value.len() <= MAX_PACKET
        && head
            .split("\r\n")
            .all(|line| !line.contains(['\0', '\r', '\n']))
}

pub(crate) fn body(message: &str) -> &str {
    message.split_once("\r\n\r\n").map_or("", |(_, b)| b)
}

pub(crate) fn fields<'a>(message: &'a str, name: &'static str) -> impl Iterator<Item = &'a str> {
    message
        .split("\r\n")
        .skip(1)
        .take_while(|line| !line.is_empty())
        .filter_map(move |line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case(name).then(|| value.trim())
        })
}

pub(crate) fn header<'a>(message: &'a str, name: &'static str) -> &'a str {
    fields(message, name).next().unwrap_or("")
}

pub(crate) fn optional<'a>(message: &'a str, name: &'static str) -> Result<Option<&'a str>> {
    let mut values = fields(message, name);
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if !field(value) || values.next().is_some() {
        return Err(Error::Protocol);
    }
    Ok(Some(value))
}

pub(crate) fn one<'a>(message: &'a str, name: &'static str) -> Result<&'a str> {
    optional(message, name)?.ok_or(Error::Protocol)
}

pub(crate) fn status(message: &str) -> Option<u16> {
    let raw = message
        .strip_prefix("SIP/2.0 ")?
        .split([' ', '\r', '\n'])
        .next()?;
    if raw.len() != 3 || !digits(raw, 3) {
        return None;
    }
    raw.parse().ok().filter(|n| (100..700).contains(n))
}

pub(crate) fn digits(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && s.bytes().all(|c| c.is_ascii_digit())
}

pub(crate) fn token(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"!%*+.~_\x60'-".contains(&c))
}

/// Split only outside quoted strings. As in the original worker, ignore
/// an unterminated quoted tail rather than treating it as a valid item.
pub(crate) fn parts(value: &str, sep: u8) -> impl Iterator<Item = &str> {
    let mut rest = Some(value);
    std::iter::from_fn(move || {
        let text = rest.take()?;
        let (mut quote, mut escape) = (false, false);
        for (i, c) in text.bytes().enumerate() {
            if escape {
                escape = false;
            } else if quote && c == b'\\' {
                escape = true;
            } else if c == b'"' {
                quote = !quote;
            } else if !quote && c == sep {
                rest = Some(&text[i + 1..]);
                return Some(text[..i].trim());
            }
        }
        (!quote).then(|| text.trim())
    })
}

pub(crate) fn tag(value: &str) -> Result<Option<&str>> {
    let tail = value.rsplit('>').next().unwrap_or_default();
    let mut result = None;
    for part in parts(tail, b';') {
        let (name, value) = part.split_once('=').unwrap_or((part, ""));
        if name.trim().eq_ignore_ascii_case("tag") {
            let item = value.trim();
            if result.is_some() || !token(item, 256) {
                return Err(Error::Protocol);
            }
            result = Some(item);
        }
    }
    Ok(result)
}

pub(crate) fn seq(message: &str, method: &str) -> Result<u32> {
    let (n, rest) = one(message, "CSeq")?
        .split_once([' ', '\t'])
        .ok_or(Error::Protocol)?;
    if !digits(n, 10) || rest.trim_start_matches([' ', '\t']) != method {
        return Err(Error::Protocol);
    }
    n.parse()
        .ok()
        .filter(|n| *n < (1u32 << 31))
        .ok_or(Error::Protocol)
}

pub(crate) fn uri(message: &str) -> Result<&str> {
    let (_, tail) = message.split_once(' ').ok_or(Error::Protocol)?;
    let (uri, _) = tail.split_once(' ').ok_or(Error::Protocol)?;
    if !field(uri) || uri.contains(char::is_whitespace) {
        return Err(Error::Protocol);
    }
    Ok(uri)
}

fn via(message: &str) -> &str {
    let full = header(message, "Via");
    if full.is_empty() {
        header(message, "v")
    } else {
        full
    }
}

pub(crate) fn branch(message: &str) -> Result<&str> {
    let first = parts(via(message), b',').next().ok_or(Error::Protocol)?;
    let mut value = None;
    for part in parts(first, b';') {
        let (k, v) = part.split_once('=').unwrap_or((part, ""));
        if k.eq_ignore_ascii_case("branch") {
            if value.is_some()
                || !v
                    .strip_prefix("z9hG4bK")
                    .is_some_and(|suffix| token(suffix, 8192))
            {
                return Err(Error::Protocol);
            }
            value = Some(v);
        }
    }
    value.ok_or(Error::Protocol)
}

fn sent_by(message: &str) -> Option<&str> {
    let top = parts(via(message), b',').next()?;
    let (protocol, host) = parts(top, b';').next()?.split_once([' ', '\t'])?;
    if !protocol.get(..8)?.eq_ignore_ascii_case("SIP/2.0/")
        || protocol.len() == 8
        || !protocol[8..].bytes().all(|c| c.is_ascii_alphanumeric())
    {
        return None;
    }
    let host = host.trim();
    (!host.is_empty() && !host.contains(char::is_whitespace)).then_some(host)
}

pub(crate) fn same_cancel(invite: &str, cancel: &str) -> Result<bool> {
    Ok(sent_by(invite)
        .zip(sent_by(cancel))
        .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
        && branch(invite).is_ok_and(|b| branch(cancel) == Ok(b))
        && seq(invite, "INVITE")? == seq(cancel, "CANCEL")?
        && one(invite, "From")? == one(cancel, "From")?
        && one(invite, "To")? == one(cancel, "To")?
        && uri(invite)? == uri(cancel)?)
}

pub(crate) fn matches_response(request: &str, response: &str) -> bool {
    status(response).is_some_and(|n| n >= 200)
        && branch(request).is_ok_and(|b| branch(response) == Ok(b))
        && one(response, "Call-ID") == Ok(header(request, "Call-ID"))
        && one(response, "CSeq") == Ok(header(request, "CSeq"))
}

pub(crate) fn same_tags(first: &str, other: &str) -> bool {
    ["From", "To"].iter().all(|name| {
        one(first, name)
            .and_then(tag)
            .is_ok_and(|t| one(other, name).and_then(tag) == Ok(t))
    })
}

/// Same transaction with a changed body is absorbed, never replayed or
/// interpreted as a second command.
pub(crate) fn same_request(first: &str, other: &str) -> bool {
    first.split("\r\n").next() == other.split("\r\n").next()
        && via(first) == via(other)
        && ["Call-ID", "CSeq", "From", "To"]
            .iter()
            .all(|name| header(first, name) == header(other, name))
}

fn sip_address(uri: &str) -> bool {
    uri.len() > 4
        && uri.get(..4).is_some_and(|v| v.eq_ignore_ascii_case("sip:"))
        && !uri.contains(['<', '>'])
        && !uri.contains(char::is_whitespace)
}

pub(crate) fn target(message: &str) -> Result<Option<&str>> {
    let Some(value) = optional(message, "Contact")? else {
        return Ok(None);
    };
    let uri = if let Some((display, rest)) = value.split_once('<') {
        let (uri, tail) = rest.split_once('>').ok_or(Error::Protocol)?;
        let tail = tail.trim_start_matches([' ', '\t']);
        if display.contains(['>', ','])
            || tail.contains(['<', '>', ','])
            || !(tail.is_empty() || tail.starts_with(';'))
        {
            return Err(Error::Protocol);
        }
        uri
    } else {
        if value.contains([',', ';']) {
            return Err(Error::Protocol);
        }
        value
    };
    if !sip_address(uri) {
        return Err(Error::Protocol);
    }
    Ok(Some(uri))
}

pub(crate) fn routes(message: &str, incoming: bool) -> Result<Vec<String>> {
    let mut routes = Vec::new();
    for field in fields(message, "Record-Route") {
        let mut entries = parts(field, b',').peekable();
        if entries.peek().is_none() {
            return Err(Error::Protocol);
        }
        for item in entries {
            let (display, rest) = item.split_once('<').ok_or(Error::Protocol)?;
            let (uri, tail) = rest.split_once('>').ok_or(Error::Protocol)?;
            let loose = uri.split(';').skip(1).any(|p| {
                p.split('=')
                    .next()
                    .is_some_and(|name| name.eq_ignore_ascii_case("lr"))
            });
            if display.contains('>')
                || !sip_address(uri)
                || !loose
                || !(tail.is_empty() || tail.starts_with(';') && tail.len() > 1)
                || tail.contains(['<', '>'])
                || tail.contains(char::is_whitespace)
            {
                return Err(Error::Protocol);
            }
            routes.push(item.to_owned());
        }
    }
    if !incoming {
        routes.reverse();
    }
    Ok(routes)
}

fn display_name(name: &str) -> bool {
    if let Some(quoted) = name.strip_prefix('"').and_then(|v| v.strip_suffix('"')) {
        let mut escaped = false;
        for c in quoted.chars() {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                return false;
            }
        }
        !escaped
    } else {
        name.chars()
            .all(|c| c.is_alphanumeric() || " _.-".contains(c))
    }
}

pub(crate) fn remote_id(message: &str) -> &str {
    let Ok(value) = optional(message, "P-Called-Party-ID") else {
        return "";
    };
    let Some(value) = value else {
        return uri(message).unwrap_or("");
    };
    let id = if let Some((name, tail)) = value.rsplit_once('<') {
        if !display_name(name.trim_end()) {
            return "";
        }
        tail.strip_suffix('>').unwrap_or("")
    } else {
        value
    };
    if id.contains(['<', '>', ',']) || id.contains(char::is_whitespace) {
        ""
    } else {
        id
    }
}

pub(crate) fn display_number(message: &str) -> &str {
    if fields(message, "Privacy")
        .flat_map(|v| v.split(';'))
        .any(|part| {
            ["id", "user", "header"]
                .iter()
                .any(|name| part.trim().eq_ignore_ascii_case(name))
        })
    {
        return "";
    }
    let from = header(message, "P-Asserted-Identity");
    let from = if from.is_empty() {
        header(message, "From")
    } else {
        from
    };
    for part in std::iter::once(from).chain(from.match_indices('<').map(|(i, _)| &from[i + 1..])) {
        if !part
            .get(..4)
            .is_some_and(|p| p.eq_ignore_ascii_case("tel:") || p.eq_ignore_ascii_case("sip:"))
        {
            continue;
        }
        let number = part[4..].split(['@', ';', '>']).next().unwrap_or_default();
        if digits(number.strip_prefix('+').unwrap_or(number), 32) {
            return number;
        }
    }
    ""
}

pub(crate) fn sdp_body(message: &str) -> Result<&str> {
    let kind = one(message, "Content-Type")?
        .split(';')
        .next()
        .unwrap_or_default();
    if !kind.trim().eq_ignore_ascii_case("application/sdp") {
        return Err(Error::Protocol);
    }
    Ok(body(message))
}

#[derive(Clone, Copy)]
pub(crate) struct Lifetime {
    pub seconds: u64,
    pub uac: bool,
}

impl Lifetime {
    pub fn lines(self) -> String {
        let role = if self.uac { "uac" } else { "uas" };
        format!(
            "Supported: timer\r\nSession-Expires: {};refresher={role}\r\n",
            self.seconds
        )
    }
}

/// Timeout denotes the distinct 422 / Min-SE case.
pub(crate) fn lifetime(message: &str) -> Result<Option<Lifetime>> {
    let Some(value) = optional(message, "Session-Expires")? else {
        return Ok(None);
    };
    let (n, role) = value
        .split_once(';')
        .map_or((value, "refresher=uac"), |(n, role)| {
            (n.trim_end(), role.trim_start())
        });
    if !digits(n, 8) {
        return Err(Error::Protocol);
    }
    let uac = if role.eq_ignore_ascii_case("refresher=uac") {
        true
    } else if role.eq_ignore_ascii_case("refresher=uas") {
        false
    } else {
        return Err(Error::Protocol);
    };
    let seconds = n.parse().map_err(|_| Error::Protocol)?;
    if seconds < 90 {
        return Err(Error::Timeout);
    }
    Ok(Some(Lifetime { seconds, uac }))
}

pub(crate) fn reply(
    message: &str,
    code: u16,
    extra: &str,
    body: &str,
    tag: Option<&str>,
) -> Packet {
    let reason = match code {
        100 => "Trying",
        180 => "Ringing",
        200 => "OK",
        400 => "Bad Request",
        420 => "Bad Extension",
        422 => "Session Interval Too Small",
        480 => "Temporarily Unavailable",
        481 => "Call/Transaction Does Not Exist",
        486 => "Busy Here",
        487 => "Request Terminated",
        488 => "Not Acceptable Here",
        491 => "Request Pending",
        500 => "Server Internal Error",
        504 => "Server Time-out",
        580 => "Precondition Failure",
        _ => unreachable!("internal reply code"),
    };
    let mut msg = format!("SIP/2.0 {code} {reason}\r\n");
    for key in ["Via", "Record-Route"] {
        for value in fields(message, key) {
            let _ = write!(msg, "{key}: {value}\r\n");
        }
    }
    let to = header(message, "To");
    let _ = write!(msg, "From: {}\r\nTo: {to}", header(message, "From"));
    if let Some(t) = tag.filter(|_| !to.contains("tag=") && code != 100) {
        let _ = write!(msg, ";tag={t}");
    }
    let _ = write!(
        msg,
        "\r\nCall-ID: {}\r\nCSeq: {}\r\n{extra}",
        header(message, "Call-ID"),
        header(message, "CSeq")
    );
    if !body.is_empty() {
        msg.push_str("Content-Type: application/sdp\r\n");
    }
    let _ = write!(msg, "Content-Length: {}\r\n\r\n{body}", body.len());
    msg.into()
}
