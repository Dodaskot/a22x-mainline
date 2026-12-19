//! A borrowed view of the single IPv6 AMR stream accepted for group calls.
//! Endpoint and codec selection use the same helpers as the CP plan builder.
use crate::{cp, Error};
use std::fmt::Write;
use std::net::Ipv6Addr;

pub(crate) fn unicast(addr: Ipv6Addr) -> bool {
    !addr.is_unspecified()
        && !addr.is_multicast()
        && !addr.is_loopback()
        && addr.to_ipv4_mapped().is_none()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Duplex,
    Send,
    Receive,
    Inactive,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Duplex => "sendrecv",
            Self::Send => "sendonly",
            Self::Receive => "recvonly",
            Self::Inactive => "inactive",
        }
    }

    fn direction(line: &str) -> Option<Self> {
        Self::try_from(line.strip_prefix("a=")?).ok()
    }
}

impl TryFrom<&str> for Mode {
    type Error = Error;

    fn try_from(value: &str) -> Result<Self, Error> {
        match value {
            "sendrecv" => Ok(Self::Duplex),
            "sendonly" => Ok(Self::Send),
            "recvonly" => Ok(Self::Receive),
            "inactive" => Ok(Self::Inactive),
            _ => Err(Error::InvalidArgs),
        }
    }
}

/// Payload identifiers remain strings, including any leading zeroes.
/// All codec names are upper-case with a final mono suffix removed.
pub struct Audio<'a> {
    pub body: &'a str,
    pub endpoint: (Ipv6Addr, u16),
    pub mode: Mode,
    pub version: u64,
    pub identity: [&'a str; 5],
    pub codec: (&'a str, String),
    mappings: Vec<(&'a str, String)>,
}

// ASCII splitlines, including lone CR and the additional separators
// recognized by the reference. SDP attributes anchored by the CP helpers
// retain their stricter beginning-of-line matching.
fn lines(mut text: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        if text.is_empty() {
            return None;
        }
        let end = text
            .bytes()
            .position(|b| matches!(b, b'\n'..=b'\r' | 28..=30));
        let (line, tail) = text.split_at(end.unwrap_or(text.len()));
        text = tail
            .strip_prefix("\r\n")
            .or_else(|| tail.get(1..))
            .unwrap_or_default();
        Some(line)
    })
}

fn number(value: &str) -> Result<u64, Error> {
    if value.len() > 20 || !value.bytes().all(|c| c.is_ascii_digit()) {
        return Err(Error::Protocol);
    }
    value.parse().map_err(|_| Error::Protocol)
}

// Keep "1", "01", "001" distinct. The finite payload set bounds both
// temporary storage and subsequent offer comparisons.
fn index(pt: &str) -> Option<usize> {
    let base = match pt.len() {
        1 => 0,
        2 => 10,
        3 => 110,
        _ => return None,
    };
    let value = number(pt).ok()?;
    (value <= 127).then_some(base + value as usize)
}

// call_out selects the first audio line case-insensitively. The group's
// stricter m= line must declare the identical ordered payload list.
fn offered(line: &str) -> Option<&str> {
    let (kind, fields) = line.split_once(' ')?;
    let (port, fields) = fields.split_once(' ')?;
    let (transport, list) = fields.split_once(' ')?;
    let list = list.split('\r').next()?;
    (kind.eq_ignore_ascii_case("m=audio")
        && !port.is_empty()
        && port.bytes().all(|b| b.is_ascii_digit())
        && transport.eq_ignore_ascii_case("RTP/AVP")
        && !list.is_empty())
    .then_some(list)
}

fn mapping(line: &str) -> Option<(usize, &str)> {
    let (head, tail) = line.split_at_checked("a=rtpmap:".len())?;
    if !head.eq_ignore_ascii_case("a=rtpmap:") {
        return None;
    }
    let (pt, tail) = tail.split_once(' ')?;
    let value = tail.split(char::is_whitespace).next()?;
    (!value.is_empty()).then_some((index(pt)?, value))
}

fn normalized(mapping: &str) -> String {
    mapping
        .strip_suffix("/1")
        .unwrap_or(mapping)
        .to_ascii_uppercase()
}

impl<'a> Audio<'a> {
    pub fn parse(body: &'a str) -> Result<Self, Error> {
        if body.len() > 32768
            || !body.is_ascii()
            || body.contains('\0')
            || lines(body).next() != Some("v=0")
        {
            return Err(Error::Protocol);
        }
        let mut origin = None;
        let mut media = None;
        let mut mode = None;
        let mut connections = 0;
        let mut count = 0;
        for line in lines(body) {
            if line.starts_with("o=") && origin.replace(line).is_some() {
                return Err(Error::Protocol);
            }
            if line.starts_with("m=") && media.replace(line).is_some() {
                return Err(Error::Protocol);
            }
            if let Some(direction) = Mode::direction(line) {
                if mode.replace(direction).is_some() {
                    return Err(Error::Protocol);
                }
            }
            connections += usize::from(line.starts_with("c="));
            count += usize::from(line.starts_with("a=rtpmap:"));
            if [
                "a=crypto:",
                "a=fingerprint:",
                "a=ice-",
                "a=candidate:",
                "a=rtcp-mux",
                "a=rtcp:",
                "a=group:BUNDLE",
            ]
            .iter()
            .any(|prefix| line.starts_with(prefix))
            {
                return Err(Error::Unsupported);
            }
        }
        let mut fields = origin.ok_or(Error::Protocol)?.split_whitespace();
        let [Some(user), Some(id), Some(version), Some(net), Some(family), Some(host)] =
            std::array::from_fn(|_| fields.next())
        else {
            return Err(Error::Protocol);
        };
        if fields.next().is_some() || connections != 1 || count > 238 {
            return Err(Error::Protocol);
        }
        number(id)?;
        let version = number(version)?;
        let endpoint = cp::sdp_endpoint(body).ok_or(Error::Protocol)?;
        if !unicast(endpoint.0) {
            return Err(Error::Unsupported);
        }
        let (port, pts) = media
            .and_then(|line| line.strip_prefix("m=audio "))
            .and_then(|line| line.split_once(" RTP/AVP "))
            .ok_or(Error::Protocol)?;
        if port.starts_with('0') || number(port)? != u64::from(endpoint.1) {
            return Err(Error::Protocol);
        }
        let list = body.lines().find_map(offered).ok_or(Error::Protocol)?;
        if list != pts
            && !list
                .split_ascii_whitespace()
                .filter(|pt| index(pt).is_some())
                .eq(pts.split(' '))
        {
            return Err(Error::Protocol);
        }
        let selected = cp::audio_codec(body).map_err(|_| Error::Unsupported)?;
        let mut values = [None; 238];
        for (slot, value) in body.lines().filter_map(mapping) {
            values[slot] = Some(value);
        }
        let mut mappings = Vec::with_capacity(count);
        for pt in pts.split(' ') {
            let value = values[index(pt).ok_or(Error::Protocol)?]
                .take()
                .ok_or(Error::Protocol)?;
            mappings.push((pt, normalized(value)));
        }
        if mappings.len() != count || !mappings.iter().any(|(pt, _)| *pt == selected.pt) {
            return Err(Error::Protocol);
        }
        Ok(Self {
            body,
            endpoint,
            mode: mode.unwrap_or(Mode::Duplex),
            version,
            identity: [user, id, net, family, host],
            codec: (selected.pt, normalized(selected.mapping)),
            mappings,
        })
    }

    pub fn mappings(&self) -> &[(&'a str, String)] {
        &self.mappings
    }

    pub fn offered(&self, answer: &Audio<'_>) -> bool {
        answer
            .mappings
            .iter()
            .all(|pair| self.mappings.contains(pair))
    }

    pub fn precedes(&self, other: &Audio<'_>) -> bool {
        self.identity == other.identity
            && (self.version < other.version
                || self.version == other.version && self.body == other.body)
    }

    pub fn same_stream(&self, other: &Audio<'_>) -> bool {
        self.endpoint == other.endpoint && self.codec == other.codec
    }

    pub fn describe(&self, direction: Mode, version: u64) -> Result<String, Error> {
        if version <= self.version {
            return Err(Error::Protocol);
        }
        let [user, id, net, family, host] = self.identity;
        let mut body = String::with_capacity(self.body.len() + 16);
        for line in lines(self.body) {
            if line.starts_with("o=") {
                let _ = write!(body, "{user} {id} {version} {net} {family} {host}");
            } else if Mode::direction(line).is_some() {
                continue;
            } else {
                body.push_str(line);
            }
            body.push_str("\r\n");
        }
        let _ = write!(body, "a={}\r\n", direction.as_str());
        Ok(body)
    }
}
