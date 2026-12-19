//! Borrow normalized SIP fields for the outgoing dialog. Route fields are
//! separated outside quoted labels and angle brackets only. The caller owns
//! the packet and the reusable scratch list for the duration of dispatch.
use crate::{cp, outgoing, sip, worker::Error};

fn single<'a>(message: &'a str, name: &'static str) -> Result<Option<&'a str>, Error> {
    let mut fields = sip::headers_with_compact(message, name);
    let value = fields.next();
    if fields.next().is_some() || value == Some("") {
        return Err(Error::Protocol);
    }
    Ok(value)
}
fn required<'a>(message: &'a str, name: &'static str) -> Result<&'a str, Error> {
    single(message, name)?.ok_or(Error::Protocol)
}
fn sequence(s: &str) -> Result<u32, Error> {
    if s.len() > 10 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Error::Protocol);
    }
    s.parse::<u32>()
        .ok()
        .filter(|n| *n <= i32::MAX as u32)
        .ok_or(Error::Protocol)
}
fn positive_sequence(s: &str) -> Result<u32, Error> {
    let value = sequence(s)?;
    (value > 0).then_some(value).ok_or(Error::Protocol)
}

fn each<'a>(
    field: &'a str,
    delimiter: u8,
    mut consume: impl FnMut(&'a str) -> Result<(), Error>,
) -> Result<(), Error> {
    let (mut quote, mut escaped, mut angle) = (false, false, false);
    let mut start = 0;
    for (offset, byte) in field.bytes().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        if quote && byte == b'\\' {
            escaped = true;
            continue;
        }
        if byte == b'"' {
            quote = !quote;
            continue;
        }
        if !quote {
            match byte {
                b'<' if !angle => angle = true,
                b'>' if angle => angle = false,
                b'<' | b'>' => return Err(Error::Protocol),
                b if b == delimiter && !angle => {
                    consume(field[start..offset].trim())?;
                    start = offset + 1;
                }
                _ => {}
            }
        }
    }
    if quote || escaped || angle {
        return Err(Error::Protocol);
    }
    consume(field[start..].trim())
}
fn parameter<'a>(field: &'a str, key: &str) -> Result<Option<&'a str>, Error> {
    let mut first = true;
    let mut found = None;
    each(field, b';', |part| {
        if first {
            first = false;
            return Ok(());
        }
        let (k, v) = part.split_once('=').unwrap_or((part, ""));
        if k.trim().eq_ignore_ascii_case(key) {
            if found.is_some()
                || v.is_empty()
                || v.len() > 256
                || !v
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".!%*_+~'-".contains(&b))
            {
                return Err(Error::Protocol);
            }
            found = Some(v);
        }
        Ok(())
    })?;
    Ok(found)
}
fn contact(field: &str) -> Result<&str, Error> {
    let mut count = 0;
    each(field, b',', |_| {
        count += 1;
        Ok(())
    })?;
    if count != 1 {
        return Err(Error::Protocol);
    }
    let uri = if let Some((_, tail)) = field.rsplit_once('<') {
        tail.split_once('>').ok_or(Error::Protocol)?.0
    } else {
        field.split(';').next().ok_or(Error::Protocol)?
    };
    if uri.get(..4).is_none_or(|s| !s.eq_ignore_ascii_case("sip:"))
        || uri.len() <= 4
        || !uri
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'<' | b'>' | b'"'))
    {
        return Err(Error::Protocol);
    }
    Ok(uri)
}
fn validate(message: &str) -> Result<(&str, &str), Error> {
    let (head, body) = message.split_once("\r\n\r\n").ok_or(Error::Protocol)?;
    if head.len() > sip::MAX_HEADER || body.len() > sip::MAX_BODY || message.contains('\0') {
        return Err(Error::Protocol);
    }
    for (i, line) in head.split("\r\n").enumerate() {
        if i >= 160
            || line.contains(['\n', '\r'])
            || (i > 0 && (line.starts_with([' ', '\t']) || !line.contains(':')))
        {
            return Err(Error::Protocol);
        }
    }
    if let Some(length) = single(head, "Content-Length")? {
        if !length.bytes().all(|b| b.is_ascii_digit())
            || length.parse::<usize>().ok() != Some(body.len())
        {
            return Err(Error::Protocol);
        }
    }
    Ok((head, body))
}

fn list<'a>(head: &'a str, name: &'static str, scratch: &mut Vec<&'a str>) -> Result<(), Error> {
    scratch.clear();
    for field in sip::headers_with_compact(head, name) {
        each(field, b',', |part| {
            if part.is_empty() {
                return Err(Error::Protocol);
            }
            if scratch.len() == 64 {
                return Err(Error::TooMany);
            }
            scratch.push(part);
            Ok(())
        })?;
    }
    Ok(())
}

pub fn response<'a>(
    message: &'a str,
    routes: &'a mut Vec<&'a str>,
) -> Result<outgoing::Response<'a>, Error> {
    let (head, body) = validate(message)?;
    let status = sip::status(message);
    if status == 0 {
        return Err(Error::Protocol);
    }
    let mut cseq = required(head, "CSeq")?.split_ascii_whitespace();
    let (Some(seq), Some(method), None) = (cseq.next(), cseq.next(), cseq.next()) else {
        return Err(Error::Protocol);
    };
    let from_tag = parameter(required(head, "From")?, "tag")?.ok_or(Error::Protocol)?;
    let to_tag = parameter(required(head, "To")?, "tag")?;
    let via = required(head, "Via")?;
    if via.contains(',') {
        return Err(Error::Protocol);
    }
    let via_branch = parameter(via, "branch")?.ok_or(Error::Protocol)?;
    list(head, "Record-Route", routes)?;
    Ok(outgoing::Response {
        call_id: required(head, "Call-ID")?,
        via_branch,
        from_tag,
        to_tag,
        cseq: positive_sequence(seq)?,
        method,
        status,
        rseq: single(head, "RSeq")?.map(positive_sequence).transpose()?,
        contact_uri: single(head, "Contact")?.map(contact).transpose()?,
        record_routes: routes,
        body,
        remote: cp::sdp_endpoint(body),
        session_expires: single(head, "Session-Expires")?,
        raw: message,
    })
}

pub fn request<'a>(
    message: &'a str,
    vias: &'a mut Vec<&'a str>,
    answer_sdp: Option<&'a str>,
) -> Result<outgoing::Request<'a>, Error> {
    parse_request(message, vias, answer_sdp, false)
}

/// Only for BYE in an established outgoing dialog. A missing From tag
/// cannot match the established remote tag, but permits a 481 response.
/// Empty, malformed and ambiguous tags are still protocol errors.
pub fn active_bye<'a>(
    message: &'a str,
    vias: &'a mut Vec<&'a str>,
) -> Result<outgoing::Request<'a>, Error> {
    parse_request(message, vias, None, true)
}

fn parse_request<'a>(
    message: &'a str,
    vias: &'a mut Vec<&'a str>,
    answer_sdp: Option<&'a str>,
    active_bye: bool,
) -> Result<outgoing::Request<'a>, Error> {
    let (head, body) = validate(message)?;
    let (method, uri) = head
        .split("\r\n")
        .next()
        .and_then(|line| line.strip_suffix(" SIP/2.0"))
        .and_then(|line| line.split_once(' '))
        .ok_or(Error::Protocol)?;
    if uri.is_empty() || uri.contains([' ', '\t']) || method.is_empty() {
        return Err(Error::Protocol);
    }
    if active_bye && method != "BYE" {
        return Err(Error::Protocol);
    }
    let cseq = required(head, "CSeq")?;
    let mut words = cseq.split_ascii_whitespace();
    // A peer may choose zero for its initial INVITE. Keep its exact CSeq
    // for queued CANCEL and ACK just as the incoming dialog parser does.
    sequence(words.next().ok_or(Error::Protocol)?)?;
    if words.next() != Some(method) || words.next().is_some() {
        return Err(Error::Protocol);
    }
    let from = required(head, "From")?;
    let to = required(head, "To")?;
    list(head, "Via", vias)?;
    if vias.is_empty() {
        return Err(Error::Protocol);
    }
    Ok(outgoing::Request {
        call_id: required(head, "Call-ID")?,
        vias,
        from,
        to,
        from_tag: match parameter(from, "tag")? {
            Some(tag) => tag,
            None if active_bye => "",
            None => return Err(Error::Protocol),
        },
        to_tag: parameter(to, "tag")?.unwrap_or(""),
        cseq,
        method,
        body,
        answer_sdp,
        remote: cp::sdp_endpoint(body),
        session_expires: single(head, "Session-Expires")?,
    })
}
