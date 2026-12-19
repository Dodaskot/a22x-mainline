//! Transfer an already admitted descriptor to the existing MM reader.
//! The lane owner supplies the live scope independently of the transfer.
use super::{Error, Ingress, Kind, Result, Scope, Session, Signaling};
use a22x_ims_channel_native::inbound::{self, Event};

/// One move-only handoff. The deadline bounds this transfer only. Reader
/// lifetime and retirement belong to the registration and its native path.
pub(crate) struct Granted<'a> {
    pub(crate) scope: inbound::Scope,
    pub(crate) session: Session,
    pub(crate) until_ns: u64,
    pub(crate) event: Event<'a>,
}

impl Granted<'_> {
    fn check(&self, current: Option<Scope>, session: Session, now_ns: u64) -> Result<()> {
        let expected = Scope {
            binding: self.scope.key.binding,
            worker_epoch: self.scope.worker_epoch,
            registration_epoch: self.scope.registration_epoch,
        };
        if current != Some(expected) || session != self.session {
            return Err(Error::Stale);
        }
        if now_ns >= self.until_ns {
            return Err(Error::Timeout);
        }
        // Only the shared reader may yield bytes to the MM packet queue.
        match self.event {
            Event::Attach { .. } | Event::Input { .. } | Event::Connected { .. } => Ok(()),
            Event::Receive { .. } => Err(Error::Rejected),
        }
    }
}

impl Ingress {
    /// Consume the transfer even on refusal. A displaced owner's event
    /// cannot advance the current reader's clock or discard a queued dialog.
    /// The caller refreshes interests before the next scheduler wait.
    pub(crate) fn admit(
        &mut self,
        signal: &mut Signaling,
        current: Option<Scope>,
        session: Session,
        now_ns: u64,
        grant: Granted<'_>,
    ) -> Result<()> {
        grant.check(current, session, now_ns)?;
        if Some(signal.scope()) != current || now_ns < self.now_ns {
            return Err(Error::Stale);
        }
        if self.pending() || signal.pending() {
            return Err(Error::InProgress);
        }
        // available() also admits the initial REGISTER reader, which may
        // never acquire a dialog channel. Withdrawal admits no new reader.
        if !self.available(signal, current, session, now_ns)? {
            return Err(Error::WrongState);
        }
        let (reg, native) = signal.parts_mut();
        if reg.epoch().is_none() || reg.ticket().is_some_and(|t| t.kind == Kind::Withdraw) {
            return Err(Error::WrongState);
        }
        // Native owns validation of the journal key, active path, peer,
        // stream epoch and descriptor. It is the only holder after success.
        native.inbound(reg, session, now_ns, grant.scope, grant.event)
    }
}
