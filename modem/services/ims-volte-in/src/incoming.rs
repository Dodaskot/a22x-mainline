//! One terminating call, from INVITE through media teardown or multi-call
//! handoff. The driver owns the SIP transport, registration and media plans.
use crate::sip::*;
use crate::{answer_sdp, Error, Session};
use a22x_ims_core::{matches_cancel, transaction_key};
use a22x_telephony::subscription::Binding;
use ims_call_out::sdp_endpoint;
use std::collections::VecDeque;
use std::fmt;
use std::net::Ipv6Addr;
use std::sync::Arc;

pub use crate::sip::Bye;

const SECOND: u64 = 1_000_000_000;
pub const DEFAULT_RINGING_SECS: u32 = 120;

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
    media_update: bool,
    // At most two reliable provisional responses exist (183, then 180).
    pracks: Vec<Exchange>,
    early: VecDeque<Exchange>,
    handoff_offered: bool,
}

impl Incoming {
    pub fn new(
        mut config: Config,
        now_ns: u64,
        invite: &str,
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
        let remote = sdp_endpoint(req.body);
        let answer =
            remote.and_then(|_| answer_sdp(&mut config.session, req.body, !preconditions).ok());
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
                hundred_rel: supports(invite, "100rel"),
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
                media_update: false,
                pracks: Vec::new(),
                early: VecDeque::new(),
                handoff_offered: false,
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
            self.rejected.then_some(self.ack_until),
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
                    self.progress(PROGRESS, true, &mut out);
                } else {
                    self.ring(&mut out);
                }
            }
            Event::Answer => {
                if self.phase == Phase::Ringing {
                    self.phase = Phase::Starting;
                    self.expires = None;
                    self.media_requested = true;
                    out.push(self.start_media()?);
                }
            }
            Event::MediaStarted(ok) if self.phase == Phase::Starting => {
                if ok {
                    self.activate(&mut out);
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
        let body = if status == PROGRESS {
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
        out.push(Intent::Report(Report::Incoming(self.caller.clone())));
    }

    fn start_media(&self) -> Result<Intent, Error> {
        Ok(Intent::MediaStart(Media {
            remote: self.remote.ok_or(Error::WrongState)?,
            local_sdp: self.local_sdp.clone(),
        }))
    }

    fn activate(&mut self, out: &mut Vec<Intent>) {
        let extra = format!(
            "Contact: {}\r\nSupported: 100rel,timer\r\nAllow: INVITE,ACK,CANCEL,BYE,UPDATE,PRACK\r\n",
            self.config.contact,
        );
        let body = if self.preconditions {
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
        out.push(Intent::Bye(Bye {
            invite: self.invite.clone(),
            tag: self.config.tag.clone(),
            local: self.config.session.me,
        }));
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
        }
    }

    fn request(&mut self, text: &str, out: &mut Vec<Intent>) -> Result<(), Error> {
        if text.starts_with("SIP/2.0 ") {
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
            "INVITE" => {} // A retransmitted INVITE does not restart this call.
            "ACK" => {
                let seq = one(&self.invite, "CSeq").and_then(|v| v.split_ascii_whitespace().next());
                if self.phase == Phase::Talking && same_dialog && seq == Some(req.seq) {
                    self.final_response = None;
                    self.acknowledged = true;
                    if self.rejected {
                        self.terminate(End::RegistrationRejected, out);
                    } else {
                        self.offer_handoff(out);
                    }
                }
            }
            "CANCEL" if matches_cancel(&self.invite, text) => {
                out.push(Intent::Reply(reply(text, OK, None, "", "")));
                if self.phase != Phase::Talking {
                    self.fail(TERMINATED, End::Remote, out);
                }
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
        if matches!(self.phase, Phase::Preparing | Phase::Starting) || self.media_update {
            // Complete the outstanding media operation before renegotiating.
            return Err(Error::InProgress);
        }
        let mut answer = "";
        if !req.body.is_empty() {
            let negotiated = sdp_endpoint(req.body)
                .filter(|_| req.has_sdp())
                .and_then(|remote| {
                    answer_sdp(&mut self.config.session, req.body, true)
                        .ok()
                        .map(|body| (remote, body))
                });
            let Some((remote, body)) = negotiated else {
                out.push(Intent::Reply(reply(
                    req.text,
                    UNACCEPTABLE,
                    Some(&self.config.tag),
                    "",
                    "",
                )));
                return Ok(());
            };
            self.remote = Some(remote);
            self.local_sdp = body.into();
            if self.config.multi {
                self.peer_body.clear();
                self.peer_body.push_str(req.body);
            }
            answer = &self.local_sdp;
            self.qos_ready = answer.lines().any(|l| l == "a=curr:qos local sendrecv")
                && answer.lines().any(|l| l == "a=curr:qos remote sendrecv");
        }
        let extra = if !prack || !answer.is_empty() {
            format!("Contact: {}\r\n", self.config.contact)
        } else {
            String::new()
        };
        let response = reply(req.text, OK, None, &extra, answer);
        out.push(Intent::Reply(response.clone()));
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
        if self.phase == Phase::Early && self.qos_ready && self.provisional.is_none() {
            self.ring(out);
        } else if self.phase == Phase::Talking
            && !req.body.is_empty()
            && !req
                .body
                .lines()
                .any(|l| l.starts_with("a=sendonly") || l.starts_with("a=inactive"))
        {
            self.media_update = true;
            out.push(self.start_media()?);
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
