use super::{
    audio::{Audio, Mode},
    sip::{self, Lifetime},
    timers::Repeat,
    Config, Control, Error, Handoff, Key, Media, Packet, Result, ALLOW, PROBE, SECOND,
};
use std::fmt::Write;

#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub(crate) enum Phase {
    Waiting,
    Answering,
    Active,
    Held,
}

/// Keep only the address fields for an ended re-INVITE that can still
/// receive a crossed final response. No media state is needed to ACK it.
pub(crate) struct Dialog {
    pub cid: String,
    local: String,
    peer: String,
    pub local_tag: String,
    remote_tag: String,
    pub target: String,
    routes: Vec<String>,
}

pub(crate) enum Method<'a> {
    Invite(&'a str),
    Update,
    Bye,
    /// A probe of the dialog only: no body and no session timer lines, so
    /// the answer can neither change the media nor take over the refresh.
    Options,
}

struct Request<'a> {
    method: &'static str,
    seq: u32,
    body: &'a str,
    timing: &'a str,
    original: Option<&'a str>,
}

impl Dialog {
    fn new(
        invite: &str,
        answer: Option<&str>,
        tag: Option<String>,
        fallback: Vec<String>,
    ) -> Result<Self> {
        let incoming = tag.is_some();
        let cid = sip::one(invite, "Call-ID")?.to_owned();
        let from = sip::one(invite, "From")?;
        let to = sip::one(invite, "To")?;
        let (local, peer, route_source) = if let Some(tag) = tag {
            if sip::tag(to)?.is_some() || !sip::token(&tag, 256) {
                return Err(Error::Protocol);
            }
            (format!("{to};tag={tag}"), from.to_owned(), invite)
        } else {
            let answer = answer.ok_or(Error::Protocol)?;
            (from.to_owned(), sip::one(answer, "To")?.to_owned(), answer)
        };
        let local_tag = sip::tag(&local)?.ok_or(Error::Protocol)?.to_owned();
        let remote_tag = sip::tag(&peer)?.ok_or(Error::Protocol)?.to_owned();
        let target = sip::target(route_source)?
            .ok_or(Error::Protocol)?
            .to_owned();
        let mut routes = sip::routes(route_source, incoming)?;
        if routes.is_empty() {
            if fallback.iter().any(|r| !sip::field(r))
                || fallback.iter().map(String::len).sum::<usize>() > sip::MAX_PACKET
            {
                return Err(Error::InvalidArgs);
            }
            routes = fallback;
        }
        Ok(Self {
            cid,
            local,
            peer,
            local_tag,
            remote_tag,
            target,
            routes,
        })
    }

    pub fn matches(&self, message: &str, response: bool) -> Result<bool> {
        let (local, remote) = if response {
            ("From", "To")
        } else {
            ("To", "From")
        };
        Ok(sip::one(message, "Call-ID")? == self.cid
            && sip::tag(sip::one(message, local)?)? == Some(self.local_tag.as_str())
            && sip::tag(sip::one(message, remote)?)? == Some(self.remote_tag.as_str()))
    }

    fn request(
        &self,
        config: &Config,
        io: &mut dyn Control,
        request: Request<'_>,
    ) -> Result<Packet> {
        let Request {
            method,
            seq,
            body,
            timing,
            original,
        } = request;
        let uri = match original {
            Some(reference) => sip::uri(reference)?,
            None => &self.target,
        };
        let mut msg = format!("{method} {uri} SIP/2.0\r\nVia: ");
        let security = if let Some(reference) = original {
            msg.push_str(sip::one(reference, "Via")?);
            sip::one(reference, "Security-Verify")?
        } else {
            let _ = write!(
                msg,
                "SIP/2.0/UDP [{}]:{};branch=z9hG4bK{:x};rport",
                config.me,
                config.pc,
                io.random()
            );
            &config.server
        };
        msg.push_str("\r\nMax-Forwards: 70\r\n");
        for route in &self.routes {
            let _ = write!(msg, "Route: {route}\r\n");
        }
        let _ = write!(msg, "From: {}\r\nTo: {}\r\nCall-ID: {}\r\nCSeq: {seq} {method}\r\nSecurity-Verify: {security}\r\n",
                       self.local, self.peer, self.cid);
        if matches!(method, "INVITE" | "UPDATE") {
            let _ = write!(msg, "Contact: {}\r\n{timing}", config.contact);
        }
        if method == "INVITE" {
            msg.push_str(ALLOW);
        }
        if !body.is_empty() {
            msg.push_str("Content-Type: application/sdp\r\n");
        }
        if original.is_none() {
            msg.push_str("Proxy-Require: sec-agree\r\nRequire: sec-agree\r\n");
        }
        let _ = write!(msg, "Content-Length: {}\r\n\r\n{body}", body.len());
        if msg.len() > sip::MAX_PACKET {
            return Err(Error::TooMany);
        }
        Ok(msg.into())
    }

    /// Non-2xx ACKs reuse the INVITE transaction. For a 2xx the refreshed
    /// target and a new branch are required, even for an already ended offer.
    pub fn ack(
        &mut self,
        config: &Config,
        io: &mut dyn Control,
        packet: &str,
        response: &str,
        success: bool,
    ) -> Result<(Packet, bool)> {
        let mut contact_ok = false;
        if success {
            if let Ok(Some(uri)) = sip::target(response) {
                self.target = uri.to_owned();
                contact_ok = true;
            }
        }
        let ack = self.request(
            config,
            io,
            Request {
                method: "ACK",
                seq: sip::seq(packet, "INVITE")?,
                body: "",
                timing: "",
                original: (!success).then_some(packet),
            },
        )?;
        Ok((ack, contact_ok))
    }
}

pub(crate) struct Leg {
    pub key: Key,
    pub incoming: bool,
    pub invite: Packet,
    pub number: String,
    pub identity: String,
    pub dialog: Dialog,
    pub invite_seq: u32,
    pub remote_seq: Option<u32>,
    pub cseq: u32,
    pub local: Audio,
    pub peer: Audio,
    pub local_answer: bool,
    version: u64,
    pub phase: Phase,
    pub initial_ack: Option<Packet>,
    pub initial_reply: Option<Packet>,
    pub expires: Option<u64>,
    pub refresh: Option<u64>,
    interval: Option<u64>,
    renew: bool,
    pub rseq: Option<u32>,
    pub prack: bool,
    pub pending_resume: bool,
    pub manual_hold: bool,
    pub awaiting_ack: Option<u32>,
    pub local_stop: bool,
    pub bye_sent: bool,
    pub repeat: Option<Repeat>,
    pub refreshing: Option<Repeat>,
    /// Next probe of a dialog whose session the other side refreshes.
    pub probe: Option<u64>,
    /// The probe in flight. It blocks no command: OPTIONS changes nothing.
    pub probing: Option<Repeat>,
}

type EarlyReplies = Vec<(String, String)>;

struct Initial {
    invite: String,
    answer: Option<String>,
    number: String,
    identity: String,
    local: Audio,
    peer: Audio,
    cseq: u32,
    tag: Option<String>,
    ack: Option<String>,
    routes: Vec<String>,
}

impl Leg {
    pub fn primary(
        key: Key,
        first: Handoff,
        now: u64,
        io: &mut dyn Control,
    ) -> Result<(Self, EarlyReplies)> {
        let (initial, early) = match first {
            Handoff::Incoming {
                invite,
                primary_final,
                number,
                local_identity,
                local_sdp,
                peer_body,
                tag,
                early_replies,
            } => (
                Initial {
                    invite,
                    answer: Some(primary_final),
                    number,
                    identity: local_identity,
                    local: Audio::parse(local_sdp)?,
                    peer: Audio::parse(peer_body)?,
                    tag: Some(tag),
                    cseq: 100 + (io.random() % 901) as u32,
                    ack: None,
                    routes: vec![],
                },
                early_replies,
            ),
            Handoff::Outgoing {
                invite,
                answer,
                number,
                local_identity,
                local_sdp,
                peer_body,
                cseq,
                ack,
                local_routes,
            } => (
                Initial {
                    invite,
                    answer: Some(answer),
                    number,
                    identity: local_identity,
                    local: Audio::parse(local_sdp)?,
                    peer: Audio::parse(peer_body)?,
                    tag: None,
                    cseq,
                    ack: Some(ack),
                    routes: local_routes,
                },
                vec![],
            ),
        };
        if early.len() > 8 {
            return Err(Error::TooMany);
        }
        let mut leg = Self::new(key, initial, now)?;
        let mut valid = Vec::with_capacity(early.len());
        for (request, reply) in early {
            if !sip::packet(&request) || !sip::packet(&reply) {
                return Err(Error::Protocol);
            }
            if leg.dialog.matches(&request, false)? {
                let method = request.split(' ').next().ok_or(Error::Protocol)?;
                let seq = sip::seq(&request, method)?;
                leg.remote_seq = leg.remote_seq.max(Some(seq));
                valid.push((request, reply));
            }
        }
        Ok((leg, valid))
    }

    pub fn waiting(
        key: Key,
        invite: &str,
        tag: String,
        local: Audio,
        peer: Audio,
        now: u64,
    ) -> Result<Self> {
        let initial = Initial {
            invite: invite.to_owned(),
            answer: None,
            number: sip::display_number(invite).to_owned(),
            identity: sip::remote_id(invite).to_owned(),
            local,
            peer,
            cseq: 0,
            tag: Some(tag),
            ack: None,
            routes: vec![],
        };
        let mut leg = Self::new(key, initial, now)?;
        leg.timer(invite, false, now)?;
        Ok(leg)
    }

    fn new(key: Key, initial: Initial, now: u64) -> Result<Self> {
        let Initial {
            invite,
            answer,
            number,
            identity,
            local,
            peer,
            cseq,
            tag,
            ack,
            routes,
        } = initial;
        let incoming = tag.is_some();
        if !invite.starts_with("INVITE ")
            || !sip::packet(&invite)
            || answer
                .as_ref()
                .is_some_and(|s| !sip::packet(s) || !matches!(sip::status(s), Some(200..=299)))
            || ack
                .as_ref()
                .is_some_and(|s| !sip::packet(s) || !s.starts_with("ACK "))
            || cseq >= (1 << 31)
            || number.contains(['\0', '\r', '\n'])
            || identity.contains(['\0', '\r', '\n'])
        {
            return Err(Error::Protocol);
        }
        let invite_seq = sip::seq(&invite, "INVITE")?;
        let dialog = Dialog::new(&invite, answer.as_deref(), tag, routes)?;
        if let Some(answer) = &answer {
            if !dialog.matches(answer, !incoming)? || sip::seq(answer, "INVITE")? != invite_seq {
                return Err(Error::Protocol);
            }
        }
        if let Some(ack) = &ack {
            if cseq < invite_seq
                || !dialog.matches(ack, true)?
                || sip::seq(ack, "ACK")? != invite_seq
            {
                return Err(Error::Protocol);
            }
        }
        if peer.mode != Mode::Duplex
            || local.mode != Mode::Duplex
            || !(if incoming {
                peer.offered(&local)
            } else {
                local.offered(&peer)
            })
        {
            return Err(Error::Unsupported);
        }
        let mut leg = Self {
            key,
            incoming,
            invite: invite.into(),
            number,
            identity,
            dialog,
            invite_seq,
            remote_seq: incoming.then_some(invite_seq),
            cseq,
            version: local.version,
            local,
            peer,
            local_answer: incoming,
            phase: if answer.is_some() {
                Phase::Active
            } else {
                Phase::Waiting
            },
            initial_ack: ack.map(Packet::from),
            initial_reply: None,
            expires: None,
            refresh: None,
            interval: None,
            renew: false,
            rseq: None,
            prack: false,
            pending_resume: false,
            manual_hold: false,
            awaiting_ack: None,
            local_stop: false,
            bye_sent: false,
            repeat: None,
            refreshing: None,
            probe: answer.is_some().then(|| now.saturating_add(PROBE)),
            probing: None,
        };
        if let Some(answer) = answer {
            leg.timer(&answer, !incoming, now)?;
            if incoming {
                leg.initial_reply = Some(answer.into());
            }
        }
        Ok(leg)
    }

    pub fn timer(&mut self, packet: &str, sent_request: bool, now: u64) -> Result {
        let info = sip::lifetime(packet)?.or_else(|| {
            self.interval
                .filter(|_| sent_request)
                .map(|seconds| Lifetime { seconds, uac: true })
        });
        if let Some(Lifetime { seconds, uac }) = info {
            self.interval = Some(seconds);
            self.renew = uac == sent_request;
            self.refresh = self.renew.then(|| now.saturating_add(seconds * SECOND / 2));
            self.expires = Some(now.saturating_add(seconds * SECOND));
        }
        Ok(())
    }

    pub fn timing(&self, sent_request: bool) -> String {
        match self.interval {
            Some(seconds) => Lifetime {
                seconds,
                uac: self.renew == sent_request,
            }
            .lines(),
            None => "Supported: timer\r\n".to_owned(),
        }
    }

    pub fn request(
        &mut self,
        config: &Config,
        io: &mut dyn Control,
        kind: Method<'_>,
    ) -> Result<Packet> {
        self.cseq = self
            .cseq
            .checked_add(1)
            .filter(|n| *n < (1 << 31))
            .ok_or(Error::TooMany)?;
        let (method, body, timing) = match kind {
            Method::Invite(body) => ("INVITE", body, self.timing(true)),
            Method::Update => ("UPDATE", "", self.timing(true)),
            Method::Bye => ("BYE", "", String::new()),
            Method::Options => ("OPTIONS", "", String::new()),
        };
        self.dialog.request(
            config,
            io,
            Request {
                method,
                seq: self.cseq,
                body,
                timing: &timing,
                original: None,
            },
        )
    }

    pub fn new_sdp(&mut self, direction: Mode) -> Result<Audio> {
        self.version = self.version.checked_add(1).ok_or(Error::TooMany)?;
        self.local.describe(direction, self.version)
    }

    pub fn media(&self) -> Media<'_> {
        Media {
            number: &self.number,
            incoming: self.incoming,
            remote: self.peer.endpoint.0,
            port: self.peer.endpoint.1,
            body: if self.local_answer {
                &self.local.body
            } else {
                &self.peer.body
            },
        }
    }
}
