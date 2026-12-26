//! Shared, I/O-free incoming VoLTE negotiation. The caller owns a different
//! session for every independent offer/answer sequence.
#![forbid(unsafe_code)]

use a22x_ims_core::address;
use ims_call_out::{audio_codec, audio_codec_near, RTP};
use std::fmt::Write as _;
use std::net::Ipv6Addr;

pub use a22x_telephony::Error;
pub mod incoming;
pub mod observation;
mod sip;

/// Origin for subsequent SDP answers. The version is the next one to emit.
/// Do not log the local address or session identifiers.
pub struct Session {
    pub me: Ipv6Addr,
    pub sdp_id: u64,
    pub sdp_ver: u64,
}

fn bandwidth(offer: &str) -> Option<&str> {
    offer.lines().find_map(|line| {
        let value = line.strip_prefix("b=AS:")?;
        let digits = value.bytes().take_while(u8::is_ascii_digit).count();
        (digits != 0).then_some(&value[..digits])
    })
}

/// Read the peer's own segmented status from the negotiated audio section.
/// A report about our end, a second track, or a token prefix cannot establish
/// that the peer has bidirectional audio resources.
fn peer_audio_ready(offer: &str) -> bool {
    let mut audio = false;
    let mut current = false;
    for line in offer.lines() {
        let mut words = line.split_ascii_whitespace();
        let Some(key) = words.next() else { continue };
        if key.starts_with("m=") {
            if audio || key != "m=audio" {
                return false;
            }
            audio = true;
        } else if matches!(key, "a=inactive" | "a=recvonly" | "a=sendonly") {
            return false;
        } else if key == "a=curr:qos" && words.next() == Some("local") {
            if !audio || current || words.next() != Some("sendrecv") || words.next().is_some() {
                return false;
            }
            current = true;
        }
    }
    current
}

/// Negotiate a single answer using the same codec, payload and clock selection
/// as the media planner. Retransmit cached answers verbatim, without calling
/// this function again. An error never advances the origin version.
pub fn answer_sdp(session: &mut Session, offer: &str, ready: bool) -> Result<String, Error> {
    answer(session, offer, ready, None)
}

/// Direction of the audio stream as its sender describes it.
fn direction(body: &str) -> &'static str {
    // Attributes before the first stream are the default for all of them.
    let mut ours = true;
    let mut streams = 0;
    let mut found = "sendrecv";
    for line in body.lines() {
        if line.starts_with("m=") {
            ours = line.starts_with("m=audio ") && streams == 0;
            streams += usize::from(line.starts_with("m=audio "));
            continue;
        }
        if !ours {
            continue;
        }
        match line.trim_end() {
            "a=sendrecv" => found = "sendrecv",
            "a=sendonly" => found = "sendonly",
            "a=recvonly" => found = "recvonly",
            "a=inactive" => found = "inactive",
            _ => {}
        }
    }
    found
}

/// The peer does not want to hear this side now. Its address may be absent
/// (RFC 3264 section 8.4), and the modem channel is left as it is.
pub fn on_hold(body: &str) -> bool {
    matches!(direction(body), "sendonly" | "inactive")
        || body.lines().any(|line| {
            line.strip_prefix("c=IN ").is_some_and(|address| {
                matches!(address.trim_end(), "IP4 0.0.0.0" | "IP6 ::" | "IP6 ::0")
            })
        })
}

/// Where the peer listens, if it has the IP version of this side. The modem
/// channel takes one version for both.
pub(crate) fn peer_endpoint(session: &Session, body: &str) -> Option<(Ipv6Addr, u16)> {
    ims_call_out::sdp_endpoint(body).filter(|(ip, _)| address::same_version(*ip, session.me))
}

/// Answer an offer inside an established call. The codec in use is kept when
/// the offer lists it, the direction mirrors the offer (RFC 3264 section 6.1)
/// and every other stream is declined. An error changes nothing.
pub fn answer_update(session: &mut Session, offer: &str, current: &str) -> Result<String, Error> {
    let version = session.sdp_ver;
    let refused = |line: &str| {
        let mut words = line.strip_prefix("m=")?.split(' ');
        let (kind, _) = (words.next()?, words.next()?);
        let (transport, format) = (words.next()?, words.next()?.trim_end());
        Some(format!("m={kind} 0 {transport} {format}\r\n"))
    };
    let streams: Vec<&str> = offer.lines().filter(|l| l.starts_with("m=")).collect();
    let audio = streams
        .iter()
        .position(|l| l.starts_with("m=audio "))
        .ok_or(Error::Unsupported)?;
    if !on_hold(offer) && peer_endpoint(session, offer).is_none()
        || streams[audio].starts_with("m=audio 0 ")
    {
        return Err(Error::Unsupported);
    }
    let body = answer(session, offer, true, audio_codec(current).ok())?;
    let answered = match direction(offer) {
        "sendonly" => "recvonly",
        "recvonly" => "sendonly",
        same => same,
    };
    let (mut before, mut after) = (String::new(), String::new());
    for (i, line) in streams.iter().enumerate() {
        match refused(line) {
            Some(text) if i < audio => before.push_str(&text),
            Some(text) if i > audio => after.push_str(&text),
            Some(_) => {}
            None => {
                session.sdp_ver = version;
                return Err(Error::Unsupported);
            }
        }
    }
    if ims_call_out::selection(&body).is_err() {
        session.sdp_ver = version;
        return Err(Error::Unsupported);
    }
    let body = body
        .replace("\r\nm=audio ", &format!("\r\n{before}m=audio "))
        .replace("a=sendrecv\r\n", &format!("a={answered}\r\n"));
    Ok(body + &after)
}

/// The offer for a request that asks this side to make one. An unchanged
/// session is repeated byte for byte. A held one offers both directions.
pub fn offer_again(session: &mut Session, current: &str) -> Result<String, Error> {
    if direction(current) == "sendrecv" {
        return Ok(current.into());
    }
    let next = session.sdp_ver.checked_add(1).ok_or(Error::TooMany)?;
    let mut body = String::with_capacity(current.len());
    for line in current.lines() {
        match line {
            "a=sendonly" | "a=recvonly" | "a=inactive" => body.push_str("a=sendrecv"),
            _ if line.starts_with("o=") => write!(
                body,
                "o=- {} {} IN {}",
                session.sdp_id,
                session.sdp_ver,
                address::sdp(session.me)
            )
            .unwrap(),
            _ => body.push_str(line),
        }
        body.push_str("\r\n");
    }
    session.sdp_ver = next;
    Ok(body)
}

fn answer(
    session: &mut Session,
    offer: &str,
    ready: bool,
    current: Option<ims_call_out::AudioCodec<'_>>,
) -> Result<String, Error> {
    // Same body limit as the multi-call SDP validator. Do not copy arbitrary
    // bytes from a peer's format parameters into SIP.
    if offer.len() > 32768
        || !offer
            .bytes()
            .all(|b| matches!(b, b'\t' | b'\r' | b'\n' | 32..=126))
        || offer.lines().any(|line| line.contains('\r'))
    {
        return Err(Error::Protocol);
    }
    let next = session.sdp_ver.checked_add(1).ok_or(Error::TooMany)?;
    let codec = audio_codec_near(offer, current.as_ref()).map_err(|_| Error::Unsupported)?;
    let pt = codec.pt;
    let rate = codec.rate;
    let bw = bandwidth(offer);
    let mut body =
        String::with_capacity(512 + codec.fmtp.map_or(0, str::len) + bw.map_or(0, str::len));
    let me = address::sdp(session.me);
    write!(
        body,
        "v=0\r\no=- {} {} IN {me}\r\ns=-\r\nc=IN {me}\r\nt=0 0\r\nm=audio {RTP} RTP/AVP {pt}",
        session.sdp_id, session.sdp_ver,
    )
    .unwrap();
    if let Some(ev) = codec.dtmf {
        write!(body, " {ev}").unwrap();
    }
    body.push_str("\r\n");
    if let Some(bw) = bw {
        write!(body, "b=AS:{bw}\r\n").unwrap();
    }
    write!(body, "a=rtpmap:{pt} {}\r\n", codec.mapping).unwrap();
    if let Some(fmtp) = codec.fmtp {
        write!(body, "a=fmtp:{pt} {fmtp}\r\n").unwrap();
    }
    if let Some(ev) = codec.dtmf {
        write!(
            body,
            "a=rtpmap:{ev} telephone-event/{rate}\r\na=fmtp:{ev} 0-15\r\n"
        )
        .unwrap();
    }
    body.push_str("a=ptime:20\r\na=maxptime:240\r\n");
    if offer.contains("a=des:qos") {
        let peer_ready = peer_audio_ready(offer);
        let local = if ready { "sendrecv" } else { "none" };
        let remote = if peer_ready { "sendrecv" } else { "none" };
        write!(
            body,
            "a=curr:qos local {local}\r\na=curr:qos remote {remote}\r\n"
        )
        .unwrap();
        body.push_str(
            "a=des:qos mandatory local sendrecv\r\na=des:qos mandatory remote sendrecv\r\n",
        );
        if !peer_ready {
            body.push_str("a=conf:qos remote sendrecv\r\n");
        }
    }
    body.push_str("a=sendrecv\r\n");
    session.sdp_ver = next;
    Ok(body)
}
