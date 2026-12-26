//! One terminating call, from INVITE through media teardown or multi-call
//! handoff. The driver owns the SIP transport, registration and media plans.
use crate::peer_endpoint;
use crate::sip::*;
use crate::{answer_sdp, answer_update, offer_again, on_hold, Error, Session};
use a22x_ims_core::{matches_cancel, transaction_key};
use a22x_telephony::subscription::Binding;
use ims_call_out::{selection, Selection};
use std::collections::VecDeque;
use std::fmt;
use std::net::Ipv6Addr;
use std::sync::Arc;

pub use crate::sip::{Bye, Probe};

const SECOND: u64 = 1_000_000_000;
/// RFC 5057 probe of an answered call. This side never refreshes the
/// session (its 200 OK has no Session-Expires), and Telekom (to O2,
/// 19.12.2026) dropped such dialogs without sending a BYE.
pub const PROBE_NS: u64 = 15 * SECOND;
pub const DEFAULT_RINGING_SECS: u32 = 120;

fn duplex_answer(answer: &str) -> bool {
    answer.lines().any(|l| l == "a=curr:qos local sendrecv")
        && answer.lines().any(|l| l == "a=curr:qos remote sendrecv")
}

pub struct Config {
    pub owner: Binding,
    pub session: Session,
    /// Worker-generated, unique local dialog tag.
    pub tag: String,
    /// Value of the local Contact header, without its field name.
    pub contact: String,
    pub ringing_secs: u32,
    pub multi: bool,
}

/// When the initial offer does not request resource preconditions, IMS can
/// still reserve its audio bearer during alerting through reliable ringing.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AnswerPlacement {
    OnAcceptance,
    ReliableRinging,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    Preparing,
    Early,
    Ringing,
    Starting,
    Talking,
    Handoff,
    Done,
}

pub enum Event<'a> {
    Tick,
    Request(&'a str),
    /// An actual verdict from the incoming preparation plan.
    Prepared(bool),
    /// An actual verdict from initial or updated media negotiation.
    /// Preparation of the initial receive channel succeeded. The peer
    /// can now send RTP, but the call is not yet locally active.
    MediaConfigured,
    MediaStarted(bool),
    Answer,
    Hangup,
    Busy,
    Quit,
    /// The worker matched registration rejection to local_identity().
    Rejected,
    SessionLost,
    /// True only when the multi-call owner has accepted responsibility.
    Handoff(bool),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum End {
    Busy,
    Declined,
    Local,
    Remote,
    MediaUnavailable,
    RegistrationRejected,
    NoAck,
    Unavailable,
    Unanswered,
    SessionLost,
}

pub enum Report {
    Incoming(String),
    Active,
    Ended(End),
}

/// Worker pipe protocol only. Output may contain the calling party's number.
/// Why an offer inside the conversation gets no answer, without its text.
fn refused(offer: &str, error: Error) {
    let count = |prefix| offer.lines().filter(|l| l.starts_with(prefix)).count();
    eprintln!(
        "a22x-ims: an offer is refused: {error:?}, streams {}, addresses {}, formats {}, held {}",
        count("m="),
        count("c="),
        count("a=rtpmap:"),
        on_hold(offer)
    );
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Incoming(n) => write!(f, "incoming {n}"),
            Self::Active => f.write_str("active"),
            Self::Ended(end) => write!(
                f,
                "ended {}",
                match end {
                    End::Busy => "busy",
                    End::Declined => "declined",
                    End::Local => "local",
                    End::Remote => "remote",
                    End::MediaUnavailable => "failed:media-unavailable",
                    End::RegistrationRejected => "failed:registration-rejected",
                    End::NoAck => "failed:no-ack",
                    End::Unavailable => "unavailable",
                    End::Unanswered => "unanswered",
                    End::SessionLost => "failed:session-lost",
                }
            ),
        }
    }
}

pub struct Media {
    pub remote: (Ipv6Addr, u16),
    pub local_sdp: Arc<str>,
}

pub struct Handoff {
    pub invite: String,
    pub primary_final: String,
    pub number: String,
    pub local_identity: String,
    pub local_sdp: String,
    pub peer_body: String,
    pub tag: String,
    pub early_replies: Vec<(String, String)>,
}

/// All submitted intents are ordered. A media intent is a request to the
/// executor, never evidence of execution. Reply carries a complete SIP reply.
pub enum Intent {
    Reply(Arc<str>),
    Prepare,
    MediaStart(Media),
    Report(Report),
    CallList {
        number: String,
        state: u8,
    },
    Bye(Bye),
    /// In-dialog OPTIONS of an answered call. Send it once, never retry.
    Probe(Probe),
    MediaStop,
    /// Clear incoming call activity if no media start was requested.
    Reset,
    /// Withdraw this call from the modem's list.
    Clear,
    Handoff(Box<Handoff>),
    /// Unrelated request for the worker's idle request handler.
    Idle(String),
    Quit,
}

impl Intent {
    /// Only these already queued operations still belong to a terminated
    /// call after the worker has released its registration and dialog.
    pub fn is_local_release(&self) -> bool {
        matches!(self, Self::MediaStop | Self::Reset | Self::Clear)
    }
}

/// The peer's last INVITE inside the answered dialog.
struct Renewal {
    /// Its headers, to recognize a repeat, its ACK and its CANCEL.
    request: Arc<str>,
    seq: u32,
    /// The final response, repeated until its ACK (RFC 3261 section 13.3.1.4).
    reply: Arc<str>,
    unconfirmed: Option<Reliable>,
    /// That response carried our offer. The ACK brings the peer's answer.
    offered: bool,
}

struct Reliable {
    text: Arc<str>,
    due: u64,
    delay: u64,
}

impl Reliable {
    fn new(text: Arc<str>, now: u64) -> Self {
        Self {
            text,
            due: now.saturating_add(SECOND / 2),
            delay: SECOND,
        }
    }

    /// True after the last interval. Only retransmit the original SIP text.
    fn expired(&mut self, now: u64, out: &mut Vec<Intent>) -> bool {
        if now < self.due {
            return false;
        }
        if self.delay > 16 * SECOND {
            return true;
        }
        out.push(Intent::Reply(self.text.clone()));
        self.due = now.saturating_add(self.delay);
        self.delay *= 2;
        false
    }
}

struct Exchange {
    request: Arc<str>,
    response: Arc<str>,
}

/// Never reuse an Incoming for a different dialog. Deliver queued CANCELs
/// before Prepared/MediaStarted. Supply nondecreasing elapsed nanoseconds and
/// arm the earliest deadline, including separate executor operation timeouts.
/// While a handoff verdict is pending the worker must serialize input.
pub struct Incoming {
    config: Config,
    phase: Phase,
    now: u64,
    invite: Arc<str>,
    caller: String,
    identity: String,
    remote: Option<(Ipv6Addr, u16)>,
    local_sdp: Arc<str>,
    peer_body: String,
    preconditions: bool,
    hundred_rel: bool,
    ringing_sdp: bool,
    answer_pending: bool,
    qos_ready: bool,
    rseq: u8,
    provisional: Option<Reliable>,
    final_response: Option<Reliable>,
    primary_final: Option<Arc<str>>,
    acknowledged: bool,
    rejected: bool,
    ack_until: u64,
    expires: Option<u64>,
    media_requested: bool,
    initial_start: bool,
    media_update: bool,
    // At most two reliable provisional responses exist (183, then 180).
    pracks: Vec<Exchange>,
    early: VecDeque<Exchange>,
    handoff_offered: bool,
    probe_ns: u64,
    probe_at: Option<u64>,
    probe_seq: Option<u32>,
    // Next CSeq of a request this side originates in the dialog.
    cseq: u32,
    // The modem channel as last requested; kept while the peer holds.
    playing: Option<Selection>,
    renewal: Option<Renewal>,
    peer_contact: Option<Arc<str>>,
    peer_holds: bool,
}

impl Incoming {
    pub fn new(config: Config, now_ns: u64, invite: &str) -> Result<(Self, Vec<Intent>), Error> {
        Self::with_placement(config, now_ns, invite, AnswerPlacement::OnAcceptance)
    }

    pub fn with_placement(
        mut config: Config,
        now_ns: u64,
        invite: &str,
        placement: AnswerPlacement,
    ) -> Result<(Self, Vec<Intent>), Error> {
        if config.owner.generation == 0 {
            return Err(Error::Stale);
        }
        if !token(&config.tag) || !valid_field(&config.contact) || config.ringing_secs == 0 {
            return Err(Error::InvalidArgs);
        }
        let req = Request::parse(invite)?;
        if req.method != "INVITE" || tag(req.from).is_none() {
            return Err(Error::Protocol);
        }
        let mut out = vec![Intent::Reply(reply(invite, TRYING, None, "", ""))];
        let preconditions = req.body.contains("a=des:qos") && supports(invite, "precondition");
        let hundred_rel = supports(invite, "100rel");
        let ringing_sdp = placement == AnswerPlacement::ReliableRinging
            && hundred_rel
            && !req.body.contains("a=des:qos")
            && req.has_sdp();
        let remote = peer_endpoint(&config.session, req.body);
        // The modem owns the local audio path. Stage a bidirectional answer
        // if the originating end already has its resources. Nothing can
        // publish it until both local preparation commands are confirmed.
        // Otherwise request confirmation and await the next offer as before.
        let initial_duplex = preconditions && crate::peer_audio_ready(req.body);
        let answer = remote.and_then(|_| {
            answer_sdp(
                &mut config.session,
                req.body,
                !preconditions || initial_duplex,
            )
            .ok()
        });
        let (phase, local_sdp) = match answer {
            Some(body) => {
                out.push(Intent::Prepare);
                (Phase::Preparing, Arc::from(body))
            }
            None => {
                out.push(Intent::Reply(reply(
                    invite,
                    UNACCEPTABLE,
                    Some(&config.tag),
                    "",
                    "",
                )));
                (Phase::Done, Arc::from(""))
            }
        };
        let peer_body = if config.multi {
            req.body.into()
        } else {
            String::new()
        };
        Ok((
            Self {
                config,
                phase,
                now: now_ns,
                invite: Arc::from(invite),
                caller: req.display_number().into(),
                identity: req.local_identity().into(),
                remote,
                local_sdp,
                peer_body,
                preconditions,
                hundred_rel,
                ringing_sdp,
                answer_pending: false,
                qos_ready: false,
                rseq: 0,
                provisional: None,
                final_response: None,
                primary_final: None,
                acknowledged: false,
                rejected: false,
                ack_until: 0,
                expires: preconditions.then(|| now_ns.saturating_add(30 * SECOND + 1)),
                media_requested: false,
                initial_start: false,
                media_update: false,
                pracks: Vec::new(),
                early: VecDeque::new(),
                handoff_offered: false,
                probe_ns: PROBE_NS,
                probe_at: None,
                probe_seq: None,
                cseq: 1,
                playing: None,
                renewal: None,
                peer_contact: None,
                peer_holds: false,
            },
            out,
        ))
    }

    pub fn session(&self) -> &Session {
        &self.config.session
    }
    pub fn into_session(self) -> Session {
        self.config.session
    }
    pub fn local_identity(&self) -> &str {
        &self.identity
    }
    pub fn is_done(&self) -> bool {
        self.phase == Phase::Done
    }
    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// The peer of this answered call agreed not to listen: we answered
    /// recvonly or inactive. The modem channel still carries the microphone.
    pub fn peer_holds(&self) -> bool {
        self.phase == Phase::Talking && self.peer_holds
    }

    /// Interval of the dialog probe; zero turns it off. Only the parity
    /// tests against the legacy Python, which never probed, use zero.
    pub fn probe_interval(&mut self, interval_ns: u64) {
        self.probe_ns = interval_ns;
        if interval_ns == 0 {
            self.probe_at = None;
        }
    }

    /// The first CSeq of requests this side originates in the dialog: the
    /// probes, then the local BYE. Set it once, before the call is answered.
    pub fn first_cseq(&mut self, cseq: u32) -> Result<(), Error> {
        if cseq >= 1 << 31 {
            return Err(Error::InvalidArgs);
        }
        self.cseq = cseq;
        Ok(())
    }

    /// CSeq for the local BYE: above every probe already sent.
    pub fn next_cseq(&self) -> u32 {
        self.cseq
    }

    /// Negotiated flags for the terminal, field-free offer observation.
    pub fn offer_flags(&self) -> (bool, bool) {
        (self.hundred_rel, self.preconditions)
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        if matches!(self.phase, Phase::Done | Phase::Handoff) {
            return None;
        }
        [
            self.expires,
            self.provisional.as_ref().map(|p| p.due),
            self.final_response.as_ref().map(|p| p.due),
            self.renewal
                .as_ref()
                .and_then(|r| r.unconfirmed.as_ref())
                .map(|p| p.due),
            self.rejected.then_some(self.ack_until),
            self.probe_at,
        ]
        .into_iter()
        .flatten()
        .min()
    }

    pub fn observe(
        &mut self,
        owner: Binding,
        now_ns: u64,
        event: Event<'_>,
    ) -> Result<Vec<Intent>, Error> {
        if owner != self.config.owner || now_ns < self.now {
            return Err(Error::Stale);
        }
        if self.is_done() {
            return Err(Error::WrongState);
        }
        if self.phase == Phase::Handoff && !matches!(event, Event::Handoff(_)) {
            return Err(Error::InProgress);
        }
        self.now = now_ns;
        let mut out = Vec::new();
        match event {
            Event::Tick => self.tick(&mut out),
            Event::Request(text) => self.request(text, &mut out)?,
            Event::Prepared(ok) if self.phase == Phase::Preparing => {
                if !ok {
                    self.fail(UNAVAILABLE, End::MediaUnavailable, &mut out);
                } else if self.preconditions {
                    self.phase = Phase::Early;
                    // This is the first point at which the staged answer is
                    // valid. A matching PRACK is still required before 180.
                    self.qos_ready = duplex_answer(&self.local_sdp);
                    self.progress(PROGRESS, true, &mut out);
                } else {
                    self.ring(&mut out);
                }
            }
            Event::Answer => {
                if self.phase == Phase::Ringing {
                    // RFC 3262 section 3 forbids a successful final response
                    // before PRACK for a reliable provisional carrying SDP.
                    // Keep the user's choice, without opening the microphone.
                    if self.ringing_sdp && self.provisional.is_some() {
                        self.answer_pending = true;
                    } else {
                        self.begin_answer(&mut out)?;
                    }
                }
            }
            Event::MediaConfigured if self.phase == Phase::Starting => {
                self.initial_start = true;
                self.answer_dialog(&mut out);
            }
            Event::MediaStarted(ok) if self.phase == Phase::Talking && self.initial_start => {
                self.initial_start = false;
                if ok {
                    self.publish_active(&mut out);
                } else {
                    // A final answer was already sent. Never send a second final.
                    self.terminate(End::MediaUnavailable, &mut out);
                }
            }
            Event::MediaStarted(ok) if self.phase == Phase::Starting => {
                if ok {
                    self.answer_dialog(&mut out);
                    self.publish_active(&mut out);
                } else {
                    self.fail(UNAVAILABLE, End::MediaUnavailable, &mut out);
                }
            }
            Event::MediaStarted(ok) if self.phase == Phase::Talking && self.media_update => {
                self.media_update = false;
                if !ok {
                    self.terminate(End::MediaUnavailable, &mut out);
                } else {
                    self.offer_handoff(&mut out);
                }
            }
            Event::Hangup | Event::Busy | Event::Quit => {
                if self.phase == Phase::Talking {
                    self.terminate(End::Local, &mut out);
                } else if matches!(event, Event::Busy) {
                    self.fail(BUSY, End::Busy, &mut out);
                } else {
                    self.fail(DECLINE, End::Declined, &mut out);
                }
                if matches!(event, Event::Quit) {
                    out.push(Intent::Quit);
                }
            }
            Event::Rejected => {
                if self.phase != Phase::Talking {
                    self.fail(UNAVAILABLE, End::RegistrationRejected, &mut out);
                } else {
                    self.rejected = true;
                    if self.acknowledged || self.now >= self.ack_until {
                        self.terminate(End::RegistrationRejected, &mut out);
                    }
                }
            }
            Event::SessionLost => self.finish(End::SessionLost, &mut out),
            Event::Handoff(accepted) if self.phase == Phase::Handoff => {
                // A failed handoff keeps the single-call owner intact.
                self.phase = if accepted {
                    Phase::Done
                } else {
                    Phase::Talking
                };
                self.arm_probe();
            }
            _ => return Err(Error::WrongState),
        }
        Ok(out)
    }

    fn progress(&mut self, status: Status, reliable: bool, out: &mut Vec<Intent>) {
        let mut extra = format!("Contact: {}\r\n", self.config.contact);
        if reliable {
            self.rseq += 1;
            let require = if status == PROGRESS {
                "100rel,precondition"
            } else {
                "100rel"
            };
            extra.push_str(&format!("Require: {require}\r\nRSeq: {}\r\n", self.rseq));
        }
        let body = if status == PROGRESS || (status == RINGING && self.ringing_sdp) {
            self.local_sdp.as_ref()
        } else {
            ""
        };
        let reply = reply(&self.invite, status, Some(&self.config.tag), &extra, body);
        if reliable {
            self.provisional = Some(Reliable::new(reply.clone(), self.now));
        }
        out.push(Intent::Reply(reply));
    }

    fn ring(&mut self, out: &mut Vec<Intent>) {
        self.progress(RINGING, self.hundred_rel, out);
        self.phase = Phase::Ringing;
        self.expires = Some(
            self.now
                .saturating_add(u64::from(self.config.ringing_secs) * SECOND + 1),
        );
        out.push(Intent::CallList {
            number: self.caller.clone(),
            state: 5,
        });
        let mut caller = self.caller.clone();
        // The suffixes of a22x-ims-client, for the worker's line only. The
        // call list of the modem keeps the plain number.
        if crate::observation::conference(&self.invite) {
            caller.push_str(";conference");
        }
        if crate::observation::forwarded(&self.invite) {
            caller.push_str(";forwarded");
        }
        out.push(Intent::Report(Report::Incoming(caller)));
    }

    fn begin_answer(&mut self, out: &mut Vec<Intent>) -> Result<(), Error> {
        let start = self.start_media()?;
        self.phase = Phase::Starting;
        self.expires = None;
        self.answer_pending = false;
        self.media_requested = true;
        out.push(start);
        Ok(())
    }

    fn start_media(&mut self) -> Result<Intent, Error> {
        self.playing = selection(&self.local_sdp).ok();
        Ok(Intent::MediaStart(Media {
            remote: self.remote.ok_or(Error::WrongState)?,
            local_sdp: self.local_sdp.clone(),
        }))
    }

    fn answer_dialog(&mut self, out: &mut Vec<Intent>) {
        let extra = format!(
            "Contact: {}\r\nSupported: 100rel,timer\r\nAllow: INVITE,ACK,CANCEL,BYE,UPDATE,PRACK\r\n",
            self.config.contact,
        );
        // RFC 6337 section 3.1.1. Do not send a second SDP answer to
        // the INVITE after the reliable response has carried one.
        let body = if self.preconditions || self.ringing_sdp {
            ""
        } else {
            self.local_sdp.as_ref()
        };
        let text = reply(&self.invite, OK, Some(&self.config.tag), &extra, body);
        self.primary_final = Some(text.clone());
        self.final_response = Some(Reliable::new(text.clone(), self.now));
        self.ack_until = self.now.saturating_add(32 * SECOND);
        self.phase = Phase::Talking;
        out.push(Intent::Reply(text));
    }

    fn publish_active(&self, out: &mut Vec<Intent>) {
        out.push(Intent::CallList {
            number: self.caller.clone(),
            state: 1,
        });
        out.push(Intent::Report(Report::Active));
    }

    fn fail(&mut self, status: Status, end: End, out: &mut Vec<Intent>) {
        out.push(Intent::Reply(reply(
            &self.invite,
            status,
            Some(&self.config.tag),
            "",
            "",
        )));
        self.finish(end, out);
    }

    fn terminate(&mut self, end: End, out: &mut Vec<Intent>) {
        out.push(Intent::Bye(self.dialog()));
        self.finish(end, out);
    }

    fn finish(&mut self, end: End, out: &mut Vec<Intent>) {
        self.phase = Phase::Done;
        out.push(Intent::Report(Report::Ended(end)));
        out.push(if self.media_requested {
            Intent::MediaStop
        } else {
            Intent::Reset
        });
        out.push(Intent::Clear);
    }

    fn tick(&mut self, out: &mut Vec<Intent>) {
        if self.rejected && self.now >= self.ack_until {
            self.terminate(End::RegistrationRejected, out);
            return;
        }
        if self
            .provisional
            .as_mut()
            .is_some_and(|p| p.expired(self.now, out))
        {
            self.provisional = None;
            if self.ringing_sdp && self.phase == Phase::Ringing {
                self.fail(UNAVAILABLE, End::Unavailable, out);
                return;
            }
        }
        if self.expires.is_some_and(|at| self.now >= at) {
            let end = if self.phase == Phase::Ringing {
                End::Unanswered
            } else {
                End::Unavailable
            };
            self.fail(UNAVAILABLE, end, out);
            return;
        }
        if self
            .final_response
            .as_mut()
            .is_some_and(|p| p.expired(self.now, out))
        {
            self.final_response = None;
            if !self.rejected {
                self.terminate(End::NoAck, out);
            }
            return;
        }
        if let Some(renewal) = &mut self.renewal {
            if renewal
                .unconfirmed
                .as_mut()
                .is_some_and(|p| p.expired(self.now, out))
            {
                // The dialog itself was confirmed long ago. A lost ACK does
                // not end the conversation; the probe finds a dead one.
                renewal.unconfirmed = None;
                renewal.offered = false;
            }
        }
        if self.phase == Phase::Talking && self.probe_at.is_some_and(|at| self.now >= at) {
            // One OPTIONS per interval, no retransmission: a lost one only
            // delays the next probe. Only a 481 to it ends the call.
            let seq = self.cseq;
            let Some(next) = seq.checked_add(1).filter(|n| *n < 1 << 31) else {
                self.probe_at = None;
                return;
            };
            self.cseq = next;
            self.probe_seq = Some(seq);
            self.probe_at = Some(self.now.saturating_add(self.probe_ns));
            out.push(Intent::Probe(Probe {
                dialog: self.dialog(),
                cseq: seq,
            }));
        }
    }

    /// Start probing once the answer is acknowledged and the call stays with
    /// this owner: no handoff to the multi-call state is still possible.
    fn arm_probe(&mut self) {
        if self.phase == Phase::Talking
            && self.acknowledged
            && self.probe_ns != 0
            && self.probe_at.is_none()
            && (!self.config.multi || self.handoff_offered)
        {
            self.probe_at = Some(self.now.saturating_add(self.probe_ns));
        }
    }

    /// RFC 5057: a 481 to a request inside the dialog ends it. The network
    /// forgot the call without a BYE, so none is sent. Any other answer, or
    /// an answer to an older probe, keeps the call.
    fn probe_response(&mut self, text: &str, out: &mut Vec<Intent>) {
        if self.phase != Phase::Talking {
            return;
        }
        let Some((code, seq, method)) = response(text) else {
            return;
        };
        if code < 200
            || method != "OPTIONS"
            || self.probe_seq != Some(seq)
            || one(text, "Call-ID") != one(&self.invite, "Call-ID")
            || one(text, "From").and_then(tag) != Some(self.config.tag.as_str())
        {
            return;
        }
        self.probe_seq = None;
        if code == 481 {
            self.finish(End::Remote, out);
        }
    }

    fn dialog(&self) -> Bye {
        Bye {
            invite: self.invite.clone(),
            tag: self.config.tag.clone(),
            local: self.config.session.me,
            contact: self.peer_contact.clone(),
        }
    }

    fn request(&mut self, text: &str, out: &mut Vec<Intent>) -> Result<(), Error> {
        if text.starts_with("SIP/2.0 ") {
            self.probe_response(text, out);
            return Ok(());
        }
        let req = Request::parse(text)?;
        if Some(req.cid) != one(&self.invite, "Call-ID") {
            if req.method == "INVITE" {
                out.push(Intent::Reply(reply(text, BUSY, None, "", "")));
            } else {
                out.push(Intent::Idle(text.into()));
            }
            return Ok(());
        }
        let same_dialog = tag(req.to) == Some(self.config.tag.as_str())
            && tag(req.from) == one(&self.invite, "From").and_then(tag);
        match req.method {
            "INVITE" => self.invite_again(&req, same_dialog, out)?,
            "ACK" if same_dialog && self.renewal_seq() == req.seq.parse().ok() => {
                self.renewal_confirmed(&req, out)?;
            }
            "ACK" => {
                let seq = one(&self.invite, "CSeq").and_then(|v| v.split_ascii_whitespace().next());
                if self.phase == Phase::Talking && same_dialog && seq == Some(req.seq) {
                    self.final_response = None;
                    self.acknowledged = true;
                    if self.rejected {
                        self.terminate(End::RegistrationRejected, out);
                    } else {
                        self.offer_handoff(out);
                        self.arm_probe();
                    }
                }
            }
            "CANCEL" if matches_cancel(&self.invite, text) => {
                out.push(Intent::Reply(reply(text, OK, None, "", "")));
                if self.phase != Phase::Talking {
                    self.fail(TERMINATED, End::Remote, out);
                }
            }
            // The renewal it names already has its final response.
            "CANCEL"
                if self
                    .renewal
                    .as_ref()
                    .is_some_and(|r| matches_cancel(&r.request, text)) =>
            {
                out.push(Intent::Reply(reply(text, OK, None, "", "")));
            }
            "CANCEL" => out.push(Intent::Reply(reply(text, UNMATCHED, None, "", ""))),
            "PRACK" | "UPDATE" | "BYE" if !same_dialog => {
                out.push(Intent::Reply(reply(text, UNMATCHED, None, "", "")));
            }
            "PRACK" | "UPDATE" => self.update(&req, out)?,
            "BYE" => {
                out.push(Intent::Reply(reply(text, OK, None, "", "")));
                self.finish(End::Remote, out);
            }
            _ => out.push(Intent::Reply(reply(text, OK, None, "", ""))),
        }
        Ok(())
    }

    fn renewal_seq(&self) -> Option<u32> {
        self.renewal.as_ref().map(|r| r.seq)
    }

    /// An INVITE that names this call: a repeat of the first one, or an
    /// update of the answered session such as hold, resume or a session
    /// timer. Every one of them gets a final response.
    fn invite_again(
        &mut self,
        req: &Request<'_>,
        same_dialog: bool,
        out: &mut Vec<Intent>,
    ) -> Result<(), Error> {
        let key = transaction_key(req.text);
        if key == transaction_key(&self.invite) {
            // The first response is still on its way, or goes out again
            // until the ACK. A repeated INVITE does not restart this call.
            if self.final_response.is_some() {
                out.extend(self.primary_final.clone().map(Intent::Reply));
            }
            return Ok(());
        }
        if let Some(last) = self
            .renewal
            .as_ref()
            .filter(|r| transaction_key(&r.request) == key)
        {
            out.push(Intent::Reply(last.reply.clone()));
            return Ok(());
        }
        let refuse = |status, extra| Intent::Reply(reply(req.text, status, None, extra, ""));
        if tag(req.to).is_none() {
            out.push(Intent::Reply(reply(
                req.text,
                LOOP,
                Some(&self.config.tag),
                "",
                "",
            )));
            return Ok(());
        }
        if !same_dialog {
            out.push(refuse(UNMATCHED, ""));
            return Ok(());
        }
        let seq: u32 = req.seq.parse().map_err(|_| Error::Protocol)?;
        let last = self.renewal_seq().or_else(|| {
            let first = one(&self.invite, "CSeq")?;
            first.split_ascii_whitespace().next()?.parse().ok()
        });
        if self.phase != Phase::Talking {
            // RFC 3261 section 14.2: the first INVITE is not answered yet.
            out.push(refuse(NOT_NOW, "Retry-After: 2\r\n"));
            return Ok(());
        }
        if last.is_some_and(|last| seq <= last) {
            out.push(refuse(NOT_NOW, ""));
            return Ok(());
        }
        out.push(refuse(TRYING, ""));
        let mut offered = false;
        let mut moved = None;
        let text = if self.offer_pending() {
            // Our own offer or its media is outstanding (RFC 3261 14.2).
            reply(req.text, PENDING, None, "", "")
        } else {
            let answer = if req.body.is_empty() {
                offered = true;
                offer_again(&mut self.config.session, &self.local_sdp).ok()
            } else if req.has_sdp() {
                moved = Some(req.body);
                let answer = answer_update(&mut self.config.session, req.body, &self.local_sdp);
                answer.map_err(|e| refused(req.body, e)).ok()
            } else {
                None
            };
            match answer {
                Some(body) => {
                    self.local_sdp = body.into();
                    self.updated(req);
                    let extra = format!(
                        "Contact: {}\r\nSupported: 100rel,timer\r\n\
                         Allow: INVITE,ACK,CANCEL,BYE,UPDATE,PRACK\r\n{}",
                        self.config.contact,
                        session_timer(req.text),
                    );
                    reply(req.text, OK, None, &extra, &self.local_sdp)
                }
                None => {
                    // The conversation goes on as it was.
                    (offered, moved) = (false, None);
                    reply(req.text, UNACCEPTABLE, None, "", "")
                }
            }
        };
        out.push(Intent::Reply(text.clone()));
        self.renewal = Some(Renewal {
            request: req.text[..req.text.len() - req.body.len()].into(),
            seq,
            reply: text.clone(),
            unconfirmed: Some(Reliable::new(text, self.now)),
            offered,
        });
        if let Some(body) = moved {
            self.follow_peer(body, out)?;
        }
        Ok(())
    }

    fn renewal_confirmed(&mut self, req: &Request<'_>, out: &mut Vec<Intent>) -> Result<(), Error> {
        let Some(renewal) = &mut self.renewal else {
            return Ok(());
        };
        renewal.unconfirmed = None;
        let answered = std::mem::take(&mut renewal.offered);
        // Whoever confirms an update has also seen the first answer.
        self.final_response = None;
        self.acknowledged = true;
        self.arm_probe();
        if answered && self.phase == Phase::Talking && req.has_sdp() {
            self.follow_peer(req.body, out)?;
        }
        Ok(())
    }

    fn offer_pending(&self) -> bool {
        self.media_update || self.initial_start || self.renewal.as_ref().is_some_and(|r| r.offered)
    }

    /// Keep what an accepted update changes in the dialog itself.
    fn updated(&mut self, req: &Request<'_>) {
        if let Some(contact) = one(req.text, "Contact").filter(|_| req.method != "PRACK") {
            self.peer_contact = Some(contact.into());
        }
        if self.config.multi && !req.body.is_empty() {
            self.peer_body.clear();
            self.peer_body.push_str(req.body);
        }
    }

    /// Move the modem channel only if the peer hears us at another address
    /// or with another codec. A hold leaves the channel alone, so the return
    /// to the same session needs no command and no gap.
    fn follow_peer(&mut self, body: &str, out: &mut Vec<Intent>) -> Result<(), Error> {
        self.peer_holds = on_hold(body);
        let Some(remote) = peer_endpoint(&self.config.session, body).filter(|_| !on_hold(body))
        else {
            return Ok(());
        };
        if self.remote == Some(remote) && self.playing == selection(&self.local_sdp).ok() {
            return Ok(());
        }
        self.remote = Some(remote);
        self.media_update = true;
        out.push(self.start_media()?);
        Ok(())
    }

    fn valid_rack(&self, req: &Request<'_>) -> bool {
        let Some(rack) = one(req.text, "RAck") else {
            return false;
        };
        let mut parts = rack.split_ascii_whitespace();
        let Some(rseq) = parts.next() else {
            return false;
        };
        self.provisional.is_some()
            && rseq == self.rseq.to_string()
            && one(&self.invite, "CSeq").is_some_and(|seq| parts.eq(seq.split_ascii_whitespace()))
    }

    fn update(&mut self, req: &Request<'_>, out: &mut Vec<Intent>) -> Result<(), Error> {
        let prack = req.method == "PRACK";
        let key = transaction_key(req.text);
        // Replay a previously successful transaction before testing RAck.
        // Its provisional response may have already been retired.
        if let Some(entry) = self
            .pracks
            .iter()
            .chain(&self.early)
            .find(|e| transaction_key(&e.request) == key)
        {
            out.push(Intent::Reply(entry.response.clone()));
            return Ok(());
        }
        if prack {
            if !self.valid_rack(req) {
                out.push(Intent::Reply(reply(req.text, UNMATCHED, None, "", "")));
                return Ok(());
            }
            if !req.body.is_empty()
                && self
                    .provisional
                    .as_ref()
                    .is_some_and(|p| p.text.ends_with("\r\n\r\n"))
            {
                out.push(Intent::Reply(reply(req.text, UNACCEPTABLE, None, "", "")));
                return Ok(());
            }
        }
        if matches!(self.phase, Phase::Preparing | Phase::Starting) {
            // Complete the outstanding media operation before renegotiating
            // (RFC 3311 section 5.2).
            out.push(Intent::Reply(reply(
                req.text,
                NOT_NOW,
                None,
                "Retry-After: 2\r\n",
                "",
            )));
            return Ok(());
        }
        if !req.body.is_empty() && self.offer_pending() {
            out.push(Intent::Reply(reply(req.text, PENDING, None, "", "")));
            return Ok(());
        }
        let talking = self.phase == Phase::Talking;
        let mut answer = "";
        if !req.body.is_empty() {
            let session = &mut self.config.session;
            let negotiated = if !req.has_sdp() {
                None
            } else if talking {
                let answer = answer_update(session, req.body, &self.local_sdp);
                answer.map_err(|e| refused(req.body, e)).ok()
            } else {
                peer_endpoint(session, req.body).and_then(|remote| {
                    let body = answer_sdp(session, req.body, true).ok()?;
                    self.remote = Some(remote);
                    Some(body)
                })
            };
            let Some(body) = negotiated else {
                out.push(Intent::Reply(reply(
                    req.text,
                    UNACCEPTABLE,
                    Some(&self.config.tag),
                    "",
                    "",
                )));
                return Ok(());
            };
            self.local_sdp = body.into();
            answer = &self.local_sdp;
            self.qos_ready = duplex_answer(answer);
        }
        let extra = if !prack || !answer.is_empty() {
            let timer = if talking {
                session_timer(req.text)
            } else {
                String::new()
            };
            format!("Contact: {}\r\n{timer}", self.config.contact)
        } else {
            String::new()
        };
        let response = reply(req.text, OK, None, &extra, answer);
        out.push(Intent::Reply(response.clone()));
        self.updated(req);
        // The worker needs full request bodies only for a multi-call handoff.
        let request: Arc<str> = if self.config.multi {
            req.text.into()
        } else {
            req.text[..req.text.len() - req.body.len()].into()
        };
        if prack {
            self.provisional = None;
            self.pracks.push(Exchange {
                request: request.clone(),
                response: response.clone(),
            });
        }
        if self.early.len() == 8 {
            self.early.pop_front();
        }
        self.early.push_back(Exchange { request, response });
        if prack && self.phase == Phase::Ringing && self.answer_pending {
            self.begin_answer(out)?;
        } else if self.phase == Phase::Early && self.qos_ready && self.provisional.is_none() {
            self.ring(out);
        } else if talking && !req.body.is_empty() {
            self.follow_peer(req.body, out)?;
        }
        self.offer_handoff(out);
        Ok(())
    }

    fn offer_handoff(&mut self, out: &mut Vec<Intent>) {
        if !self.config.multi
            || self.handoff_offered
            || self.phase != Phase::Talking
            || self.rejected
            || !self.acknowledged
            || self.provisional.is_some()
            || self.media_update
            || self.initial_start
        {
            return;
        }
        let Some(final_reply) = &self.primary_final else {
            return;
        };
        self.handoff_offered = true;
        self.phase = Phase::Handoff;
        out.push(Intent::Handoff(Box::new(Handoff {
            invite: self.invite.to_string(),
            primary_final: final_reply.to_string(),
            number: self.caller.clone(),
            local_identity: self.identity.clone(),
            local_sdp: self.local_sdp.to_string(),
            peer_body: self.peer_body.clone(),
            tag: self.config.tag.clone(),
            early_replies: self
                .early
                .iter()
                .map(|pair| (pair.request.to_string(), pair.response.to_string()))
                .collect(),
        })));
    }
}
