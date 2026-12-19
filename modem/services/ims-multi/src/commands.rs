use super::{
    audio::{Audio, Mode},
    leg::Method,
    sip,
    timers::{Change, Kind, Offer, Repeat, Retry},
    Action, Control, Error, Key, Phase, Result, State, ALLOW,
};

impl State {
    pub(super) fn release(&mut self, io: &mut dyn Control) -> Result {
        if self.playing.take().is_some() && !io.release() {
            self.fenced = true;
            return Err(Error::Rejected);
        }
        Ok(())
    }

    fn acquire(&mut self, key: Key, io: &mut dyn Control) -> Result<bool> {
        if self.playing.is_some() || self.fenced {
            return Err(Error::Rejected);
        }
        self.playing = Some(key);
        if io.acquire(self.leg(key).ok_or(Error::NotFound)?.media()) {
            Ok(true)
        } else {
            self.release(io)?;
            Ok(false)
        }
    }

    fn bye(&mut self, key: Key, io: &mut dyn Control) -> Result {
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

    fn interrupted(&self, kind: Offer, target: Option<Key>, io: &mut dyn Control) {
        if let Some(target) = self.alive(target).filter(|_| kind == Offer::Hold) {
            Self::event(io, target, "failed", "interrupted");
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
        self.retire(index, cause, io);
        if recover {
            self.recover(io)?;
        }
        Ok(())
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
        if self.choice.is_some_and(|(k, _)| k == key) {
            self.choice = None;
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
    }

    pub(super) fn recover(&mut self, io: &mut dyn Control) -> Result {
        if self.playing.is_some() || self.change.is_some() || self.retry.is_some() || self.finished
        {
            return Ok(());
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
            Self::event(io, owner, "failed", "offer");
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
        if !self.acquire(key, io)? {
            return self.reject(key, 480, "failed-media", io);
        }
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
        if leg.local_stop || matches!(code, 408 | 481) {
            self.interrupted(tx.kind, tx.target, io);
            let cause = if leg.local_stop {
                "local"
            } else {
                "failed-dialog"
            };
            return self.leave(tx.leg, cause, leg.local_stop || code == 408, true, io);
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
            if let Some(k) = self.alive(tx.target.or(Some(tx.leg))) {
                Self::event(io, k, "failed", "hold");
            }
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
                    Offer::Resume => peer.mode == Mode::Duplex,
                };
                if !contact_ok
                    || !allowed
                    || !tx.proposal.offered(&peer)
                    || !leg.peer.precedes(&peer)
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
                if let Some(k) = self.alive(tx.target) {
                    Self::event(io, k, "failed", "answer");
                }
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
        } else if self.acquire(key, io)? {
            let leg = self.leg_mut(key)?;
            leg.phase = Phase::Active;
            leg.manual_hold = false;
            Self::event(io, key, "active", "");
        } else {
            self.leave(key, "failed-media", true, true, io)?;
        }
        Ok(())
    }

    fn drop_all(&mut self, io: &mut dyn Control) -> Result {
        self.finished = true;
        self.retry = None;
        self.choice = None;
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

    pub(super) fn keys(&self) -> [Option<Key>; 2] {
        [
            self.legs.first().map(|l| l.key),
            self.legs.get(1).map(|l| l.key),
        ]
    }

    pub(super) fn shutdown(&mut self, cause: &'static str, mut notify: bool, io: &mut dyn Control) {
        self.finished = true;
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
