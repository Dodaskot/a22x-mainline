//! SUBSCRIBE wire format and NOTIFY validation shared by both slots.
use crate::{Endpoint, Error, Transport};
use a22x_ims_core::headers_with_compact as headers;
use std::fmt::Write;
use std::net::Ipv6Addr;

pub(crate) fn header<'a>(msg: &'a str, name: &'static str) -> &'a str {
    headers(msg, name).next().unwrap_or_default()
}

pub(crate) fn check_headers(msg: &str) -> Result<(), Error> {
    let head = msg.split_once("\r\n\r\n").map_or(msg, |(head, _)| head);
    if head.lines().any(|line| line.contains(['\0', '\r'])) {
        return Err(Error::Protocol);
    }
    Ok(())
}

/// Only SIP URIs are supported for reg-event. Preserve URI parameters inside
/// angle brackets and discard display names and outer header parameters.
pub(crate) fn uri(field: &str) -> Option<&str> {
    if field.bytes().any(|b| b.is_ascii_control()) {
        return None;
    }
    let value = match field.split_once('<') {
        Some((before, rest)) => {
            let (inner, after) = rest.split_once('>')?;
            if before.contains('>') || after.contains(['<', '>']) {
                return None;
            }
            inner
        }
        None => field,
    };
    (value.len() > 4
        && value.get(..4)?.eq_ignore_ascii_case("sip:")
        && !value.contains(['<', '>', ','])
        && !value.contains(char::is_whitespace))
    .then_some(value)
}

pub(crate) fn param<'a>(value: &'a str, name: &str) -> &'a str {
    // A SIP URI may itself contain a tag, branch, or id parameter.
    let outer = value.rsplit_once('>').map_or(value, |(_, tail)| tail);
    outer
        .split(';')
        .find_map(|part| {
            let (key, value) = part.split_once('=')?;
            if !key.trim().eq_ignore_ascii_case(name) {
                return None;
            }
            let first = value
                .trim_start()
                .split(|c: char| c == ',' || c.is_whitespace())
                .next()?;
            (!first.is_empty()).then_some(first)
        })
        .unwrap_or_default()
}

pub(crate) fn num(value: &str) -> Option<u32> {
    if !(1..=10).contains(&value.len()) || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value.parse().ok().filter(|n| *n <= i32::MAX as u32)
}

pub(crate) fn notify_seq(msg: &str) -> Option<u32> {
    let prefix = header(msg, "CSeq").strip_suffix("NOTIFY")?;
    let digits = prefix.trim_end();
    if digits.len() == prefix.len() {
        return None;
    }
    num(digits)
}

pub(crate) fn token(value: &str) -> &str {
    value
        .split_once(';')
        .map_or(value, |(first, _)| first)
        .trim()
}

/// Detect duplicates even when the long and compact spellings are mixed.
pub(crate) fn body(msg: &str) -> Result<&str, Reply> {
    const UNIQUE: [&str; 8] = [
        "Call-ID",
        "From",
        "To",
        "CSeq",
        "Event",
        "Subscription-State",
        "Content-Type",
        "Content-Length",
    ];
    let body = msg.split_once("\r\n\r\n").map_or("", |(_, body)| body);
    if UNIQUE.iter().any(|key| headers(msg, key).nth(1).is_some())
        || headers(msg, "Content-Length")
            .next()
            .is_some_and(|len| num(len).map(|n| n as usize) != Some(body.len()))
    {
        return Err(Reply::BadRequest);
    }
    if !body.is_empty()
        && !token(header(msg, "Content-Type")).eq_ignore_ascii_case("application/reginfo+xml")
    {
        return Err(Reply::BadMedia);
    }
    Ok(body)
}

pub(crate) fn record_routes(msg: &str) -> Option<Vec<String>> {
    headers(msg, "Record-Route")
        .flat_map(|line| line.split(','))
        .map(|part| {
            let route = part.trim();
            uri(route)?;
            Some(route.to_owned())
        })
        .collect()
}

fn loose(route: &str) -> bool {
    route.split(';').skip(1).any(|p| {
        p.split(['?', '='])
            .next()
            .is_some_and(|name| name.eq_ignore_ascii_case("lr"))
    })
}

pub(crate) fn random_hex<const N: usize>(transport: &mut impl Transport) -> Result<String, Error> {
    const DIGITS: &[u8] = b"0123456789abcdef";
    let mut bytes = [0; N];
    transport.entropy(&mut bytes)?;
    let mut text = String::with_capacity(N * 2);
    for b in bytes {
        text.push(DIGITS[(b >> 4) as usize] as char);
        text.push(DIGITS[(b & 15) as usize] as char);
    }
    Ok(text)
}

pub(crate) struct Request<'a> {
    pub endpoint: Endpoint<'a>,
    pub aor: &'a str,
    pub address: &'a str,
    pub routes: &'a [String],
    pub remote: &'a str,
    pub local_tag: &'a str,
    pub remote_tag: &'a str,
    pub call_id: &'a str,
    pub seq: u32,
    pub branch: &'a str,
    pub expires: u32,
}

impl Request<'_> {
    pub fn render(self) -> Result<String, Error> {
        let Endpoint {
            me,
            ps,
            routes,
            server,
        } = self.endpoint;
        let me: Ipv6Addr = me.parse().map_err(|_| Error::InvalidArgs)?;
        if ps == 0 || server.contains(['\r', '\n', '\0']) {
            return Err(Error::InvalidArgs);
        }
        let (target, routes) = if self.remote_tag.is_empty() {
            (self.aor, routes)
        } else {
            (self.remote, self.routes)
        };
        let strict = match routes.first() {
            Some(first) => Some(uri(first.trim()).ok_or(Error::InvalidArgs)?).filter(|r| !loose(r)),
            None => None,
        };
        let mut out = String::with_capacity(640);
        write!(out, "SUBSCRIBE {} SIP/2.0\r\n", strict.unwrap_or(target)).unwrap();
        write!(
            out,
            "Via: SIP/2.0/UDP {}:{ps};branch=z9hG4bK{};rport\r\n",
            a22x_ims_core::address::host(me),
            self.branch
        )
        .unwrap();
        out.push_str("Max-Forwards: 70\r\n");
        write!(
            out,
            "From: <{}>;tag={}\r\nTo: <{}>",
            self.aor, self.local_tag, self.aor
        )
        .unwrap();
        if !self.remote_tag.is_empty() {
            write!(out, ";tag={}", self.remote_tag).unwrap();
        }
        write!(
            out,
            "\r\nCall-ID: {}\r\nCSeq: {} SUBSCRIBE\r\n",
            self.call_id, self.seq
        )
        .unwrap();
        write!(out, "Contact: <{}>\r\n", self.address).unwrap();
        out.push_str("Event: reg\r\nAccept: application/reginfo+xml\r\n");
        write!(
            out,
            "Expires: {}\r\nP-Preferred-Identity: <{}>\r\n",
            self.expires, self.aor
        )
        .unwrap();
        for route in &routes[usize::from(strict.is_some())..] {
            let route = route.trim();
            uri(route).ok_or(Error::InvalidArgs)?;
            write!(out, "Route: {route}\r\n").unwrap();
        }
        if strict.is_some() {
            write!(out, "Route: <{target}>\r\n").unwrap();
        }
        if !server.is_empty() {
            write!(
                out,
                "Security-Verify: {server}\r\nRequire: sec-agree\r\nProxy-Require: sec-agree\r\n"
            )
            .unwrap();
        }
        out.push_str("Content-Length: 0\r\n\r\n");
        Ok(out)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reply {
    Ok,
    BadRequest,
    BadMedia,
    WrongDialog,
    OutOfOrder,
}

pub(crate) fn answer(
    msg: &str,
    reply: Reply,
    address: &str,
    transport: &mut impl Transport,
) -> Result<(), Error> {
    let status = match reply {
        Reply::Ok => "200 OK",
        Reply::BadRequest => "400 Bad Request",
        Reply::BadMedia => "415 Unsupported Media Type",
        Reply::WrongDialog => "481 Subscription Does Not Exist",
        Reply::OutOfOrder => "500 Server Internal Error",
    };
    let mut out = String::with_capacity(384);
    write!(out, "SIP/2.0 {status}\r\n").unwrap();
    for via in headers(msg, "Via") {
        write!(out, "Via: {via}\r\n").unwrap();
    }
    if reply == Reply::Ok {
        for route in headers(msg, "Record-Route") {
            write!(out, "Record-Route: {route}\r\n").unwrap();
        }
    }
    for key in ["From", "To", "Call-ID", "CSeq"] {
        write!(out, "{key}: {}\r\n", header(msg, key)).unwrap();
    }
    if reply == Reply::Ok {
        write!(out, "Contact: <{address}>\r\n").unwrap();
    } else if reply == Reply::BadMedia {
        out.push_str("Accept: application/reginfo+xml\r\n");
    }
    out.push_str("Content-Length: 0\r\n\r\n");
    // A known local I/O error is handled by the notifier's UDP timer.
    // A handler exception, refusal or unknown delivery must stay visible.
    match transport.answer(&out) {
        Err(Error::Protocol) => Ok(()),
        result => result,
    }
}
