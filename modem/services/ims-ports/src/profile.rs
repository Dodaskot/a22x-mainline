use super::*;
use dispatch::{client::SECOND, multi};
use std::net::Ipv6Addr;

fn field(value: &str, max_len: usize) -> bool {
    !value.trim().is_empty()
        && value.len() <= max_len
        && !value.bytes().any(|b| b.is_ascii_control())
}

impl ProfileView<'_> {
    /// Borrowed views come from the registration adapter after it accepted
    /// the exact response. Check shape and generation before retaining a copy.
    fn path(&self) -> Result<Session, Error> {
        let r = self.registration;
        if self.binding.generation == 0 || self.epoch == 0 {
            return Err(Error::Stale);
        }
        if r.port == 0
            || r.proxy_port == 0
            || self.ps == 0
            || !field(r.identity, 2048)
            || !field(r.contact, 2048)
            || !field(r.server, 2048)
            || !field(r.domain, 253)
            || !r
                .domain
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
            || r.routes.len() > 64
            || r.routes.iter().any(|s| !field(s, sip::MAX_HEADER))
            || r.routes.iter().map(String::len).sum::<usize>() > sip::MAX_HEADER
            || self.home.len() > 64
            || self.home.bytes().any(|b| b.is_ascii_control())
        {
            return Err(Error::InvalidArgs);
        }
        let local = r.me.parse().map_err(|_| Error::InvalidArgs)?;
        let peer = r.pcscf.parse().map_err(|_| Error::InvalidArgs)?;
        Session::new(local, peer, None).ok_or(Error::InvalidArgs)
    }

    /// The registration adapter may instead supply its existing View::group_path.
    pub fn multi_config(&self) -> Result<multi::Config, Error> {
        let reg = self.registration;
        Ok(multi::Config {
            me: self.path()?.local(),
            pc: reg.port,
            contact: reg.contact.into(),
            server: reg.server.into(),
            ringing_ns: u64::from(self.policy.ringing) * SECOND,
        })
    }
}

/// One owned snapshot per accepted path. Commands borrow it without
/// re-parsing the address strings or copying routes on each reader turn.
pub(super) struct Snapshot {
    pub owner: Binding,
    pub epoch: u64,
    pub until_ns: u64,
    pub ps: u16,
    pub policy: sip::VoicePolicy,
    pub home: Box<str>,
    pub path: Session,
    identity: Box<str>,
    me: Box<str>,
    domain: Box<str>,
    pcscf: Box<str>,
    server: Box<str>,
    contact: Box<str>,
    port: u16,
    proxy_port: u16,
    routes: Box<[String]>,
}

impl Snapshot {
    pub fn capture(view: ProfileView<'_>, now: u64, network: Network) -> Result<Self, Error> {
        let path = view.path()?;
        if now >= view.until_ns {
            return Err(Error::Timeout);
        }
        if !network
            .session
            .is_some_and(|s| path.same(s, Some(path.primary())))
        {
            return Err(Error::Stale);
        }
        let r = view.registration;
        Ok(Self {
            owner: view.binding,
            epoch: view.epoch,
            until_ns: view.until_ns,
            ps: view.ps,
            policy: view.policy,
            home: view.home.into(),
            path,
            identity: r.identity.into(),
            me: r.me.into(),
            domain: r.domain.into(),
            pcscf: r.pcscf.into(),
            server: r.server.into(),
            contact: r.contact.into(),
            port: r.port,
            proxy_port: r.proxy_port,
            routes: r.routes.into(),
        })
    }

    pub fn same_owner(&self, next: &Self) -> bool {
        self.owner == next.owner
            && self.epoch == next.epoch
            && self.home == next.home
            && self.domain == next.domain
            && self.path == next.path
            && self.ps == next.ps
            && self.policy == next.policy
            && self.contact == next.contact
    }

    pub fn registration(&self) -> ussi::Registration<'_> {
        ussi::Registration {
            identity: &self.identity,
            me: &self.me,
            domain: &self.domain,
            pcscf: &self.pcscf,
            server: &self.server,
            contact: &self.contact,
            port: self.port,
            proxy_port: self.proxy_port,
            routes: &self.routes,
        }
    }

    pub fn endpoint(&self) -> dispatch::reg_event::Endpoint<'_> {
        dispatch::reg_event::Endpoint {
            me: &self.me,
            ps: self.ps,
            routes: &self.routes,
            server: &self.server,
        }
    }

    pub fn peer(&self) -> Ipv6Addr {
        self.path.primary()
    }

    pub fn mode(&self, rows: &[(&str, &str)]) -> Option<Mode> {
        if self.home.is_empty() {
            return None;
        }
        let mut matched = rows.iter().filter(|(key, _)| *key == self.home.as_ref());
        let mode = Mode::parse(matched.next()?.1)?;
        matched.next().is_none().then_some(mode)
    }

    pub fn group_path(&self) -> multi::Config {
        multi::Config {
            me: self.path.local(),
            pc: self.port,
            contact: self.contact.as_ref().into(),
            server: self.server.as_ref().into(),
            ringing_ns: u64::from(self.policy.ringing) * SECOND,
        }
    }

    pub fn group_matches(&self, path: &multi::Config) -> bool {
        path.me == self.path.local()
            && path.pc == self.port
            && path.contact == self.contact.as_ref()
            && path.server == self.server.as_ref()
            && path.ringing_ns == u64::from(self.policy.ringing) * SECOND
    }
}

pub(super) struct Active {
    pub snapshot: Snapshot,
    pub availability: Availability,
    pub mode: Option<Mode>,
    pub advertised: bool,
    pub policy_error: Option<Error>,
    pub voice: Option<Arc<cp::Profile>>,
    pub sdp_id: u64,
    pub sdp_ver: u64,
    pub sdp_dialog: Option<u64>,
    pub outgoing: bool,
    pub group_attempted: bool,
    pub group_dialog: Option<u64>,
}

impl Active {
    pub fn new(snapshot: Snapshot, availability: Availability, mode: Option<Mode>) -> Self {
        Self {
            snapshot,
            availability,
            mode,
            advertised: false,
            policy_error: None,
            voice: None,
            sdp_id: 0,
            sdp_ver: 2,
            sdp_dialog: None,
            outgoing: false,
            group_attempted: false,
            group_dialog: None,
        }
    }
    pub fn deadline(&self) -> u64 {
        self.availability
            .cs_return_until_ns
            .unwrap_or(self.snapshot.until_ns)
            .min(self.snapshot.until_ns)
    }
    pub fn reachable(&self, now: u64) -> bool {
        let network = self.availability.network;
        now < self.deadline()
            && network.lte
            && network
                .session
                .is_some_and(|s| self.snapshot.path.same(s, Some(self.snapshot.peer())))
    }

    pub fn usable(&self, now: u64) -> bool {
        self.availability.registered && self.reachable(now)
    }

    /// A builder may only use this registration, its profile and its path.
    pub fn outgoing_matches(&self, ctx: &Context<'_>, built: &dispatch::mo::Config) -> bool {
        Arc::ptr_eq(ctx.profile, &built.profile)
            && built.session.sdp_id == ctx.sdp_id
            && built.session.me == self.snapshot.path.local()
            && built.session.pcscf == self.snapshot.peer()
            && built.session.port == ctx.ps
            && built.session.proxy_port == ctx.registration.proxy_port
            && built.session.server == ctx.registration.server
            && built.session.identity == ctx.registration.identity
            && built.session.contact == ctx.registration.contact
            && built.session.routes == ctx.registration.routes
            && built.policy == ctx.policy
    }

    pub fn context(&self, dialog: u64, now_ns: u64) -> Result<Context<'_>, Error> {
        if !self.usable(now_ns) {
            return Err(Error::WrongState);
        }
        Ok(Context {
            binding: self.snapshot.owner,
            epoch: self.snapshot.epoch,
            dialog,
            now_ns,
            registration: self.snapshot.registration(),
            ps: self.snapshot.ps,
            policy: self.snapshot.policy,
            profile: self.voice.as_ref().ok_or(Error::Unsupported)?,
            sdp_id: self.sdp_id,
            sdp_ver: self.sdp_ver,
        })
    }
}
