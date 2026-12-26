//! Translate persistent single-dialog and multi-dialog ownership. The caller
//! remains the only reader, including while draining locally ended INVITEs.
use crate::{cp, incoming, incoming_sdp, multi, outgoing as mo, sip, worker};
use std::collections::VecDeque;
use std::net::Ipv6Addr;
use worker::{
    marker::Store,
    service::{idle_request, Idle, Intent, Service, Voice},
    wire::Control,
    Binding, Error,
};

/// Use the normalized result of DialPlan::full_number. The IMS controller
/// never retains the SIM identity or chooses the user's home region.
pub fn outgoing(
    now_ns: u64,
    normalized: Option<&str>,
    policy: sip::VoicePolicy,
    multi: bool,
) -> (mo::Outgoing, Vec<mo::Intent>) {
    let mode = mo::Mode::Persistent {
        ringback_secs: u32::from(policy.ringback),
        multi,
    };
    mo::Outgoing::new(
        mode,
        now_ns,
        true,
        // A line with several calls also calls the server of a conference.
        normalized.filter(|n| ims_dialplan::is_e164(n) || multi && worker::wire::address(n)),
    )
}

/// Gate the initial INVITE before returning any bytes for dispatch. On a
/// failed preparation no INVITE exists and the engine may still use fallback.
pub fn prepared<S: Store>(
    service: &mut Service<S>,
    owner: Binding,
    serial: u64,
    call: &mut mo::Outgoing,
    now_ns: u64,
    accepted: bool,
) -> Result<Vec<mo::Intent>, Error> {
    if service.registration().owner() != owner || service.voice() != Some(serial) {
        return Err(Error::Stale);
    }
    let ready = accepted
        && service.registration().usable()
        && service
            .registration()
            .valid_until()
            .is_some_and(|t| now_ns < t);
    let actions = call
        .observe(now_ns, mo::Event::Prepared(ready))
        .map_err(|_| Error::Protocol)?;
    if actions.iter().any(|a| matches!(a, mo::Intent::Send(_))) {
        service.inviting(owner, serial)?;
    }
    Ok(actions)
}

pub enum Report<'a> {
    Outgoing(mo::Report),
    Incoming(&'a incoming::Report),
    Multi(&'a str),
}
pub fn report<S: Store>(
    service: &mut Service<S>,
    owner: Binding,
    serial: u64,
    value: Report<'_>,
    out: &mut Vec<Intent>,
) -> Result<(), Error> {
    match value {
        Report::Outgoing(v) => service.voice_report(owner, serial, &v.to_string(), out),
        Report::Incoming(v) => service.voice_report(owner, serial, &v.to_string(), out),
        Report::Multi(line) => service.voice_report(owner, serial, line, out),
    }
}

/// Early rejection before any incoming report leaves no announced call.
pub fn release_unannounced<S: Store>(
    service: &mut Service<S>,
    owner: Binding,
    serial: u64,
    call: &incoming::Incoming,
) -> Result<(), Error> {
    if !call.is_done() {
        return Err(Error::InProgress);
    }
    service.release_unannounced(owner, serial)
}

pub fn outgoing_control(
    action: &Voice,
    rejected: bool,
) -> Result<Option<mo::Event<'static>>, Error> {
    Ok(match action {
        Voice::Control(Control::Hangup) => Some(mo::Event::Hangup),
        Voice::SessionLost => Some(mo::Event::SessionLost),
        Voice::Quit => Some(mo::Event::Quit),
        Voice::BindingRemoved(_) => rejected.then_some(mo::Event::Rejected),
        _ => return Err(Error::WrongState),
    })
}
pub fn incoming_control(
    action: &Voice,
    rejected: bool,
) -> Result<Option<incoming::Event<'static>>, Error> {
    Ok(match action {
        Voice::Control(Control::Hangup) => Some(incoming::Event::Hangup),
        Voice::Control(Control::Answer) => Some(incoming::Event::Answer),
        Voice::Control(Control::Busy) => Some(incoming::Event::Busy),
        Voice::SessionLost => Some(incoming::Event::SessionLost),
        Voice::Quit => Some(incoming::Event::Quit),
        Voice::BindingRemoved(_) => rejected.then_some(incoming::Event::Rejected),
        _ => return Err(Error::WrongState),
    })
}

pub fn multi_control(
    state: &mut multi::State,
    owner: Binding,
    now_ns: u64,
    action: &Voice,
    io: &mut dyn multi::Control,
) -> Result<(), Error> {
    match action {
        Voice::Control(Control::Hangup) => state.legacy_hangup(owner, now_ns, io),
        Voice::Multi(value) => state.command(owner, now_ns, value, io),
        Voice::Quit => state.stop(owner, now_ns, io),
        Voice::SessionLost => state.session_lost(owner, now_ns, io),
        Voice::BindingRemoved(_) => state.tick(owner, now_ns, io),
        _ => Err(Error::WrongState),
    }
}

pub fn answer_sdp(me: Ipv6Addr, sdp_id: u64, offer: &str) -> Result<String, Error> {
    incoming_sdp::answer_sdp(
        &mut incoming_sdp::Session {
            me,
            sdp_id,
            sdp_ver: 1,
        },
        offer,
        true,
    )
}

/// The answer to an offer inside a conversation. `origin` is the number and
/// the version of our session.
pub fn answer_update(
    me: Ipv6Addr,
    (sdp_id, sdp_ver): (u64, u64),
    offer: &str,
    current: &str,
) -> Result<String, Error> {
    let mut session = incoming_sdp::Session {
        me,
        sdp_id,
        sdp_ver,
    };
    incoming_sdp::answer_update(&mut session, offer, current)
}

/// Move media and transaction state without cloning SIP/SDP strings. Return
/// Handoff(true) only after State::start succeeds, false on a clean refusal.
pub fn incoming_handoff(h: incoming::Handoff) -> multi::Handoff {
    multi::Handoff::Incoming {
        invite: h.invite,
        primary_final: h.primary_final,
        number: h.number,
        local_identity: h.local_identity,
        local_sdp: h.local_sdp,
        peer_body: h.peer_body,
        tag: h.tag,
        early_replies: h.early_replies,
    }
}
pub fn outgoing_handoff(h: mo::Handoff) -> multi::Handoff {
    multi::Handoff::Outgoing {
        invite: h.invite,
        answer: h.answer,
        number: h.number,
        local_identity: h.local_identity,
        local_sdp: h.local_sdp,
        peer_body: h.peer_body,
        cseq: h.cseq,
        ack: h.ack,
        local_routes: h.local_routes,
    }
}

pub fn incoming_plan(
    action: &incoming::Intent,
    profile: &cp::Profile,
    local: Ipv6Addr,
) -> Result<Option<cp::Plan>, cp::Error> {
    Ok(Some(match action {
        incoming::Intent::Prepare => cp::incoming_prepare(profile, local, false),
        incoming::Intent::MediaStart(m) => {
            cp::media_start(profile, local, m.remote, Some(&m.local_sdp), true, false)?
        }
        incoming::Intent::CallList { number, state } => cp::call_list(number, Some(*state), true)?,
        incoming::Intent::MediaStop => cp::media_stop(profile, false),
        incoming::Intent::Reset => cp::activity(false),
        incoming::Intent::Clear => cp::call_list("", None, true)?,
        _ => return Ok(None),
    }))
}
pub fn outgoing_plan(
    action: &mo::Intent,
    number: &str,
    profile: &cp::Profile,
    local: Ipv6Addr,
) -> Result<Option<cp::Plan>, cp::Error> {
    Ok(Some(match action {
        mo::Intent::Prepare => cp::outgoing_prepare(profile, local),
        mo::Intent::CallList(state) => cp::call_list(number, state.value(), false)?,
        mo::Intent::StartMedia { remote, body } => {
            cp::media_start(profile, local, *remote, Some(body), false, false)?
        }
        mo::Intent::StopMedia => cp::media_stop(profile, false),
        mo::Intent::DisableVoice => cp::activity(false),
        mo::Intent::EndVoice => cp::idle(),
        _ => return Ok(None),
    }))
}

pub enum Dispatch {
    Incoming,
    Ignore,
    Reply(String),
}
/// Render an idle response using the original Via/Record-Route order.
pub fn idle(packet: &str, removed: bool, occupied: bool) -> Result<Dispatch, Error> {
    let method = packet
        .split_ascii_whitespace()
        .next()
        .ok_or(Error::Protocol)?;
    let (code, text, extra) =
        match idle_request(method, sip::subscription_packet(packet), removed, occupied) {
            Idle::Incoming => return Ok(Dispatch::Incoming),
            Idle::Ignore => return Ok(Dispatch::Ignore),
            Idle::Reply(code, text, extra) => (code, text, extra),
        };
    let mut reply = format!("SIP/2.0 {code} {text}\r\n");
    for name in ["Via", "Record-Route", "From", "To", "Call-ID", "CSeq"] {
        let mut count = 0;
        for value in sip::headers_with_compact(packet, name) {
            count += 1;
            if value.is_empty()
                || value.contains(['\r', '\n', '\0'])
                || reply.len() + value.len() > sip::MAX_HEADER
            {
                return Err(Error::Protocol);
            }
            reply.push_str(name);
            reply.push_str(": ");
            reply.push_str(value);
            reply.push_str("\r\n");
        }
        if (count == 0 && name != "Record-Route")
            || (count > 1 && !matches!(name, "Via" | "Record-Route"))
        {
            return Err(Error::Protocol);
        }
    }
    reply.push_str(extra);
    reply.push_str("Content-Length: 0\r\n\r\n");
    if reply.len() > sip::MAX_HEADER {
        return Err(Error::TooMany);
    }
    Ok(Dispatch::Reply(reply))
}

/// Late finals from a locally ended INVITE must not be delivered to a new
/// call. A full table refuses another retirement instead of evicting a live
/// transaction. Drop this whole table when its registration is closed.
pub struct Late {
    owner: Binding,
    epoch: u64,
    calls: VecDeque<mo::Outgoing>,
}
impl Late {
    pub fn new(owner: Binding, epoch: u64) -> Result<Self, Error> {
        if epoch == 0 || owner.generation == 0 {
            return Err(Error::Stale);
        }
        Ok(Self {
            owner,
            epoch,
            calls: VecDeque::new(),
        })
    }
    fn check(&self, owner: Binding, epoch: u64) -> Result<(), Error> {
        if owner != self.owner || epoch != self.epoch {
            return Err(Error::Stale);
        }
        Ok(())
    }
    pub fn expire(&mut self, now_ns: u64) {
        self.calls
            .retain(|call| call.deadline_ns().is_some_and(|t| t > now_ns));
    }
    pub fn deadline_ns(&self) -> Option<u64> {
        self.calls
            .iter()
            .filter_map(mo::Outgoing::deadline_ns)
            .min()
    }
    pub fn retire(
        &mut self,
        owner: Binding,
        epoch: u64,
        now_ns: u64,
        call: mo::Outgoing,
    ) -> Result<(), Error> {
        self.check(owner, epoch)?;
        self.expire(now_ns);
        if call.phase() != mo::Phase::Detached
            || call.call_id().is_none()
            || call.deadline_ns().is_none_or(|t| t <= now_ns)
        {
            return Err(Error::WrongState);
        }
        if self.calls.iter().any(|c| c.call_id() == call.call_id()) {
            return Err(Error::Stale);
        }
        if self.calls.len() >= 32 {
            return Err(Error::TooMany);
        }
        self.calls.push_back(call);
        Ok(())
    }
    pub fn receive(
        &mut self,
        owner: Binding,
        epoch: u64,
        now_ns: u64,
        usable: bool,
        response: mo::Response<'_>,
    ) -> Result<Option<Vec<mo::Intent>>, Error> {
        self.check(owner, epoch)?;
        self.expire(now_ns);
        let Some(call) = self
            .calls
            .iter_mut()
            .find(|c| c.call_id() == Some(response.call_id))
        else {
            return Ok(None);
        };
        if !usable {
            return Ok(Some(Vec::new()));
        }
        // Isolate malformed late packets from the current call.
        Ok(Some(
            call.observe(now_ns, mo::Event::Response(response))
                .map_err(|_| Error::Protocol)?,
        ))
    }
}
