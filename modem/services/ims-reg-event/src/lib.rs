//! Nonblocking SIP registration-event subscription. The owner supplies a
//! protected transport and monotonic timestamps in nanoseconds. One instance
//! belongs to one slot and generation for its entire life.
//!
//! Never log messages, URIs or transaction identifiers. Observations contain
//! only protocol status, binding classifications and structural profiles.
#![forbid(unsafe_code)]

mod service;
mod wire;
pub use service::{Handled, RegistrationEvents};

use a22x_ims_core::{matches_response, status};
pub use a22x_telephony::{subscription::Binding, Error};
pub use ims_reginfo::{BindingDetail, BindingEvent};
use ims_reginfo::{RegInfo, Verdict};
use std::collections::VecDeque;
use std::sync::Arc;
use wire::{header, num, param, random_hex, token, uri, Reply};

pub const DEFAULT_LIFE: u32 = 600_000;
const SECOND: u64 = 1_000_000_000;
const TIMER_F: u64 = 32 * SECOND;
const NEVER: u64 = u64::MAX;
const CACHE_SIZE: usize = 64;

fn after(now: u64, seconds: u32) -> u64 {
    now.saturating_add(u64::from(seconds) * SECOND)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Direction {
    Unknown,
    Active,
    Lost,
}

impl Direction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Active => "active",
            Self::Lost => "lost",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Observation<'a> {
    Started,
    Final(u16),
    FirstNotify(Direction),
    Detail(BindingDetail),
    Profile(&'a str),
}

pub struct Endpoint<'a> {
    /// Local IPv6 address without brackets.
    pub me: &'a str,
    pub ps: u16,
    /// Service routes established at registration, used for the initial request.
    pub routes: &'a [String],
    /// Value of Security-Verify, empty if not negotiated.
    pub server: &'a str,
}

/// No socket, timer, thread or randomness source is opened by this library.
/// Supply a cryptographically secure entropy source. An unknown send outcome
/// must return Timeout, Aborted or Stale, which disarms retries. Rejected
/// is also terminal. Protocol indicates a known local I/O error (OSError
/// on the original port). Other errors stop the service timer.
pub trait Transport {
    fn binding(&self) -> Binding;
    fn endpoint(&self) -> Endpoint<'_>;
    fn entropy(&mut self, dest: &mut [u8]) -> Result<(), Error>;
    fn send(&mut self, packet: &str) -> Result<(), Error>;
    fn answer(&mut self, packet: &str) -> Result<(), Error>;
    fn observe(&mut self, _event: Observation<'_>) {}
}

#[derive(Default, Clone)]
struct Identity {
    call_id: String,
    local_tag: String,
    remote_tag: String,
}

struct Accepted {
    id: Arc<Identity>,
    seq: u32,
    branch: Box<str>,
    until: u64,
}

struct Dialog {
    id: Arc<Identity>,
    remote: String,
    routes: Vec<String>,
    pending: String,
    next_action: u64,
    stop_at: u64,
    expires_at: u64,
    notify_due: u64,
    interval: u64,
    last_seq: Option<u32>,
    seq: u32,
    notify_life: bool,
    lease_cap: u64,
    previous_end: u64,
    refresh_at: u64,
    resync_at: u64,
    direction: Direction,
    media_reported: bool,
    last_profile: Option<Box<str>>,
}

impl Dialog {
    fn new(next_action: u64) -> Self {
        Self {
            id: Arc::default(),
            remote: String::new(),
            routes: Vec::new(),
            pending: String::new(),
            next_action,
            stop_at: NEVER,
            expires_at: NEVER,
            notify_due: NEVER,
            interval: SECOND / 2,
            last_seq: None,
            seq: 0,
            notify_life: false,
            lease_cap: NEVER,
            previous_end: NEVER,
            refresh_at: NEVER,
            resync_at: NEVER,
            direction: Direction::Unknown,
            media_reported: false,
            last_profile: None,
        }
    }

    fn timeout(&self) -> u64 {
        self.stop_at.min(self.expires_at).min(self.notify_due)
    }

    fn established(&self) -> bool {
        !self.id.remote_tag.is_empty()
    }
}

struct Notification<'a> {
    remote: &'a str,
    seq: u32,
    branch: &'a str,
    state: &'a str,
    subscription: &'a str,
    contact: Option<&'a str>,
    first_routes: Option<Vec<String>>,
    body: &'a str,
}

pub struct Subscription {
    owner: Binding,
    last_time: u64,
    aor: String,
    address: String,
    desired: u32,
    failures: u8,
    cached: VecDeque<Accepted>,
    // These outlive any one dialog. A new dialog can describe the same loss.
    loss_event: Option<BindingEvent>,
    loss_reported: bool,
    not_before: u64,
    report: RegInfo,
    dialog: Dialog,
}

impl Subscription {
    /// Invalid registration identities fail setup without arming a timer.
    pub fn new(
        binding: Binding,
        aor: &str,
        contact: &str,
        desired: Option<u32>,
    ) -> Result<Self, Error> {
        if binding.generation == 0 {
            return Err(Error::Stale);
        }
        let aor = uri(aor).ok_or(Error::InvalidArgs)?;
        let address = uri(contact).ok_or(Error::InvalidArgs)?;
        let report = RegInfo::new(aor, address).map_err(|_| Error::InvalidArgs)?;
        Ok(Self {
            owner: binding,
            last_time: 0,
            aor: aor.to_owned(),
            address: address.to_owned(),
            desired: desired
                .filter(|n| (60..=604_800).contains(n))
                .unwrap_or(DEFAULT_LIFE),
            failures: 0,
            cached: VecDeque::new(),
            loss_event: None,
            loss_reported: false,
            not_before: 0,
            report,
            dialog: Dialog::new(0),
        })
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        let deadline = self.dialog.next_action.min(self.dialog.timeout());
        (deadline != NEVER).then_some(deadline)
    }

    pub fn direction(&self) -> Direction {
        self.dialog.direction
    }

    pub fn matches_aor(&self, aor: &str) -> bool {
        self.report.matches_aor(aor)
    }

    /// Consume after handle() has answered. Only an explicit network removal
    /// produces a loss. Check the current registration AOR before acting on it.
    pub fn take_loss_event(&mut self) -> Option<BindingEvent> {
        self.loss_event.take()
    }

    fn check(
        &mut self,
        binding: Binding,
        now: u64,
        transport: &impl Transport,
    ) -> Result<(), Error> {
        if self.owner != binding || transport.binding() != binding || now < self.last_time {
            return Err(Error::Stale);
        }
        if now == NEVER {
            return Err(Error::InvalidArgs);
        }
        self.last_time = now;
        // Entries are inserted in monotonic order. Retire dialog identifiers
        // as soon as the retransmission window has elapsed.
        while self.cached.front().is_some_and(|entry| entry.until <= now) {
            self.cached.pop_front();
        }
        Ok(())
    }

    fn reset(&mut self, at: u64) {
        self.dialog = Dialog::new(at);
        self.report.reset();
    }

    fn retry(&mut self, now: u64, minimum: u32) {
        self.failures = (self.failures + 1).min(5);
        self.not_before = self.not_before.max(after(now, minimum));
        self.reset(self.not_before.max(after(now, 30 << (self.failures - 1))));
    }

    fn request(&mut self, expires: u32, transport: &mut impl Transport) -> Result<String, Error> {
        let d = &mut self.dialog;
        if d.id.call_id.is_empty() {
            let id = Arc::make_mut(&mut d.id);
            id.call_id = random_hex::<16>(transport)? + "@a22x";
            id.local_tag = random_hex::<8>(transport)?;
        }
        d.seq = d
            .seq
            .checked_add(1)
            .filter(|n| *n <= i32::MAX as u32)
            .ok_or(Error::TooMany)?;
        let branch = random_hex::<12>(transport)?;
        wire::Request {
            endpoint: transport.endpoint(),
            aor: &self.aor,
            address: &self.address,
            routes: &d.routes,
            remote: &d.remote,
            local_tag: &d.id.local_tag,
            remote_tag: &d.id.remote_tag,
            call_id: &d.id.call_id,
            seq: d.seq,
            branch: &branch,
            expires,
        }
        .render()
    }

    /// Perform at most one scheduled action. UDP retransmissions send exactly
    /// the original bytes until Timer F, expiry, or a matched final response.
    pub fn tick(
        &mut self,
        binding: Binding,
        now_ns: u64,
        transport: &mut impl Transport,
    ) -> Result<(), Error> {
        self.check(binding, now_ns, transport)?;
        self.tick_checked(now_ns, transport)
    }

    fn tick_checked(&mut self, now_ns: u64, transport: &mut impl Transport) -> Result<(), Error> {
        if self.deadline_ns().is_none_or(|t| now_ns < t) {
            return Ok(());
        }
        if now_ns >= self.dialog.timeout() {
            self.retry(now_ns, 0);
            return Ok(());
        }
        let started = self.dialog.pending.is_empty();
        if started {
            let request = match self.request(self.desired, transport) {
                Ok(request) => request,
                Err(Error::InvalidArgs) => {
                    // Invalid local route or endpoint. No transmission occurred.
                    self.retry(now_ns, 0);
                    return Ok(());
                }
                Err(err) => return self.send_failed(now_ns, err),
            };
            let d = &mut self.dialog;
            d.previous_end = d.expires_at;
            d.pending = request;
            d.lease_cap = after(now_ns, self.desired);
            d.notify_life = false;
            d.resync_at = NEVER;
            d.interval = SECOND / 2;
            d.stop_at = now_ns.saturating_add(TIMER_F);
            d.notify_due = d.stop_at;
        }
        let d = &mut self.dialog;
        if let Err(err) = transport.send(&d.pending) {
            return self.send_failed(now_ns, err);
        }
        d.next_action = now_ns.saturating_add(d.interval);
        d.interval = (d.interval * 2).min(4 * SECOND);
        if started {
            transport.observe(Observation::Started);
        }
        Ok(())
    }

    fn send_failed(&mut self, now: u64, err: Error) -> Result<(), Error> {
        if err != Error::Protocol {
            self.reset(NEVER);
            Err(err)
        } else {
            self.retry(now, 0);
            Ok(())
        }
    }

    fn lifetime(&mut self, now: u64, life: u32) {
        let d = &mut self.dialog;
        d.expires_at = d.lease_cap.min(after(now, life.min(self.desired)));
        d.lease_cap = d.expires_at;
        let life = d.expires_at.saturating_sub(now);
        let delay = (SECOND / 2)
            .max(life.div_ceil(2))
            .max(life.saturating_sub(600 * SECOND));
        d.refresh_at = now.saturating_add(delay);
        if d.pending.is_empty() {
            d.next_action = self.not_before.max(d.refresh_at);
        }
    }

    fn final_response(&mut self, msg: &str, now: u64, code: u16, transport: &mut impl Transport) {
        let d = &mut self.dialog;
        if d.pending.is_empty() || !matches_response(&d.pending, msg) {
            return;
        }
        d.pending = String::new();
        d.stop_at = NEVER;
        d.next_action = NEVER;
        transport.observe(Observation::Final(code));
        if code < 300 {
            // An early NOTIFY can already have established a shorter lease on
            // another fork. A final response must never extend its lifetime.
            let fork = d.established() && param(header(msg, "To"), "tag") != d.id.remote_tag;
            if let Some(life) = num(header(msg, "Expires"))
                .filter(|life| !fork && (!d.notify_life || after(now, *life) < d.lease_cap))
            {
                self.lifetime(now, life);
            } else if d.notify_life {
                d.next_action = self.not_before.max(d.refresh_at);
            } else if d.notify_due == NEVER {
                self.retry(now, 0);
            }
            self.dialog.next_action = self.dialog.next_action.min(self.dialog.resync_at);
            return;
        }
        let retry = header(msg, "Retry-After")
            .split(';')
            .next()
            .and_then(num)
            .unwrap_or(0);
        let minimum = num(header(msg, "Min-Expires")).unwrap_or(0);
        if d.established()
            && now < d.previous_end
            && !matches!(code, 404 | 405 | 410 | 416 | 480..=485 | 489 | 501 | 604)
        {
            d.notify_due = NEVER;
            d.expires_at = d.previous_end;
            d.lease_cap = d.previous_end;
            if code == 423 {
                self.desired = self.desired.max(minimum);
            }
            self.not_before = after(now, if retry == 0 { 30 } else { retry });
            d.next_action = self.not_before;
        } else {
            match code {
                403 | 405 | 489 | 501 => self.reset(NEVER),
                423 if minimum > self.desired => {
                    self.desired = minimum;
                    self.reset(after(now, 1));
                }
                423 => self.retry(now, 0),
                _ => self.retry(now, retry),
            }
        }
    }

    /// Offer a packet received on this binding's authenticated protected flow.
    /// Returns false for unrelated traffic. Retransmitted NOTIFYs are answered
    /// again but their XML and state transitions are never applied twice.
    pub fn handle(
        &mut self,
        binding: Binding,
        now_ns: u64,
        message: &str,
        transport: &mut impl Transport,
    ) -> Result<bool, Error> {
        self.check(binding, now_ns, transport)?;
        self.handle_checked(now_ns, message, transport)
    }

    fn handle_checked(
        &mut self,
        now_ns: u64,
        message: &str,
        transport: &mut impl Transport,
    ) -> Result<bool, Error> {
        let code = status(message);
        if code != 0 {
            let id = &self.dialog.id;
            if id.call_id.is_empty()
                || header(message, "Call-ID") != id.call_id
                || !header(message, "CSeq").ends_with(" SUBSCRIBE")
            {
                return Ok(false);
            }
            if code >= 200 {
                self.final_response(message, now_ns, code, transport);
            }
            return Ok(true);
        }
        if !message.starts_with("NOTIFY ")
            || !token(header(message, "Event")).eq_ignore_ascii_case("reg")
        {
            return Ok(false);
        }
        // An answer echoes several received headers. Never relay an isolated
        // carriage return or NUL into the next transport's header block.
        wire::check_headers(message)?;
        let mut checked = self.validate(message);
        let reply = checked.as_ref().err().copied().unwrap_or(Reply::Ok);
        // The notifier's dialog and CSeq are established before answering.
        // An exception at the port must not commit XML, loss or reply cache.
        let first = if let Ok(Some(note)) = &mut checked {
            self.establish(note)
        } else {
            false
        };
        wire::answer(message, reply, &self.address, transport)?;
        match checked {
            Ok(Some(note)) => self.accept(note, first, now_ns, transport),
            Err(Reply::BadMedia) if !self.dialog.established() && !self.dialog.media_reported => {
                self.dialog.media_reported = true;
                transport.observe(Observation::Detail(BindingDetail::ContentType));
            }
            _ => {}
        }
        Ok(true)
    }

    // Ok(None) denotes a duplicate of an accepted transaction. The cache
    // remains live across dialog resets and close to drain retransmissions.
    fn validate<'a>(&self, msg: &'a str) -> Result<Option<Notification<'a>>, Reply> {
        let call_id = header(msg, "Call-ID");
        let local = param(header(msg, "To"), "tag");
        let remote = param(header(msg, "From"), "tag");
        let seq = wire::notify_seq(msg);
        let branch = param(header(msg, "Via"), "branch");
        if self.cached.iter().any(|entry| {
            seq == Some(entry.seq)
                && branch == entry.branch.as_ref()
                && call_id == entry.id.call_id
                && local == entry.id.local_tag
                && remote == entry.id.remote_tag
        }) {
            return Ok(None);
        }
        let d = &self.dialog;
        if d.id.call_id.is_empty()
            || call_id != d.id.call_id
            || local != d.id.local_tag
            || remote.is_empty()
            || (d.established() && remote != d.id.remote_tag)
            || !param(header(msg, "Event"), "id").is_empty()
        {
            return Err(Reply::WrongDialog);
        }
        let seq = seq.ok_or(Reply::BadRequest)?;
        if d.last_seq.is_some_and(|last| seq <= last) {
            return Err(Reply::OutOfOrder);
        }
        let subscription = header(msg, "Subscription-State");
        let state = token(subscription);
        let contact = uri(header(msg, "Contact"));
        if !state.eq_ignore_ascii_case("terminated")
            && (contact.is_none()
                || !(state.eq_ignore_ascii_case("active") || state.eq_ignore_ascii_case("pending")))
        {
            return Err(Reply::BadRequest);
        }
        let body = wire::body(msg)?;
        let first_routes = if d.established() {
            None
        } else {
            Some(wire::record_routes(msg).ok_or(Reply::BadRequest)?)
        };
        Ok(Some(Notification {
            remote,
            seq,
            branch,
            state,
            subscription,
            contact,
            first_routes,
            body,
        }))
    }

    fn establish(&mut self, note: &mut Notification<'_>) -> bool {
        let d = &mut self.dialog;
        let first = note.first_routes.is_some();
        if let Some(routes) = note.first_routes.take() {
            d.routes = routes;
            Arc::make_mut(&mut d.id).remote_tag = note.remote.to_owned();
        }
        d.last_seq = Some(note.seq);
        if let Some(contact) = note.contact {
            contact.clone_into(&mut d.remote);
        }
        first
    }

    fn accept(
        &mut self,
        note: Notification<'_>,
        first: bool,
        now: u64,
        transport: &mut impl Transport,
    ) {
        let d = &mut self.dialog;
        if self.cached.len() == CACHE_SIZE {
            self.cached.pop_front();
        }
        self.cached.push_back(Accepted {
            id: Arc::clone(&d.id),
            seq: note.seq,
            branch: note.branch.into(),
            until: now.saturating_add(TIMER_F),
        });
        d.notify_due = NEVER;
        self.failures = 0;

        let verdict = self.binding_update(first, note.state, note.body, transport);
        if note.state.eq_ignore_ascii_case("terminated") {
            let reason = param(note.subscription, "reason");
            if ["rejected", "noresource", "invariant"]
                .iter()
                .any(|s| reason.eq_ignore_ascii_case(s))
            {
                self.reset(NEVER);
            } else if reason.eq_ignore_ascii_case("deactivated")
                || reason.eq_ignore_ascii_case("timeout")
            {
                self.reset(after(now, 1));
            } else {
                self.retry(
                    now,
                    num(param(note.subscription, "retry-after")).unwrap_or(0),
                );
            }
            if verdict == Verdict::Lost {
                self.dialog.direction = Direction::Lost;
            }
        } else {
            if let Some(life) = num(param(note.subscription, "expires")) {
                self.dialog.notify_life = true;
                self.lifetime(now, life);
            }
            let d = &mut self.dialog;
            if d.pending.is_empty() && d.expires_at == NEVER {
                self.retry(now, 0);
            } else if verdict == Verdict::Resync {
                d.resync_at = after(now, 5);
                if d.pending.is_empty() {
                    d.next_action = d.next_action.min(d.resync_at);
                }
            }
        }
    }

    fn binding_update(
        &mut self,
        first: bool,
        state: &str,
        body: &str,
        transport: &mut impl Transport,
    ) -> Verdict {
        let verdict = if body.is_empty() {
            Verdict::Unchanged
        } else {
            self.report.apply(body)
        };
        if !body.is_empty() && !state.eq_ignore_ascii_case("pending") {
            match self.report.binding_event() {
                Some(BindingEvent::Active) => self.loss_reported = false,
                Some(event) if !self.loss_reported => {
                    self.loss_event = Some(event);
                    self.loss_reported = true;
                }
                _ => {}
            }
        }
        let d = &mut self.dialog;
        d.direction = match verdict {
            Verdict::Active => Direction::Active,
            Verdict::Lost => Direction::Lost,
            Verdict::Unknown | Verdict::Resync => Direction::Unknown,
            Verdict::Unchanged => d.direction,
        };
        if first {
            transport.observe(Observation::FirstNotify(d.direction));
            if d.direction == Direction::Unknown {
                let detail = if body.is_empty() {
                    Some(BindingDetail::Empty)
                } else {
                    self.report.detail()
                };
                if let Some(detail) = detail {
                    transport.observe(Observation::Detail(detail));
                }
            }
        }
        if d.direction != Direction::Unknown {
            d.last_profile = None;
        } else if !body.is_empty() {
            if let Some(profile) = self
                .report
                .profile()
                .filter(|s| Some(*s) != d.last_profile.as_deref())
            {
                d.last_profile = Some(profile.into());
                transport.observe(Observation::Profile(profile));
            }
        }
        verdict
    }

    /// Best-effort withdrawal once on the current flow. No subsequent timers.
    /// Drop the entire instance on slot/generation replacement.
    pub fn close(&mut self, binding: Binding, transport: &mut impl Transport) -> Result<(), Error> {
        self.check(binding, self.last_time, transport)?;
        if self.dialog.established() {
            if let Ok(request) = self.request(0, transport) {
                let _ = transport.send(&request);
            }
        }
        self.reset(NEVER);
        Ok(())
    }
}
