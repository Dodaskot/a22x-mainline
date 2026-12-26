use super::*;

/// Already selected endpoint values supplied by the path owner. These fields
/// are protocol metadata, never a secret, challenge or authorization header.
pub struct EndpointFields<'a> {
    pub client_port: u16,
    pub proxy_port: u16,
    pub server: &'a str,
    /// The identity this operator wants to see in calls.
    pub naming: sip::Naming,
}

struct Details {
    identity: String,
    routes: Vec<String>,
    pcscf: String,
    server: String,
    client_port: u16,
    proxy_port: u16,
}

/// A candidate view for one positive response. Only publish it after the
/// dispatcher accepted the exact response. Replacement never modifies an
/// existing snapshot, so refusal or cancellation cannot corrupt it.
#[derive(Clone)]
pub struct Snapshot {
    pub(super) context: Arc<Context>,
    pub(super) ticket: Ticket,
    pub(super) path: Path,
    pub(super) sequence: u32,
    pub(super) since_ns: u64,
    pub(super) until_ns: u64,
    details: Arc<Details>,
}

impl Prepared {
    /// An unchallenged refresh renews the lease only. Python keeps its
    /// established identity, route set and path in that case.
    pub fn projection(
        &self,
        source: Path,
        now_ns: u64,
        message: &str,
        replacement: Option<EndpointFields<'_>>,
    ) -> Result<Snapshot, Error> {
        if self.requested == 0 || (!self.protected && self.old.is_none()) {
            return Err(Error::WrongState);
        }
        if self.lookup(source.id) != Some(source)
            || now_ns < self.since_ns
            || self
                .old
                .as_ref()
                .is_some_and(|s| now_ns < s.since_ns || now_ns >= s.until_ns)
        {
            return Err(Error::Stale);
        }
        let fields =
            sip::registered_fields(&self.metadata, message).map_err(|_| Error::Protocol)?;
        let until_ns = now_ns
            .checked_add(u64::from(fields.lifetime) * SECOND)
            .ok_or(Error::TooMany)?;
        let details = match (self.protected, replacement, self.old.as_ref()) {
            (false, None, Some(old)) => Arc::clone(&old.details),
            (true, Some(new), previous) => {
                let policy = self.context.policy;
                let expected = match previous {
                    Some(old) => policy
                        .next_client(old.details.client_port)
                        .map_err(|_| Error::InvalidArgs)?,
                    None => policy.client,
                };
                if new.client_port != expected
                    || new.proxy_port == 0
                    || new.server.trim().is_empty()
                    || new.server.len() > 2048
                    || new.server.bytes().any(|b| b.is_ascii_control())
                {
                    return Err(Error::InvalidArgs);
                }
                let identity = new.naming.of(message).map(str::to_owned);
                Arc::new(Details {
                    identity: identity.unwrap_or(fields.identity),
                    routes: fields.routes,
                    server: new.server.into(),
                    pcscf: source.peer.to_string(),
                    client_port: new.client_port,
                    proxy_port: new.proxy_port,
                })
            }
            _ => return Err(Error::WrongState),
        };
        Ok(Snapshot {
            context: Arc::clone(&self.context),
            ticket: self.ticket,
            path: source,
            sequence: self.leg.sequence,
            since_ns: now_ns,
            until_ns,
            details,
        })
    }
}

impl Snapshot {
    pub fn epoch(&self) -> u64 {
        self.context.epoch
    }
    pub fn ticket(&self) -> Ticket {
        self.ticket
    }
    pub fn path(&self) -> Path {
        self.path
    }
    pub fn until_ns(&self) -> u64 {
        self.until_ns
    }
    pub fn policy(&self) -> sip::VoicePolicy {
        self.context.policy
    }

    /// Validate at every event-loop step, including after suspend. A changed
    /// unused backup does not invalidate the current selected peer.
    pub fn view(
        &self,
        owner: Binding,
        epoch: u64,
        session: Session,
        now_ns: u64,
    ) -> Result<View<'_>, Error> {
        if owner != self.context.owner
            || epoch != self.context.epoch
            || now_ns < self.since_ns
            || self.context.local != session.local()
            || !session.contains(self.path.peer)
        {
            return Err(Error::Stale);
        }
        if now_ns >= self.until_ns {
            return Err(Error::Timeout);
        }
        Ok(View(self))
    }
}

/// A borrow for one synchronous dispatch step. Delegate the two metadata
/// methods from the real owner. The other trait methods reject all effects.
pub struct View<'a>(pub(super) &'a Snapshot);

impl<'a> View<'a> {
    pub fn endpoint_fields(&self) -> reg_event::Endpoint<'a> {
        let c = &self.0.context;
        let d = &self.0.details;
        reg_event::Endpoint {
            me: &c.me,
            ps: c.policy.server,
            routes: &d.routes,
            server: &d.server,
        }
    }
    pub fn registration_fields(&self) -> ussi::Registration<'a> {
        let c = &self.0.context;
        let d = &self.0.details;
        ussi::Registration {
            identity: &d.identity,
            me: &c.me,
            domain: &c.domain,
            pcscf: &d.pcscf,
            server: &d.server,
            contact: &c.contact,
            port: d.client_port,
            proxy_port: d.proxy_port,
            routes: &d.routes,
        }
    }
    fn matches(&self, owner: Binding, epoch: u64) -> bool {
        self.0.context.owner == owner && self.0.context.epoch == epoch
    }
}

impl Ports for View<'_> {
    fn endpoint(&self, owner: Binding, epoch: u64) -> Option<reg_event::Endpoint<'_>> {
        self.matches(owner, epoch).then(|| self.endpoint_fields())
    }
    fn registration(&self, owner: Binding, epoch: u64) -> Option<ussi::Registration<'_>> {
        self.matches(owner, epoch)
            .then(|| self.registration_fields())
    }
    fn group_config(
        &mut self,
        owner: Binding,
        epoch: u64,
        dialog: u64,
        last_serial: u64,
    ) -> Result<dispatch::group::Config, Error> {
        if !self.matches(owner, epoch) || dialog == 0 {
            return Err(Error::Stale);
        }
        self.group_path(last_serial)
    }
}
