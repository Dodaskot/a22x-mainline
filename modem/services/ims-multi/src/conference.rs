//! Several calls of one line as one conversation (3GPP TS 24.147 5.3.1.3).
//!
//! The network mixes the speech. This side puts its conversation on hold,
//! calls the conference server through the same reservation as a second call,
//! and asks the server inside that dialog to take over each call (RFC 3515,
//! RFC 3891). A call becomes a member only by the word of the server. Until
//! then it stays what it was, and a refused join returns to the conversation.
//!
//! A line has two places. A member keeps the one of its call, so a conference
//! has two members next to the user and there is no third call beside it.
//!
//! The dialog with the server has the position 3. What the owner reads about
//! that key holds for every member.
use super::{
    leg::Method, sip, timers::Kind, timers::Repeat, Action, Control, Error, Key, LIFETIME,
};
use super::{Leg, Phase, Result, State};
use std::fmt::Write;

struct Member {
    key: Key,
    uri: String,
}

struct Refer {
    key: Key,
    uri: String,
    seq: u32,
    /// Take the member out instead.
    leave: bool,
    timer: Option<Repeat>,
    until: u64,
    accepted: bool,
    /// The dialog of the call ended while the server took it over.
    gone: bool,
}

pub(crate) struct Conference {
    focus: Key,
    /// The conversation to return to if nobody could be joined.
    back: Option<Key>,
    queue: Vec<Key>,
    members: Vec<Member>,
    refer: Option<Refer>,
}

/// The address of the other side for Refer-To. A tel: number can not carry
/// the dialog, so it becomes a sip: address of the server's own domain.
fn address(peer: &str, server: &str) -> Option<String> {
    let uri = match peer.split_once('<') {
        Some((_, rest)) => rest.split_once('>')?.0,
        None => peer.split(';').next()?,
    };
    let plain = |v: &str| {
        !v.is_empty() && v.len() <= 256 && !v.contains(['?', '<', '>', '"', ' ', '\t', ','])
    };
    if let Some(number) = uri.strip_prefix("tel:") {
        let number = number.split(';').next()?;
        let host = server.rsplit_once('@').map_or(server, |(_, host)| host);
        let host = host.split([';', '>']).next()?;
        let host = host.strip_prefix("sip:").unwrap_or(host);
        let host = host.strip_prefix("conf-factory.").unwrap_or(host);
        return (plain(number) && plain(host)).then(|| format!("sip:{number}@{host};user=phone"));
    }
    (plain(uri) && (uri.starts_with("sip:") || uri.starts_with("sips:"))).then(|| uri.to_owned())
}

fn escaped(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 16);
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

impl State {
    fn settled(&self, leg: &Leg) -> bool {
        leg.awaiting_ack.is_none()
            && leg.refreshing.is_none()
            && !leg.pending_resume
            && !leg.local_stop
            && match leg.phase {
                Phase::Active => self.playing == Some(leg.key),
                Phase::Held => self.playing != Some(leg.key),
                _ => false,
            }
    }

    /// True while the server is being called or asked. No call of the line
    /// changes meanwhile.
    pub(super) fn conferring(&self) -> bool {
        self.conference
            .as_ref()
            .is_some_and(|c| c.refer.is_some() || self.calling(c.focus))
    }

    /// A request inside the dialog with the server.
    pub(super) fn of_conference(&self, message: &str) -> bool {
        self.conference.as_ref().is_some_and(|c| {
            self.leg(c.focus)
                .is_some_and(|leg| leg.dialog.matches(message, false) == Ok(true))
        })
    }

    /// The members as they are named in the lines for the owner.
    pub fn member_names(&self) -> impl Iterator<Item = String> + '_ {
        let members = self.conference.iter().flat_map(|c| c.members.iter());
        members.map(|m| m.key.to_string())
    }

    /// The members of the conference, for the owner's own limits.
    pub fn members(&self) -> usize {
        self.conference.as_ref().map_or(0, |c| c.members.len())
    }

    /// Join the two calls of this line. A refusal is "multi refused CAUSE" and changes nothing.
    pub fn join(
        &mut self,
        binding: super::Binding,
        now_ns: u64,
        server: &str,
        io: &mut dyn Control,
    ) -> Result {
        let server = server.to_owned();
        self.input(binding, now_ns, io, move |state, io| {
            state.reserve_join(server, io)
        })
    }

    fn reserve_join(&mut self, server: String, io: &mut dyn Control) -> Result {
        let ready = self.legs.len() == 2
            && self.legs.iter().all(|leg| self.settled(leg))
            && self.playing.is_some();
        let refusal = if self.finished || !sip::field(&server) || io.binding_loss() {
            Some("unavailable")
        } else if self.change.is_some()
            || self.retry.is_some()
            || self.choice.is_some()
            || self.dialing.is_some()
            || self.conferring()
        {
            Some("pending")
        } else if !ready || self.conference.is_some() {
            Some("state")
        } else {
            None
        };
        if let Some(cause) = refusal {
            io.line(&format!("multi refused {cause}"));
            return Ok(());
        }
        self.server = server;
        self.back = None;
        let serial = self.serial.checked_add(1).ok_or(Error::TooMany)?;
        let focus = Key {
            position: 3,
            serial,
        };
        let current = self.playing.ok_or(Error::WrongState)?;
        // The conversation comes first, as the user hears it end last.
        let mut queue = vec![current];
        queue.extend(self.legs.iter().map(|l| l.key).filter(|k| *k != current));
        self.conference = Some(Conference {
            focus,
            back: Some(current),
            queue,
            members: Vec::new(),
            refer: None,
        });
        self.serial = serial;
        self.reserve(focus, Some(current), io)
    }

    /// The call to the server is up and has the audio.
    pub(super) fn conference_ready(&mut self, key: Key, io: &mut dyn Control) -> Result {
        if self.conference.as_ref().is_some_and(|c| c.focus == key) {
            self.next_member(io)?;
        }
        Ok(())
    }

    /// The reservation ended without a call. The former conversation is the
    /// one that [State::recover] returns to.
    pub(super) fn conference_refused(&mut self, key: Key) {
        if let Some(c) = self.conference.take_if(|c| c.focus == key) {
            self.back = c.back;
        }
    }

    fn next_member(&mut self, io: &mut dyn Control) -> Result {
        loop {
            let Some(c) = &mut self.conference else {
                return Ok(());
            };
            if c.refer.is_some() {
                return Ok(());
            }
            let focus = c.focus;
            if c.queue.is_empty() {
                if c.members.is_empty() {
                    return self.leave(focus, "local", true, true, io);
                }
                return Ok(());
            }
            let key = c.queue.remove(0);
            let Some(leg) = self.leg(key).filter(|leg| !leg.bye_sent) else {
                continue;
            };
            let Some(uri) = address(leg.dialog.peer(), &self.server) else {
                Self::event(io, key, "failed", "address");
                if self.members() == 0 {
                    return self.abandon(io);
                }
                continue;
            };
            let replaces = escaped(&leg.dialog.replaces());
            let target = format!("<{uri}?Replaces={replaces}>");
            return self.refer(key, uri, &target, false, io);
        }
    }

    fn refer(
        &mut self,
        key: Key,
        uri: String,
        target: &str,
        leave: bool,
        io: &mut dyn Control,
    ) -> Result {
        let focus = self.conference.as_ref().ok_or(Error::WrongState)?.focus;
        let config = &self.config;
        let leg = self
            .legs
            .iter_mut()
            .find(|leg| leg.key == focus)
            .ok_or(Error::NotFound)?;
        let packet = leg.request(config, io, Method::Refer(target))?;
        let seq = sip::seq(&packet, "REFER")?;
        let sent = io.send(&packet).sent()?;
        let now = self.now;
        if let Some(c) = &mut self.conference {
            c.refer = Some(Refer {
                key,
                uri,
                seq,
                leave,
                timer: Some(Repeat::new(packet, now, Kind::Bye)),
                until: now.saturating_add(LIFETIME),
                accepted: false,
                gone: false,
            });
        }
        if sent {
            Ok(())
        } else {
            self.unjoined(io)
        }
    }

    /// The server has said that it is done.
    fn joined(&mut self, io: &mut dyn Control) -> Result {
        let Some(c) = &mut self.conference else {
            return Ok(());
        };
        let Some(refer) = c.refer.take() else {
            return Ok(());
        };
        let key = refer.key;
        if refer.leave {
            c.members.retain(|m| m.key != key);
            Self::event(io, key, "ended", "local");
            return self.next_member(io);
        }
        c.members.push(Member {
            key,
            uri: refer.uri,
        });
        Self::event(io, key, "joined", "");
        // The server replaced this dialog. Its own BYE may still come.
        if self.leg(key).is_some() {
            self.bye(key, io)?;
            if self.playing == Some(key) {
                self.release(io)?;
            }
            self.legs.retain(|leg| leg.key != key);
        }
        self.next_member(io)
    }

    /// The server refused, or never said how it ended.
    fn unjoined(&mut self, io: &mut dyn Control) -> Result {
        let Some(c) = &mut self.conference else {
            return Ok(());
        };
        let Some(refer) = c.refer.take() else {
            return Ok(());
        };
        if refer.leave {
            Self::event(io, refer.key, "failed", "drop");
            return Ok(());
        }
        if refer.gone {
            Self::event(io, refer.key, "ended", "remote");
        } else {
            Self::event(io, refer.key, "failed", "join");
        }
        if c.members.is_empty() {
            return self.abandon(io);
        }
        self.next_member(io)
    }

    /// Nobody joined. The call to the server is of no use without members.
    fn abandon(&mut self, io: &mut dyn Control) -> Result {
        let Some(c) = &mut self.conference else {
            return Ok(());
        };
        c.queue.clear();
        self.back = c.back;
        let focus = c.focus;
        self.leave(focus, "failed-join", true, true, io)
    }

    pub(super) fn refer_answered(
        &mut self,
        message: &str,
        status: u16,
        io: &mut dyn Control,
    ) -> Result<bool> {
        let now = self.now;
        let Some(c) = &mut self.conference else {
            return Ok(false);
        };
        let focus = c.focus;
        let Some(refer) = c.refer.as_mut().filter(|r| {
            r.timer
                .as_ref()
                .is_some_and(|tx| sip::matches_response(&tx.packet, message))
        }) else {
            return Ok(false);
        };
        if status < 200 {
            return Ok(true);
        }
        refer.timer = None;
        refer.until = now.saturating_add(LIFETIME);
        if !(200..300).contains(&status) {
            self.unjoined(io)?;
            if matches!(status, 408 | 481) && self.leg(focus).is_some() {
                self.leave(focus, "failed-dialog", status == 408, true, io)?;
            }
            return Ok(true);
        }
        refer.accepted = true;
        // A server which took the member out, or which already replaced the
        // dialog, needs no further word.
        if refer.leave || refer.gone {
            self.joined(io)?;
        }
        Ok(true)
    }

    /// A NOTIFY inside the dialog with the server, already answered with 200.
    pub(super) fn notified(&mut self, message: &str, io: &mut dyn Control) -> Result {
        let event = sip::header(message, "Event");
        let mut parts = event.split(';').map(str::trim);
        if !parts
            .next()
            .is_some_and(|name| name.eq_ignore_ascii_case("refer"))
        {
            return Ok(());
        }
        let about = parts.find_map(|p| p.strip_prefix("id=")?.parse::<u32>().ok());
        let Some(refer) = self.conference.as_ref().and_then(|c| c.refer.as_ref()) else {
            return Ok(());
        };
        if about.is_some_and(|id| id != refer.seq) {
            return Ok(());
        }
        match sip::status(sip::body(message)) {
            Some(200..=299) => self.joined(io),
            Some(300..) => self.unjoined(io),
            _ => Ok(()),
        }
    }

    /// The other side ended the dialog that the server is taking over. True
    /// if this is no end of the call.
    pub(super) fn replaced(&mut self, key: Key, io: &mut dyn Control) -> Result<bool> {
        let Some(refer) = self
            .conference
            .as_mut()
            .and_then(|c| c.refer.as_mut())
            .filter(|r| r.key == key && !r.leave && !r.gone)
        else {
            return Ok(false);
        };
        refer.gone = true;
        let accepted = refer.accepted;
        if self.playing == Some(key) {
            self.release(io)?;
        }
        self.legs.retain(|leg| leg.key != key);
        if accepted {
            self.joined(io)?;
        }
        Ok(true)
    }

    /// What the user asks of a member. True if `key` is one.
    pub(super) fn act_member(
        &mut self,
        key: Key,
        action: Action,
        io: &mut dyn Control,
    ) -> Result<bool> {
        let Some(c) = &self.conference else {
            return Ok(false);
        };
        let focus = c.focus;
        let Some(member) = c.members.iter().find(|m| m.key == key) else {
            // A call on its way into the conference can not leave midway.
            let moving = c.refer.as_ref().is_some_and(|r| r.key == key) || c.queue.contains(&key);
            if moving && self.conferring() {
                Self::event(io, key, "failed", "pending");
                return Ok(true);
            }
            return Ok(false);
        };
        if action != Action::Drop {
            self.act(focus, action, io)?;
            return Ok(true);
        }
        if c.refer.is_some() {
            Self::event(io, key, "failed", "pending");
            return Ok(true);
        }
        if c.members.len() == 1 {
            self.act(focus, Action::Drop, io)?;
            return Ok(true);
        }
        let uri = member.uri.clone();
        let target = format!("<{uri};method=BYE>");
        self.refer(key, uri, &target, true, io)?;
        Ok(true)
    }

    /// The dialog with the server is over, and with it every member.
    pub(super) fn conference_ended(&mut self, key: Key, cause: &str, io: &mut dyn Control) {
        let Some(c) = self.conference.take_if(|c| c.focus == key) else {
            return;
        };
        for member in &c.members {
            Self::event(io, member.key, "ended", cause);
        }
        if let Some(refer) = c.refer.filter(|r| r.gone) {
            Self::event(io, refer.key, "ended", cause);
        }
    }

    pub(super) fn refer_deadline(&self) -> Option<u64> {
        let refer = self.conference.as_ref()?.refer.as_ref()?;
        Some(refer.timer.as_ref().map_or(refer.until, Repeat::deadline))
    }

    pub(super) fn advance_refer(&mut self, io: &mut dyn Control) -> Result {
        let now = self.now;
        let Some(refer) = self.conference.as_mut().and_then(|c| c.refer.as_mut()) else {
            return Ok(());
        };
        let over = match &mut refer.timer {
            Some(tx) if now < tx.end() => {
                tx.resend(now, io)?;
                false
            }
            Some(_) => true,
            None => now >= refer.until,
        };
        if over {
            self.unjoined(io)?;
        }
        Ok(())
    }
}
