use super::{
    audio::{Audio, Mode},
    leg::Method,
    sip,
    timers::{Change, Kind, Offer, Repeat, Retry},
    Acquired, Action, Control, Error, Key, Phase, Result, Start, State, ALLOW,
};

impl State {
    pub(super) fn release(&mut self, io: &mut dyn Control) -> Result {
        if self.playing.take().is_some() && !io.release() {
            self.fenced = true;
            return Err(Error::Rejected);
        }
        Ok(())
    }

    pub(super) fn acquire(&mut self, start: Start, io: &mut dyn Control) -> Result {
        if self.playing.is_some() || self.starting.is_some() || self.fenced {
            return Err(Error::Rejected);
        }
        let key = start.key();
        self.playing = Some(key);
        let leg = self.leg_mut(key)?;
        leg.endpoint = leg.peer.endpoint;
        leg.format = leg.agreed();
        match io.acquire_media(leg.media()) {
            Acquired::Ready => self.started(start, true, io),
            Acquired::Refused => self.started(start, false, io),
            Acquired::Pending => {
                self.starting = Some(start);
                Ok(())
            }
        }
    }

    pub(super) fn started(&mut self, start: Start, ok: bool, io: &mut dyn Control) -> Result {
        let key = start.key();
        if !ok {
            self.release(io)?;
        }
        match start {
            Start::Answer(_) if ok => self.accept(key, io),
            Start::Answer(_) => self.reject(key, 480, "failed-media", io),
            Start::Resume(_) if ok => self.talking(key, io),
            // Another offer can have come meanwhile.
            Start::Renew(_) if ok => self.settled_offer(key, io),
            Start::Resume(_) | Start::Renew(_) => self.leave(key, "failed-media", true, true, io),
        }
    }

    fn settled_offer(&mut self, key: Key, io: &mut dyn Control) -> Result {
        match self.leg(key) {
            Some(leg) if leg.awaiting_ack.is_none() => self.retune(key, io),
            _ => Ok(()),
        }
    }

    /// The conversation has its audio. A call that was put aside before it
    /// now returns by the rules for the end of this conversation.
    pub(super) fn talking(&mut self, key: Key, io: &mut dyn Control) -> Result {
        let legacy = self.legacy;
        for leg in &mut self.legs {
            if leg.key == key || !legacy {
                leg.manual_hold = false;
            }
        }
        let leg = self.leg_mut(key)?;
        leg.phase = Phase::Active;
        let detail = if leg.peer.holds() { "held-by-peer" } else { "" };
        Self::event(io, key, "active", detail);
        Ok(())
    }

    pub(super) fn bye(&mut self, key: Key, io: &mut dyn Control) -> Result {
        let leg = self
            .legs
            .iter_mut()
            .find(|leg| leg.key == key)
            .ok_or(Error::NotFound)?;
        if leg.bye_sent {
            return Ok(());
        }
        let packet = leg.request(&self.config, io, Method::Bye)?;
        leg.bye_sent = true;
        io.send(&packet).sent()?;
        self.byes
            .retain(|tx| sip::header(&tx.packet, "Call-ID") != leg.dialog.cid);
        if self.byes.len() == 48 {
            self.byes.remove(0);
        }
        self.byes.push(Repeat::new(packet, self.now, Kind::Bye));
        Ok(())
    }

    /// The peer of an unfinished hold is gone, so nothing keeps the call the
    /// user already chose from taking the audio.
    fn interrupted(&mut self, kind: Offer, target: Option<Key>, io: &mut dyn Control) {
        if kind != Offer::Hold {
            return;
        }
        if self.legacy || self.finished {
            self.unsettled(target, "interrupted", io);
        } else {
            self.follow = self.alive(target);
        }
    }

    /// The chosen call did not get the audio. A waiting or held one stays.
    pub(super) fn unsettled(&mut self, target: Option<Key>, why: &str, io: &mut dyn Control) {
        let Some(key) = self.alive(target) else {
            return;
        };
        if self.calling(key) {
            self.end_dial("failed:hold", io);
        } else {
            Self::event(io, key, "failed", why);
        }
    }

    pub(super) fn leave(
        &mut self,
        key: Key,
        cause: &'static str,
        notify: bool,
        recover: bool,
        io: &mut dyn Control,
    ) -> Result {
        let Some(index) = self.legs.iter().position(|leg| leg.key == key) else {
            return Ok(());
        };
        if notify && self.legs[index].phase != Phase::Waiting {
            self.bye(key, io)?;
        }
        if self.playing == Some(key) {
            self.release(io)?;
        }
        // Telecom returns to the held call after the user hangs up or the
        // second call never connects. After the other side or the network
        // ends a conversation, the return belongs to the user.
        let returns = self.auto_return
            || self.back.is_some()
            || cause == "local"
            || self.legs[index].phase != Phase::Active
            || !recover;
        self.retire(index, cause, io);
        if let Some(next) = self.follow.take() {
            return self.connect(next, None, io);
        }
        if !returns {
            self.leave_held(io);
        }
        if recover {
            self.recover(io)?;
        }
        Ok(())
    }

    fn leave_held(&mut self, io: &mut dyn Control) {
        if self.playing.is_some() || self.dialing.is_some() || self.finished {
            return;
        }
        for leg in &mut self.legs {
            if leg.phase == Phase::Held && !leg.manual_hold && !leg.local_stop {
                leg.manual_hold = true;
                leg.pending_resume = false;
                // Distinct from "manual", the answer to the user's own hold.
                Self::event(io, leg.key, "held", "kept");
            }
        }
    }

    fn retire(&mut self, index: usize, cause: &'static str, io: &mut dyn Control) {
        let key = self.legs[index].key;
        if self
            .retry
            .as_ref()
            .is_some_and(|r| r.leg == key || r.kind == Offer::Hold && r.target == Some(key))
        {
            if let Some(r) = self.retry.take() {
                self.interrupted(r.kind, r.target, io);
            }
        }
        if let Some((target, action)) = self.choice {
            if target == key {
                self.choice = None;
            } else if action == Action::Replace && self.legs[index].phase == Phase::Active {
                // A reliable waiter can still be awaiting PRACK when its
                // only active peer departs. Keep the waiter addressable,
                // but retire the replacement request with that peer.
                self.choice = None;
                Self::event(io, target, "failed", "interrupted");
            }
        }
        let leg = self.legs.remove(index);
        if self.changing(key) {
            if let Some(tx) = self.change.take() {
                self.interrupted(tx.kind, tx.target, io);
                self.ended
                    .insert(self.now, (tx.timer.packet, leg.dialog), |a, b| a.0 == b.0);
            }
        }
        Self::event(io, key, "ended", cause);
        self.conference_ended(key, cause, io);
    }

    pub(super) fn recover(&mut self, io: &mut dyn Control) -> Result {
        if self.playing.is_some()
            || self.change.is_some()
            || self.retry.is_some()
            || self.dialing.is_some()
            || self.finished
        {
            return Ok(());
        }
        if let Some(back) = self.back.take() {
            if self.leg(back).is_some_and(|leg| leg.phase == Phase::Held)
                && self.offer(back, Offer::Resume, None, false, io)?
            {
                return Ok(());
            }
        }
        let Some(held) = self.remaining(Phase::Held) else {
            return Ok(());
        };
        if self.legs.len() == 1
            && !held.local_stop
            && !held.manual_hold
            && !io.dialog_rejected(&held.identity)
        {
            let key = held.key;
            if held.awaiting_ack.is_some() || held.refreshing.is_some() {
                self.leg_mut(key)?.pending_resume = true;
            } else {
                self.offer(key, Offer::Resume, None, false, io)?;
            }
        }
        Ok(())
    }

    pub(super) fn reject(
        &mut self,
        key: Key,
        code: u16,
        cause: &'static str,
        io: &mut dyn Control,
    ) -> Result {
        if let Some(leg) = self.leg(key) {
            let invite = leg.invite.clone();
            let tag = leg.dialog.local_tag.clone();
            self.reply(&invite, code, "", "", Some(&tag), io)?;
            self.leave(key, cause, false, true, io)?;
        }
        Ok(())
    }

    fn cancelled(&mut self, key: Key, io: &mut dyn Control) -> Result<bool> {
        let leg = self.leg(key).ok_or(Error::NotFound)?;
        if let Some(packet) = io.queued_cancel(&leg.invite) {
            if !packet.starts_with("CANCEL ") {
                return Err(Error::Protocol);
            }
            self.receive(&packet, io)?;
        }
        self.sample(io);
        Ok(self.leg(key).is_none())
    }

    pub(super) fn changing(&self, key: Key) -> bool {
        self.change.as_ref().is_some_and(|tx| tx.leg == key)
    }

    pub(super) fn offer(
        &mut self,
        key: Key,
        kind: Offer,
        target: Option<Key>,
        again: bool,
        io: &mut dyn Control,
    ) -> Result<bool> {
        let Some(leg) = self.legs.iter_mut().find(|leg| leg.key == key) else {
            return Ok(false);
        };
        if self.change.is_some()
            || self.retry.is_some()
            || leg.awaiting_ack.is_some()
            || leg.refreshing.is_some()
            || self.finished
            || leg.local_stop
            || (kind == Offer::Hold) != (self.playing == Some(key))
        {
            return Ok(false);
        }
        leg.pending_resume = false;
        let mode = if kind == Offer::Hold {
            Mode::Send
        } else {
            Mode::Duplex
        };
        let request = leg.new_sdp(mode).and_then(|proposal| {
            let packet = leg.request(&self.config, io, Method::Invite(&proposal.body))?;
            Ok((proposal, packet))
        });
        let Ok((proposal, packet)) = request else {
            let owner = self
                .alive(target)
                .filter(|_| kind == Offer::Hold)
                .unwrap_or(key);
            self.unsettled(Some(owner), "offer", io);
            if kind == Offer::Resume {
                self.restore(target, io)?;
            }
            return Ok(true);
        };
        self.change = Some(Change {
            leg: key,
            kind,
            target,
            again,
            proposal,
            provisional: false,
            timer: Repeat::new(packet.clone(), self.now, Kind::Invite),
        });
        if !io.send(&packet).sent()? {
            self.refused(503, io)?;
        }
        Ok(true)
    }

    fn restore(&mut self, target: Option<Key>, io: &mut dyn Control) -> Result {
        if let Some(leg) = target
            .and_then(|k| self.leg(k))
            .filter(|leg| leg.phase == Phase::Held)
        {
            self.offer(leg.key, Offer::Resume, None, false, io)?;
        }
        Ok(())
    }

    pub(super) fn control(&mut self, command: &str, io: &mut dyn Control) -> Result {
        if command == "drop-all" {
            return self.drop_all(io);
        }
        let Some((action, key)) = command.split_once(' ') else {
            return Ok(());
        };
        let action = match action {
            "accept" => Action::Accept,
            "replace" => Action::Replace,
            "drop" => Action::Drop,
            "hold" => Action::Hold,
            _ => return Ok(()),
        };
        let Some(key) = Key::parse(key) else {
            return Ok(());
        };
        self.act(key, action, io)
    }

    pub(super) fn act(&mut self, key: Key, action: Action, io: &mut dyn Control) -> Result {
        self.back = None;
        if self.calling(key) {
            return self.act_dial(key, action, io);
        }
        if self.act_member(key, action, io)? {
            return Ok(());
        }
        let Some(leg) = self.leg(key) else {
            return Ok(());
        };
        if action == Action::Drop {
            if leg.phase == Phase::Waiting {
                self.reject(key, 486, "busy", io)?;
            } else if leg.awaiting_ack.is_some() || self.changing(key) {
                self.leg_mut(key)?.local_stop = true;
                if self.playing == Some(key) {
                    self.release(io)?;
                }
            } else {
                self.leave(key, "local", true, true, io)?;
            }
            return Ok(());
        }
        if self.choice.is_some()
            || self.change.is_some()
            || self.retry.is_some()
            || self.dialing.is_some()
            || self.conferring()
            || io.binding_loss()
            || self.finished
        {
            Self::event(io, key, "failed", "pending");
            return Ok(());
        }
        if action == Action::Hold {
            if leg.phase == Phase::Held {
                Self::event(io, key, "held", if leg.manual_hold { "manual" } else { "" });
            } else if self.legs.len() != 1
                || leg.phase != Phase::Active
                || self.playing != Some(key)
                || leg.awaiting_ack.is_some()
                || leg.refreshing.is_some()
                || leg.local_stop
            {
                Self::event(io, key, "failed", "pending");
            } else {
                self.offer(key, Offer::Hold, None, false, io)?;
            }
            return Ok(());
        }
        if !matches!(leg.phase, Phase::Held | Phase::Waiting) || leg.local_stop {
            Self::event(io, key, "failed", "state");
            return Ok(());
        }
        let mut current = self.playing;
        if current
            .and_then(|k| self.leg(k))
            .is_some_and(|l| l.awaiting_ack.is_some() || l.local_stop)
            || leg.awaiting_ack.is_some()
            || leg.refreshing.is_some()
        {
            Self::event(io, key, "failed", "pending");
            return Ok(());
        }
        // act can run twice, once at command arrival and once after PRACK.
        // Never reinterpret Replace as an independent answer or resume.
        if action == Action::Replace
            && current
                .and_then(|k| self.leg(k))
                .is_none_or(|peer| peer.phase != Phase::Active || peer.key == key)
        {
            Self::event(io, key, "failed", "state");
            return Ok(());
        }
        if leg.phase == Phase::Waiting {
            let needs_prack = leg.rseq.is_some() && !leg.prack;
            if self.cancelled(key, io)? {
                return Ok(());
            }
            if needs_prack {
                self.choice = Some((key, action));
                return Ok(());
            }
        }
        if let Some(k) = current.filter(|_| action == Action::Replace) {
            self.leave(k, "local", true, false, io)?;
            current = None;
        }
        if let Some(k) = current {
            if self.leg(k).is_some_and(|leg| leg.refreshing.is_some()) {
                Self::event(io, key, "failed", "session-refresh");
            } else {
                self.offer(k, Offer::Hold, Some(key), false, io)?;
            }
        } else {
            self.connect(key, None, io)?;
        }
        Ok(())
    }

    fn unavailable(&self, key: Key, io: &dyn Control) -> bool {
        io.binding_loss()
            || self
                .leg(key)
                .and_then(|leg| leg.expires)
                .is_some_and(|due| self.now >= due)
    }

    fn connect(&mut self, key: Key, previous: Option<Key>, io: &mut dyn Control) -> Result {
        if self.dial_free(key) {
            return Ok(());
        }
        let Some(leg) = self.leg(key) else {
            return self.recover(io);
        };
        if leg.phase == Phase::Held {
            if !self.offer(key, Offer::Resume, previous, false, io)? && self.change.is_none() {
                Self::event(io, key, "failed", "pending");
            }
            return Ok(());
        }
        if leg.phase != Phase::Waiting || self.playing.is_some() {
            Self::event(io, key, "failed", "state");
            return Ok(());
        }
        if self.cancelled(key, io)? {
            return Ok(());
        }
        if self.unavailable(key, io) {
            return self.reject(key, 480, "unavailable", io);
        }
        self.acquire(Start::Answer(key), io)
    }

    /// The channel is up. The answer may still find a crossed CANCEL.
    fn accept(&mut self, key: Key, io: &mut dyn Control) -> Result {
        if self.cancelled(key, io)? {
            return Ok(());
        }
        if self.unavailable(key, io) {
            return self.reject(key, 480, "unavailable", io);
        }
        let leg = self.leg(key).ok_or(Error::NotFound)?;
        let extra = format!(
            "Contact: {}\r\n{ALLOW}{}",
            self.config.contact,
            leg.timing(false)
        );
        let invite = leg.invite.clone();
        let reply = sip::reply(
            &invite,
            200,
            &extra,
            &leg.local.body,
            Some(&leg.dialog.local_tag),
        );
        if !self.answer(invite, reply.clone(), 200, io)? {
            return self.leave(key, "failed-transport", false, true, io);
        }
        let now = self.now;
        let leg = self.leg_mut(key)?;
        leg.phase = Phase::Answering;
        leg.awaiting_ack = Some(leg.invite_seq);
        leg.repeat = Some(Repeat::new(reply.clone(), now, Kind::Ok));
        leg.expires = None;
        leg.timer(&reply, false, now)
    }

    pub(super) fn refused(&mut self, code: u16, io: &mut dyn Control) -> Result {
        let tx = self.change.take().ok_or(Error::WrongState)?;
        let Some(leg) = self.leg(tx.leg) else {
            return self.recover(io);
        };
        let stopped = leg.local_stop;
        if stopped || matches!(code, 408 | 481) {
            self.interrupted(tx.kind, tx.target, io);
            let cause = if stopped { "local" } else { "failed-dialog" };
            return self.leave(tx.leg, cause, stopped || code == 408, true, io);
        }
        let desired =
            tx.kind == Offer::Resume || tx.target.is_none() || self.alive(tx.target).is_some();
        if code == 491 && !tx.again && desired {
            // The Call-ID owner uses the longer window (RFC 3261 14.1).
            let units = if leg.incoming {
                io.random() % 201
            } else {
                210 + io.random() % 191
            };
            self.retry = Some(Retry {
                leg: tx.leg,
                kind: tx.kind,
                target: tx.target,
                next: self.now.saturating_add(units * 10_000_000),
            });
        } else if tx.kind == Offer::Hold {
            self.unsettled(tx.target.or(Some(tx.leg)), "hold", io);
        } else {
            Self::event(io, tx.leg, "failed", "resume");
            self.restore(tx.target, io)?;
        }
        Ok(())
    }

    pub(super) fn committed(
        &mut self,
        response: &str,
        contact_ok: bool,
        io: &mut dyn Control,
    ) -> Result {
        let tx = self.change.take().ok_or(Error::WrongState)?;
        let key = tx.leg;
        let Some(leg) = self.leg(key) else {
            return self.recover(io);
        };
        if leg.local_stop {
            self.interrupted(tx.kind, tx.target, io);
            return self.leave(key, "local", true, true, io);
        }
        let peer = sip::sdp_body(response)
            .and_then(|body| Audio::parse(body.to_owned()))
            .and_then(|peer| {
                let allowed = match tx.kind {
                    Offer::Hold => matches!(peer.mode, Mode::Receive | Mode::Inactive),
                    // The other side may hold this call by itself. That is
                    // no reason to lose it.
                    Offer::Resume => peer.mode == Mode::Duplex || !self.legacy,
                };
                if !contact_ok
                    || !allowed
                    || !tx.proposal.offered(&peer)
                    || self.legacy && !leg.peer.precedes(&peer)
                {
                    return Err(Error::Protocol);
                }
                Ok(peer)
            })
            .and_then(|peer| {
                let now = self.now;
                self.leg_mut(key)?.timer(response, true, now)?;
                Ok(peer)
            });
        let Ok(peer) = peer else {
            // The remote side may already have committed a hold. Reconcile
            // it with a new offer instead of starting the waiting channel.
            if tx.kind == Offer::Hold {
                self.release(io)?;
                self.leg_mut(key)?.phase = Phase::Held;
                Self::event(io, key, "held", "");
                self.unsettled(tx.target, "answer", io);
                self.offer(key, Offer::Resume, None, false, io)?;
            } else {
                self.leave(key, "failed-answer", true, true, io)?;
            }
            return Ok(());
        };
        let leg = self.leg_mut(key)?;
        leg.local = tx.proposal;
        leg.peer = peer;
        leg.local_answer = false;
        if tx.kind == Offer::Hold {
            self.release(io)?;
            let leg = self.leg_mut(key)?;
            leg.phase = Phase::Held;
            leg.manual_hold = tx.target.is_none();
            Self::event(io, key, "held", if leg.manual_hold { "manual" } else { "" });
            if let Some(k) = self.alive(tx.target) {
                self.connect(k, Some(key), io)?;
            } else {
                self.recover(io)?;
            }
            Ok(())
        } else {
            self.acquire(Start::Resume(key), io)
        }
    }

    fn drop_all(&mut self, io: &mut dyn Control) -> Result {
        self.finished = true;
        self.retry = None;
        self.choice = None;
        self.drop_dial(io);
        for key in self.keys().into_iter().flatten() {
            let Some(leg) = self.leg(key) else { continue };
            if leg.phase == Phase::Waiting {
                self.reject(key, 480, "local", io)?;
            } else if leg.awaiting_ack.is_some() || self.changing(key) {
                self.leg_mut(key)?.local_stop = true;
                if self.playing == Some(key) {
                    self.release(io)?;
                }
            } else {
                self.leave(key, "local", true, false, io)?;
            }
        }
        Ok(())
    }

    pub(super) fn keys(&self) -> [Option<Key>; 3] {
        [
            self.legs.first().map(|l| l.key),
            self.legs.get(1).map(|l| l.key),
            self.legs.get(2).map(|l| l.key),
        ]
    }

    pub(super) fn shutdown(&mut self, cause: &'static str, mut notify: bool, io: &mut dyn Control) {
        self.finished = true;
        self.starting = None;
        self.end_dial(cause, io);
        while let Some(leg) = self.legs.first() {
            let key = leg.key;
            if notify {
                let outcome = if leg.phase == Phase::Waiting {
                    let response =
                        sip::reply(&leg.invite, 480, "", "", Some(&leg.dialog.local_tag));
                    io.answer(&response).sent().map(|_| ())
                } else if leg.awaiting_ack.is_none() {
                    self.bye(key, io)
                } else {
                    Ok(())
                };
                if outcome.is_err() {
                    self.fenced = true;
                    notify = false;
                }
            }
            let reason = if self.playing == Some(key) && self.release(io).is_err() {
                "failed-media"
            } else {
                cause
            };
            self.retire(0, reason, io);
        }
    }
}
