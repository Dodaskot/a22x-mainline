use super::*;
use service::{Delivery, Notice, NoticeKind, Operation};

/// Only inspect the synchronous result from the exact Input::Response call.
/// Empty means ignored. A detached receipt or a later worker event cannot
/// identify a registration grant.
enum Reply {
    Ignored,
    Handoff(Key, u64),
    Forwarded(u64),
    Granted(dispatch::client::Grant),
    Withdrawn,
    Refused,
    Fence(Option<Key>),
}

trait ResultBatch: Sized {
    fn inspect(batch: &[Self], ticket: Ticket) -> Reply;
}

fn action(value: &Output, ticket: Ticket) -> Reply {
    match *value {
        Output::Protected {
            key,
            ticket: t,
            deadline_ns,
        } if t == ticket && key.binding == ticket.owner => Reply::Handoff(key, deadline_ns),
        Output::Declined(f) if f.key.binding == ticket.owner && !f.uncertain => Reply::Refused,
        Output::Declined(f) if f.key.binding == ticket.owner => Reply::Fence(Some(f.key)),
        _ => Reply::Fence(None),
    }
}

impl ResultBatch for Output {
    fn inspect(batch: &[Self], ticket: Ticket) -> Reply {
        match batch {
            [] => Reply::Ignored,
            [Output::Observe {
                binding,
                value: Feedback::Complete { ticket: t, result },
            }] if *binding == ticket.owner && *t == ticket => match *result {
                ResultOf::Granted(g) => Reply::Granted(g),
                ResultOf::Withdrawn => Reply::Withdrawn,
                ResultOf::Refused => Reply::Refused,
                _ => Reply::Fence(None),
            },
            [first, ..] if matches!(first, Output::Declined(_)) => action(first, ticket),
            [only] => action(only, ticket),
            _ => Reply::Fence(None),
        }
    }
}

impl ResultBatch for Notice {
    fn inspect(batch: &[Self], ticket: Ticket) -> Reply {
        if batch
            .iter()
            .any(|n| n.binding != ticket.owner || n.serial.is_some())
        {
            return Reply::Fence(None);
        }
        match batch {
            [] => Reply::Ignored,
            [Notice {
                operation: Some(Operation::Pipe(key)),
                kind: NoticeKind::Receipt(r),
                ..
            }] if r.key == *key
                && key.binding == ticket.owner
                && key.serial > 0
                && r.serial.is_none()
                && r.delivery == Delivery::Written =>
            {
                Reply::Forwarded(key.serial)
            }
            [Notice {
                kind: NoticeKind::Action(a @ Output::Declined(_)),
                ..
            }, ..] => action(a, ticket),
            [Notice {
                operation: Some(Operation::Dispatch(op)),
                kind: NoticeKind::Action(a @ Output::Protected { key, .. }),
                ..
            }] if op == key => action(a, ticket),
            _ => Reply::Fence(None),
        }
    }
}

impl Registration {
    /// Pass the exact closure |input| dispatcher.step(owner, now_ns, wall, input, ports).
    pub fn respond(
        &mut self,
        ticket: Ticket,
        now_ns: u64,
        source: Path,
        message: &str,
        dispatch: impl FnOnce(Input<'_>) -> Result<Vec<Output>, Error>,
    ) -> Result<Vec<Output>, Error> {
        self.receive(ticket, now_ns, source, message, dispatch)
    }

    /// The service consumes Observe privately. Only its single, in-turn,
    /// successful feedback write may acknowledge a validated positive response.
    /// This does not imply CP confirmation or voice readiness.
    pub fn respond_service(
        &mut self,
        ticket: Ticket,
        now_ns: u64,
        source: Path,
        message: &str,
        dispatch: impl FnOnce(Input<'_>) -> Result<Vec<Notice>, Error>,
    ) -> Result<Vec<Notice>, Error> {
        self.receive(ticket, now_ns, source, message, dispatch)
    }

    fn receive<T: ResultBatch>(
        &mut self,
        ticket: Ticket,
        now_ns: u64,
        source: Path,
        message: &str,
        dispatch: impl FnOnce(Input<'_>) -> Result<Vec<T>, Error>,
    ) -> Result<Vec<T>, Error> {
        self.advance(ticket.owner, now_ns)?;
        let x = self
            .exchange
            .as_ref()
            .filter(|x| x.prepared.ticket() == ticket)
            .ok_or(Error::Stale)?;
        if !matches!(x.phase, Phase::Watching) {
            return Err(Error::WrongState);
        }
        let input = x.prepared.response(source, message)?;
        let code = sip::status(message);
        if code == 0
            || sip::header(message, "CSeq").split_ascii_whitespace().nth(1) != Some("REGISTER")
        {
            return Err(Error::InvalidArgs);
        }
        let selected = x.selected == Some(source);
        if !selected && (code < 300 || x.endpoint.is_none()) {
            return Err(Error::Stale);
        }
        let projected = if code == 200
            && ticket.kind != Kind::Withdraw
            && (ticket.kind != Kind::Initial || x.endpoint.is_some())
        {
            if self.active.as_ref().is_some_and(|a| {
                a.snapshot.path() != source && a.retired.len() >= sip::MAX_TRANSACTIONS
            }) {
                return Err(Error::TooMany);
            }
            Some(x.prepared.projection(
                source,
                now_ns,
                message,
                x.endpoint.as_ref().map(exchange::Endpoint::fields),
            )?)
        } else {
            None
        };
        let batch = dispatch(input)?;
        let reply = T::inspect(&batch, ticket);
        if let Reply::Forwarded(serial) = reply {
            if serial <= self.last_pipe {
                self.interrupt(ticket.owner)?;
                return Ok(batch);
            }
            self.last_pipe = serial;
        }
        match reply {
            Reply::Ignored => {}
            Reply::Handoff(key, deadline)
                if code == 401
                    && selected
                    && x.endpoint.is_none()
                    && key.serial > self.last_key
                    && deadline > now_ns =>
            {
                self.exchange.as_mut().ok_or(Error::Stale)?.phase = Phase::Handoff {
                    key,
                    deadline_ns: deadline,
                };
            }
            Reply::Granted(grant)
                if projected.as_ref().is_some_and(|s| {
                    s.path().peer == grant.peer
                        && s.until_ns().checked_sub(now_ns)
                            == Some(u64::from(grant.lifetime) * SECOND)
                }) =>
            {
                self.adopt(
                    projected.ok_or(Error::Protocol)?,
                    Some((grant.sole_aor, grant.subscribe)),
                )?;
            }
            Reply::Forwarded(_) if projected.is_some() => {
                self.adopt(projected.ok_or(Error::Protocol)?, None)?;
            }
            Reply::Withdrawn | Reply::Forwarded(_)
                if ticket.kind == Kind::Withdraw && code == 200 =>
            {
                self.withdrawn = Some(self.withdraw_paths()?);
            }
            Reply::Refused | Reply::Forwarded(_) => self.finish(RefreshEnd::Refused),
            Reply::Fence(key) => {
                self.uncertain = key;
                self.interrupt(ticket.owner)?;
            }
            _ => self.interrupt(ticket.owner)?,
        }
        Ok(batch)
    }

    fn adopt(
        &mut self,
        snapshot: Snapshot,
        grant_flags: Option<(bool, bool)>,
    ) -> Result<(), Error> {
        let path = snapshot.path().id;
        let mut unused_old = None;
        let exchange = self.exchange.as_ref().ok_or(Error::WrongState)?;
        let sequence = exchange.sequence;
        let replacement = exchange.endpoint.as_ref().map(|e| (e.client_port, e.refs));
        if let Some(a) = &mut self.active {
            if a.snapshot.path().id != path {
                if let Some(until) = a
                    .routes
                    .adopt(self.owner, self.now, path, a.snapshot.until_ns())
                    .map_err(|_| Error::Stale)?
                {
                    a.retired.push((a.snapshot.path().id, until));
                } else {
                    unused_old = Some(a.snapshot.path().id);
                }
            }
            if let Some((client, refs)) = replacement {
                a.client_port = client;
                a.refs = refs;
            }
            a.sequence = sequence;
            a.since_ns = self.now;
            a.grant_flags = grant_flags;
            a.snapshot = snapshot;
        } else {
            let home = self
                .exchange
                .as_mut()
                .and_then(|x| x.home.take())
                .ok_or(Error::WrongState)?;
            let (client_port, refs) = replacement.ok_or(Error::WrongState)?;
            self.active = Some(Active {
                snapshot,
                since_ns: self.now,
                grant_flags,
                client_port,
                refs,
                sequence,
                home,
                routes: sip::Routes::new(self.owner, path),
                retired: Vec::new(),
            });
        }
        self.finish_with_release(RefreshEnd::Renewed, unused_old);
        Ok(())
    }
}
