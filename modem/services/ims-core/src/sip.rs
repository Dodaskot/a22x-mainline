use crate::Error;
use std::borrow::Cow;

pub const MAX_HEADER: usize = 16_384;
pub const MAX_BODY: usize = 65_535;

pub(crate) fn head(text: &str) -> &str {
    let h = text.split_once("\r\n\r\n").map_or(text, |(h, _)| h);
    h.split_once("\n\n").map_or(h, |(h, _)| h)
}

/// Return bounded logical header lines for parsing structured SIP fields.
/// Line folding applies only to the headers, never to the message body.
pub fn unfolded_headers(text: &str) -> Option<Cow<'_, str>> {
    let block = head(text);
    (block.len() <= MAX_HEADER).then(|| unfold(block))
}

/// Only the header region may be unfolded. Preserve borrowed values on the usual path.
pub(crate) fn unfold(h: &str) -> Cow<'_, str> {
    if !h.contains("\r\n ") && !h.contains("\r\n\t") {
        return Cow::Borrowed(h);
    }
    let mut out = String::with_capacity(h.len());
    for (n, line) in h.split("\r\n").enumerate() {
        if n != 0 && line.starts_with([' ', '\t']) {
            out.push(' ');
            out.push_str(line.trim_start_matches([' ', '\t']));
        } else {
            if n != 0 {
                out.push_str("\r\n");
            }
            out.push_str(line);
        }
    }
    Cow::Owned(out)
}

pub(crate) fn long_name(name: &str) -> &str {
    if name.len() != 1 {
        return name;
    }
    match name.as_bytes()[0].to_ascii_lowercase() {
        b'v' => "Via",
        b'f' => "From",
        b't' => "To",
        b'i' => "Call-ID",
        b'l' => "Content-Length",
        b'c' => "Content-Type",
        b'm' => "Contact",
        b'k' => "Supported",
        b'o' => "Event",
        _ => name,
    }
}

fn fields(text: &str) -> impl Iterator<Item = (&str, &str)> {
    head(text)
        .lines()
        .take_while(|line| !line.is_empty())
        .filter_map(|line| {
            let (key, value) = line.split_once(':')?;
            Some((key.trim_end_matches([' ', '\t']), value.trim()))
        })
}

/// Literal header name, case insensitive. Never searches a message body.
pub fn header<'a>(text: &'a str, name: &str) -> &'a str {
    fields(text)
        .find_map(|(key, value)| key.eq_ignore_ascii_case(name).then_some(value))
        .unwrap_or_default()
}

pub fn headers<'a>(text: &'a str, name: &'a str) -> impl Iterator<Item = &'a str> {
    fields(text).filter_map(move |(key, value)| key.eq_ignore_ascii_case(name).then_some(value))
}

/// Match long and compact spellings in wire order, e.g. for an ordered Via list.
pub fn headers_with_compact<'a>(text: &'a str, name: &'a str) -> impl Iterator<Item = &'a str> {
    fields(text).filter_map(move |(key, value)| {
        long_name(key)
            .eq_ignore_ascii_case(long_name(name))
            .then_some(value)
    })
}

pub(crate) fn single<'a>(text: &'a str, name: &'static str) -> Result<&'a str, Error> {
    let mut values = headers_with_compact(text, name);
    let value = values
        .next()
        .filter(|v| !v.is_empty())
        .ok_or(Error::Incomplete)?;
    if values.next().is_some() {
        return Err(Error::Ambiguous);
    }
    if value.contains(['\r', '\n', '\0']) {
        return Err(Error::InvalidHeader);
    }
    Ok(value)
}

pub fn status(text: &str) -> u16 {
    let Some(rest) = text.strip_prefix("SIP/2.0 ") else {
        return 0;
    };
    let Some(code) = rest.get(..3) else { return 0 };
    if !matches!(code.as_bytes()[0], b'1'..=b'6')
        || !code.as_bytes()[1..].iter().all(u8::is_ascii_digit)
    {
        return 0;
    }
    let tail = &rest[3..];
    if tail.is_empty() || tail.starts_with([' ', '\n']) || tail.starts_with("\r\n") {
        code.parse().unwrap_or_default()
    } else {
        0
    }
}

pub(crate) fn parse_cseq(value: &str) -> Option<(u32, &str)> {
    let (n, method) = value.split_once([' ', '\t'])?;
    let method = method.trim_start_matches([' ', '\t']);
    if n.len() > 10 || !digits(n) || !valid_method(method) {
        return None;
    }
    Some((n.parse().ok()?, method))
}

pub(crate) fn digits(s: &str) -> bool {
    !s.is_empty() && s.as_bytes().iter().all(u8::is_ascii_digit)
}

pub(crate) fn token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".!%*_+~'-".contains(&c))
}

pub(crate) fn valid_method(s: &str) -> bool {
    s.len() <= 32
        && token(s)
        && s.as_bytes()[0].is_ascii_uppercase()
        && !s.bytes().any(|c| c.is_ascii_lowercase())
}

pub fn subscription_packet(text: &str) -> bool {
    if text.starts_with("NOTIFY ") {
        return headers_with_compact(text, "Event")
            .next()
            .is_some_and(|event| {
                event
                    .split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .eq_ignore_ascii_case("reg")
            });
    }
    text.starts_with("SIP/2.0 ")
        && matches!(parse_cseq(header(text, "CSeq")), Some((_, "SUBSCRIBE")))
}

pub fn transaction_key(message: &str) -> (&str, &str, &str) {
    (
        headers_with_compact(message, "Call-ID")
            .next()
            .unwrap_or_default(),
        header(message, "CSeq"),
        headers_with_compact(message, "Via")
            .next()
            .unwrap_or_default(),
    )
}

pub(crate) fn branch(via: &str) -> Option<&str> {
    // Whitespace before a Via list separator belongs to the delimiter.
    let first = via.split(',').next()?.trim_end_matches([' ', '\t']);
    let mut values = first.split(';').filter_map(|part| {
        let (key, val) = part.trim_start_matches([' ', '\t']).split_once('=')?;
        key.trim_end()
            .eq_ignore_ascii_case("branch")
            .then_some((key, val))
    });
    let (key, value) = values.next()?;
    if key.len() != "branch".len() || values.next().is_some() || !token(value) {
        return None;
    }
    Some(value)
}

pub(crate) struct Transaction<'a> {
    pub call: &'a str,
    pub cseq: &'a str,
    pub branch: &'a str,
}

impl<'a> Transaction<'a> {
    pub fn parse(text: &'a str, withdrawal: bool) -> Result<Self, Error> {
        let call = single(text, "Call-ID")?;
        let cseq = single(text, "CSeq")?;
        let mut vias = headers_with_compact(text, "Via");
        let via = vias.next().ok_or(Error::Incomplete)?;
        if withdrawal && (vias.next().is_some() || via.contains(',')) {
            return Err(Error::Ambiguous);
        }
        let branch = branch(via).ok_or(Error::InvalidHeader)?;
        Ok(Self { call, cseq, branch })
    }

    pub fn matches(&self, response: &str, withdrawal: bool) -> bool {
        if status(response) < 200 || (withdrawal && !response.contains("\r\n\r\n")) {
            return false;
        }
        let h = head(response);
        if h.len() > MAX_HEADER || h.contains('\0') {
            return false;
        }
        let h = if withdrawal {
            let Ok(h) = crate::withdrawal_head(response) else {
                return false;
            };
            h
        } else {
            unfold(h)
        };
        Transaction::parse(&h, withdrawal)
            .is_ok_and(|r| self.call == r.call && self.cseq == r.cseq && self.branch == r.branch)
    }
}

/// A final is associated only by its top Via branch, Call-ID and entire CSeq.
/// Reject ambiguous singleton headers even for positive registration.
pub fn matches_response(request: &str, response: &str) -> bool {
    let withdrawal = request.starts_with("REGISTER ") && header(request, "Expires") == "0";
    if head(request).len() > MAX_HEADER {
        return false;
    }
    Transaction::parse(request, withdrawal).is_ok_and(|tx| tx.matches(response, withdrawal))
}

/// Match a queued CANCEL against a pending incoming INVITE before sending a final.
pub fn matches_cancel(invite: &str, cancel: &str) -> bool {
    if !invite.starts_with("INVITE ") || !cancel.starts_with("CANCEL ") {
        return false;
    }
    let (Ok(i), Ok(c)) = (
        Transaction::parse(invite, false),
        Transaction::parse(cancel, false),
    ) else {
        return false;
    };
    matches!((parse_cseq(i.cseq), parse_cseq(c.cseq)),
        (Some((a, "INVITE")), Some((b, "CANCEL"))) if a == b)
        && i.call == c.call
        && i.branch == c.branch
}
