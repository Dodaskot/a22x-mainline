//! Strict subset negotiated by the second-dialog path. A single supported
//! AMR mapping is insufficient here. Every payload and origin must agree.
use super::{sip::digits, Error, Result};
use std::net::Ipv6Addr;

pub(crate) use crate::address::usable as unicast;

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

/// What the channel of the modem was opened with. Its mode-set is left out: a
/// new one never was a reason to refuse an offer.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Format {
    pt: String,
    codec: String,
    aligned: bool,
}

/// An error, and what it was about in fixed words for the journal.
pub(crate) type Refused = (Error, &'static str);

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
        Self::read(body, true).map_err(|(error, _)| error)
    }

    /// An offer inside a conversation which has its codec already. What the
    /// other side adds to its list is no reason to refuse it: a format or an
    /// attribute which the answer does not name is declined by that (RFC 3264
    /// section 6, RFC 5761, RFC 8839). The error comes with its reason.
    pub(crate) fn again(body: String) -> std::result::Result<Self, Refused> {
        Self::read(body, false)
    }

    fn read(body: String, strict: bool) -> std::result::Result<Self, Refused> {
        let bad = |why| (Error::Protocol, why);
        if body.len() > 32768
            || !body.is_ascii()
            || body.contains('\0')
            || body.lines().next() != Some("v=0")
        {
            return Err(bad("no readable description"));
        }
        let mut origins = body.lines().filter(|line| line.starts_with("o="));
        let mut fields = origins
            .next()
            .ok_or(bad("no origin"))?
            .split_ascii_whitespace();
        let [Some(user), Some(id), Some(version), Some(net), Some(family), Some(host)] =
            std::array::from_fn(|_| fields.next())
        else {
            return Err(bad("origin"));
        };
        if origins.next().is_some()
            || fields.next().is_some()
            || !digits(id, 20)
            || !digits(version, 20)
            || id.parse::<u64>().is_err()
        {
            return Err(bad("origin"));
        }
        let version = version.parse().map_err(|_| bad("origin"))?;
        let origin = [format!("{user} {id}"), format!("{net} {family} {host}")];
        // What stands with the stream goes before what stands above it.
        let (above, stream) = match body.find("\nm=") {
            Some(at) => body.split_at(at + 1),
            None => return Err(bad("no stream")),
        };
        let one = |prefix: &str| -> std::result::Result<&str, Refused> {
            if strict {
                return unique(&body, prefix).map_err(|e| (e, "address or stream"));
            }
            unique(stream, prefix)
                .or_else(|_| unique(above, prefix))
                .map_err(|e| (e, "address"))
        };
        let addr = one("c=")?
            .strip_prefix("IN ")
            .and_then(crate::address::from_sdp)
            .filter(|addr| unicast(*addr))
            .ok_or(bad("address"))?;
        let media = unique(&body, "m=")
            .map_err(|e| (e, "more than one stream"))?
            .strip_prefix("audio ")
            .ok_or(bad("no sound"))?;
        let (port, pts) = media
            .split_once(" RTP/AVP ")
            .ok_or(bad("transport of the sound"))?;
        if !digits(port, 5) || port.starts_with('0') {
            return Err(bad("port"));
        }
        let port = port
            .parse::<u16>()
            .ok()
            .filter(|p| *p < u16::MAX)
            .ok_or(bad("port"))?;

        // The direction above the streams, and the one with the stream.
        let mut modes = [None; 2];
        let mut maps = [None; 128];
        let mut count = 0;
        let mut below = 0;
        for line in body.lines() {
            below |= usize::from(line.starts_with("m="));
            if let Some(new) = Mode::parse(line) {
                let old = modes[below].replace(new);
                if old.is_some_and(|old| strict || old != new)
                    || strict && modes[below ^ 1].is_some()
                {
                    return Err(bad("two directions"));
                }
            }
            if strict
                && [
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
                return Err((Error::Unsupported, "attribute"));
            }
            if let Some(value) = line.strip_prefix("a=rtpmap:") {
                let named = value.split_once(' ').and_then(|(pt, codec)| {
                    let item = &mut maps[usize::from(payload(pt).ok()?)];
                    let codec = codec.split_ascii_whitespace().next()?;
                    Some((item.replace((pt, codec)), codec))
                });
                let Some((before, codec)) = named else {
                    return Err(bad("name of a format"));
                };
                if before.is_some_and(|(_, old)| strict || old != codec) {
                    return Err(bad("two names of a format"));
                }
                count += 1;
            }
        }
        let mut mappings = Vec::with_capacity(count);
        let mut codec = None;
        for pt in pts.split(' ') {
            let number = payload(pt).map_err(|e| (e, "number of a format"))?;
            let known = maps[usize::from(number)].take().filter(|(m, _)| *m == pt);
            // A format without a name, or listed twice, is not ours.
            let Some((_, value)) = known else {
                if strict {
                    return Err(bad("format without a name"));
                }
                continue;
            };
            let mut value = value.to_ascii_uppercase();
            if value.ends_with("/1") {
                value.truncate(value.len() - 2);
            }
            if codec.is_none() && matches!(value.as_str(), "AMR/8000" | "AMR-WB/16000") {
                codec = Some(mappings.len());
            }
            mappings.push((pt.to_owned(), value));
        }
        if strict && mappings.len() != count {
            return Err(bad("name without a format"));
        }
        let codec = codec.ok_or((Error::Unsupported, "no AMR"))?;
        Ok(Self {
            body,
            endpoint: (addr, port),
            version,
            mode: modes[1].or(modes[0]).unwrap_or(Mode::Duplex),
            origin,
            mappings,
            codec,
        })
    }

    /// The numbers and names in the list, for the journal. They are the only
    /// text of the other side in it, so nothing else than a name passes.
    pub(crate) fn list(&self) -> String {
        let plain = |c: &char| c.is_ascii_alphanumeric() || matches!(c, '-' | '/' | '.');
        let name = |i: usize| {
            let Format { pt, codec, aligned } = self.format_at(i);
            let codec: String = codec.chars().filter(plain).take(24).collect();
            format!("{pt}:{codec}{}", if aligned { "+aligned" } else { "" })
        };
        let names: Vec<_> = (0..self.mappings.len().min(16)).map(name).collect();
        names.join(" ")
    }

    fn format_at(&self, index: usize) -> Format {
        let (pt, codec) = &self.mappings[index];
        let terms = self.body.lines().find_map(|line| {
            line.strip_prefix("a=fmtp:")?
                .strip_prefix(pt.as_str())?
                .strip_prefix(' ')
        });
        let aligned = terms.is_some_and(|terms| {
            terms
                .split(';')
                .any(|term| term.trim().eq_ignore_ascii_case("octet-align=1"))
        });
        Format {
            pt: pt.clone(),
            codec: codec.clone(),
            aligned,
        }
    }

    /// The format in use: the first one the modem can carry.
    pub(crate) fn format(&self) -> Format {
        self.format_at(self.codec)
    }

    /// This format as the list has it: under its number, or else the same
    /// codec with the same framing under another one, first with the same
    /// parameters. A network numbers the formats of each offer as it likes
    /// (Vodafone, 25.12.2026: AMR-WB was 104, and 99 after a hold).
    pub(crate) fn find(&self, used: &Format, terms: &str) -> Option<Format> {
        let all = || {
            let same = |f: &Format| f.codec == used.codec && f.aligned == used.aligned;
            (0..self.mappings.len())
                .map(|i| self.format_at(i))
                .filter(same)
        };
        all()
            .find(|f| f.pt == used.pt)
            .or_else(|| all().find(|f| self.modes(f) == terms))
            .or_else(|| all().next())
    }

    /// The set of rates which the format is limited to, as it is written.
    pub(crate) fn modes(&self, format: &Format) -> &str {
        let terms = self.body.lines().find_map(|line| {
            line.strip_prefix("a=fmtp:")?
                .strip_prefix(format.pt.as_str())?
                .strip_prefix(' ')
        });
        let mut terms = terms.unwrap_or_default().split(';').map(str::trim);
        terms
            .find_map(|term| term.strip_prefix("mode-set="))
            .unwrap_or_default()
    }

    /// The offer with this format alone, and what belongs to every format.
    pub(crate) fn only(&self, format: &Format) -> String {
        let keeps = |pt: &str| {
            let named = self.mappings.iter().find(|(n, _)| n == pt);
            pt == format.pt || named.is_some_and(|(_, c)| c.starts_with("TELEPHONE-EVENT/"))
        };
        let mut body = String::with_capacity(self.body.len());
        for line in self.body.lines() {
            let of = ["a=rtpmap:", "a=fmtp:", "a=rtcp-fb:"]
                .iter()
                .find_map(|name| line.strip_prefix(name))
                .and_then(|rest| rest.split(' ').next());
            if let Some((start, list)) = line
                .starts_with("m=")
                .then(|| line.split_once(" RTP/AVP "))
                .flatten()
            {
                let kept: Vec<_> = list.split(' ').filter(|pt| keeps(pt)).collect();
                body.push_str(&format!("{start} RTP/AVP {}\r\n", kept.join(" ")));
            } else if of.is_none_or(keeps) {
                body.push_str(line);
                body.push_str("\r\n");
            }
        }
        body
    }

    /// Our own session, as an answer has to name it.
    pub(crate) fn origin_id(&self) -> Option<u64> {
        self.origin[0].strip_prefix("o=- ")?.parse().ok()
    }

    pub(crate) fn offered(&self, answer: &Self) -> bool {
        answer
            .mappings
            .iter()
            .all(|pair| self.mappings.contains(pair))
    }

    /// This description as an answer to `offer`. After an offer of our own it
    /// can name more formats than the other side chose; an answer names only
    /// what was offered (RFC 3264 6.1).
    pub(crate) fn within(&self, offer: &Self) -> Result<Self> {
        if !self.mappings.contains(&offer.mappings[offer.codec]) {
            return Err(Error::Unsupported);
        }
        let gone: Vec<&str> = self
            .mappings
            .iter()
            .filter(|pair| !offer.mappings.contains(pair))
            .map(|(pt, _)| pt.as_str())
            .collect();
        let mut body = String::with_capacity(self.body.len());
        for line in self.body.lines() {
            if let Some((start, formats)) = line
                .starts_with("m=")
                .then(|| line.split_once(" RTP/AVP "))
                .flatten()
            {
                let kept: Vec<_> = formats.split(' ').filter(|pt| !gone.contains(pt)).collect();
                body.push_str(&format!("{start} RTP/AVP {}\r\n", kept.join(" ")));
                continue;
            }
            let format = ["a=rtpmap:", "a=fmtp:", "a=rtcp-fb:"]
                .iter()
                .find_map(|name| line.strip_prefix(name))
                .and_then(|rest| rest.split(' ').next());
            if format.is_none_or(|pt| !gone.contains(&pt)) {
                body.push_str(line);
                body.push_str("\r\n");
            }
        }
        Self::parse(body)
    }

    pub(crate) fn precedes(&self, other: &Self) -> bool {
        self.origin == other.origin
            && (self.version < other.version
                || self.version == other.version && self.body == other.body)
    }

    pub(crate) fn same_stream(&self, other: &Self) -> bool {
        self.endpoint == other.endpoint && self.same_codec(other)
    }

    /// The other side does not listen: it holds this conversation.
    pub(crate) fn holds(&self) -> bool {
        matches!(self.mode, Mode::Send | Mode::Inactive)
    }

    pub(crate) fn same_codec(&self, other: &Self) -> bool {
        self.mappings[self.codec] == other.mappings[other.codec]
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
