//! One nonblocking read for the existing MM registration owner. Neither
//! initial traffic nor a registration response enters the packet queue.
use super::{
    ims_pump::Live,
    ims_scheduler::{Feed, Scheduler},
    ims_signaling::{Scope, Signaling},
    Backend, Binding, Error, Result, Work,
};
use a22x_ims_channel_native::{
    registration::dispatch::adapters::sip, ExchangeState, Incoming, Interests, Kind, Session,
};
use a22x_ims_runtime as rt;

#[path = "ims_ingress/admission.rs"]
mod admission;
pub(crate) use admission::Granted;

/// Keep the application boundary distinct from local datagram submission
/// and the modem's media receipts. Only fixed classes leave call_trace.
pub(crate) fn trace_dialog(b: Binding, packet: &str, sent: Option<rt::Outcome>) {
    let Some(t) = a22x_ims_access::call_trace(packet) else {
        return;
    };
    shape(b, packet, sent);
    let slot = b.slot as u8 + 1;
    let stage = match sent {
        None => "rx",
        Some(rt::Outcome::Confirmed) => "queued",
        Some(rt::Outcome::Rejected) => "rejected",
        Some(rt::Outcome::Unknown) => "unknown",
    };
    eprintln!(
        "a22x-modemd: ims{slot} sip {stage} {:?} {} {:?} rel={} pre={} des={} mandatory={} local={} remote={} confirm={} audio={} audio_c={} multi={}",
        t.method, t.response, t.via, t.reliable, t.precondition, t.desired, t.mandatory,
        t.local, t.remote, t.confirm, t.audio, t.audio_connection, t.multiple_media
    );
}

/// The terms of a call message in fixed words, on a line of their own. Our
/// requests get theirs where they leave, because a trial term can change them.
fn shape(b: Binding, packet: &str, sent: Option<rt::Outcome>) {
    let stage = match sent {
        None => "rx",
        Some(rt::Outcome::Confirmed) if packet.starts_with("SIP/2.0 ") => "sent",
        Some(_) => return,
    };
    if let Some(shape) = a22x_ims_access::run_shape(packet, sent.is_some()) {
        eprintln!("a22x-modemd: ims{} shape {stage} {shape}", b.slot.number());
    }
}

/// A packet or a connection that ends here leaves one line with its class.
pub(crate) fn dropped(b: Binding, what: &str, why: impl std::fmt::Debug) {
    eprintln!(
        "a22x-modemd: ims{} dropped {what} ({why:?})",
        b.slot.number()
    );
}

struct Pending {
    scope: Scope,
    until_ns: u64,
}

#[derive(Default)]
pub(crate) struct Ingress {
    now_ns: u64,
    pending: Option<Pending>,
    // Feed borrows the text until the caller leaves its current turn.
    text: String,
}

impl Ingress {
    pub(crate) fn pending(&self) -> bool {
        self.pending.is_some()
    }

    fn discard(&mut self, error: Error) -> Error {
        self.pending = None;
        self.text = String::new();
        error
    }

    /// Check the independently supplied authority before touching a channel.
    /// A buffered packet can never outlive its original registration lease.
    fn check(&mut self, current: Option<Scope>, now_ns: u64) -> Result<()> {
        if now_ns < self.now_ns
            || self
                .pending
                .as_ref()
                .is_some_and(|p| Some(p.scope) != current)
        {
            return Err(self.discard(Error::Stale));
        }
        self.now_ns = now_ns;
        if self.pending.as_ref().is_some_and(|p| now_ns >= p.until_ns) {
            return Err(self.discard(Error::Timeout));
        }
        Ok(())
    }

    fn available(
        &mut self,
        signal: &Signaling,
        current: Option<Scope>,
        session: Session,
        now_ns: u64,
    ) -> Result<bool> {
        self.check(current, now_ns)?;
        let scope = signal.scope();
        let (reg, native) = signal.parts();
        if current != Some(scope)
            || Scope::from(native) != scope
            || reg.binding() != scope.binding
            || reg.epoch().is_some_and(|e| e != scope.registration_epoch)
            || (self.pending() && reg.epoch().is_none())
        {
            return Err(self.discard(Error::Stale));
        }
        if signal.uncertain().is_some() || reg.stopped() {
            return Err(self.discard(Error::Aborted));
        }
        if self.pending() {
            reg.view(scope.binding, scope.registration_epoch, session, now_ns)
                .map_err(|error| self.discard(error))?;
            return Ok(false);
        }
        if signal.pending() {
            return Ok(false);
        }
        self.text = String::new();
        Ok(reg.epoch().is_some()
            || matches!(reg.state(), ExchangeState::Watching(ticket)
            if ticket.owner == scope.binding && ticket.kind == Kind::Initial
                && ticket.serial == scope.registration_epoch))
    }

    /// The driver also wakes on pending() or Signaling::pending(). Rebuild
    /// the interest set after every reader, timer or channel change.
    pub(crate) fn interests(
        &mut self,
        signal: &mut Signaling,
        current: Option<Scope>,
        session: Session,
        now_ns: u64,
    ) -> Result<Interests> {
        if !self.available(signal, current, session, now_ns)? {
            return Ok(Interests {
                fds: Vec::new(),
                buffered: false,
            });
        }
        let (reg, native) = signal.parts_mut();
        native.interests(reg, session, now_ns)
    }

    /// Only the scheduler can advance a worker. A stale MM view, an
    /// occupied reader or a pending local completion cannot consume the fd.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn read(
        &mut self,
        signal: &mut Signaling,
        current: Option<Scope>,
        session: Session,
        now_ns: u64,
        scheduler: &mut Scheduler,
        work: &mut Work,
        backend: &mut Backend,
        ports: &mut impl rt::Ports,
        circuit: [Option<Binding>; 2],
    ) -> Result<bool> {
        let available = self.available(signal, current, session, now_ns)?;
        if !available && !self.pending() {
            return Ok(false);
        }
        let scope = signal.scope();
        let b = scope.binding;
        if backend.line(b.slot).owner != b
            || work.ims.binding(b.slot) != Some(b)
            || work.ims.worker_epoch(b) != Some(scope.worker_epoch)
            || work.ims.registration_epoch(b) != Some(scope.registration_epoch)
        {
            return Err(self.discard(Error::Stale));
        }
        if scheduler.fault() || work.ims.uncertain(b.slot).is_some() {
            return Err(self.discard(Error::InProgress));
        }
        if !available || !scheduler.reader_available(work, b) {
            return Ok(false);
        }
        let (reg, native) = signal.parts_mut();
        let (ticket, source, packet) = if reg.epoch().is_none() {
            let Some(initial) = native.read_initial(reg, now_ns)? else {
                return Ok(false);
            };
            if !session.contains(initial.source.peer) {
                return Err(Error::Stale);
            }
            // An unconfirmed path has no application reader. Only REGISTER
            // replies can reach the registrar, which still checks the exact
            // transaction and the in-turn feedback from the worker.
            let text = initial.packet.as_ref();
            if sip::status(text) == 0
                || sip::header(text, "CSeq").split_ascii_whitespace().nth(1) != Some("REGISTER")
            {
                return Ok(true);
            }
            (initial.ticket, initial.source, initial.packet)
        } else {
            let result = native.read(reg, session, now_ns);
            for (note, why) in native.take_notes() {
                use a22x_ims_channel_native::inbound::Note as Stream;
                match (note, why) {
                    // Each packet has its own lines already.
                    (Stream::Received(_) | Stream::Reply(_), _) => {}
                    (note, Some(why)) => dropped(b, "stream", (note, why)),
                    (note, None) => {
                        eprintln!("a22x-modemd: ims{} server stream {note:?}", b.slot.number());
                    }
                }
            }
            match result.inspect_err(|e| dropped(b, "packet", e))? {
                None => return Ok(false),
                Some(Incoming::Registration {
                    ticket,
                    source,
                    packet,
                }) => (ticket, source, packet),
                Some(Incoming::Application(packet)) => {
                    let until_ns = reg
                        .profile(b, scope.registration_epoch, session, now_ns)?
                        .until_ns;
                    trace_dialog(b, &packet.message, None);
                    self.text = packet.message;
                    self.pending = Some(Pending { scope, until_ns });
                    return Ok(true);
                }
            }
        };
        work.ims_response_reserved(
            backend,
            reg,
            ticket,
            now_ns,
            source,
            packet.as_ref(),
            &mut scheduler.owner(ports, circuit),
            &mut Live,
        )?;
        Ok(true)
    }

    /// Consume the permit before exposing its borrow. A refusal by the
    /// scheduler cannot make the same application packet available again.
    pub(crate) fn input(
        &mut self,
        current: Option<Scope>,
        now_ns: u64,
    ) -> Result<Option<Feed<'_>>> {
        if !self.pending() {
            self.text = String::new();
            return Ok(None);
        }
        self.check(current, now_ns)?;
        let permit = self.pending.take().ok_or(Error::Protocol)?;
        Ok(Some(Feed::Packet {
            binding: permit.scope.binding,
            epoch: permit.scope.registration_epoch,
            text: &self.text,
        }))
    }
}

#[cfg(test)]
#[path = "ims_ingress/admission_tests.rs"]
mod admission_tests;

#[cfg(test)]
#[path = "../tests/ims_ingress/mod.rs"]
mod tests;

#[cfg(test)]
pub(crate) use tests::{config as fixture_config, register as fixture_response};
