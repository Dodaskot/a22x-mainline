use crate::Error;
use std::net::Ipv6Addr;

/// Keep wire tokens intact for answering an offer (including leading zeros).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AudioCodec<'a> {
    pub pt: &'a str,
    pub mapping: &'a str,
    pub fmtp: Option<&'a str>,
    pub dtmf: Option<&'a str>,
    pub rate: u16,
}

fn prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let (head, rest) = s.split_at_checked(prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then_some(rest)
}

fn audio_line(line: &str) -> Option<&str> {
    let (port, rest) = prefix_ci(line, "m=audio ")?.split_once(' ')?;
    if port.is_empty() || !port.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    // Both m= and fmtp values stop at CR or LF. A lone CR ends a
    // value but does not anchor another SDP field in the same line.
    let pts = prefix_ci(rest, "RTP/AVP ")?.split('\r').next()?;
    (!pts.is_empty()).then_some(pts)
}

// The Python reference uses string keys. This keeps 1, 01 and 001
// distinct without allocating a hash map or scanning the SDP per token.
fn index(pt: &str) -> Option<usize> {
    let base = match pt.len() {
        1 => 0,
        2 => 10,
        3 => 110,
        _ => return None,
    };
    if !pt.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let id = pt.parse::<u8>().ok()?;
    (id <= 127).then_some(base + usize::from(id))
}

fn mapping(line: &str) -> Option<(&str, &str)> {
    let (pt, rest) = prefix_ci(line, "a=rtpmap:")?.split_once(' ')?;
    let value = rest.split(char::is_whitespace).next()?;
    (!value.is_empty()).then_some((pt, value))
}

fn clock(mapping: &str) -> Option<u16> {
    let base = mapping.strip_suffix("/1").unwrap_or(mapping);
    if base.eq_ignore_ascii_case("AMR-WB/16000") {
        Some(16000)
    } else if base.eq_ignore_ascii_case("AMR/8000") {
        Some(8000)
    } else {
        None
    }
}

pub(crate) fn checked(body: &str) -> bool {
    body.len() <= 32768 && body.is_ascii() && !body.contains('\0')
}

/// Choose the first supported AMR payload in offer order. The last matching
/// rtpmap and fmtp win. Mode validation is deferred to media negotiation.
pub fn audio_codec(body: &str) -> Result<AudioCodec<'_>, Error> {
    audio_codec_near(body, None)
}

/// The same choice for an offer inside a running call: the codec in use wins
/// over the order of the offer, so an unchanged session keeps its channel.
pub fn audio_codec_near<'a>(
    body: &'a str,
    current: Option<&AudioCodec<'_>>,
) -> Result<AudioCodec<'a>, Error> {
    if !checked(body) {
        return Err(Error::InvalidSdp);
    }
    let pts = body
        .lines()
        .find_map(audio_line)
        .ok_or(Error::UnsupportedTransport)?;
    let mut maps = [None; 238];
    for (pt, name) in body.lines().filter_map(mapping) {
        if let Some(i) = index(pt) {
            maps[i] = Some(name);
        }
    }
    let mut listed = pts
        .split_ascii_whitespace()
        .filter_map(|pt| Some((pt, maps[index(pt)?]?)));
    let format = |pt: &str| {
        body.lines().rev().find_map(|line| {
            let (id, value) = line.strip_prefix("a=fmtp:")?.split_once(' ')?;
            let value = value.split('\r').next()?;
            (id == pt && !value.is_empty()).then_some(value)
        })
    };
    let (pt, mapping, rate) = listed
        .clone()
        .filter_map(|(pt, name)| Some((pt, name, clock(name)?)))
        // The first of equally near payloads wins.
        .min_by_key(|(pt, _, rate)| {
            current.map_or(0, |now| {
                let modes = |fmtp| crate::profile::mode_mask(fmtp, *rate == 16000).ok();
                if *rate != now.rate {
                    3
                } else if modes(format(pt)) != modes(now.fmtp) {
                    2
                } else {
                    u8::from(*pt != now.pt)
                }
            })
        })
        .ok_or(Error::UnsupportedCodec)?;
    let event = if rate == 16000 {
        "telephone-event/16000"
    } else {
        "telephone-event/8000"
    };
    let dtmf = listed.find_map(|(id, name)| name.eq_ignore_ascii_case(event).then_some(id));
    let fmtp = format(pt);
    Ok(AudioCodec {
        pt,
        mapping,
        rate,
        dtmf,
        fmtp,
    })
}

fn endpoint_port(line: &str) -> Option<&str> {
    let value = line.strip_prefix("m=audio ")?;
    let n = value.bytes().take_while(u8::is_ascii_digit).count();
    (n > 0).then_some(&value[..n])
}

/// Extract the RTP peer from an SDP body. The address of the audio stream
/// itself counts before the one of the session (RFC 4566 section 5.7). Policy such as rejecting
/// multicast or multiple streams is owned by the SIP dialog controller.
pub fn sdp_endpoint(body: &str) -> Option<(Ipv6Addr, u16)> {
    if !checked(body) {
        return None;
    }
    let (mut session, mut audio, mut section) = (None, None, 0);
    for line in body.lines() {
        if line.starts_with("m=") {
            // 1 for the first audio stream, 2 for every other one.
            section = if section == 0 && endpoint_port(line).is_some() {
                1
            } else {
                2
            };
        } else if let Some(address) = line.strip_prefix("c=IN ") {
            match section {
                0 => session = session.or(Some(address)),
                1 => audio = audio.or(Some(address)),
                _ => {}
            }
        }
    }
    let address = crate::address::from_sdp(audio.or(session)?)?;
    let token = body.lines().find_map(endpoint_port)?;
    if token.len() > 5 {
        return None;
    }
    let port = token.parse::<u16>().ok()?;
    (1..=65534).contains(&port).then_some((address, port))
}

/// As in call_out.sdp_remote, skip SIP headers up to the first CRLF CRLF.
pub fn sdp_remote(text: &str) -> Option<(Ipv6Addr, u16)> {
    sdp_endpoint(text.split_once("\r\n\r\n")?.1)
}
