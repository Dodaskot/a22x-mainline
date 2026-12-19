use super::*;
use timing::{Arrived, Pending};

/// Readiness and complete, already decoded packets for one synchronous turn.
/// The loop owns every external resource. IDs are local tokens, not handles.
pub trait Reader {
    type Id: Copy + Eq;
    fn ids(&self, path: u64) -> &[Self::Id];
    fn buffered(&self, path: u64) -> bool;
    fn ready(&mut self, ids: &[Self::Id], timeout_ns: u64) -> Result<Vec<Self::Id>, Error>;
    fn take(&mut self, path: u64, timeout_ns: u64) -> Result<Option<(Route, Arrived)>, Error>;

    /// A standalone client has one preselected path and no dialog table.
    fn standalone(&mut self, path: u64, timeout_ns: u64) -> Result<Option<Arrived>, Error> {
        match self.take(path, timeout_ns)? {
            Some((route, item)) if route.path == path => Ok(Some(item)),
            Some(_) => Err(Error::Stale),
            None => Ok(None),
        }
    }
}

pub enum Incoming {
    Registration {
        ticket: Ticket,
        source: Path,
        packet: Arrived,
    },
    Application(Arrived),
}

/// A standalone request or a REGISTER goes directly to its caller's selected
/// endpoint. No endpoint metadata is copied to or from the dialog ledger.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Target {
    Selected,
    Dialog(Route),
}

pub fn outgoing(
    channel: Option<&mut Channel<'_>>,
    answer: bool,
    message: &str,
    live: Option<Route>,
) -> Result<Target, Error> {
    if message.is_empty()
        || message.contains('\0')
        || message.len() > sip::MAX_HEADER + 4 + sip::MAX_BODY
    {
        return Err(Error::InvalidArgs);
    }
    match channel {
        Some(c) if answer || !message.starts_with("REGISTER ") => {
            c.route(answer, message, live).map(Target::Dialog)
        }
        _ => Ok(Target::Selected),
    }
}

/// A preselected standalone receiver has no dialog buffers to inspect.
pub fn pending_ready(
    pending: &Pending,
    channel: Option<&Channel<'_>>,
    reader: Option<&impl Reader>,
) -> bool {
    pending.has_pending()
        || channel
            .zip(reader)
            .is_some_and(|(c, r)| c.readers().any(|p| r.buffered(p)))
}

/// A borrow valid for one dispatch turn and one verified session.
pub struct Channel<'a> {
    binding: Binding,
    epoch: u64,
    now_ns: u64,
    deadline_ns: Option<u64>,
    active: &'a mut Active,
    tentative: Option<u64>,
    watching: Option<(&'a Prepared, Path)>,
}

impl Registration {
    pub fn channel(
        &mut self,
        binding: Binding,
        epoch: u64,
        session: Session,
        now_ns: u64,
    ) -> Result<Channel<'_>, Error> {
        self.advance(binding, now_ns)?;
        self.view(binding, epoch, session, now_ns)?;
        let watching = self
            .exchange
            .as_ref()
            .and_then(|x| matches!(x.phase, Phase::Watching).then_some((&x.prepared, x.selected?)));
        Ok(Channel {
            binding,
            epoch,
            now_ns,
            deadline_ns: self.deadline_ns(),
            watching,
            active: self.active.as_mut().ok_or(Error::WrongState)?,
            tentative: self
                .exchange
                .as_ref()
                .and_then(|x| x.endpoint.as_ref().map(|e| e.path)),
        })
    }
}

impl Channel<'_> {
    /// A snapshot of opaque reader IDs. The owner reconciles path lifetimes
    /// after every step. A tentative path accepts only its REGISTER response.
    pub fn readers(&self) -> impl Iterator<Item = u64> + '_ {
        std::iter::once(self.active.snapshot.path().id)
            .chain(self.active.retired.iter().map(|&(id, _)| id))
            .chain(self.tentative)
    }

    pub fn read_sockets<R: Reader>(&self, reader: &R) -> Vec<R::Id> {
        self.readers()
            .flat_map(|p| reader.ids(p).iter().copied())
            .collect()
    }

    pub fn has_pending(&self, pending: &Pending, reader: &impl Reader) -> bool {
        pending_ready(pending, Some(self), Some(reader))
    }

    /// Read at most once per ready path in current, retired, tentative order.
    /// For a matching REGISTER, return control to the registration owner first.
    /// The caller merges the wait with timer deadlines before this turn.
    pub fn read_network<R: Reader>(
        &mut self,
        reader: &mut R,
        timeout_ns: u64,
    ) -> Result<Option<Incoming>, Error> {
        self.read_network_with(reader, timeout_ns, |_, _| Ok(false))
    }

    /// Give an external refresh owner each complete packet before applying
    /// dialog routing. A consumed packet does not end this readiness snapshot.
    pub fn read_network_with<R: Reader>(
        &mut self,
        reader: &mut R,
        timeout_ns: u64,
        mut consume: impl FnMut(Route, &Arrived) -> Result<bool, Error>,
    ) -> Result<Option<Incoming>, Error> {
        let timeout_ns = self.deadline_ns.map_or(timeout_ns, |t| {
            timeout_ns.min(t.saturating_sub(self.now_ns))
        });
        if self.tentative.is_none() && self.active.retired.is_empty() {
            return self.take(
                reader,
                self.active.snapshot.path().id,
                timeout_ns,
                &mut consume,
            );
        }
        let mut ids = Vec::new();
        let mut groups = Vec::new();
        for path in self.readers() {
            let start = ids.len();
            ids.extend_from_slice(reader.ids(path));
            groups.push((path, start..ids.len()));
        }
        let wait = if self.readers().any(|p| reader.buffered(p)) {
            0
        } else {
            timeout_ns
        };
        let ready = reader.ready(&ids, wait)?;
        for (path, group) in groups {
            if reader.buffered(path) || ids[group].iter().any(|id| ready.contains(id)) {
                if let Some(packet) = self.take(reader, path, 0, &mut consume)? {
                    return Ok(Some(packet));
                }
            }
        }
        Ok(None)
    }

    fn take<R: Reader>(
        &mut self,
        reader: &mut R,
        path: u64,
        timeout_ns: u64,
        consume: &mut impl FnMut(Route, &Arrived) -> Result<bool, Error>,
    ) -> Result<Option<Incoming>, Error> {
        let Some((route, packet)) = reader.take(path, timeout_ns)? else {
            return Ok(None);
        };
        if route.path != path {
            return Err(Error::Stale);
        }
        if consume(route, &packet)? {
            return Ok(None);
        }
        if let Some((prepared, selected)) = self.watching {
            let source = if selected.id == path {
                selected
            } else {
                self.active.snapshot.path()
            };
            if source.id == path && prepared.matches_final(source, &packet.message) {
                return Ok(Some(Incoming::Registration {
                    ticket: prepared.ticket(),
                    source,
                    packet,
                }));
            }
        }
        if self.packet(route, &packet.message)?.is_some() {
            Ok(Some(Incoming::Application(packet)))
        } else {
            Ok(None)
        }
    }

    /// Inspect one known request's position without returning other keys.
    pub fn position_for(
        &self,
        outbound: bool,
        message: &str,
    ) -> Result<Option<(usize, Route)>, Error> {
        self.active
            .routes
            .position_for(self.binding, outbound, message)
            .map_err(|_| Error::Protocol)
    }

    pub fn transaction_count(&self) -> usize {
        self.active.routes.count()
    }

    /// The dispatcher already runs its reg-event handler before USSI and calls.
    /// No second subscription engine or transport is created here.
    pub fn packet<'m>(
        &mut self,
        route: Route,
        message: &'m str,
    ) -> Result<Option<Input<'m>>, Error> {
        if message.is_empty() || message.contains('\0') || message.len() > 2 * sip::MAX_HEADER {
            return Err(Error::Protocol);
        }
        if self.tentative == Some(route.path) {
            return Ok(None);
        }
        let accept = self
            .active
            .routes
            .inbound(self.binding, self.now_ns, route, message)
            .map_err(|_| Error::Protocol)?;
        Ok(accept.then_some(Input::Packet {
            epoch: self.epoch,
            text: message,
        }))
    }

    /// Select a path for a port's request or answer. A stale stream may not
    /// silently fall back to a datagram, even if the old path has expired.
    pub fn route(
        &mut self,
        answer: bool,
        message: &str,
        live: Option<Route>,
    ) -> Result<Route, Error> {
        if message.starts_with("REGISTER ")
            || message.contains('\0')
            || message.len() > sip::MAX_HEADER + 4 + sip::MAX_BODY
        {
            return Err(Error::InvalidArgs);
        }
        let routes = &mut self.active.routes;
        let result = if answer {
            routes.answer(self.binding, self.now_ns, message, live)
        } else {
            routes.outbound(self.binding, self.now_ns, message)
        };
        result.map_err(|e| match e {
            sip::Error::InvalidPath | sip::Error::Stale => Error::Stale,
            _ => Error::Protocol,
        })
    }
}
