use super::{
    audio::Audio, leg::Method, Control, Error, Key, Packet, Phase, Result, State, LIFETIME, SECOND,
    T1,
};
use std::collections::VecDeque;

pub(crate) struct Cache<T> {
    entries: VecDeque<(u64, T)>,
}

impl<T> Cache<T> {
    pub fn new() -> Self {
        Self {
            entries: VecDeque::new(),
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    fn expires(&self) -> Option<u64> {
        self.entries.iter().map(|(expiry, _)| *expiry).min()
    }

    fn expire(&mut self, now: u64) {
        self.entries.retain(|(end, _)| now < *end);
    }

    pub fn insert(&mut self, now: u64, item: T, same: impl Fn(&T, &T) -> bool) {
        let until = now.saturating_add(LIFETIME);
        if let Some(old) = self.entries.iter_mut().find(|(_, old)| same(old, &item)) {
            *old = (until, item);
            return;
        }
        if self.entries.len() == 48 {
            self.entries.pop_front();
        }
        self.entries.push_back((until, item));
    }

    pub fn get(&self, now: u64, f: impl Fn(&T) -> bool) -> Option<&T> {
        self.entries
            .iter()
            .find(|(until, item)| now < *until && f(item))
            .map(|(_, item)| item)
    }

    pub fn take(&mut self, now: u64, f: impl Fn(&T) -> bool) -> Option<T> {
        let index = self
            .entries
            .iter()
            .position(|(until, item)| now < *until && f(item))?;
        self.entries.remove(index).map(|(_, item)| item)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Ring,
    Ok,
    Refresh,
    /// An in-dialog OPTIONS. Only 481 ends the call; silence does not.
    Probe,
    Bye,
    Invite,
}

pub(crate) struct Repeat {
    pub packet: Packet,
    kind: Kind,
    end: u64,
    next: u64,
    gap: u64,
}

impl Repeat {
    pub fn new(packet: Packet, now: u64, kind: Kind) -> Self {
        let end = now.saturating_add(LIFETIME);
        // A stream delivers a request once. Only its deadline remains.
        let reliable = !matches!(kind, Kind::Ring | Kind::Ok)
            && super::sip::header(&packet, "Via").starts_with("SIP/2.0/TCP ");
        Self {
            packet,
            kind,
            end,
            next: if reliable {
                end
            } else {
                now.saturating_add(T1)
            },
            gap: T1,
        }
    }

    pub(super) fn end(&self) -> u64 {
        self.end
    }

    pub(super) fn deadline(&self) -> u64 {
        self.end.min(self.next)
    }

    fn reschedule(&mut self, now: u64) {
        self.gap = self.gap.saturating_mul(2);
        if self.kind != Kind::Invite {
            self.gap = self.gap.min(4 * SECOND);
        }
        self.next = now.saturating_add(self.gap);
    }

    pub(super) fn resend(&mut self, now: u64, io: &mut dyn Control) -> Result {
        if now >= self.next {
            io.send(&self.packet).sent()?;
            self.reschedule(now);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum Offer {
    Hold,
    Resume,
}

pub(crate) struct Change {
    pub leg: Key,
    pub target: Option<Key>,
    pub kind: Offer,
    pub timer: Repeat,
    pub again: bool,
    pub provisional: bool,
    pub proposal: Audio,
}

pub(crate) struct Retry {
    pub leg: Key,
    pub target: Option<Key>,
    pub kind: Offer,
    pub next: u64,
}

impl State {
    /// Earliest useful wakeup. A provisional INVITE response stops Timer A
    /// but keeps the transaction deadline. Cache lifetime is also checked
    /// at lookup, so a replay cannot revive a transaction between ticks.
    pub fn deadline_ns(&self) -> Option<u64> {
        if !self.running {
            return None;
        }
        let mut due = self.retry.as_ref().map(|r| r.next);
        let mut add = |when| due = Some(due.map_or(when, |old| old.min(when)));
        for expiry in [
            self.replies.expires(),
            self.acks.expires(),
            self.ended.expires(),
        ]
        .into_iter()
        .flatten()
        {
            add(expiry);
        }
        if let Some(tx) = &self.change {
            add(if tx.provisional {
                tx.timer.end
            } else {
                tx.timer.deadline()
            });
        }
        for tx in &self.byes {
            add(tx.deadline());
        }
        if let Some(due) = self.refer_deadline() {
            add(due);
        }
        for leg in &self.legs {
            if let Some(expiry) = leg.expires {
                add(expiry);
            }
            if let Some(tx) = &leg.repeat {
                add(tx.deadline());
            }
            if let Some(tx) = &leg.refreshing {
                add(tx.deadline());
            }
            if let Some(tx) = &leg.probing {
                add(tx.deadline());
            } else if let Some(due) = leg.probe.filter(|_| self.probed(leg)) {
                add(due);
            }
            if leg.awaiting_ack.is_none()
                && leg.refreshing.is_none()
                && !leg.local_stop
                && !self.changing(leg.key)
            {
                if leg.pending_resume
                    && self.change.is_none()
                    && self.retry.is_none()
                    && self.playing.is_none()
                    && self.legs.len() == 1
                    && !self.finished
                {
                    add(self.now);
                }
                if let Some(renewal) = leg.refresh {
                    add(renewal);
                }
            }
        }
        due
    }

    /// RFC 5057: a 481 to a request inside the dialog ends it. When the other
    /// side refreshes the session (refresher=uas) or there is no session timer,
    /// a network that drops the dialog without a BYE (Telekom/O2, 19.12.2026:
    /// 481 "sipstack Error" to our late BYE) would leave the call up for ever.
    fn probed(&self, leg: &super::Leg) -> bool {
        // Another transaction in the dialog already gets its 481, if any.
        !leg.local_stop
            && leg.refresh.is_none()
            && leg.refreshing.is_none()
            && leg.awaiting_ack.is_none()
            && !self.changing(leg.key)
            && matches!(leg.phase, Phase::Active | Phase::Held)
    }

    fn check_leg(&mut self, key: Key, now: u64, io: &mut dyn Control) -> Result {
        let Some(leg) = self.leg(key) else {
            return Ok(());
        };
        let rejected = io.dialog_rejected(&leg.identity);
        if leg.phase == Phase::Waiting && (rejected || io.binding_loss()) {
            return self.reject(key, 480, "failed-registration", io);
        }
        if rejected {
            if leg.awaiting_ack.is_none() {
                return self.leave(key, "failed-registration", true, true, io);
            }
            self.leg_mut(key)?.local_stop = true;
            if self.playing == Some(key) {
                // In the same transition as drop, release speech while still
                // accepting a late ACK. No BYE before the ACK or its timeout.
                self.release(io)?;
            }
        }
        let leg = self.leg_mut(key)?;
        if leg.expires.is_some_and(|due| now >= due) {
            return if leg.phase == Phase::Waiting {
                self.reject(key, 480, "unanswered", io)
            } else {
                self.leave(key, "failed-expired", true, true, io)
            };
        }
        if let Some(tx) = &mut leg.repeat {
            if now >= tx.end {
                return if tx.kind == Kind::Ring {
                    self.reject(key, 504, "failed-no-prack", io)
                } else {
                    self.leave(key, "failed-no-ack", true, true, io)
                };
            }
            if now >= tx.next {
                let sent = io.replay(&tx.packet).sent()?;
                if !sent && tx.kind == Kind::Ring {
                    return self.leave(key, "failed-transport", false, true, io);
                }
                // A failed 200 replay can cross a valid ACK on another
                // association. Retain the ACK deadline in that case.
                tx.reschedule(now);
            }
        }
        if leg.pending_resume && leg.awaiting_ack.is_none() && leg.refreshing.is_none() {
            self.recover(io)?;
        }
        if !self.changing(key) {
            let leg = self
                .legs
                .iter_mut()
                .find(|l| l.key == key)
                .ok_or(Error::NotFound)?;
            if !leg.local_stop
                && leg.refresh.is_some_and(|due| now >= due)
                && leg.awaiting_ack.is_none()
                && leg.refreshing.is_none()
                && matches!(leg.phase, Phase::Active | Phase::Held)
            {
                let packet = leg.request(&self.config, io, Method::Update)?;
                io.send(&packet).sent()?;
                leg.refreshing = Some(Repeat::new(packet, now, Kind::Refresh));
                leg.refresh = None;
            }
        }
        let eligible = self.leg(key).is_some_and(|leg| self.probed(leg));
        let config = &self.config;
        let leg = self
            .legs
            .iter_mut()
            .find(|l| l.key == key)
            .ok_or(Error::NotFound)?;
        let interval = self.probe_ns;
        if interval == 0 {
            leg.probe = None;
        } else if eligible && leg.probing.is_none() {
            match leg.probe {
                None => leg.probe = Some(now.saturating_add(interval)),
                Some(due) if now >= due => {
                    let packet = leg.request(config, io, Method::Options)?;
                    io.send(&packet).sent()?;
                    leg.probing = Some(Repeat::new(packet, now, Kind::Probe));
                    leg.probe = None;
                }
                Some(_) => {}
            }
        }
        Ok(())
    }

    pub(super) fn advance(&mut self, io: &mut dyn Control) -> Result {
        let now = self.now;
        self.replies.expire(now);
        self.acks.expire(now);
        self.ended.expire(now);
        for key in self.keys().into_iter().flatten() {
            self.check_leg(key, now, io)?;
        }
        self.byes.retain(|tx| now < tx.end);
        for tx in &mut self.byes {
            tx.resend(now, io)?;
        }
        self.advance_refer(io)?;
        let interval = self.probe_ns;
        for key in self.keys().into_iter().flatten() {
            let leg = self.leg_mut(key)?;
            if let Some(tx) = leg.probing.as_mut() {
                if now >= tx.end {
                    // An unanswered probe proves nothing: probe again later.
                    leg.probing = None;
                    leg.probe = (interval > 0).then(|| now.saturating_add(interval));
                } else {
                    tx.resend(now, io)?;
                }
            }
            if let Some(tx) = self.leg_mut(key)?.refreshing.as_mut() {
                if now >= tx.end {
                    self.leave(key, "failed-dialog", true, true, io)?;
                } else {
                    tx.resend(now, io)?;
                }
            }
        }
        if let Some(tx) = &mut self.change {
            if now >= tx.timer.end {
                self.refused(408, io)?;
            } else if !tx.provisional {
                tx.timer.resend(now, io)?;
            }
        }
        if self.retry.as_ref().is_some_and(|r| now >= r.next) {
            let retry = self.retry.take().ok_or(Error::WrongState)?;
            if self.leg(retry.leg).is_some_and(|leg| !leg.local_stop)
                && (retry.kind == Offer::Resume
                    || retry.target.is_none()
                    || self.alive(retry.target).is_some())
                && !self.offer(retry.leg, retry.kind, retry.target, true, io)?
            {
                let key = self.alive(retry.target).unwrap_or(retry.leg);
                self.unsettled(Some(key), "pending", io);
            }
        }
        Ok(())
    }
}
