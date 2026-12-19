//! Shared, I/O-free incoming VoLTE negotiation. The caller owns a different
//! session for every independent offer/answer sequence.
#![forbid(unsafe_code)]

use ims_call_out::{audio_codec, RTP};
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

/// Negotiate a single answer using the same codec, payload and clock selection
/// as the media planner. Retransmit cached answers verbatim, without calling
/// this function again. An error never advances the origin version.
pub fn answer_sdp(session: &mut Session, offer: &str, ready: bool) -> Result<String, Error> {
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
    let codec = audio_codec(offer).map_err(|_| Error::Unsupported)?;
    let pt = codec.pt;
    let rate = codec.rate;
    let bw = bandwidth(offer);
    let mut body =
        String::with_capacity(512 + codec.fmtp.map_or(0, str::len) + bw.map_or(0, str::len));
    let me = session.me;
    write!(
        body,
        "v=0\r\no=- {} {} IN IP6 {me}\r\ns=-\r\nc=IN IP6 {me}\r\nt=0 0\r\nm=audio {RTP} RTP/AVP {pt}",
        session.sdp_id, session.sdp_ver,
    ).unwrap();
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
        let peer_ready = offer
            .lines()
            .any(|line| line.starts_with("a=curr:qos local sendrecv"));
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
