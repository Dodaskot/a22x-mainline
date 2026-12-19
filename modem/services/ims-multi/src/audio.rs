//! Strict subset negotiated by the second-dialog path. A single supported
//! AMR mapping is insufficient here. Every payload and origin must agree.
use super::{sip::digits, Error, Result};
use std::net::Ipv6Addr;

pub(crate) fn unicast(addr: Ipv6Addr) -> bool {
    !addr.is_unspecified()
        && !addr.is_multicast()
        && !addr.is_loopback()
        && addr.to_ipv4_mapped().is_none()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    Duplex,
    Send,
    Receive,
    Inactive,
}
impl Mode {
    fn parse(line: &str) -> Option<Self> {
        match line {
            "a=sendrecv" => Some(Self::Duplex),
            "a=sendonly" => Some(Self::Send),
            "a=recvonly" => Some(Self::Receive),
            "a=inactive" => Some(Self::Inactive),
            _ => None,
        }
    }

    fn line(self) -> &'static str {
        match self {
            Self::Duplex => "a=sendrecv",
            Self::Send => "a=sendonly",
            Self::Receive => "a=recvonly",
            Self::Inactive => "a=inactive",
        }
    }
}

pub(crate) struct Audio {
    pub body: String,
    pub mode: Mode,
    pub endpoint: (Ipv6Addr, u16),
    pub version: u64,
    origin: [String; 2],
    mappings: Vec<(String, String)>,
    codec: usize,
}

fn unique<'a>(body: &'a str, prefix: &str) -> Result<&'a str> {
    let mut values = body.lines().filter_map(|line| line.strip_prefix(prefix));
    let value = values.next().ok_or(Error::Protocol)?;
    if values.next().is_some() {
        return Err(Error::Protocol);
    }
    Ok(value)
}

fn payload(pt: &str) -> Result<u8> {
    if !digits(pt, 3) {
        return Err(Error::Protocol);
    }
    pt.parse::<u8>()
        .ok()
        .filter(|n| *n <= 127)
        .ok_or(Error::Protocol)
}

impl Audio {
    pub(crate) fn parse(body: String) -> Result<Self> {
        if body.len() > 32768
            || !body.is_ascii()
            || body.contains('\0')
            || body.lines().next() != Some("v=0")
        {
            return Err(Error::Protocol);
        }
        let mut origins = body.lines().filter(|line| line.starts_with("o="));
        let mut fields = origins
            .next()
            .ok_or(Error::Protocol)?
            .split_ascii_whitespace();
        let [Some(user), Some(id), Some(version), Some(net), Some(family), Some(host)] =
            std::array::from_fn(|_| fields.next())
        else {
            return Err(Error::Protocol);
        };
        if origins.next().is_some()
            || fields.next().is_some()
            || !digits(id, 20)
            || !digits(version, 20)
            || id.parse::<u64>().is_err()
        {
            return Err(Error::Protocol);
        }
        let version = version.parse().map_err(|_| Error::Protocol)?;
        let origin = [format!("{user} {id}"), format!("{net} {family} {host}")];
        let addr = unique(&body, "c=")?
            .strip_prefix("IN IP6 ")
            .ok_or(Error::Protocol)?
            .split_ascii_whitespace()
            .next()
            .ok_or(Error::Protocol)?
            .parse::<Ipv6Addr>()
            .map_err(|_| Error::Protocol)?;
        if !unicast(addr) {
            return Err(Error::Protocol);
        }

        let media = unique(&body, "m=")?
            .strip_prefix("audio ")
            .ok_or(Error::Protocol)?;
        let (port, pts) = media.split_once(" RTP/AVP ").ok_or(Error::Protocol)?;
        if !digits(port, 5) || port.starts_with('0') {
            return Err(Error::Protocol);
        }
        let port = port
            .parse::<u16>()
            .ok()
            .filter(|p| *p < u16::MAX)
            .ok_or(Error::Protocol)?;

        let mut mode = None;
        let mut maps = [None; 128];
        let mut count = 0;
        for line in body.lines() {
            if let Some(new) = Mode::parse(line) {
                if mode.replace(new).is_some() {
                    return Err(Error::Protocol);
                }
            }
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
            if let Some(value) = line.strip_prefix("a=rtpmap:") {
                let (pt, codec) = value.split_once(' ').ok_or(Error::Protocol)?;
                let item = &mut maps[usize::from(payload(pt)?)];
                let codec = codec
                    .split_ascii_whitespace()
                    .next()
                    .ok_or(Error::Protocol)?;
                if item.replace((pt, codec)).is_some() {
                    return Err(Error::Protocol);
                }
                count += 1;
            }
        }
        let mut mappings = Vec::with_capacity(count);
        let mut codec = None;
        for pt in pts.split(' ') {
            let (mapped, value) = maps[usize::from(payload(pt)?)]
                .take()
                .ok_or(Error::Protocol)?;
            if mapped != pt {
                return Err(Error::Protocol);
            }
            let mut value = value.to_ascii_uppercase();
            if value.ends_with("/1") {
                value.truncate(value.len() - 2);
            }
            if codec.is_none() && matches!(value.as_str(), "AMR/8000" | "AMR-WB/16000") {
                codec = Some(mappings.len());
            }
            mappings.push((pt.to_owned(), value));
        }
        if mappings.len() != count {
            return Err(Error::Protocol);
        }
        let codec = codec.ok_or(Error::Unsupported)?;
        Ok(Self {
            body,
            endpoint: (addr, port),
            version,
            mode: mode.unwrap_or(Mode::Duplex),
            origin,
            mappings,
            codec,
        })
    }

    pub(crate) fn offered(&self, answer: &Self) -> bool {
        answer
            .mappings
            .iter()
            .all(|pair| self.mappings.contains(pair))
    }

    pub(crate) fn precedes(&self, other: &Self) -> bool {
        self.origin == other.origin
            && (self.version < other.version
                || self.version == other.version && self.body == other.body)
    }

    pub(crate) fn same_stream(&self, other: &Self) -> bool {
        self.endpoint == other.endpoint && self.mappings[self.codec] == other.mappings[other.codec]
    }

    pub(crate) fn describe(&self, mode: Mode, version: u64) -> Result<Self> {
        if version <= self.version {
            return Err(Error::Protocol);
        }
        let mut updated = String::with_capacity(self.body.len() + 16);
        for line in self.body.lines() {
            if line.starts_with("o=") {
                updated.push_str(&format!("{} {version} {}", self.origin[0], self.origin[1]));
            } else if Mode::parse(line).is_some() {
                continue;
            } else {
                updated.push_str(line);
            }
            updated.push_str("\r\n");
        }
        updated.push_str(mode.line());
        updated.push_str("\r\n");
        Self::parse(updated)
    }
}
