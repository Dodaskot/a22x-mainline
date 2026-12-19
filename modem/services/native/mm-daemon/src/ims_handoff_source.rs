//! One local grant owner per admitted MM worker. There is no second
//! dispatcher, pending slot, credential source or channel factory here.
use super::{
    rt::Binding, Begin, Error, Grant, Kind, Need, Owner, Path, Protected, Record, Request, Result,
    Scope, Session, Source, Ticket,
};

/// Routes verifies the live lane before installing the original owner's
/// move-only lookup. A different owner requires release and a new worker.
/// The lookup must return immediately, without I/O or generating a value.
pub(in super::super) fn install(
    source: &mut Source,
    binding: Binding,
    worker: u64,
    take: impl FnMut(Need) -> Result<Grant> + 'static,
) -> Result<()> {
    if binding.generation == 0 || worker == 0 {
        return Err(Error::Stale);
    }
    if source.is_some() {
        return Err(Error::InProgress);
    }
    *source = Some(Box::new(Installed {
        binding,
        worker,
        take,
        last_key: 0,
        last_ticket: 0,
        initial: None,
        current: None,
    }));
    Ok(())
}

struct Installed<F> {
    binding: Binding,
    worker: u64,
    take: F,
    last_key: u64,
    last_ticket: u64,
    // Keep only the original public correlation, never the owner's grant.
    initial: Option<(Scope, Session)>,
    current: Option<Ticket>,
}

impl<F> Installed<F> {
    fn consume(&mut self, r: Request) -> Result<()> {
        if !r.valid()
            || r.scope.binding != self.binding
            || r.scope.worker_epoch != self.worker
            || r.deadline_ns == 0
            || r.key.serial <= self.last_key
        {
            return Err(Error::Stale);
        }
        // Consume before calling the owner, including a definitive refusal
        // or a value which fails correlation. Never search for another one.
        self.last_key = r.key.serial;
        Ok(())
    }

    fn continuation(&mut self, r: Request, path: Path) -> Result<()> {
        self.consume(r)?;
        if self.current.take() != Some(r.ticket)
            || self.initial != Some((r.scope, r.session))
            || path.id == 0
            || !r.session.contains(path.peer)
        {
            return Err(Error::Stale);
        }
        Ok(())
    }
}

impl<F: FnMut(Need) -> Result<Grant>> Owner for Installed<F> {
    fn begin(&mut self, r: Request, requested: u32) -> Result<Begin> {
        self.consume(r)?;
        if r.ticket.serial <= self.last_ticket {
            return Err(Error::Stale);
        }
        self.last_ticket = r.ticket.serial;
        self.current = None;
        // After a refused initial, Signaling alone decides whether a newer
        // initial is admissible. It cannot inherit the prior session.
        if r.ticket.kind == Kind::Initial {
            self.initial = None;
        } else if self.initial != Some((r.scope, r.session)) {
            return Err(Error::Stale);
        }
        if (r.ticket.kind == Kind::Withdraw) != (requested == 0) {
            return Err(Error::Protocol);
        }
        let Grant::Begin(value) = (self.take)(Need::Begin(r, requested))? else {
            return Err(Error::Stale);
        };
        let value = value.checked(r, requested)?;
        self.initial = Some((r.scope, r.session));
        self.current = Some(r.ticket);
        Ok(value)
    }

    fn inbound(
        &mut self,
        scope: Scope,
        session: Session,
    ) -> Result<Option<super::Granted<'static>>> {
        if self.initial != Some((scope, session))
            || self.current.is_none_or(|t| t.kind == Kind::Withdraw)
        {
            return Err(Error::Stale);
        }
        // The channel's journal checks its own serial. An Attach and
        // subsequent Input must not consume any registration key.
        let Grant::Inbound(value) = (self.take)(Need::Inbound(scope, session))? else {
            return Err(Error::Stale);
        };
        Ok(value)
    }

    fn protected(&mut self, r: Request, selected: Path, client: u16) -> Result<Protected> {
        self.continuation(r, selected)?;
        if client == 0 {
            return Err(Error::Stale);
        }
        let Grant::Protected(value) = (self.take)(Need::Protected(r, selected, client))? else {
            return Err(Error::Stale);
        };
        let value = value.checked(r, selected, client)?;
        self.current = Some(r.ticket);
        Ok(value)
    }

    fn datagram(&mut self, r: Request, path: Path, attempt: u8) -> Result<Record> {
        self.continuation(r, path)?;
        if attempt == 0 {
            return Err(Error::Stale);
        }
        let Grant::Record(value) = (self.take)(Need::Record(r, path, attempt))? else {
            return Err(Error::Stale);
        };
        let value = value.checked(r, path, attempt)?;
        self.current = Some(r.ticket);
        Ok(value)
    }
}
