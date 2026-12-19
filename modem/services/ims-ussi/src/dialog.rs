use crate::{
    sip::{self, one, tag, Origin, Peer, Request},
    wire::{self, Envelope, Event, Mode, Reason},
    xml::{self, Body},
    Error, Transport,
};
use a22x_ims_core::{
    headers_with_compact, matches_response, status, transaction_key, MAX_BODY, MAX_HEADER,
};
use std::collections::{HashSet, VecDeque};

const KEEP_MS: u64 = 32_000; // 64 * T1
const USER_MS: u64 = 120_000;
const INVALID_INFO_MS: u64 = 5_000;
const MAX_RETIRED: usize = 8;
const MAX_FORKS: usize = 8;
const MAX_REPLIES: usize = 16;

struct Confirmed {
    tag: String,
    to: String,
    uri: String,
    routes: Vec<String>,
    ack: String,
}

impl Confirmed {
    fn peer(&self) -> Peer<'_> {
        Peer {
            to: &self.to,
            uri: &self.uri,
            routes: &self.routes,
        }
    }
}

struct Dialog {
    token: u64,
    origin: Origin,
    invite: String,
    confirmed: Option<Confirmed>,
    info: Option<String>,
    seq: u32,
    remote_seq: Option<u32>,
    deadline_ms: u64,
    provisional: bool,
    cancelled: bool,
    closed: bool,
    wait_user: bool,
    invalid_info: bool,
    responses: VecDeque<String>,
    forks: Vec<(String, String)>,
}

impl Dialog {
    /// Building an INVITE or INFO can cross a deadline or the loss of
    /// this registration. Recheck both before the sole write.
    fn can_write(io: &impl Transport, deadline_ms: u64) -> bool {
        io.now_ms().is_none_or(|now| now < deadline_ms) && io.usable()
    }

    fn new(
        token: u64,
        dial: &str,
        deadline_ms: u64,
        io: &mut impl Transport,
    ) -> Result<(Self, String), Error> {
        let (origin, request) = Origin::invite(dial, io)?;
        let dialog = Self {
            token,
            origin,
            invite: sip::transaction(&request),
            confirmed: None,
            info: None,
            seq: 1,
            remote_seq: None,
            deadline_ms,
            provisional: false,
            cancelled: false,
            closed: false,
            wait_user: false,
            invalid_info: false,
            responses: VecDeque::new(),
            forks: Vec::new(),
        };
        Ok((dialog, request))
    }

    fn finish(&mut self, result: Result<String, Reason>, io: &mut impl Transport) {
        if self.closed {
            return;
        }
        self.closed = true;
        let token = self.token;
        io.event(match result {
            Ok(text) => Event::Result { token, text },
            Err(reason) => Event::Error { token, reason },
        });
    }

    fn cancel(&mut self, io: &mut impl Transport) -> Result<(), Error> {
        self.cancelled = true;
        let packet = self.origin.request(io, Request::Cancel, 1)?;
        io.send(&packet)
    }

    fn abort(&mut self, reason: Reason, io: &mut impl Transport) {
        if self.closed {
            return;
        }
        self.finish(Err(reason), io);
        // Delivery may already be uncertain. Cleanup is best effort, and no
        // subsequent transition will send the user's operation a second time.
        if !io.usable() {
            return;
        }
        if let Some(dialog) = &self.confirmed {
            if let Some(next) = self.seq.checked_add(1) {
                self.seq = next;
                if let Ok(bye) = self.origin.request(io, Request::Bye(dialog.peer()), next) {
                    let _ = io.send(&bye);
                }
            }
        } else if self.provisional && !self.cancelled {
            let _ = self.cancel(io);
        }
    }

    fn reply_info(
        &mut self,
        result: Result<&str, u8>,
        deadline_ms: u64,
        io: &mut impl Transport,
    ) -> Result<(), Error> {
        let dialog = self.confirmed.as_ref().ok_or(Error::InvalidState)?;
        if self.closed || !self.wait_user {
            return Err(Error::InvalidState);
        }
        self.wait_user = false;
        self.deadline_ms = deadline_ms;
        self.seq = self.seq.checked_add(1).ok_or(Error::InvalidState)?;
        let body = match result {
            Ok(text) => xml::text(text)?,
            Err(code) => xml::error(code)?,
        };
        let request = self
            .origin
            .request(io, Request::Info(dialog.peer(), &body), self.seq)?;
        if !Self::can_write(io, deadline_ms) {
            return Err(Error::Unavailable);
        }
        self.info = Some(sip::transaction(&request));
        io.send(&request)
    }

    fn successful(
        &mut self,
        message: &str,
        to: &str,
        remote_tag: &str,
        io: &mut impl Transport,
    ) -> Result<(), Error> {
        if let Some(dialog) = &self.confirmed {
            if dialog.tag == remote_tag {
                return io.send(&dialog.ack);
            }
        }
        if let Some((_, ack)) = self.forks.iter().find(|(t, _)| t == remote_tag) {
            return io.send(ack);
        }
        let routes = sip::routes(message)?;
        let contact = sip::contact(message);
        let uri = contact.unwrap_or(&self.origin.target);
        let peer = Peer {
            to,
            uri,
            routes: &routes,
        };
        let ack = self.origin.request(io, Request::Ack(peer), 1)?;
        if self.closed || self.confirmed.is_some() {
            // A late 2xx or an unused fork still needs an ACK. Keep the
            // original ACK and issue a single BYE for each tracked fork.
            io.send(&ack)?;
            if self.forks.len() < MAX_FORKS {
                self.forks.push((remote_tag.to_owned(), ack));
                let bye = self.origin.request(io, Request::Bye(peer), 2)?;
                io.send(&bye)?;
            }
            return Ok(());
        }
        let dialog = self.confirmed.insert(Confirmed {
            tag: remote_tag.to_owned(),
            to: to.to_owned(),
            uri: uri.to_owned(),
            routes,
            ack,
        });
        io.send(&dialog.ack)?;
        if contact.is_none() || !sip::accepted(message)? {
            self.abort(Reason::Protocol, io);
        }
        Ok(())
    }

    fn response(
        &mut self,
        message: &str,
        status: u16,
        io: &mut impl Transport,
    ) -> Result<(), Error> {
        let cseq = one(message, "CSeq", false)?;
        if let Some(info) = self.info.as_ref().filter(|info| sip::cseq(info) == cseq) {
            if matches_response(info, message)
                && tag(one(message, "To", false)?)
                    == self.confirmed.as_ref().map(|peer| peer.tag.as_str())
                && tag(one(message, "From", false)?) == Some(self.origin.local_tag.as_str())
            {
                self.info = None;
                if status >= 300 {
                    self.abort(Reason::Failed, io);
                }
            }
            return Ok(());
        }
        if cseq != "1 INVITE"
            || tag(one(message, "From", false)?) != Some(self.origin.local_tag.as_str())
        {
            return Ok(());
        }
        if status < 200 {
            if sip::branch(message) == Some(self.origin.branch.as_str()) {
                self.provisional = true;
                if self.closed
                    && self.confirmed.is_none()
                    && !self.cancelled
                    && self.forks.is_empty()
                {
                    self.cancel(io)?;
                }
            }
            return Ok(());
        }
        if !matches_response(&self.invite, message) {
            return Ok(());
        }
        let to = one(message, "To", false)?;
        if status >= 300 {
            let packet = self.origin.request(io, Request::NegativeAck(to), 1)?;
            io.send(&packet)?;
            if self.confirmed.is_none() {
                self.cancelled = true;
                self.finish(
                    Err(if status == 404 {
                        Reason::Unsupported
                    } else {
                        Reason::Failed
                    }),
                    io,
                );
            }
            return Ok(());
        }
        let remote_tag = tag(to).ok_or(Error::InvalidSip)?;
        self.successful(message, to, remote_tag, io)
    }

    fn respond(&mut self, message: &str, code: u16, io: &mut impl Transport) -> Result<(), Error> {
        let reply = sip::reply(message, code)?;
        io.answer(&reply)?;
        if self.responses.len() == MAX_REPLIES {
            self.responses.pop_front();
        }
        self.responses.push_back(reply);
        Ok(())
    }

    fn final_result(&self, message: &str) -> Result<String, Reason> {
        let (kind, body) = sip::content(message).map_err(|_| Reason::Protocol)?;
        if self.invalid_info || (!body.is_empty() && !kind.eq_ignore_ascii_case(sip::CONTENT)) {
            return Err(Reason::Protocol);
        }
        if body.is_empty() {
            return Ok(String::new());
        }
        match xml::read(body) {
            Ok(Body::Text(text)) => Ok(text),
            Ok(Body::Error(code)) => Err(Reason::Network(code)),
            Err(_) => Err(Reason::Protocol),
        }
    }

    fn incoming(&mut self, message: &str, now: u64, io: &mut impl Transport) -> Result<(), Error> {
        let method = message.split(' ').next().unwrap_or_default();
        if method == "ACK" {
            return Ok(());
        }
        let reject = |io: &mut _, code| Transport::answer(io, &sip::reply(message, code)?);
        if self.confirmed.is_none()
            || tag(one(message, "From", false)?)
                != self.confirmed.as_ref().map(|peer| peer.tag.as_str())
            || tag(one(message, "To", false)?) != Some(self.origin.local_tag.as_str())
        {
            return reject(io, 481);
        }
        let Some(seq) = sip::sequence(one(message, "CSeq", false)?, method) else {
            return reject(io, 400);
        };
        let key = transaction_key(message);
        if let Some(cached) = self
            .responses
            .iter()
            .rev()
            .find(|response| transaction_key(response) == key)
        {
            return io.answer(cached);
        }
        if self.closed {
            return reject(io, 481);
        }
        if self.remote_seq.is_some_and(|last| seq <= last) {
            return reject(io, 500);
        }
        self.remote_seq = Some(seq);

        if method == "BYE" {
            self.respond(message, 200, io)?;
            // The peer has already ended this dialog. Even malformed XML must
            // finish locally without another BYE.
            self.finish(self.final_result(message), io);
            return Ok(());
        }
        if method != "INFO" {
            return self.respond(message, 405, io);
        }
        if !one(message, "Info-Package", true)?.eq_ignore_ascii_case(sip::PACKAGE) {
            return self.respond(message, 469, io);
        }
        let (kind, body) = sip::content(message)?;
        let disposition = sip::before_parameters(one(message, "Content-Disposition", true)?);
        if !kind.eq_ignore_ascii_case(sip::CONTENT)
            || !(disposition.is_empty() || disposition.eq_ignore_ascii_case("info-package"))
        {
            return self.respond(message, 415, io);
        }
        if self.wait_user || self.invalid_info {
            return self.respond(message, 491, io);
        }
        self.respond(message, 200, io)?;
        match xml::read(body) {
            Ok(Body::Error(code)) => self.abort(Reason::Network(code), io),
            Ok(Body::Text(text)) if text.is_empty() => self.abort(Reason::Protocol, io),
            Ok(Body::Text(text)) => {
                self.wait_user = true;
                self.deadline_ms = now.saturating_add(USER_MS);
                io.event(Event::Need {
                    token: self.token,
                    text,
                });
            }
            Err(_) => {
                self.invalid_info = true;
                self.wait_user = true;
                self.reply_info(Err(1), now.saturating_add(INVALID_INFO_MS), io)?;
            }
        }
        Ok(())
    }

    fn receive(&mut self, message: &str, now: u64, io: &mut impl Transport) -> Result<(), Error> {
        let (head, body) = message.split_once("\r\n\r\n").unwrap_or((message, ""));
        if head.len() > MAX_HEADER
            || body.len() > MAX_BODY
            || one(message, "Call-ID", false)? != self.origin.cid
        {
            return Err(Error::InvalidSip);
        }
        match status(message) {
            0 => self.incoming(message, now, io),
            code => self.response(message, code, io),
        }
    }
}

/// One active exchange and a bounded UDP transaction window for one IMS owner.
/// Use distinct instances per SIM. The worker must call reset on owner change.
#[derive(Default)]
pub struct Dialogs {
    cookie: Option<u64>,
    active: Option<Dialog>,
    retired: VecDeque<(u64, Dialog)>,
}

impl Dialogs {
    /// A new registration starts with no cookie, active dialog or retired
    /// transactions. Detached voice calls remain with the voice owner.
    pub fn new() -> Self {
        Self::default()
    }

    /// Resolve a row of the worker's ussi_by_plmn policy and issue a fresh
    /// cookie. Unknown or ambiguous rows suppress the readiness announcement.
    /// Always invalidate the old registration before requesting entropy.
    pub fn register_home(
        &mut self,
        home: Option<&str>,
        table: &[(&str, &str)],
        io: &mut impl Transport,
    ) -> Result<(), Error> {
        self.reset(false, io);
        let Some(home) = home.filter(|s| !s.is_empty()) else {
            return Ok(());
        };
        let mut rows = table.iter().filter(|(key, _)| *key == home);
        let Some(mode) = rows.next().and_then(|(_, value)| Mode::parse(value)) else {
            return Ok(());
        };
        if rows.next().is_some() {
            return Ok(());
        }
        let mut bytes = [0; 8];
        io.random(&mut bytes)?;
        self.advertise(u64::from_be_bytes(bytes), mode, io);
        Ok(())
    }

    /// The caller resolves the home operator's policy and generates the new
    /// cookie. No home match means no USSI advertisement on this registration.
    pub fn registered(&mut self, cookie: u64, mode: Option<Mode>, io: &mut impl Transport) {
        self.reset(false, io);
        if let Some(mode) = mode {
            self.advertise(cookie, mode, io);
        }
    }

    fn advertise(&mut self, cookie: u64, mode: Mode, io: &mut impl Transport) {
        self.cookie = Some(cookie);
        io.event(Event::Ready { cookie, mode });
    }

    /// Withdraw while the old transport is still usable. For registration
    /// loss, discard all old transactions without sending on a replacement.
    pub fn reset(&mut self, withdraw: bool, io: &mut impl Transport) {
        if let Some(mut dialog) = self.active.take() {
            if withdraw {
                dialog.abort(Reason::Lost, io);
            } else {
                dialog.finish(Err(Reason::Lost), io);
            }
        }
        self.retired.clear();
        self.cookie = None;
    }

    pub fn deadline_ms(&self) -> Option<u64> {
        self.active.as_ref().map(|d| d.deadline_ms)
    }

    pub fn timeout_ms(&self, now: u64, limit: u64) -> u64 {
        self.deadline_ms()
            .map_or(limit, |deadline| limit.min(deadline.saturating_sub(now)))
    }

    fn retire_closed(&mut self, now: u64) {
        if let Some(dialog) = self.active.take_if(|d| d.closed) {
            if self.retired.len() == MAX_RETIRED {
                self.retired.pop_front();
            }
            self.retired
                .push_back((now.saturating_add(KEEP_MS), dialog));
        }
    }

    pub fn expire(&mut self, now_ms: u64, io: &mut impl Transport) {
        self.retired.retain(|(until, _)| now_ms < *until);
        if let Some(dialog) = self.active.as_mut().filter(|d| now_ms >= d.deadline_ms) {
            dialog.abort(Reason::Expired, io);
            self.retire_closed(now_ms);
        }
    }

    /// Process one drained batch, after reserving precedence for all queued
    /// cancellations and any active or queued voice call or quit command.
    /// Pass usable=false on binding loss. Commands may include the ussi prefix.
    pub fn control(
        &mut self,
        now_ms: u64,
        usable: bool,
        in_call_or_queued_call: bool,
        commands: &[String],
        io: &mut impl Transport,
    ) {
        self.expire(now_ms, io);
        if commands.is_empty() {
            return;
        }
        let Some(cookie) = self.cookie else {
            wire::offline(commands, |event| io.event(event));
            return;
        };
        let envelopes = || commands.iter().filter_map(|line| Envelope::parse(line));
        let cancelled: HashSet<u64> = envelopes()
            .filter(|cmd| cmd.cancels(cookie))
            .map(|cmd| cmd.token)
            .collect();
        for cmd in envelopes() {
            let token = cmd.token;
            let current = self.active.as_mut().filter(|d| d.token == token);
            if cmd.cookie != Some(cookie) {
                io.event(Event::Error {
                    token,
                    reason: Reason::Lost,
                });
            } else if cancelled.contains(&token) {
                if let Some(current) = current {
                    current.abort(Reason::Cancelled, io);
                } else if cmd.action != "cancel" {
                    io.event(Event::Error {
                        token,
                        reason: Reason::Cancelled,
                    });
                }
            } else if self
                .handle(cmd, now_ms, usable, in_call_or_queued_call, io)
                .is_err()
            {
                if let Some(current) = self.active.as_mut().filter(|d| d.token == token) {
                    current.abort(Reason::Failed, io);
                } else {
                    io.event(Event::Error {
                        token,
                        reason: Reason::Failed,
                    });
                }
            }
            self.retire_closed(now_ms);
        }
    }

    fn handle(
        &mut self,
        cmd: Envelope<'_>,
        now: u64,
        usable: bool,
        voice: bool,
        io: &mut impl Transport,
    ) -> Result<(), Error> {
        if !usable {
            return Err(Error::Unavailable);
        }
        let token = cmd.token;
        let (deadline, text) = cmd.data(now).ok_or(Error::InvalidCommand)?;
        let current = self.active.as_mut().filter(|d| d.token == token);
        if cmd.action == "start" {
            if current.is_some() || self.retired.iter().any(|(_, d)| d.token == token) {
                return Ok(());
            }
            if voice || self.active.is_some() {
                io.event(Event::Error {
                    token,
                    reason: Reason::Busy,
                });
                return Ok(());
            }
            let (dialog, invite) = Dialog::new(token, &text, deadline, io)?;
            // A faulty entropy source must never alias the identity of a
            // transaction still eligible for late packets.
            if self
                .retired
                .iter()
                .any(|(_, d)| d.origin.cid == dialog.origin.cid)
                || !Dialog::can_write(io, deadline)
            {
                return Err(Error::Unavailable);
            }
            self.active = Some(dialog);
            io.send(&invite)?;
        } else if let Some(current) = current.filter(|d| d.wait_user) {
            current.reply_info(Ok(&text), deadline, io)?;
        } else {
            io.event(Event::Error {
                token,
                reason: Reason::Failed,
            });
        }
        Ok(())
    }

    /// True if this packet belongs to an active or recently closed USSI
    /// dialog. Unrelated packets stay with the worker's existing single reader.
    pub fn receive(&mut self, now_ms: u64, message: &str, io: &mut impl Transport) -> bool {
        self.expire(now_ms, io);
        if self.active.is_none() && self.retired.is_empty() {
            return false;
        }
        let Some(cid) = headers_with_compact(message, "Call-ID").next() else {
            return false;
        };
        self.receive_from(now_ms, message, cid, true, io)
    }

    pub(crate) fn receive_from(
        &mut self,
        now_ms: u64,
        message: &str,
        cid: &str,
        same_owner: bool,
        io: &mut impl Transport,
    ) -> bool {
        let dialog = self
            .active
            .as_mut()
            .filter(|d| d.origin.cid == cid)
            .or_else(|| {
                self.retired
                    .iter_mut()
                    .find(|(_, d)| d.origin.cid == cid)
                    .map(|(_, d)| d)
            });
        let Some(dialog) = dialog else { return false };
        if !same_owner {
            return true;
        }
        if dialog.receive(message, now_ms, io).is_err() {
            dialog.abort(Reason::Protocol, io);
        }
        self.retire_closed(now_ms);
        true
    }
}
