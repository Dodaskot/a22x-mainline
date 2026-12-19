use std::{fmt, net::Ipv6Addr};

/// Conservative identity for the SIP AOR and Contact formats emitted by IMS.
/// Only the scheme and DNS host fold ASCII case. A port's spelling, the user
/// and the entire suffix are significant, even for an explicit UDP transport.
#[derive(Clone)]
pub struct UriKey(Box<str>);

impl fmt::Debug for UriKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("UriKey(<redacted>)")
    }
}

impl PartialEq for UriKey {
    fn eq(&self, other: &Self) -> bool {
        self.parts() == other.parts()
    }
}

impl Eq for UriKey {}

impl UriKey {
    pub(crate) fn parts(&self) -> Parts<'_> {
        // Only uri_key constructs this immutable value.
        parse(&self.0).expect("validated SIP URI")
    }

    pub(crate) fn matches(&self, value: &str) -> bool {
        parse(value).is_some_and(|uri| uri == self.parts())
    }
}

/// Invalid keys never identify a contact. Avoid comparing two None values.
pub fn uri_key(value: &str) -> Option<UriKey> {
    parse(value)?;
    Some(UriKey(value.into()))
}

#[derive(Eq)]
enum Host<'a> {
    Name(&'a str),
    V6(Ipv6Addr),
}

impl PartialEq for Host<'_> {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Name(a), Self::Name(b)) => a.eq_ignore_ascii_case(b),
            (Self::V6(a), Self::V6(b)) => a == b,
            _ => false,
        }
    }
}

#[derive(Eq, PartialEq)]
pub(crate) struct Parts<'a> {
    secure: bool,
    user: &'a str,
    host: Host<'a>,
    port: Option<&'a str>,
    params: Option<&'a str>,
}

pub(crate) fn parse(value: &str) -> Option<Parts<'_>> {
    let (scheme, address) = value.split_once(':')?;
    let secure = scheme.eq_ignore_ascii_case("sips");
    if !secure && !scheme.eq_ignore_ascii_case("sip") {
        return None;
    }
    let (user, rest) = address.split_once('@')?;
    if user.is_empty()
        || address
            .bytes()
            .any(|b| matches!(b, b'<' | b'>' | b' ' | 9..=13))
    {
        return None;
    }
    let (authority, params) = rest
        .find([';', '?'])
        .map_or((rest, None), |i| (&rest[..i], Some(&rest[i..])));
    let (host, port) = if let Some(ip) = authority.strip_prefix('[') {
        let (ip, rest) = ip.split_once(']')?;
        let port = if rest.is_empty() {
            None
        } else {
            Some(rest.strip_prefix(':')?)
        };
        (Host::V6(ip.parse().ok()?), port)
    } else {
        let (name, port) = authority
            .split_once(':')
            .map_or((authority, None), |(name, port)| (name, Some(port)));
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
        {
            return None;
        }
        (Host::Name(name), port)
    };
    if let Some(port) = port {
        if port.len() > 5
            || !port.bytes().all(|b| b.is_ascii_digit())
            || port.parse::<u16>().ok()? == 0
        {
            return None;
        }
    }
    Some(Parts {
        secure,
        user,
        host,
        port,
        params,
    })
}

// Diagnostics classify *failed* matches only. No peer-supplied field may
// become part of the observable profile or be used to relax equality.
pub(crate) enum Miss {
    Format,
    Params(&'static str),
    Port(&'static str),
    Other,
}

impl Miss {
    pub(crate) fn shape(&self) -> &'static str {
        match self {
            Self::Format => "format",
            Self::Params(label) | Self::Port(label) => label,
            Self::Other => "other",
        }
    }
}

impl Parts<'_> {
    pub(crate) fn mismatch(&self, value: &str) -> Option<Miss> {
        let Some(actual) = parse(value) else {
            return Some(Miss::Format);
        };
        if actual.secure != self.secure || actual.user != self.user || actual.host != self.host {
            return Some(Miss::Other);
        }
        if actual.port != self.port {
            if actual.params != self.params {
                return Some(Miss::Other);
            }
            return Some(Miss::Port(match (actual.port, self.port) {
                (None, _) => "absent",
                (Some(a), Some(b)) if a.trim_start_matches('0') == b.trim_start_matches('0') => {
                    "decimal"
                }
                _ => "port",
            }));
        }
        if actual.params == self.params {
            return None;
        }
        Some(Miss::Params(match (actual.params, self.params) {
            (Some(tail), None) if tail.eq_ignore_ascii_case(";transport=udp") => "udp",
            (Some(tail), None) => suffix_shape(tail).unwrap_or("params-format"),
            _ => "params",
        }))
    }
}

fn token(value: &str, query: bool) -> bool {
    value.bytes().all(|b| {
        b.is_ascii_alphanumeric() || b"_.!~*'()%+:$/[]-".contains(&b) || (!query && b == b'&')
    })
}

fn suffix_shape(tail: &str) -> Option<&'static str> {
    if tail.len() > 1024 || !tail.is_ascii() {
        return None;
    }
    for (pos, _) in tail.match_indices('%') {
        if !tail
            .as_bytes()
            .get(pos + 1..pos + 3)?
            .iter()
            .all(u8::is_ascii_hexdigit)
        {
            return None;
        }
    }
    let (params, query) = tail
        .split_once('?')
        .map_or((tail, None), |(p, q)| (p, Some(q)));
    let (mut transport, mut extra) = (false, false);
    if !params.is_empty() {
        for field in params.strip_prefix(';')?.split(';') {
            let (name, value) = field
                .split_once('=')
                .map_or((field, None), |(n, v)| (n, Some(v)));
            if name.is_empty()
                || !token(name, false)
                || value.is_some_and(|v| v.is_empty() || !token(v, false))
            {
                return None;
            }
            if name.eq_ignore_ascii_case("transport") {
                if transport || value.is_none() {
                    return None;
                }
                transport = true;
            } else {
                extra = true;
            }
        }
    }
    if let Some(query) = query {
        for pair in query.split('&') {
            let (name, value) = pair.split_once('=')?;
            if name.is_empty() || !token(name, true) || !token(value, true) {
                return None;
            }
        }
    }
    Some(match (transport, extra, query.is_some()) {
        (true, true, true) => "transport-params-query",
        (true, true, false) => "transport-params",
        (true, false, true) => "transport-query",
        (true, false, false) => "transport",
        (false, true, true) => "params-query",
        (false, true, false) => "params",
        (false, false, true) => "query",
        (false, false, false) => return None,
    })
}
