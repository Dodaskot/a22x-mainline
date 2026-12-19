//! Public registration metadata for the named dispatch ports. No network,
//! authorization, active devices, timers, side effects or packet logging.
#![forbid(unsafe_code)]
use a22x_ims_dispatch as dispatch;
use dispatch::{
    adapters::sip,
    client::{Kind, Session, SECOND},
    reg_event, ussi, Binding, Error, Input, Key, Output, Ports, Response, Source, Ticket,
    Transmission,
};
use std::net::Ipv6Addr;
use std::sync::Arc;

/// Opaque path IDs and their exact advertised peer. Never log the addresses.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Path {
    pub id: u64,
    pub peer: Ipv6Addr,
}

/// Suffix of the actual top Via branch and its matching CSeq.
#[derive(Clone, Copy)]
pub struct Leg {
    pub sequence: u32,
    pub branch: u64,
}

/// Values already selected by the generation owner. No source of entropy,
/// subscriber data or device features is opened here.
pub struct Profile<'a> {
    pub owner: Binding,
    pub user: &'a str,
    pub domain: &'a str,
    pub call_id: &'a str,
    pub policy: sip::VoicePolicy,
}

struct Context {
    owner: Binding,
    epoch: u64,
    local: Ipv6Addr,
    me: String,
    domain: String,
    call_id: String,
    contact: String,
    policy: sip::VoicePolicy,
}

impl Context {
    fn metadata(&self, leg: Leg, via_port: u16, requested: u32) -> Result<String, Error> {
        sip::RegisterMetadata {
            domain: &self.domain,
            local: self.local,
            via_port,
            contact: &self.contact,
            call_id: &self.call_id,
            sequence: leg.sequence,
            branch: leg.branch,
            expires: requested,
        }
        .render()
        .map_err(|_| Error::InvalidArgs)
    }
}

/// One operation, never an executing client. The dispatcher alone decides
/// whether to send, when to retransmit, and whether a reply is admissible.
pub struct Prepared {
    context: Arc<Context>,
    old: Option<Snapshot>,
    since_ns: u64,
    ticket: Ticket,
    key: Key,
    requested: u32,
    deadline_ns: u64,
    leg: Leg,
    metadata: String,
    paths: [u64; 2],
    primary: Path,
    backup: Option<Path>,
    protected: bool,
}

struct Offer {
    key: Key,
    ticket: Ticket,
    session: Session,
    requested: u32,
    deadline_ns: u64,
}

fn request(output: &Output, owner: Binding, now_ns: u64) -> Result<Offer, Error> {
    let Output::Prepare {
        key,
        ticket,
        session,
        requested,
        deadline_ns,
    } = *output
    else {
        return Err(Error::WrongState);
    };
    if owner.generation == 0
        || ticket.owner != owner
        || key.binding != owner
        || ticket.serial == 0
        || key.serial == 0
    {
        return Err(Error::Stale);
    }
    if now_ns >= deadline_ns {
        return Err(Error::Timeout);
    }
    if (ticket.kind == Kind::Withdraw) != (requested == 0) {
        return Err(Error::Protocol);
    }
    Ok(Offer {
        key,
        ticket,
        session,
        requested,
        deadline_ns,
    })
}

impl Prepared {
    pub fn initial(
        output: &Output,
        now_ns: u64,
        profile: Profile<'_>,
        paths: &[Path],
        leg: Leg,
    ) -> Result<Self, Error> {
        let o = request(output, profile.owner, now_ns)?;
        if o.ticket.kind != Kind::Initial {
            return Err(Error::WrongState);
        }
        let (primary, backup) = match paths {
            [a] => (*a, None),
            [a, b] if a.id != b.id && a.peer != b.peer => (*a, Some(*b)),
            _ => return Err(Error::InvalidArgs),
        };
        if !o.session.contains(primary.peer) || backup.is_some_and(|b| !o.session.contains(b.peer))
        {
            return Err(Error::Stale);
        }
        profile
            .policy
            .next_client(profile.policy.client)
            .map_err(|_| Error::InvalidArgs)?;
        if !(60..=604800).contains(&profile.policy.subscription)
            || !(20..=300).contains(&profile.policy.ringing)
            || !(20..=300).contains(&profile.policy.ringback)
            || profile.domain.len() > 253
            || profile.call_id.len() > 256
        {
            return Err(Error::InvalidArgs);
        }
        let local = o.session.local();
        let contact = sip::contact(profile.user, local, profile.policy.server)
            .map_err(|_| Error::InvalidArgs)?;
        let context = Arc::new(Context {
            owner: profile.owner,
            epoch: o.ticket.serial,
            local,
            me: local.to_string(),
            domain: profile.domain.into(),
            call_id: profile.call_id.into(),
            contact,
            policy: profile.policy,
        });
        let metadata = context.metadata(leg, 5060, o.requested)?;
        Ok(Self {
            context,
            old: None,
            since_ns: now_ns,
            ticket: o.ticket,
            key: o.key,
            requested: o.requested,
            deadline_ns: o.deadline_ns,
            leg,
            metadata,
            primary,
            backup,
            paths: [primary.id, backup.map_or(0, |b| b.id)],
            protected: false,
        })
    }

    /// Refresh and withdrawal preserve the exact public binding and selected peer.
    pub fn renew(
        output: &Output,
        now_ns: u64,
        current: &Snapshot,
        leg: Leg,
    ) -> Result<Self, Error> {
        let context = &current.context;
        let o = request(output, context.owner, now_ns)?;
        if !matches!(o.ticket.kind, Kind::Refresh | Kind::Withdraw) {
            return Err(Error::WrongState);
        }
        if o.ticket.serial <= current.ticket.serial
            || o.session.local() != context.local
            || !o.session.contains(current.path.peer)
            || leg.sequence <= current.sequence
            || now_ns < current.since_ns
            || (o.ticket.kind == Kind::Refresh && now_ns >= current.until_ns)
        {
            return Err(Error::Stale);
        }
        let metadata = context.metadata(leg, context.policy.server, o.requested)?;
        Ok(Self {
            context: Arc::clone(context),
            old: Some(current.clone()),
            since_ns: now_ns,
            ticket: o.ticket,
            key: o.key,
            requested: o.requested,
            deadline_ns: o.deadline_ns,
            leg,
            metadata,
            primary: current.path,
            backup: None,
            paths: [current.path.id, 0],
            protected: false,
        })
    }

    /// The external owner has already completed its handoff. Only a new
    /// path ID for the same selected peer and fresh transaction fields enter.
    pub fn protected(
        &self,
        output: &Output,
        now_ns: u64,
        selected: Path,
        new_id: u64,
        leg: Leg,
    ) -> Result<Self, Error> {
        let Output::Protected {
            key,
            ticket,
            deadline_ns,
        } = *output
        else {
            return Err(Error::WrongState);
        };
        if self.protected
            || now_ns < self.since_ns
            || ticket != self.ticket
            || key.binding != ticket.owner
            || key.serial <= self.key.serial
            || self.lookup(selected.id) != Some(selected)
            || self.lookup(new_id).is_some()
            || leg.sequence <= self.leg.sequence
            || leg.branch == self.leg.branch
        {
            return Err(Error::Stale);
        }
        if now_ns >= deadline_ns {
            return Err(Error::Timeout);
        }
        let metadata = self
            .context
            .metadata(leg, self.context.policy.server, self.requested)?;
        Ok(Self {
            context: Arc::clone(&self.context),
            old: self.old.clone(),
            since_ns: now_ns,
            ticket,
            key,
            requested: self.requested,
            deadline_ns,
            leg,
            metadata,
            paths: [new_id, 0],
            primary: Path {
                id: new_id,
                peer: selected.peer,
            },
            backup: None,
            protected: true,
        })
    }

    fn lookup(&self, id: u64) -> Option<Path> {
        if self.primary.id == id {
            Some(self.primary)
        } else {
            self.backup.filter(|b| b.id == id)
        }
    }

    pub fn ticket(&self) -> Ticket {
        self.ticket
    }

    /// Correlation is read-only. Only the dispatcher can admit this reply.
    pub fn matches_final(&self, source: Path, message: &str) -> bool {
        self.response(source, message).is_ok() && sip::matches_response(&self.metadata, message)
    }

    /// Borrow the matching copy for precisely this dispatch key.
    pub fn input(&self, owner: Binding, now_ns: u64) -> Result<Input<'_>, Error> {
        if owner != self.context.owner || now_ns < self.since_ns {
            return Err(Error::Stale);
        }
        if now_ns >= self.deadline_ns {
            return Err(Error::Timeout);
        }
        Ok(if self.protected {
            Input::Protected {
                key: self.key,
                path: self.primary.id,
                metadata: &self.metadata,
            }
        } else {
            Input::Begin {
                key: self.key,
                paths: &self.paths[..1 + usize::from(self.backup.is_some())],
                metadata: &self.metadata,
            }
        })
    }

    /// Resolve a dispatcher-issued registration output only. No delivery
    /// receipt is manufactured and no retry is scheduled by this function.
    pub fn path_for(&self, output: &Output, now_ns: u64) -> Result<Path, Error> {
        let Output::Send {
            key,
            source: Source::Registration,
            deadline_ns,
            transmission:
                Transmission::Registration {
                    ticket,
                    path,
                    attempt,
                },
        } = *output
        else {
            return Err(Error::WrongState);
        };
        if key.binding != self.context.owner
            || now_ns < self.since_ns
            || key.serial <= self.key.serial
            || ticket != self.ticket
            || !(1..=3).contains(&attempt)
        {
            return Err(Error::Stale);
        }
        if now_ns >= deadline_ns {
            return Err(Error::Timeout);
        }
        self.lookup(path).ok_or(Error::Stale)
    }

    /// Call only after delivery was confirmed. The previous path can report a
    /// negative final for a challenged refresh, never a successful replacement.
    pub fn response<'m>(&'m self, source: Path, message: &'m str) -> Result<Input<'m>, Error> {
        let previous_error = self.protected
            && self.old.as_ref().is_some_and(|s| s.path == source)
            && sip::status(message) >= 300;
        if self.lookup(source.id) != Some(source) && !previous_error {
            return Err(Error::Stale);
        }
        if message.len() > sip::MAX_HEADER + 4 + sip::MAX_BODY || message.contains('\0') {
            return Err(Error::Protocol);
        }
        Ok(Input::Response {
            ticket: self.ticket,
            response: Response {
                path: source.id,
                message,
                peer: source.peer,
                contact: &self.context.contact,
                desired: Some(self.context.policy.subscription),
            },
        })
    }
}

mod snapshot;
pub use snapshot::*;

mod voice;
pub use voice::*;
