use crate::wire::{field, outgoing_headers, tag, Dialog, Method, Wire};
use crate::{
    body_codec, CallState, End, Endpoint, Error, Event, Fallback, Handoff, Intent, Mode, Report,
    Request, Response,
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

const SECOND: u64 = 1_000_000_000;
const SETUP: u64 = 700_000_000;
// RFC 3261 §17.1.1.2: UDP timer A starts at T1 and doubles. Timer B
// is absolute on both transports, including time lost to delayed ticks.
const T1: u64 = SECOND / 2;
const TRANSACTION: u64 = 64 * T1;
/// The first proxy answers an INVITE at once with 100. A person does not wait
/// the 32 s of Timer B for a network that said nothing. A late answer still
/// belongs to this transaction and is cancelled or released.
const SILENCE: u64 = 10 * SECOND;
/// With its first answer, also a bare 100, the network has the call and looks
/// for the other phone. Timer C of the stock profiles ends that search
/// (imsprofile: C:180000), nothing in its call states does it earlier.
const SEARCH: u64 = 180 * SECOND;
/// The standalone mode goes over to the circuit instead of waiting.
const STALL: u64 = 10 * SECOND;
/// RFC 5057 probe of an answered call whose session the network refreshes:
/// Telekom (to O2, 19.12.2026) dropped such dialogs without a BYE.
const PROBE: u64 = 15 * SECOND;
const MAX_FORKS: usize = 8;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    Registering,
    WaitingForSession,
    Warming,
    Preparing,
    Inviting,
    StartingMedia,
    OfferingHandoff,
    Active,
    Releasing,
    /// The user has already seen ended local. Only finish the outstanding INVITE.
    Detached,
    Deregistering,
    Delegated,
    Done,
}

struct Media {
    remote: Endpoint,
    body: Arc<str>,
}

/// An INVITE can have several early dialogs with the same Call-ID and
/// different remote tags. Only the winning dialog can supply missing SDP.
#[derive(Default)]
struct EarlyMedia {
    peer: Option<Media>,
    local_answer: Option<String>,
}

struct Refresh {
    // Preserve the negotiated decimal spelling when constructing UPDATE.
    digits: Box<str>,
    half_ns: u64,
    awaiting_active: bool,
}

struct Release {
    branch: String,
    reason: End,
    until: u64,
}

/// Own exactly one instance per outgoing transaction. It is intentionally not
/// Clone: a detached INVITE and a new command must never share mutable state.
pub struct Outgoing {
    mode: Mode,
    phase: Phase,
    number: String,
    /// The conference server that this call goes to instead of a number.
    server: Option<Box<str>>,
    start: u64,
    now: u64,
    exit: Option<u8>,
    registered: bool,
    voice: bool,
    wire: Option<Box<Wire>>,
    invite: Option<Arc<str>>,
    invited_at: u64,
    retransmit_at: u64,
    sent: u8,
    heard_at: Option<u64>,
    /// The first sign of the other side, or its first ringing.
    progress_at: Option<u64>,
    rang: bool,
    hung: bool,
    rejected: bool,
    cancelled_at: Option<u64>,
    cancel_behind_prack: bool,
    stalled: bool,
    cseq: u32,
    pracks: BTreeSet<(String, u32)>,
    early_media: BTreeMap<String, EarlyMedia>,
    dialog: Option<Dialog>,
    ack: Option<Arc<str>>,
    media: Option<Media>,
    media_requested: bool,
    changing_media: bool,
    local_answer: Option<String>,
    final_packet: Option<String>,
    refresh: Option<Refresh>,
    refresh_at: Option<u64>,
    probe_at: Option<u64>,
    probe_seq: Option<u32>,
    /// CSeq and end of an offer this side made in a 200 to an INVITE without
    /// one. The peer answers it in the ACK.
    offered: Option<(String, u64)>,
    peer_holds: bool,
    release: Option<Release>,
    detached_until: u64,
    detached_final: bool,
    detached_acks: Vec<(String, Arc<str>)>,
}

impl Outgoing {
    /// number is the normalized result of full_number or ims-dialplan. Pass None
    /// for an unsupported destination. No raw subscriber identity is required.
    pub fn new(
        mode: Mode,
        now_ns: u64,
        has_session: bool,
        number: Option<&str>,
    ) -> (Self, Vec<Intent>) {
        let mut state = Self::empty(mode, now_ns);
        let mut out = Vec::new();
        if !has_session {
            state.fallback_no_session(&mut out);
        } else if let Some(address) = number.filter(|n| server(n, mode)) {
            // No number to show: the modem's call list gets none either.
            state.server = Some(address.into());
            state.phase = Phase::WaitingForSession;
        } else if let Some(number) = number.filter(|n| valid_number(n, mode)) {
            state.number = number.to_owned();
            if mode == Mode::Standalone {
                state.phase = Phase::Registering;
                out.push(Intent::RegistrationState(false));
                out.push(Intent::Register);
            } else {
                state.phase = Phase::WaitingForSession;
            }
        } else {
            state.finish(Report::Fallback(Fallback::NotFullNumber), &mut out);
        }
        (state, out)
    }

    /// The standalone --deregister path never makes a call.
    pub fn recover(now_ns: u64, marked: bool) -> (Self, Vec<Intent>) {
        let mut state = Self::empty(Mode::Standalone, now_ns);
        if marked {
            state.phase = Phase::Deregistering;
            (state, vec![Intent::ClearRegistration])
        } else {
            state.exit = Some(0);
            (state, Vec::new())
        }
    }

    fn empty(mode: Mode, now: u64) -> Self {
        Self {
            mode,
            phase: Phase::Done,
            number: String::new(),
            server: None,
            start: now,
            now,
            exit: None,
            registered: false,
            voice: false,
            wire: None,
            invite: None,
            invited_at: 0,
            retransmit_at: 0,
            sent: 0,
            heard_at: None,
            progress_at: None,
            rang: false,
            hung: false,
            rejected: false,
            cancelled_at: None,
            cancel_behind_prack: false,
            stalled: false,
            cseq: 1,
            pracks: BTreeSet::new(),
            early_media: BTreeMap::new(),
            dialog: None,
            ack: None,
            media: None,
            media_requested: false,
            changing_media: false,
            local_answer: None,
            final_packet: None,
            refresh: None,
            refresh_at: None,
            probe_at: None,
            probe_seq: None,
            offered: None,
            peer_holds: false,
            release: None,
            detached_until: 0,
            detached_final: false,
            detached_acks: Vec::new(),
        }
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }
    pub fn number(&self) -> &str {
        &self.number
    }

    /// Routing key for the worker's single reader, including detached legs.
    pub fn call_id(&self) -> Option<&str> {
        self.wire.as_deref().map(|w| w.call_id.as_str())
    }

    /// Available after cleanup of a standalone command. A persistent worker
    /// consumes Report directly and never derives retry policy from exit codes.
    pub fn exit_code(&self) -> Option<u8> {
        (self.phase == Phase::Done && !self.persistent())
            .then_some(self.exit)
            .flatten()
    }

    /// Nothing but its INVITE was written for this call, and nothing heard.
    pub fn invite_only(&self) -> bool {
        self.persistent()
            && self.phase == Phase::Inviting
            && self.heard_at.is_none()
            && self.cancelled_at.is_none()
    }

    fn persistent(&self) -> bool {
        self.mode != Mode::Standalone
    }

    fn wire(&self) -> &Wire {
        self.wire
            .as_deref()
            .expect("dialog phases require a validated session")
    }

    fn ringback(&self) -> u64 {
        match self.mode {
            Mode::Standalone => 120 * SECOND,
            Mode::Persistent { ringback_secs, .. } => u64::from(ringback_secs) * SECOND,
        }
    }

    fn silence(&self) -> u64 {
        if self.persistent() {
            SILENCE
        } else {
            TRANSACTION
        }
    }

    /// How long an answered INVITE goes on without any sign of the other side.
    fn search(&self) -> u64 {
        if self.persistent() {
            SEARCH
        } else {
            STALL
        }
    }

    /// The last instant of the ringing. It starts with the other phone, which
    /// can be found late, and not with the INVITE.
    fn ring_end(&self) -> u64 {
        let from = match (self.heard_at, self.progress_at) {
            (Some(_), None) if self.persistent() => return u64::MAX,
            (_, Some(at)) if self.persistent() => at,
            _ => self.invited_at,
        };
        from.saturating_add(self.ringback())
    }

    fn cancel_wait(&self) -> u64 {
        if self.persistent() && (self.rejected || self.stalled) {
            TRANSACTION
        } else if self.stalled {
            3 * SECOND + 1
        } else if self.persistent() {
            6 * SECOND
        } else {
            6 * SECOND + 1
        }
    }

    /// Earliest instant at which a Tick can advance the state. The original
    /// strict ">" comparisons use the next integer nanosecond.
    pub fn deadline_ns(&self) -> Option<u64> {
        Some(match self.phase {
            Phase::Warming => self.start.saturating_add(SETUP),
            Phase::Inviting => {
                if let Some(at) = self.cancelled_at {
                    return Some(at.saturating_add(self.cancel_wait()));
                }
                if self.rejected && self.heard_at.is_none() {
                    return Some(self.invited_at.saturating_add(TRANSACTION));
                }
                let mut next = self.ring_end().saturating_add(1);
                if let Some(first) = self.heard_at {
                    let waits = if self.persistent() {
                        self.progress_at.is_none()
                    } else {
                        self.dialog.is_none() && self.pracks.is_empty()
                    };
                    if waits {
                        next = next.min(first.saturating_add(self.search() + 1));
                    }
                } else {
                    if !self.wire().tcp {
                        next = next.min(self.retransmit_at);
                    }
                    next = next.min(self.invited_at.saturating_add(self.silence()));
                }
                next
            }
            Phase::Active => return self.refresh_at.into_iter().chain(self.probe_at).min(),
            Phase::Releasing => self.release.as_ref()?.until,
            Phase::Detached => self.detached_until,
            _ => return None,
        })
    }

    /// Supply commands before a simultaneous Tick. Never replay a previous
    /// intent after a failed or uncertain send. Send Event::Failed instead.
    pub fn observe(&mut self, now_ns: u64, event: Event<'_>) -> Result<Vec<Intent>, Error> {
        if now_ns < self.now {
            return Err(Error::TimeReversed);
        }
        self.now = now_ns;
        let mut out = Vec::new();
        match self.phase {
            Phase::Done | Phase::Delegated => return Ok(out),
            Phase::Deregistering => {
                match event {
                    Event::Deregistered(ok) => {
                        if ok {
                            out.push(Intent::Mark(false));
                        }
                        self.exit.get_or_insert(u8::from(!ok));
                        self.phase = Phase::Done;
                    }
                    Event::Failed | Event::SessionLost => {
                        self.exit.get_or_insert(1);
                        self.phase = Phase::Done;
                    }
                    _ => {}
                }
                return Ok(out);
            }
            Phase::Detached => {
                if now_ns >= self.detached_until
                    || matches!(event, Event::Failed | Event::SessionLost)
                {
                    self.phase = Phase::Done;
                } else if let Event::Response(response) = event {
                    self.detached(&response, &mut out)?;
                }
                return Ok(out);
            }
            _ => {}
        }
        match event {
            Event::Tick => self.tick(&mut out)?,
            Event::Ready(session)
                if matches!(self.phase, Phase::Registering | Phase::WaitingForSession) =>
            {
                if !self.persistent() {
                    self.registered = true;
                    out.push(Intent::Mark(true));
                    out.push(Intent::RegistrationState(true));
                    out.push(Intent::Report(Report::Registered));
                }
                let target = match &self.server {
                    Some(address) => address.to_string(),
                    None => format!("tel:{}", self.number),
                };
                match Wire::new(session, target, self.mode) {
                    Ok(wire) => self.wire = Some(Box::new(wire)),
                    Err(_) if self.registered => {
                        // Registration already succeeded. Preserve the marker
                        // and release it even when the dialog cannot be built.
                        self.finish(Report::Ended(End::RuntimeError), &mut out);
                        return Ok(out);
                    }
                    Err(error) => return Err(error),
                }
                self.phase = Phase::Warming;
                if self.hung {
                    self.finish(Report::Ended(End::Local), &mut out);
                } else {
                    self.tick(&mut out)?;
                }
            }
            Event::Path {
                port,
                contact,
                server,
            } => {
                self.wire
                    .as_deref_mut()
                    .ok_or(Error::UnexpectedEvent)?
                    .change_path(port, contact, server)?;
            }
            Event::RegistrationFailed if self.phase == Phase::Registering => {
                self.finish(
                    if self.hung {
                        Report::Ended(End::Local)
                    } else {
                        Report::Fallback(Fallback::NoRegistration)
                    },
                    &mut out,
                );
            }
            Event::Prepared(ok) if self.phase == Phase::Preparing => {
                if ok {
                    let packet = self.wire().render(Method::Invite, 1);
                    self.invite = Some(packet.bytes.clone());
                    self.sent = 1;
                    self.invited_at = self.now;
                    self.retransmit_at = self.now.saturating_add(T1);
                    self.phase = Phase::Inviting;
                    out.push(Intent::Send(packet.bytes));
                } else if self.persistent() {
                    self.fallback_no_session(&mut out);
                } else {
                    self.finish(Report::Ended(End::RuntimeError), &mut out);
                }
            }
            // The network knows nothing of this call, and the registration is
            // as good as before. The worker has been told of an INVITE, so
            // this is no longer a call which may go over the circuit.
            Event::InviteNotSent if self.invite_only() && self.sent == 1 => {
                self.sent = 0;
                self.invite = None;
                self.finish(Report::Ended(End::NotSent), &mut out);
            }
            // An earlier copy went out. The next one is due as always.
            Event::InviteNotSent if self.invite_only() => {}
            Event::Unavailable if self.sent == 0 => self.fallback_no_session(&mut out),
            Event::FailedBeforeMedia
                if self.phase == Phase::StartingMedia && !self.changing_media =>
            {
                self.media_requested = false;
                self.finish(Report::Ended(End::RuntimeError), &mut out);
            }
            Event::StopBeforeMedia(reason @ (End::Local | End::Rejected | End::SessionLost))
                if self.persistent()
                    && self.phase == Phase::StartingMedia
                    && !self.changing_media =>
            {
                // Service.outgoing releases an answered leg before setting
                // media = True. No media teardown or active-call BYE wait.
                self.media_requested = false;
                if reason == End::SessionLost {
                    self.finish(Report::Ended(reason), &mut out);
                } else {
                    self.bye(reason, false, &mut out)?;
                }
            }
            Event::Unacceptable(r) => {
                if !valid_request(&r) {
                    return Err(Error::InvalidMessage);
                }
                out.push(Intent::Reply(if self.accepts_offer(&r) {
                    self.wire().refuse("488 Not Acceptable Here", &r)
                } else {
                    self.wire().reply(&r, true, false, false, "")
                }));
            }
            Event::InvalidMedia if self.persistent() => {
                if self.phase == Phase::StartingMedia {
                    // A final 200 has already been ACKed. Release that leg once.
                    self.bye(End::InvalidMedia, false, &mut out)?;
                } else if matches!(self.phase, Phase::Inviting | Phase::Active) {
                    self.finish(Report::Ended(End::InvalidMedia), &mut out);
                } else {
                    return Err(Error::UnexpectedEvent);
                }
            }
            Event::SessionLost | Event::Unavailable | Event::Failed => {
                let reason = if let Some(release) = &self.release {
                    release.reason
                } else if matches!(event, Event::Failed) {
                    End::RuntimeError
                } else {
                    End::SessionLost
                };
                self.finish(Report::Ended(reason), &mut out);
            }
            Event::HangupWithResponse(response)
                if self.phase == Phase::Inviting && self.persistent() =>
            {
                // A final answer already in the reader takes precedence over
                // CANCEL. The packet must still belong to this transaction.
                if self.rejected {
                    self.response(&response, &mut out)?;
                } else if self.matches_invite(&response) {
                    self.hung = true;
                    // A malformed late answer cannot prevent local release.
                    if self.detached(&response, &mut out).is_err() && self.heard_at.is_some() {
                        self.cancel(false, &mut out);
                    }
                    self.detach(&mut out);
                } else {
                    self.hang(true, false, &mut out)?;
                }
            }
            Event::Hangup | Event::Quit | Event::Rejected => {
                self.hang(
                    matches!(event, Event::Hangup),
                    matches!(event, Event::Rejected),
                    &mut out,
                )?;
            }
            Event::Response(response) => self.response(&response, &mut out)?,
            Event::Request(request) => self.request(&request, &mut out)?,
            Event::MediaStarted(ok) if self.phase == Phase::StartingMedia => {
                self.media_result(ok, &mut out)?
            }
            Event::Handoff(accepted) if self.phase == Phase::OfferingHandoff => {
                self.phase = if accepted {
                    Phase::Delegated
                } else {
                    Phase::Active
                };
            }
            _ => return Err(Error::UnexpectedEvent),
        }
        Ok(out)
    }

    fn tick(&mut self, out: &mut Vec<Intent>) -> Result<(), Error> {
        if self.deadline_ns().is_none_or(|t| self.now < t) {
            return Ok(());
        }
        match self.phase {
            Phase::Warming => {
                self.phase = Phase::Preparing;
                self.voice = true;
                out.push(Intent::CallList(CallState::Dialing));
                out.push(Intent::Prepare);
            }
            Phase::Inviting => {
                if self.cancelled_at.is_some() {
                    let report = if self.rejected {
                        Report::Ended(End::Rejected)
                    } else if self.stalled && !self.hung {
                        if self.persistent() {
                            Report::Ended(End::CancelTimeout)
                        } else {
                            Report::Fallback(Fallback::NoProgress)
                        }
                    } else {
                        Report::Ended(End::Local)
                    };
                    self.finish(report, out);
                } else if self.rejected {
                    self.finish(Report::Ended(End::Rejected), out);
                } else if self.heard_at.is_none() && self.hung {
                    self.finish(Report::Ended(End::Local), out);
                } else if self.heard_at.is_none()
                    && self.now >= self.invited_at.saturating_add(self.silence())
                {
                    let report = if self.persistent() {
                        Report::Ended(End::NoAnswer)
                    } else {
                        Report::Fallback(Fallback::NoAnswer)
                    };
                    self.finish(report, out);
                    // Retain the completed call's identity for late 2xx cleanup.
                    // Never start media or dial again after the terminal report.
                    let until = self.invited_at.saturating_add(2 * TRANSACTION);
                    if self.persistent() && self.now < until {
                        self.phase = Phase::Detached;
                        self.detached_until = until;
                    }
                } else if self.now > self.ring_end() {
                    self.hang(self.heard_at.is_none(), false, out)?;
                } else if self.heard_at.is_some() {
                    self.cancel(true, out);
                } else if !self.wire().tcp {
                    // Same INVITE bytes, Call-ID, branch and CSeq. No new call.
                    out.push(Intent::Send(self.invite.as_ref().unwrap().clone()));
                    self.retransmit_at = self.now.saturating_add(T1 << self.sent);
                    self.sent += 1;
                }
            }
            Phase::Active => {
                if self.refresh_at.is_some_and(|t| self.now >= t) {
                    let seq = self.next_seq()?;
                    let secs = &self.refresh.as_ref().unwrap().digits;
                    let packet = self
                        .wire()
                        .render(Method::Refresh(self.dialog.as_ref().unwrap(), secs), seq);
                    out.push(Intent::Send(packet.bytes));
                    self.set_refresh(false);
                }
                if self.probe_at.is_some_and(|t| self.now >= t) {
                    // One OPTIONS per interval, no retransmission: a lost one
                    // only delays the next probe. Only a 481 ends the call.
                    let seq = self.next_seq()?;
                    let packet = self
                        .wire()
                        .render(Method::Probe(self.dialog.as_ref().unwrap()), seq);
                    out.push(Intent::Send(packet.bytes));
                    self.probe_seq = Some(seq);
                    self.probe_at = Some(self.now.saturating_add(PROBE));
                }
            }
            Phase::Releasing => {
                self.finish(Report::Ended(self.release.as_ref().unwrap().reason), out)
            }
            _ => {}
        }
        Ok(())
    }

    fn hang(&mut self, local: bool, rejected: bool, out: &mut Vec<Intent>) -> Result<(), Error> {
        self.hung = true;
        self.rejected |= rejected;
        match self.phase {
            Phase::Registering => {} // Consume the outstanding result and clean it up.
            Phase::WaitingForSession | Phase::Warming | Phase::Preparing if rejected => {
                self.fallback_no_session(out);
            }
            Phase::WaitingForSession | Phase::Warming | Phase::Preparing => {
                self.finish(Report::Ended(End::Local), out);
            }
            Phase::Inviting => {
                if local && self.persistent() && !self.rejected {
                    if self.heard_at.is_some() {
                        self.cancel(false, out);
                    }
                    self.detach(out);
                } else if self.heard_at.is_some() {
                    self.cancel(false, out);
                } else if !self.rejected && self.persistent() {
                    self.finish(Report::Ended(End::Local), out);
                }
            }
            Phase::Active | Phase::StartingMedia | Phase::OfferingHandoff => {
                let reason = if self.rejected {
                    End::Rejected
                } else {
                    End::Local
                };
                self.bye(reason, true, out)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn detach(&mut self, out: &mut Vec<Intent>) {
        self.finish(Report::Ended(End::Local), out);
        self.phase = Phase::Detached;
        self.detached_until = self.now.saturating_add(TRANSACTION);
    }

    /// Rejection is already latched, but the reliable provisional response
    /// must be acknowledged before the first CANCEL can leave the queue.
    pub fn cancel_behind_prack(&self) -> bool {
        self.phase == Phase::Inviting && self.cancel_behind_prack
    }

    /// The serial owner is about to issue this CANCEL after accepting the
    /// exact PRACK receipt. Delay before that receipt is outside the wait.
    pub fn begin_queued_cancel(&mut self, now_ns: u64) -> Result<(), Error> {
        if !self.cancel_behind_prack() {
            return Err(Error::UnexpectedEvent);
        }
        if now_ns < self.now {
            return Err(Error::TimeReversed);
        }
        self.cancel_behind_prack = false;
        self.now = now_ns;
        self.cancelled_at = Some(now_ns);
        Ok(())
    }

    fn cancel(&mut self, stalled: bool, out: &mut Vec<Intent>) {
        if self.cancelled_at.is_none() {
            self.cancelled_at = Some(self.now);
            self.stalled = stalled;
            out.push(Intent::Send(self.wire().render(Method::Cancel, 1).bytes));
        }
    }

    fn next_seq(&mut self) -> Result<u32, Error> {
        if self.cseq >= i32::MAX as u32 {
            return Err(Error::SequenceExhausted);
        }
        self.cseq += 1;
        Ok(self.cseq)
    }

    /// A queued response may be consumed together with a local hangup only
    /// for the still-pending, non-rejected INVITE of this exact transaction.
    pub fn pending_invite_response(&self, r: &Response<'_>) -> bool {
        self.persistent()
            && self.phase == Phase::Inviting
            && !self.rejected
            && self.matches_invite(r)
            && (r.status < 200 || r.to_tag.is_some())
            && (!(200..300).contains(&r.status) || r.contact_uri.is_some())
    }

    fn matches_invite(&self, r: &Response<'_>) -> bool {
        let w = self.wire();
        r.call_id == w.call_id
            && r.cseq == 1
            && r.method == "INVITE"
            && r.from_tag == w.from_tag
            && r.via_branch == w.invite_branch
            && (100..=699).contains(&r.status)
            && r.to_tag.is_none_or(tag)
    }

    fn response(&mut self, r: &Response<'_>, out: &mut Vec<Intent>) -> Result<(), Error> {
        if self.sent == 0 {
            return Ok(());
        }
        if self.phase == Phase::Active
            && r.method == "OPTIONS"
            && self.probe_seq == Some(r.cseq)
            && r.call_id == self.wire().call_id
            && r.from_tag == self.wire().from_tag
            && r.status >= 200
        {
            // RFC 5057: a 481 to a request inside the dialog ends it. The
            // network forgot the call without telling us (no BYE).
            self.probe_seq = None;
            if r.status == 481 {
                self.finish(Report::Ended(End::Remote), out);
            }
            return Ok(());
        }
        if let Some(release) = &self.release {
            if r.call_id == self.wire().call_id
                && r.cseq == self.cseq
                && r.method == "BYE"
                && r.from_tag == self.wire().from_tag
                && r.via_branch == release.branch
                && r.to_tag == self.dialog.as_ref().map(|d| d.tag.as_str())
                && (200..=699).contains(&r.status)
            {
                self.finish(Report::Ended(release.reason), out);
                return Ok(());
            }
        }
        if !self.matches_invite(r) {
            return Ok(());
        }
        if self.phase != Phase::Inviting {
            if r.status == 200 && r.to_tag == self.dialog.as_ref().map(|d| d.tag.as_str()) {
                if let Some(ack) = &self.ack {
                    out.push(Intent::Send(ack.clone()));
                }
            } else if self.persistent()
                && self.phase == Phase::Active
                && (200..300).contains(&r.status)
            {
                return self.release_fork(r, out);
            }
            return Ok(());
        }
        if r.status >= 300 {
            let ack = self
                .wire()
                .render(Method::RefusalAck(r.to_tag.unwrap_or("")), 1);
            out.push(Intent::Send(ack.bytes));
            self.finish(self.refusal(r.status), out);
            return Ok(());
        }

        // Do not change state until all fields used in a new request validate.
        if self
            .wire()
            .reachable(r.remote)
            .is_some_and(|(_, p)| !(1..=65534).contains(&p) || r.body.is_empty())
            || r.rseq.is_some_and(|v| v == 0 || v > i32::MAX as u32)
            || (r.status >= 200 && r.to_tag.is_none())
        {
            return Err(Error::InvalidMessage);
        }
        let dialog = r
            .to_tag
            .map(|_| Dialog::from_response(r, &self.wire().target))
            .transpose()?;
        self.heard_at.get_or_insert(self.now);
        if (101..199).contains(&r.status)
            && (self.progress_at.is_none() || r.status == 180 && !self.rang)
        {
            self.progress_at = Some(self.now);
        }
        if r.status < 200 {
            let reliable = r
                .rseq
                .filter(|_| r.status > 100)
                .map(|seq| (r.to_tag.unwrap_or("").to_owned(), seq));
            let duplicate = reliable
                .as_ref()
                .is_some_and(|key| self.pracks.contains(key));
            if r.status == 199 {
                return self.early_end(dialog, reliable.filter(|_| !duplicate), out);
            }
            if let Some(dialog) = dialog.filter(|_| !duplicate) {
                if let Some(remote) = self
                    .wire()
                    .reachable(r.remote)
                    .filter(|_| self.can_store_early(&dialog.tag))
                {
                    self.early_media.entry(dialog.tag.clone()).or_default().peer = Some(Media {
                        remote,
                        body: r.body.into(),
                    });
                }
                self.dialog = Some(dialog);
            }
            // The persistent owner still owes PRACK on the open INVITE
            // transaction after rejection or a ringback timeout. Suppress
            // progress and never start media on that path.
            if self.hung && !self.persistent() {
                self.cancel(false, out);
                return Ok(());
            }
            if !self.hung && !self.rang {
                if r.status == 183 {
                    out.push(Intent::Report(Report::Progress));
                } else if r.status == 180 {
                    self.rang = true;
                    out.push(Intent::CallList(CallState::Ringing));
                    out.push(Intent::Report(Report::Ringing));
                }
            }
            if let Some(key) = reliable.filter(|_| !duplicate) {
                let seq = self.next_seq()?;
                let rseq = key.1;
                self.pracks.insert(key);
                let target = r.to_tag.and(self.dialog.as_ref());
                let packet = self.wire().render(Method::Prack(target, rseq), seq);
                out.push(Intent::Send(packet.bytes));
                self.cancel_behind_prack = self.rejected && self.cancelled_at.is_none();
            }
            if self.hung {
                // A receipt for PRACK must precede any newly issued CANCEL.
                self.cancel(false, out);
            }
            return Ok(());
        }

        let dialog = dialog.ok_or(Error::InvalidMessage)?;
        let early = self.early_media.remove(&dialog.tag).unwrap_or_default();
        self.early_media.clear();
        self.local_answer = early.local_answer;
        self.media = self
            .wire()
            .reachable(r.remote)
            .map(|remote| Media {
                remote,
                body: r.body.into(),
            })
            .or(early.peer);
        self.dialog = Some(dialog);
        let ack = self
            .wire()
            .render(Method::Ack(self.dialog.as_ref().unwrap()), 1);
        self.ack = Some(ack.bytes.clone());
        out.push(Intent::Send(ack.bytes));
        let end = if self.rejected {
            Some(End::Rejected)
        } else if r.status != 200 {
            // The accepted leg still needs ACK and BYE. A local timeout
            // takes precedence over the unsupported code in the report.
            Some(if self.persistent() && self.hung {
                End::Local
            } else {
                End::Failed(r.status)
            })
        } else if self.media.is_none() {
            Some(End::NoMedia)
        } else if self.cancelled_at.is_some() || self.hung {
            Some(End::Local)
        } else {
            None
        };
        if let Some(reason) = end {
            return self.bye(reason, false, out);
        }
        self.refresh = r.session_expires.and_then(refresh_interval);
        if matches!(self.mode, Mode::Persistent { multi: true, .. }) {
            self.final_packet = Some(outgoing_headers(r.raw));
        }
        self.start_media(false, out);
        Ok(())
    }

    /// RFC 6228: one early dialog is over, the INVITE goes on. Its media can
    /// not be used any more. The other dialogs and the progress stay.
    fn early_end(
        &mut self,
        ended: Option<Dialog>,
        reliable: Option<(String, u32)>,
        out: &mut Vec<Intent>,
    ) -> Result<(), Error> {
        if let Some(ended) = &ended {
            self.early_media.remove(&ended.tag);
            if self.dialog.as_ref().is_some_and(|d| d.tag == ended.tag) {
                self.dialog = None;
            }
        }
        if let Some(key) = reliable {
            let seq = self.next_seq()?;
            let prack = Method::Prack(ended.as_ref(), key.1);
            out.push(Intent::Send(self.wire().render(prack, seq).bytes));
            self.pracks.insert(key);
            self.cancel_behind_prack = self.rejected && self.cancelled_at.is_none();
        }
        if self.hung {
            self.cancel(false, out);
        }
        Ok(())
    }

    fn refusal(&self, code: u16) -> Report {
        if self.rejected {
            return Report::Ended(End::Rejected);
        }
        if self.stalled && !self.hung {
            if !self.persistent() {
                return Report::Fallback(Fallback::NoProgress);
            }
            if !self.rang && code == 487 {
                return Report::Ended(End::NoProgress);
            }
        }
        if self.hung || (!self.persistent() && self.cancelled_at.is_some()) {
            return Report::Ended(End::Local);
        }
        if !self.persistent()
            && !self.rang
            && matches!(
                code,
                380 | 403 | 408 | 415 | 420 | 421 | 488 | 500..=504 | 580 | 606
            )
        {
            return Report::Fallback(Fallback::Answer(code));
        }
        Report::Ended(match code {
            486 | 600 => End::Busy,
            603 => End::Declined,
            404 | 484 | 604 => End::NoSuchNumber,
            480 => End::Unavailable,
            487 => End::Local,
            code => End::Failed(code),
        })
    }

    fn bye(&mut self, reason: End, wait: bool, out: &mut Vec<Intent>) -> Result<(), Error> {
        let seq = self.next_seq()?;
        let packet = self
            .wire()
            .render(Method::Bye(self.dialog.as_ref().unwrap()), seq);
        out.push(Intent::Send(packet.bytes));
        if wait {
            self.phase = Phase::Releasing;
            self.release = Some(Release {
                branch: packet.branch,
                reason,
                until: self.now.saturating_add(2 * SECOND),
            });
        } else {
            self.finish(Report::Ended(reason), out);
        }
        Ok(())
    }

    fn detached(&mut self, r: &Response<'_>, out: &mut Vec<Intent>) -> Result<(), Error> {
        if !self.matches_invite(r) {
            return Ok(());
        }
        if r.status < 200 {
            if self.cancelled_at.is_none() && !self.detached_final {
                self.cancel(false, out);
                self.detached_until = self.now.saturating_add(TRANSACTION);
            }
            return Ok(());
        }
        let Some(remote_tag) = r.to_tag else {
            return Ok(());
        };
        if r.status >= 300 {
            self.detached_final = true;
            out.push(Intent::Send(
                self.wire().render(Method::RefusalAck(remote_tag), 1).bytes,
            ));
            return Ok(());
        }
        self.release_fork(r, out)?;
        self.detached_final = true;
        Ok(())
    }

    /// One more endpoint accepted the same INVITE (RFC 3261 13.2.2.4). It
    /// gets its ACK and a BYE; the conversation in progress is not touched.
    fn release_fork(&mut self, r: &Response<'_>, out: &mut Vec<Intent>) -> Result<(), Error> {
        let Some(remote_tag) = r.to_tag else {
            return Ok(());
        };
        if let Some((_, ack)) = self.detached_acks.iter().find(|(t, _)| t == remote_tag) {
            out.push(Intent::Send(ack.clone()));
            return Ok(());
        }
        if r.contact_uri.is_none() {
            return Err(Error::InvalidMessage);
        }
        let d = Dialog::from_response(r, &self.wire().target)?;
        let ack = self.wire().render(Method::Ack(&d), 1);
        out.push(Intent::Send(ack.bytes.clone()));
        if self.detached_acks.len() < MAX_FORKS {
            let seq = self
                .cseq
                .checked_add(1)
                .filter(|v| *v <= i32::MAX as u32)
                .ok_or(Error::SequenceExhausted)?;
            out.push(Intent::Send(self.wire().render(Method::Bye(&d), seq).bytes));
            self.detached_acks.push((d.tag, ack.bytes));
        }
        Ok(())
    }

    fn start_media(&mut self, changing: bool, out: &mut Vec<Intent>) {
        let media = self.media.as_ref().unwrap();
        self.media_requested = true;
        self.changing_media = changing;
        self.phase = Phase::StartingMedia;
        out.push(Intent::StartMedia {
            remote: media.remote,
            body: media.body.clone(),
        });
    }

    fn media_result(&mut self, ok: bool, out: &mut Vec<Intent>) -> Result<(), Error> {
        if !ok {
            return self.bye(End::MediaRefused, false, out);
        }
        self.phase = Phase::Active;
        if self.changing_media {
            return Ok(());
        }
        self.set_refresh(true);
        if self.refresh.is_none() && self.dialog.is_some() {
            self.probe_at = Some(self.now.saturating_add(PROBE));
        }
        out.push(Intent::CallList(CallState::Active));
        out.push(Intent::Report(Report::Active));
        if let Some(answer) = self.final_packet.take() {
            let data = Handoff {
                invite: self.invite.take().unwrap().to_string(),
                answer,
                number: self.number.clone(),
                local_identity: self.wire().identity().to_owned(),
                local_sdp: self.local_sdp().to_owned(),
                peer_body: self.media.as_ref().unwrap().body.to_string(),
                cseq: self.cseq,
                ack: self.ack.as_ref().unwrap().to_string(),
                local_routes: self.wire().routes().to_owned(),
            };
            self.phase = Phase::OfferingHandoff;
            out.push(Intent::Handoff(Box::new(data)));
        }
        Ok(())
    }

    fn set_refresh(&mut self, awaiting_active: bool) {
        self.refresh_at = self.refresh.as_mut().map(|timer| {
            timer.awaiting_active = awaiting_active;
            self.now.saturating_add(timer.half_ns + 1)
        });
    }

    /// An asynchronous owner confirms the active call list before publishing
    /// active. Only that first confirmation may move the initial refresh.
    /// Synchronous owners use the media result timestamp by default.
    pub fn active_reported(&mut self, now_ns: u64) -> Result<(), Error> {
        if now_ns < self.now {
            return Err(Error::TimeReversed);
        }
        if !matches!(self.phase, Phase::Active | Phase::OfferingHandoff) {
            return Err(Error::UnexpectedEvent);
        }
        if self
            .refresh
            .as_ref()
            .is_some_and(|timer| timer.awaiting_active)
        {
            self.now = now_ns;
            self.set_refresh(false);
        }
        Ok(())
    }

    /// The peer of this answered call agreed not to listen: we answered
    /// recvonly or inactive. The modem channel still carries the microphone.
    pub fn peer_holds(&self) -> bool {
        self.peer_holds && matches!(self.phase, Phase::Active | Phase::StartingMedia)
    }

    /// The peer's description the modem channel was set up with.
    pub fn media_body(&self) -> Option<&str> {
        self.media.as_ref().map(|m| &*m.body)
    }

    /// Our description that the peer has: the last answer before the call
    /// was accepted, or the initial offer.
    pub fn local_sdp(&self) -> &str {
        self.local_answer.as_deref().unwrap_or(&self.wire().offer)
    }

    /// Only a request from the current peer may affect existing media.
    pub fn matches_dialog(&self, r: &Request<'_>) -> bool {
        self.call_id() == Some(r.call_id)
            && r.to_tag == self.wire().from_tag
            && self.dialog.as_ref().is_some_and(|d| r.from_tag == d.tag)
    }

    fn can_store_early(&self, remote_tag: &str) -> bool {
        self.early_media.len() < MAX_FORKS || self.early_media.contains_key(remote_tag)
    }

    /// Validate the offer's dialog before the adapter creates an answer or
    /// advances its SDP version. A peer can send UPDATE before its first 183.
    pub fn accepts_offer(&self, r: &Request<'_>) -> bool {
        match self.phase {
            Phase::Inviting => {
                r.method == "UPDATE"
                    && self.call_id() == Some(r.call_id)
                    && r.to_tag == self.wire().from_tag
                    && tag(r.from_tag)
                    && self.can_store_early(r.from_tag)
            }
            Phase::Active => matches!(r.method, "INVITE" | "UPDATE") && self.matches_dialog(r),
            _ => false,
        }
    }

    fn request(&mut self, r: &Request<'_>, out: &mut Vec<Intent>) -> Result<(), Error> {
        if !matches!(self.phase, Phase::Inviting | Phase::Active) {
            return Ok(());
        }
        let active = self.phase == Phase::Active;
        if !valid_request(r) {
            return Err(Error::InvalidMessage);
        }
        let same_call = r.call_id == self.wire().call_id;
        let matched = self.matches_dialog(r);
        if active && r.method == "BYE" {
            if matched || self.persistent() {
                out.push(Intent::Reply(
                    self.wire().reply(r, !matched, false, false, ""),
                ));
            }
            if matched {
                self.finish(Report::Ended(End::Remote), out);
            }
            return Ok(());
        }
        if !same_call {
            if self.persistent() {
                out.push(Intent::OtherRequest);
            }
            return Ok(());
        }
        if r.method == "ACK" {
            let seq = r.cseq.split_ascii_whitespace().next();
            if matched
                && self
                    .offered
                    .as_ref()
                    .is_some_and(|(s, _)| Some(&**s) == seq)
            {
                self.offered = None;
                self.follow_peer(r, r.body, out);
            }
            return Ok(());
        }
        let offer = (active && matches!(r.method, "INVITE" | "UPDATE"))
            || (!active && r.method == "UPDATE" && !r.body.is_empty());
        if offer && !self.accepts_offer(r) {
            if self.persistent() {
                out.push(Intent::Reply(self.wire().reply(r, true, false, false, "")));
            }
            return Ok(());
        }
        let now = self.now;
        self.offered = self.offered.take().filter(|(_, end)| now < *end);
        let seq = r.cseq.split_ascii_whitespace().next().unwrap_or_default();
        if active && offer && self.offered.as_ref().is_some_and(|(s, _)| s != seq) {
            // Our own offer still waits for its answer (RFC 3261 14.2).
            out.push(Intent::Reply(self.wire().refuse("491 Request Pending", r)));
            return Ok(());
        }
        let offers = active && r.method == "INVITE" && r.body.is_empty();
        let answer = if offers {
            // The peer asks for an offer; its answer comes with the ACK.
            r.answer_sdp.unwrap_or("")
        } else if offer && !r.body.is_empty() {
            r.answer_sdp
                .filter(|s| !s.is_empty())
                .ok_or(Error::MissingSdpAnswer)?
        } else {
            ""
        };
        out.push(Intent::Reply(self.wire().reply(
            r,
            false,
            offer,
            active && offer,
            answer,
        )));
        if answer.is_empty() {
            return Ok(());
        }
        if offers {
            self.offered = Some((seq.to_owned(), now.saturating_add(TRANSACTION)));
        } else if !active {
            let named = self.wire().reachable(r.remote);
            let early = self.early_media.entry(r.from_tag.to_owned()).or_default();
            early.local_answer = Some(answer.to_owned());
            if let Some(remote) = named.or_else(|| early.peer.as_ref().map(|m| m.remote)) {
                early.peer = Some(Media {
                    remote,
                    body: r.body.into(),
                });
            }
        } else {
            self.follow_peer(r, answer, out);
        }
        Ok(())
    }

    /// Move the modem channel only if the peer hears us at another address
    /// or the agreed codec changed. A hold leaves the channel alone.
    fn follow_peer(&mut self, r: &Request<'_>, agreed: &str, out: &mut Vec<Intent>) {
        // An offer without a usable address gets here only as a hold.
        self.peer_holds = held(r.body)
            || self
                .wire()
                .reachable(r.remote)
                .is_none_or(|(a, _)| a.is_unspecified());
        let Some(remote) = self.wire().reachable(r.remote).filter(|_| !self.peer_holds) else {
            return;
        };
        // The answer may keep the codec in use although the offer prefers
        // another one. The modem has to follow the answer.
        let body = if self.persistent() && body_codec(r.body) != body_codec(agreed) {
            agreed
        } else {
            r.body
        };
        let old = self.media.as_ref().unwrap();
        if remote != old.remote || body_codec(body) != body_codec(&old.body) {
            self.media = Some(Media {
                remote,
                body: body.into(),
            });
            self.start_media(true, out);
        }
    }

    fn fallback_no_session(&mut self, out: &mut Vec<Intent>) {
        let reason = if self.persistent() {
            Fallback::NotRegistered
        } else {
            Fallback::NoImsSession
        };
        self.finish(Report::Fallback(reason), out);
    }

    fn finish(&mut self, report: Report, out: &mut Vec<Intent>) {
        self.early_media.clear();
        debug_assert!(
            !self.persistent() || !matches!(report, Report::Fallback(_)) || self.sent == 0
        );
        // Service.outgoing runs its finally block before Service.step
        // publishes an exception, including loss of an established session.
        // Another call may follow a fallback at once: first take back what
        // the preparation told the modem.
        let after_cleanup = self.persistent()
            && matches!(
                report,
                Report::Ended(
                    End::RuntimeError | End::InvalidMedia | End::SessionLost | End::NotSent
                ) | Report::Fallback(_)
            );
        if !after_cleanup {
            out.push(Intent::Report(report));
        }
        self.exit = Some(match report {
            Report::Fallback(_) => 3,
            Report::Ended(
                End::RuntimeError | End::InvalidMedia | End::MediaRefused | End::SessionLost,
            ) => 1,
            _ => 0,
        });
        if self.voice || self.registered {
            out.push(if self.media_requested {
                Intent::StopMedia
            } else {
                Intent::DisableVoice
            });
            out.push(Intent::CallList(CallState::Clear));
        }
        if after_cleanup {
            out.push(Intent::Report(report));
        }
        if self.registered {
            out.push(Intent::EndVoice);
            out.push(Intent::Deregister);
            self.phase = Phase::Deregistering;
        } else {
            self.phase = Phase::Done;
        }
    }
}

/// The audio stream of the peer goes one way at most, towards this side.
/// Attributes of another stream say nothing about it.
fn held(body: &str) -> bool {
    let (mut audio, mut seen, mut result) = (true, false, false);
    for line in body.lines() {
        if line.starts_with("m=") {
            audio = !seen && line.starts_with("m=audio ");
            seen |= audio;
        } else if audio {
            match line.trim_end() {
                "a=sendonly" | "a=inactive" => result = true,
                "a=sendrecv" | "a=recvonly" => result = false,
                _ => {}
            }
        }
    }
    result
}

/// Only a line with several calls has a conference to call.
fn server(address: &str, mode: Mode) -> bool {
    matches!(mode, Mode::Persistent { multi: true, .. })
        && address.starts_with("sip:")
        && address.contains('@')
        && address.len() <= 160
        && address
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.+:@".contains(&b))
}

fn valid_number(number: &str, mode: Mode) -> bool {
    let Some(digits) = number.strip_prefix('+') else {
        return false;
    };
    let length_ok = if mode == Mode::Standalone {
        digits.len() >= 8
    } else {
        (7..=15).contains(&digits.len()) && !digits.starts_with('0')
    };
    length_ok && digits.bytes().all(|d| d.is_ascii_digit())
}

fn valid_request(r: &Request<'_>) -> bool {
    let mut seq = r.cseq.split_ascii_whitespace();
    [r.call_id, r.from, r.to, r.cseq, r.method]
        .into_iter()
        .all(field)
        && !r.vias.is_empty()
        && r.vias.iter().all(|v| field(v))
        && r.session_expires.is_none_or(field)
        && r.remote.is_none_or(|(_, port)| (1..=65534).contains(&port))
        && seq.next().is_some_and(|s| {
            s.len() <= 10
                && s.bytes().all(|b| b.is_ascii_digit())
                && s.parse::<u32>().is_ok_and(|n| n <= i32::MAX as u32)
        })
        && seq.next() == Some(r.method)
        && seq.next().is_none()
}

fn refresh_interval(header: &str) -> Option<Refresh> {
    let mut parts = header.split(';');
    let digits = parts.next()?.trim();
    let seconds = digits.parse::<u32>().ok()?;
    if seconds == 0
        || !digits.bytes().all(|b| b.is_ascii_digit())
        || !parts.any(|part| part.trim() == "refresher=uac")
    {
        return None;
    }
    Some(Refresh {
        digits: digits.into(),
        half_ns: u64::from(seconds) * (SECOND / 2),
        awaiting_active: false,
    })
}
