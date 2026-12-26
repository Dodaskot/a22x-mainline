use super::{
    audio::{Audio, Mode, Refused},
    sip,
    timers::{Kind, Repeat},
    Control, Error, Key, Leg, Packet, Phase, Result, Start, State, SECOND,
};
use std::collections::BTreeSet;
use std::fmt::Write;
use std::net::Ipv6Addr;

struct Renewal {
    target: Option<String>,
    timer: Option<sip::Lifetime>,
    media: Option<(Audio, Audio)>,
}

impl State {
    pub(super) fn remember(&mut self, request: Packet, response: Packet) {
        self.replies.insert(self.now, (request, response), |a, b| {
            sip::same_request(&a.0, &b.0)
        });
    }

    pub(super) fn answer(
        &mut self,
        request: impl Into<Packet>,
        response: Packet,
        code: u16,
        io: &mut dyn Control,
    ) -> Result<bool> {
        if response.len() > sip::MAX_PACKET {
            return Ok(false);
        }
        if !io.answer(&response).sent()? {
            return Ok(false);
        }
        self.sample(io);
        if code >= 180 {
            self.remember(request.into(), response);
        }
        Ok(true)
    }

    pub(super) fn reply(
        &mut self,
        message: &str,
        code: u16,
        extra: &str,
        body: &str,
        tag: Option<&str>,
        io: &mut dyn Control,
    ) -> Result<Option<Packet>> {
        let response = sip::reply(message, code, extra, body, tag);
        let sent = self.answer(message, response.clone(), code, io)?;
        Ok(sent.then_some(response))
    }

    fn simple(
        &mut self,
        message: &str,
        code: u16,
        tag: Option<&str>,
        io: &mut dyn Control,
    ) -> Result {
        self.reply(message, code, "", "", tag, io)?;
        Ok(())
    }

    fn server_error(&mut self, message: &str, io: &mut dyn Control) -> Result {
        let extra = format!("Retry-After: {}\r\n", io.random() % 11);
        self.reply(message, 500, &extra, "", None, io)?;
        Ok(())
    }

    fn negotiation_error(
        &mut self,
        message: &str,
        (error, why): Refused,
        tag: Option<&str>,
        io: &mut dyn Control,
    ) -> Result {
        eprintln!("a22x-ims: an offer is refused: {why} ({error:?})");
        if error == Error::Timeout {
            self.reply(message, 422, "Min-SE: 90\r\n", "", tag, io)?;
        } else {
            self.simple(message, 488, tag, io)?;
        }
        Ok(())
    }

    pub(super) fn receive(&mut self, message: &str, io: &mut dyn Control) -> Result {
        if !sip::packet(message) {
            return Ok(());
        }
        let result = if let Some(status) = sip::status(message) {
            self.response(message, status, io)
        } else if message.starts_with("SIP/2.0")
            && message.split_ascii_whitespace().next() != Some("SIP/2.0")
        {
            // Unknown versions are not requests. A bare SIP/2.0 token with
            // no status follows the same idle path as the worker, which
            // ignores it without replying or associating it with a leg.
            return Ok(());
        } else {
            self.request(message, io)
        };
        match result {
            Err(Error::Protocol | Error::Unsupported | Error::Timeout) => {
                if !message.starts_with("SIP/2.0")
                    && !message.starts_with("ACK ")
                    && ["Via", "Call-ID", "CSeq"]
                        .iter()
                        .all(|n| !sip::header(message, n).is_empty())
                {
                    self.simple(message, 400, None, io)?;
                }
                Ok(())
            }
            other => other,
        }
    }

    fn response(&mut self, message: &str, status: u16, io: &mut dyn Control) -> Result {
        let success = (200..300).contains(&status);
        if status >= 200 {
            if let Some((_, ack)) = self.acks.get(self.now, |(packet, ack)| {
                sip::matches_response(packet, message)
                    && sip::same_tags(packet, message)
                    && success == (sip::header(packet, "Via") != sip::header(ack, "Via"))
            }) {
                io.send(ack).sent()?;
                return Ok(());
            }
            if let Some((packet, mut dialog)) = self.ended.take(self.now, |(packet, dialog)| {
                sip::matches_response(packet, message) && dialog.matches(message, true) == Ok(true)
            }) {
                let (ack, _) = dialog.ack(&self.config, io, &packet, message, success)?;
                self.acks
                    .insert(self.now, (packet, ack.clone()), |a, b| a.0 == b.0);
                io.send(&ack).sent()?;
                return Ok(());
            }
        }
        let cid = sip::one(message, "Call-ID")?;
        if let Some(index) = self
            .byes
            .iter()
            .position(|tx| sip::matches_response(&tx.packet, message))
        {
            self.byes.remove(index);
            return Ok(());
        }
        if self.refer_answered(message, status, io)? {
            return Ok(());
        }
        let Some(leg) = self.legs.iter_mut().find(|l| l.dialog.cid == cid) else {
            return Ok(());
        };
        let key = leg.key;
        if let Some(ack) = leg
            .initial_ack
            .as_ref()
            .filter(|_| success && sip::matches_response(&leg.invite, message))
        {
            if leg.dialog.matches(message, true)? {
                io.send(ack).sent()?;
            }
            return Ok(());
        }
        if leg
            .probing
            .as_ref()
            .is_some_and(|tx| sip::matches_response(&tx.packet, message))
        {
            if status < 200 || !leg.dialog.matches(message, true)? {
                return Ok(());
            }
            leg.probing = None;
            if status == 481 {
                // The network no longer knows this dialog: it ended without BYE.
                self.leave(key, "failed-dialog", false, true, io)?;
            } else {
                // Any other answer, a 405 included, shows the dialog alive.
                leg.probe = (self.probe_ns > 0).then(|| self.now.saturating_add(self.probe_ns));
            }
            return Ok(());
        }
        if leg
            .refreshing
            .as_ref()
            .is_some_and(|tx| sip::matches_response(&tx.packet, message))
        {
            if !leg.dialog.matches(message, true)? {
                return Ok(());
            }
            leg.refreshing = None;
            if success {
                leg.timer(message, true, self.now)?;
                if let Some(contact) = sip::target(message)? {
                    leg.dialog.target = contact.to_owned();
                }
            } else if matches!(status, 408 | 481) {
                self.leave(key, "failed-dialog", status == 408, true, io)?;
            }
            return Ok(());
        }
        let Some(tx) = self.change.as_mut().filter(|tx| tx.leg == key) else {
            return Ok(());
        };
        let packet = &tx.timer.packet;
        if sip::seq(message, "INVITE")? != sip::seq(packet, "INVITE")?
            || sip::branch(message)? != sip::branch(packet)?
        {
            return Ok(());
        }
        if status != 100 && !leg.dialog.matches(message, true)? {
            return Ok(());
        }
        if status < 200 {
            tx.provisional = true;
            return Ok(());
        }
        let (ack, contact_ok) = leg.dialog.ack(&self.config, io, packet, message, success)?;
        self.acks
            .insert(self.now, (packet.clone(), ack.clone()), |a, b| a.0 == b.0);
        let sent = io.send(&ack).sent()?;
        if success {
            self.committed(message, contact_ok && sent, io)
        } else {
            self.refused(status, io)
        }
    }

    fn request(&mut self, message: &str, io: &mut dyn Control) -> Result {
        let method = message.split(' ').next().unwrap_or("");
        if !matches!(
            method,
            "INVITE" | "BYE" | "CANCEL" | "ACK" | "PRACK" | "UPDATE"
        ) && !(method == "NOTIFY" && self.of_conference(message))
        {
            io.idle_request(message);
            return Ok(());
        }
        let cid = sip::one(message, "Call-ID")?;
        let seq = sip::seq(message, method)?;
        if let Some((old, reply)) = self
            .replies
            .get(self.now, |(req, _)| sip::same_request(req, message))
        {
            if message == old.as_ref() {
                io.replay(reply).sent()?;
            }
            return Ok(());
        }
        let Some(leg) = self.legs.iter_mut().find(|leg| leg.dialog.cid == cid) else {
            return match method {
                "INVITE" => self.waiting(message, io),
                "ACK" => Ok(()),
                _ => self.simple(message, 481, None, io),
            };
        };
        let key = leg.key;
        let waiting = leg.phase == Phase::Waiting;
        if method == "CANCEL" {
            if !leg.incoming || !sip::same_cancel(&leg.invite, message)? {
                return self.simple(message, 481, None, io);
            }
            let tag = leg.dialog.local_tag.clone();
            self.simple(message, 200, Some(&tag), io)?;
            if waiting {
                self.reject(key, 487, "remote", io)?;
            }
            return Ok(());
        }
        if !leg.dialog.matches(message, false)? {
            if method != "ACK" {
                self.simple(message, 481, None, io)?;
            }
            return Ok(());
        }
        if method == "ACK" {
            if leg.awaiting_ack != Some(seq) {
                return Ok(());
            }
            leg.awaiting_ack = None;
            leg.repeat = None;
            if leg.local_stop {
                self.leave(key, "local", true, true, io)?;
            } else if leg.phase == Phase::Answering {
                self.talking(key, io)?;
            } else {
                self.retune(key, io)?;
            }
            return Ok(());
        }
        if leg.remote_seq.is_some_and(|n| seq <= n) {
            return self.server_error(message, io);
        }
        if method == "PRACK" {
            let rack = sip::one(message, "RAck")?;
            if !waiting
                || leg.prack
                || !leg.rseq.is_some_and(|n| {
                    let expected = format!("{n} {} INVITE", leg.invite_seq);
                    rack.split_whitespace().eq(expected.split_whitespace())
                })
            {
                return self.simple(message, 481, None, io);
            }
            if !sip::body(message).is_empty() {
                return self.simple(message, 488, None, io);
            }
            if self.reply(message, 200, "", "", None, io)?.is_some() {
                let leg = self.leg_mut(key)?;
                leg.prack = true;
                leg.repeat = None;
                leg.remote_seq = Some(seq);
                if let Some((_, action)) = self.choice.filter(|(k, _)| *k == key) {
                    self.choice = None;
                    self.act(key, action, io)?;
                }
            }
            return Ok(());
        }
        leg.remote_seq = Some(seq);
        if method == "NOTIFY" {
            self.simple(message, 200, None, io)?;
            return self.notified(message, io);
        }
        if method == "BYE" {
            self.simple(message, 200, None, io)?;
            if self.replaced(key, io)? {
                return Ok(());
            }
            if waiting {
                self.reject(key, 487, "remote", io)
            } else {
                self.leave(key, "remote", false, true, io)
            }
        } else {
            self.reconfirm(key, message, method, seq, io)
        }
    }

    fn start_waiting(&self, invite: &str, tag: &str, io: &mut dyn Control) -> Result<Leg> {
        let peer = Audio::parse(sip::sdp_body(invite)?.to_owned())?;
        if peer.body.contains("a=des:qos") || peer.mode != Mode::Duplex {
            return Err(Error::Unsupported);
        }
        sip::branch(invite)?;
        let origin = io.random() & ((1 << 62) - 1);
        let answer = io
            .answer_sdp(self.config.me, origin, &peer.body)
            .map_err(|_| Error::Unsupported)?;
        Leg::waiting(
            self.key()?,
            invite,
            tag.to_owned(),
            Audio::parse(answer)?,
            peer,
            self.now,
        )
    }

    fn waiting(&mut self, invite: &str, io: &mut dyn Control) -> Result {
        let tag = format!("a22x{:x}", io.random());
        if sip::tag(sip::one(invite, "To")?)?.is_some() {
            return self.simple(invite, 481, None, io);
        }
        if io.binding_loss() || self.finished {
            return self.simple(invite, 480, Some(&tag), io);
        }
        let primary = self
            .remaining(Phase::Active)
            .or_else(|| self.remaining(Phase::Held));
        if self.legs.len() != 1
            || self.change.is_some()
            || self.retry.is_some()
            || self.dialing.is_some()
            || self.conference.is_some()
            || primary.is_none_or(|leg| {
                leg.local_stop || leg.awaiting_ack.is_some() || leg.pending_resume
            })
        {
            self.simple(invite, 486, Some(&tag), io)?;
            io.caller_refused(invite);
            return Ok(());
        }
        if self.reply(invite, 100, "", "", None, io)?.is_none() {
            return Ok(());
        }
        let mut lifetime = self.config.ringing_ns;
        match sip::optional(invite, "Expires") {
            Ok(Some(value)) if sip::digits(value, 10) => {
                let seconds = value.parse::<u64>().map_err(|_| Error::Protocol)?;
                lifetime = lifetime.min(seconds.saturating_mul(SECOND));
            }
            Ok(None) => {}
            _ => return self.simple(invite, 488, Some(&tag), io),
        }
        if lifetime == 0 {
            return self.simple(invite, 480, Some(&tag), io);
        }
        let mut required: BTreeSet<_> = sip::fields(invite, "Require")
            .flat_map(|v| v.split(','))
            .map(|s| s.trim().to_ascii_lowercase())
            .collect();
        if required.contains("precondition") {
            return self.simple(invite, 580, Some(&tag), io);
        }
        let reliable = required.remove("100rel");
        required.remove("sec-agree");
        required.remove("timer");
        if !required.is_empty() {
            if required.iter().any(|s| !sip::token(s, 100)) {
                return self.simple(invite, 400, Some(&tag), io);
            }
            let extra = format!(
                "Unsupported: {}\r\n",
                required.into_iter().collect::<Vec<_>>().join(", ")
            );
            self.reply(invite, 420, &extra, "", Some(&tag), io)?;
            return Ok(());
        }
        let mut leg = match self.start_waiting(invite, &tag, io) {
            Ok(leg) => leg,
            Err(error) => {
                let why = (error, "a waiting call");
                return self.negotiation_error(invite, why, Some(&tag), io);
            }
        };
        let mut extra = format!(
            "Contact: {}\r\nAlert-Info: <urn:alert:service:call-waiting>\r\n",
            self.config.contact
        );
        if reliable {
            let rseq = (1 + io.random() % 0x7fff_ffff) as u32;
            leg.rseq = Some(rseq);
            let _ = write!(extra, "Require: 100rel\r\nRSeq: {rseq}\r\n");
        }
        let ringing = sip::reply(invite, 180, &extra, "", Some(&tag));
        if !self.answer(leg.invite.clone(), ringing.clone(), 180, io)? {
            return Ok(());
        }
        if reliable {
            leg.repeat = Some(Repeat::new(ringing, self.now, Kind::Ring));
        }
        leg.expires = Some(self.now.saturating_add(lifetime));
        leg.refresh = None;
        Self::event(io, leg.key, "waiting", &leg.number);
        self.add(leg);
        Ok(())
    }

    /// The CSeq keeps offers in their order. The origin line does not matter
    /// here: a network can repeat its first description, or change it, without
    /// a higher version (Vodafone, 25.12.2026: a call that was held and given
    /// a shorter list could not be resumed). Nor does the last offer. What
    /// counts is the codec in use.
    fn renewal(
        leg: &mut Leg,
        message: &str,
        method: &str,
        legacy: bool,
        me: Ipv6Addr,
        io: &mut dyn Control,
    ) -> std::result::Result<Renewal, Refused> {
        let target = sip::target(message).map_err(|e| (e, "contact"))?;
        let target = target.map(str::to_owned);
        let timer = sip::lifetime(message).map_err(|e| (e, "session timer"))?;
        let media = if !sip::body(message).is_empty() {
            let body = sip::sdp_body(message).map_err(|e| (e, "kind of the body"))?;
            let peer = match legacy {
                true => Audio::parse(body.to_owned()).map_err(|e| (e, "description"))?,
                false => Audio::again(body.to_owned())?,
            };
            if legacy
                && !(leg.peer.precedes(&peer)
                    && leg.peer.same_stream(&peer)
                    && peer.offered(&leg.local))
            {
                return Err((Error::Unsupported, "another description"));
            }
            let mode = if leg.phase == Phase::Held {
                if matches!(peer.mode, Mode::Duplex | Mode::Receive) {
                    Mode::Send
                } else {
                    Mode::Inactive
                }
            } else {
                // RFC 3264 6.1: a conversation the other side holds stays
                // connected with the mirrored direction.
                match peer.mode {
                    Mode::Duplex => Mode::Duplex,
                    _ if legacy => return Err((Error::Unsupported, "a hold")),
                    Mode::Send => Mode::Receive,
                    Mode::Receive => Mode::Send,
                    Mode::Inactive => Mode::Inactive,
                }
            };
            let local = if legacy {
                leg.new_sdp(mode).map_err(|e| (e, "our description"))?
            } else {
                leg.answer_offer(mode, &peer, me, io)?
            };
            Some((local, peer))
        } else if method == "INVITE" {
            return Err((Error::Unsupported, "no description"));
        } else {
            None
        };
        Ok(Renewal {
            target,
            timer,
            media,
        })
    }

    fn reconfirm(
        &mut self,
        key: Key,
        message: &str,
        method: &str,
        seq: u32,
        io: &mut dyn Control,
    ) -> Result {
        let leg = self.leg(key).ok_or(Error::NotFound)?;
        if leg.phase == Phase::Waiting && method == "INVITE" {
            return self.server_error(message, io);
        }
        if self.changing(key) || leg.awaiting_ack.is_some() {
            return self.simple(message, 491, None, io);
        }
        if !matches!(leg.phase, Phase::Active | Phase::Held) {
            let why = (Error::Unsupported, "the call is not up");
            return self.negotiation_error(message, why, None, io);
        }
        let legacy = self.legacy;
        let me = self.config.me;
        let leg = self.leg_mut(key)?;
        let renewal = match Self::renewal(leg, message, method, legacy, me, io) {
            Ok(renewal) => renewal,
            Err(error) => return self.negotiation_error(message, error, None, io),
        };
        let mut extra = format!("Contact: {}\r\n", self.config.contact);
        if let Some(interval) = renewal.timer {
            extra.push_str(&interval.lines());
        }
        let body = renewal
            .media
            .as_ref()
            .map_or("", |(local, _)| local.body.as_str());
        let Some(reply) = self.reply(message, 200, &extra, body, None, io)? else {
            return Ok(());
        };
        let now = self.now;
        let leg = self.leg_mut(key)?;
        if let Some(target) = renewal.target {
            leg.dialog.target = target;
        }
        let held = leg.peer.holds();
        if let Some((local, peer)) = renewal.media {
            leg.local = local;
            leg.peer = peer;
            leg.local_answer = true;
        }
        leg.timer(&reply, false, now)?;
        if method == "INVITE" {
            leg.awaiting_ack = Some(seq);
            leg.repeat = Some(Repeat::new(reply, now, Kind::Ok));
        }
        let holds = leg.peer.holds();
        if holds != held && leg.phase == Phase::Active {
            let detail = if holds {
                "held-by-peer"
            } else {
                "resumed-by-peer"
            };
            Self::event(io, key, "active", detail);
        }
        let leg = self.leg(key).ok_or(Error::NotFound)?;
        // The other side uses a new number once it has our answer.
        if leg.awaiting_ack.is_some() && leg.format != leg.agreed() {
            return Ok(());
        }
        self.retune(key, io)
    }

    /// Only a two-way stream that moved, or has another number, needs a new
    /// channel. A held peer may point at its music source for a while. The
    /// channel is closed and opened as between two calls.
    pub(super) fn retune(&mut self, key: Key, io: &mut dyn Control) -> Result {
        let leg = self.leg(key).ok_or(Error::NotFound)?;
        if self.playing == Some(key)
            && self.starting.is_none()
            && leg.phase == Phase::Active
            && leg.peer.mode == Mode::Duplex
            && (leg.peer.endpoint != leg.endpoint || leg.format != leg.agreed())
        {
            self.release(io)?;
            self.acquire(Start::Renew(key), io)?;
        }
        Ok(())
    }
}
