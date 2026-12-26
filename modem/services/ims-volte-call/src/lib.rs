//! One outgoing IMS call on one subscription. No transport, clocks, files or threads.
//!
//! The owner supplies a monotonic timestamp, validated SIP fields, negotiated SDP
//! and fresh per-call identifiers. It executes each returned intent once, in order.
//! A persistent call may only report CS fallback before attempting INVITE.
//! The separate standalone mode preserves the old command's exit codes and advice.
//! See README.uk.md for the integration contract.
#![forbid(unsafe_code)]

use std::fmt;
use std::net::Ipv6Addr;
use std::sync::Arc;

// The one address type of the service, see there.
#[allow(dead_code)]
#[path = "../../ims-core/src/address.rs"]
mod address;
mod state;
mod wire;

pub use state::{Outgoing, Phase};
pub use wire::{offer_sdp, Session};

/// Number conversion used only by the two standalone volte_call.py copies.
/// Only the home MCC is needed. Persistent mode uses ims-dialplan instead.
pub fn full_number(number: &str, home_mcc: &str) -> Option<String> {
    let digits = number.strip_prefix('+').unwrap_or(number);
    if !digits.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    if number.starts_with('+') {
        return (digits.len() >= 8).then(|| number.to_owned());
    }
    if let Some(international) = digits.strip_prefix("00") {
        return (international.len() >= 8).then(|| format!("+{international}"));
    }
    let national = digits.strip_prefix('0')?;
    if national.len() < 6 {
        return None;
    }
    let cc = match home_mcc.get(..3)? {
        "262" => "49",
        "255" => "380",
        "260" => "48",
        "232" => "43",
        "228" => "41",
        "204" => "31",
        "208" => "33",
        "222" => "39",
        "234" => "44",
        "214" => "34",
        "230" => "420",
        "206" => "32",
        "238" => "45",
        "240" => "46",
        "216" => "36",
        "226" => "40",
        _ => return None,
    };
    Some(format!("+{cc}{national}"))
}

/// First audio payload and its mapping. Both slices borrow the original SDP.
pub fn body_codec(body: &str) -> (Option<&str>, Option<&str>) {
    fn digits(input: &str) -> Option<&str> {
        let n = input.bytes().take_while(u8::is_ascii_digit).count();
        (n > 0).then_some(&input[..n])
    }
    let pt = body.lines().find_map(|line| {
        let line = line.strip_prefix("m=audio ")?;
        let port = digits(line)?;
        let (transport, rest) = line[port.len()..].strip_prefix(' ')?.split_once(' ')?;
        if transport.is_empty() || transport.contains(char::is_whitespace) {
            return None;
        }
        digits(rest)
    });
    let codec = body.lines().find_map(|line| {
        let rest = line
            .strip_prefix("a=rtpmap:")?
            .strip_prefix(pt.unwrap_or("x"))?
            .strip_prefix(' ')?;
        rest.split(char::is_whitespace)
            .next()
            .filter(|v| !v.is_empty())
    });
    (pt, codec)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode {
    Standalone,
    Persistent { ringback_secs: u32, multi: bool },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Fallback {
    NoImsSession,
    NotFullNumber,
    NoRegistration,
    NotRegistered,
    NoAnswer,
    NoProgress,
    Answer(u16),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum End {
    Local,
    Remote,
    Busy,
    Declined,
    NoSuchNumber,
    Unavailable,
    NoMedia,
    NoAnswer,
    NoProgress,
    CancelTimeout,
    Rejected,
    SessionLost,
    MediaRefused,
    InvalidMedia,
    Failed(u16),
    RuntimeError,
    /// The INVITE never left the phone.
    NotSent,
}

/// The worker adds its own outgoing command key. No SIP text is echoed here.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Report {
    Registered,
    Progress,
    Ringing,
    Active,
    Ended(End),
    Fallback(Fallback),
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Registered => "registered",
            Self::Progress => "progress",
            Self::Ringing => "ringing",
            Self::Active => "active",
            Self::Fallback(reason) => match reason {
                Fallback::NoImsSession => "fallback no-ims-session",
                Fallback::NotFullNumber => "fallback not-a-full-number",
                Fallback::NoRegistration => "fallback no-registration",
                Fallback::NotRegistered => "fallback not-registered",
                Fallback::NoAnswer => "fallback no-answer-from-network",
                Fallback::NoProgress => "fallback no-progress",
                Fallback::Answer(code) => return write!(f, "fallback answer-{code}"),
            },
            Self::Ended(reason) => match reason {
                End::Local => "ended local",
                End::Remote => "ended remote",
                End::Busy => "ended busy",
                End::Declined => "ended declined",
                End::NoSuchNumber => "ended no-such-number",
                End::Unavailable => "ended unavailable",
                End::NoMedia => "ended failed:no-media",
                End::NoAnswer => "ended failed:no-answer-from-network",
                End::NoProgress => "ended failed:no-progress",
                End::CancelTimeout => "ended failed:cancel-timeout",
                End::Rejected => "ended failed:registration-rejected",
                End::SessionLost => "ended failed:session-lost",
                End::MediaRefused => "ended failed:MediaRefused",
                End::InvalidMedia => "ended failed:ValueError",
                End::RuntimeError => "ended failed:RuntimeError",
                End::NotSent => "ended failed:not-sent",
                End::Failed(code) => return write!(f, "ended failed:{code}"),
            },
        })
    }
}

pub type Endpoint = (Ipv6Addr, u16);

/// A validated SIP response. Header values are unquoted, compact names expanded.
/// via_branch includes z9hG4bK. record_routes are individual entries in wire order.
/// Only a 200 response eligible for multi-call handoff needs raw SIP text.
#[derive(Default)]
pub struct Response<'a> {
    pub call_id: &'a str,
    pub via_branch: &'a str,
    pub from_tag: &'a str,
    pub to_tag: Option<&'a str>,
    pub cseq: u32,
    pub method: &'a str,
    pub status: u16,
    pub rseq: Option<u32>,
    pub contact_uri: Option<&'a str>,
    pub record_routes: &'a [&'a str],
    pub body: &'a str,
    pub remote: Option<Endpoint>,
    pub session_expires: Option<&'a str>,
    pub raw: &'a str,
}

/// Header ownership stays with the IMS reader. Only pass unambiguous requests.
/// Provide answer_sdp from ims-volte-in for in-dialog offers and remote from
/// ims-call-out for bodies that describe a valid remote audio endpoint.
#[derive(Default)]
pub struct Request<'a> {
    pub call_id: &'a str,
    pub vias: &'a [&'a str],
    pub from: &'a str,
    pub to: &'a str,
    pub from_tag: &'a str,
    pub to_tag: &'a str,
    pub cseq: &'a str,
    pub method: &'a str,
    pub body: &'a str,
    pub answer_sdp: Option<&'a str>,
    pub remote: Option<Endpoint>,
    pub session_expires: Option<&'a str>,
}

pub enum Event<'a> {
    /// Registration succeeded, or the worker supplied a standing registration.
    Ready(Session),
    RegistrationFailed,
    /// Credentials and identity stay with the owner. Only the dialog path changes.
    Path {
        port: u16,
        contact: &'a str,
        server: &'a str,
    },
    Tick,
    /// A signal, pipe EOF or a user hangup all set the same latched intent.
    Hangup,
    /// The reader observed a local hangup and a response in the same turn.
    HangupWithResponse(Response<'a>),
    Quit,
    Rejected,
    Unavailable,
    SessionLost,
    /// An operation failed or delivery became uncertain. Never reissue it.
    Failed,
    /// The first ACK was refused before the queued media plan was issued.
    FailedBeforeMedia,
    /// The first ACK was confirmed, but a stop displaced the unissued
    /// initial media plan. Only Local, Rejected and SessionLost apply.
    StopBeforeMedia(End),
    /// A matched dialog's offer or answer cannot be negotiated.
    InvalidMedia,
    /// Result of preparing the call path and rechecking registration.
    Prepared(bool),
    /// The owner proved that this copy of the INVITE never left the phone.
    InviteNotSent,
    Response(Response<'a>),
    Request(Request<'a>),
    /// A request whose offer cannot be negotiated. The call goes on.
    Unacceptable(Request<'a>),
    MediaStarted(bool),
    Handoff(bool),
    Deregistered(bool),
}

/// Ownership moves to ims-multi only after Handoff(true).
pub struct Handoff {
    pub invite: String,
    pub answer: String,
    pub number: String,
    pub local_identity: String,
    pub local_sdp: String,
    pub peer_body: String,
    pub cseq: u32,
    pub ack: String,
    pub local_routes: Vec<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CallState {
    Dialing,
    Ringing,
    Active,
    Clear,
}

impl CallState {
    /// State argument for ims-call-out's outgoing call_list plan.
    pub fn value(self) -> Option<u8> {
        match self {
            Self::Dialing => Some(3),
            Self::Ringing => Some(4),
            Self::Active => Some(1),
            Self::Clear => None,
        }
    }
}

/// No Debug implementation for data-bearing types. Never write SIP or SDP to logs.
pub enum Intent {
    Register,
    Mark(bool),
    RegistrationState(bool),
    /// Run one outgoing voice setup via ims-call-out, then return Prepared.
    Prepare,
    CallList(CallState),
    Send(Arc<str>),
    Reply(String),
    StartMedia {
        remote: Endpoint,
        body: Arc<str>,
    },
    StopMedia,
    DisableVoice,
    EndVoice,
    Deregister,
    /// Recover a marker from a previous standalone process with Expires 0.
    ClearRegistration,
    Report(Report),
    Handoff(Box<Handoff>),
    /// The persistent worker routes a different dialog to its normal idle handler.
    OtherRequest,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    TimeReversed,
    UnexpectedEvent,
    InvalidSession,
    InvalidMessage,
    MissingSdpAnswer,
    SequenceExhausted,
}
