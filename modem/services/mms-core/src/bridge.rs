use crate::{
    messages,
    profile::usable_address,
    push_part, select_profile, Binding, Database, Error, FileId, Message, Profile, Protocol,
    PushPart, Slot,
    Unavailable::{self, *},
};
use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;

pub const MMS_APN_TYPE: u32 = 1 << 3;
pub const MMS_BEARER_INDEX: u32 = 1;
pub const MAX_LIFETIME_NS: u64 = 15_000_000_000;

/// The owner supplies a coherent snapshot for a Binding. A changed identity
/// witness must advance its generation, even on the same home network.
#[derive(Clone, Copy, Default)]
pub struct Registration<'a> {
    pub present: bool,
    pub session: bool,
    pub identity_received: bool,
    pub ready: bool,
    pub connected: bool,
    pub modem_connected: bool,
    pub unlock_required: u32,
    pub primary_slot: u32,
    /// The Sim property is a real path and SimSlots contains only that path.
    pub single_slot: bool,
    pub active: bool,
    pub home: &'a str,
    pub operator: &'a str,
    pub packet_service_state: u32,
    pub registration_state: u32,
    pub primary_apn: Option<&'a str>,
}

impl Registration<'_> {
    fn roaming(&self) -> Option<bool> {
        if !(self.present
            && self.session
            && self.identity_received
            && !self.home.is_empty()
            && self.ready
            && self.connected
            && self.modem_connected
            && self.unlock_required == 1
            && self.primary_slot == 1
            && self.single_slot
            && self.active
            && self.operator == self.home
            && self.packet_service_state == 2)
        {
            return None;
        }
        match self.registration_state {
            1 => Some(false),
            5 => Some(true),
            _ => None,
        }
    }

    fn distinct(&self, profile: &Profile) -> bool {
        !self
            .primary_apn
            .is_some_and(|apn| apn.eq_ignore_ascii_case(&profile.apn))
    }
}

pub struct Request<'a> {
    pub registration: Registration<'a>,
    pub providers: Database<'a>,
    pub apns: Database<'a>,
    /// All pre-existing spool IDs, including messages not yet decoded.
    pub existing: &'a [FileId],
}

/// Opaque owner-issued request identity. A late callback cannot replace the
/// current session. A same-generation serial must never be reused.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Intent {
    binding: Binding,
    serial: u64,
}

impl Intent {
    pub fn binding(self) -> Binding {
        self.binding
    }
    pub fn serial(self) -> u64 {
        self.serial
    }
}

struct Session {
    intent: Intent,
    profile: Profile,
    roaming: bool,
    started_ns: u64,
}

#[derive(PartialEq, Eq, Default)]
pub struct Family {
    pub address: String,
    pub prefix: u32,
    pub dns: Vec<String>,
    pub gateway: String,
}

impl Family {
    fn validate(&self, v4: bool) -> Result<(), Unavailable> {
        if self.prefix > if v4 { 32 } else { 128 } {
            return Err(BadPrefix);
        }
        if self.dns.len() > 3 {
            return Err(BadDns);
        }
        for address in std::iter::once(&self.address)
            .chain(&self.dns)
            .chain((!self.gateway.is_empty()).then_some(&self.gateway))
        {
            let addr = address.parse::<IpAddr>().map_err(|_| BadAddress)?;
            if addr.is_ipv4() != v4 || !usable_address(addr) {
                return Err(BadAddress);
            }
        }
        Ok(())
    }
}

/// A driver confirmation only. Supplying this never requests an APN write,
/// makes a network connection or modifies routing.
#[derive(PartialEq, Eq)]
pub struct Context {
    pub request: Intent,
    pub slot: Slot,
    pub cid: u32,
    pub interface: String,
    pub role: String,
    pub confirmed: bool,
    pub isolated_routes: bool,
    pub apn: String,
    pub expires_at_ns: u64,
    pub v4: Option<Family>,
    pub v6: Option<Family>,
}

impl Context {
    fn validate(
        &self,
        session: &Session,
        now_ns: u64,
        internet: &str,
        ims: &str,
    ) -> Result<(), Unavailable> {
        if self.request != session.intent {
            return Err(StaleRequest);
        }
        if self.slot != Slot::One || self.slot != session.intent.binding.slot || self.role != "mms"
        {
            return Err(WrongRole);
        }
        if !(self.confirmed && self.isolated_routes) {
            return Err(NotReady);
        }
        if !(1..=MAX_LIFETIME_NS).contains(&self.expires_at_ns.saturating_sub(now_ns)) {
            return Err(ExpiredContext);
        }
        if !(4..=255).contains(&self.cid) {
            return Err(ReservedSession);
        }
        let name = self.interface.as_str();
        if !(1..=15).contains(&name.len())
            || name.starts_with('.')
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
            || [internet, ims, "lo"].contains(&name)
        {
            return Err(ReservedInterface);
        }
        if !self.apn.eq_ignore_ascii_case(&session.profile.apn) {
            return Err(WrongApn);
        }
        if self.v4.is_none() && self.v6.is_none() {
            return Err(NoAddress);
        }
        match session.profile.protocol {
            Protocol::Ip if self.v6.is_some() => return Err(WrongFamily),
            Protocol::Ipv6 if self.v4.is_some() => return Err(WrongFamily),
            _ => {}
        }
        if let Some(family) = &self.v4 {
            family.validate(true)?;
        }
        if let Some(family) = &self.v6 {
            family.validate(false)?;
        }
        Ok(())
    }
}

/// Properties for an independent MM bearer. The runtime supplies the empty
/// Stats map and maps each family's DNS entries to dns1..dns3 in order.
pub struct Bearer<'a> {
    pub interface: &'a str,
    pub apn: &'a str,
    pub v4: Option<&'a Family>,
    pub v6: Option<&'a Family>,
}

impl Bearer<'_> {
    pub const CONNECTED: bool = true;
    pub const APN_TYPE: u32 = MMS_APN_TYPE;
    pub const CONNECTION_ERROR: (&'static str, &'static str) = ("", "");
    pub const SUSPENDED: bool = false;
    pub const MULTIPLEXED: bool = false;
    pub const RELOAD_STATS_SUPPORTED: bool = false;
    pub const IP_TIMEOUT: u32 = 20;
    pub const BEARER_TYPE: u32 = 1;
    pub const PROFILE_ID: i32 = -1;
    pub fn ip_method(family: Option<&Family>) -> u32 {
        if family.is_some() {
            2
        } else {
            0
        }
    }
}

/// Call after normal interface/path/type validation. Use Connect for both
/// Connect and CreateBearer. Disconnect covers Disconnect and DeleteBearer.
pub enum Method<'a> {
    Bearer { primary: bool },
    Disconnect { all_or_primary: bool },
    Connect { apn_type: u32, apn: Option<&'a str> },
    Other,
}

/// Identity of one export attempt, distinct even on re-confirmation after
/// expiry of an earlier link in the same request.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ExportToken {
    intent: Intent,
    sequence: u64,
}

pub enum Event<'a> {
    Check(Registration<'a>),
    Confirm {
        registration: Registration<'a>,
        link: Box<Context>,
        internet: &'a str,
        ims: &'a str,
        path_in_use: bool,
    },
    Exported {
        registration: Registration<'a>,
        token: ExportToken,
        success: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Change {
    #[default]
    None,
    /// Read staged(token), export on the owner thread, then send Exported.
    Export(ExportToken),
    /// Export succeeded. Advertise the secondary bearer and capacity.
    Advertise,
    /// Update the properties of the already exported bearer.
    Refresh,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct Update {
    /// Apply first, even on errors. Withdraw binary SMS objects without
    /// consuming their sources, disconnect, advertise, and unexport.
    pub withdraw: bool,
    pub change: Change,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rejection {
    pub reason: Unavailable,
    pub withdraw: bool,
}

impl From<Rejection> for Error {
    fn from(rejection: Rejection) -> Self {
        rejection.reason.into()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    pub dev: u64,
    pub ino: u64,
    pub mtime_ns: i64,
    pub size: u64,
}

pub enum Collection<'a> {
    Sms,
    Held,
    Part(Incoming<'a>),
}

pub struct Incoming<'a> {
    token: ExportToken,
    file: FileId,
    stamp: Stamp,
    chunk: PushPart<'a>,
}

struct Link {
    token: ExportToken,
    context: Box<Context>,
}

#[derive(Default)]
pub struct State {
    generation: u64,
    last_serial: u64,
    request: Option<Session>,
    pending: Option<Link>,
    active: Option<Link>,
    exports: u64,
    old: BTreeSet<FileId>,
    held: BTreeMap<FileId, Stamp>,
}

impl State {
    pub fn intent(&self) -> Option<Intent> {
        self.request.as_ref().map(|session| session.intent)
    }

    pub fn profile(&self) -> Option<&Profile> {
        self.request.as_ref().map(|session| &session.profile)
    }

    pub fn roaming(&self) -> Option<bool> {
        self.request.as_ref().map(|session| session.roaming)
    }

    pub fn context(&self) -> Option<&Context> {
        self.active.as_ref().map(|link| link.context.as_ref())
    }

    fn properties<'a>(&'a self, context: &'a Context) -> Option<Bearer<'a>> {
        Some(Bearer {
            interface: &context.interface,
            apn: &self.profile()?.apn,
            v4: context.v4.as_ref(),
            v6: context.v6.as_ref(),
        })
    }

    pub fn staged(&self, token: ExportToken) -> Option<Bearer<'_>> {
        self.properties(
            &self
                .pending
                .as_ref()
                .filter(|link| link.token == token)?
                .context,
        )
    }

    pub fn published(&self) -> Option<Bearer<'_>> {
        self.properties(self.context()?)
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        self.active
            .as_ref()
            .or(self.pending.as_ref())
            .map(|link| link.context.expires_at_ns)
    }

    pub fn capacity(&self) -> u32 {
        1 + u32::from(self.active.is_some())
    }

    pub fn paths<'a>(
        &self,
        connected: bool,
        primary: &'a str,
        secondary: &'a str,
    ) -> impl Iterator<Item = &'a str> {
        connected
            .then_some(primary)
            .into_iter()
            .chain((connected && self.active.is_some()).then_some(secondary))
    }

    pub fn reserved(&self, method: Method<'_>) -> bool {
        match method {
            Method::Bearer { primary } => !primary,
            Method::Disconnect { all_or_primary } => !all_or_primary,
            Method::Connect { apn_type, apn } => {
                apn_type & MMS_APN_TYPE != 0
                    || self.profile().is_some_and(|profile| {
                        !profile.combined
                            && apn.is_some_and(|value| profile.apn.eq_ignore_ascii_case(value))
                    })
            }
            Method::Other => false,
        }
    }

    // A replacement may be observed while no MMS service is open. Remember
    // it even if profile selection fails, so a late begin cannot reopen the
    // previous card by picking a higher serial.
    fn note_generation(&mut self, binding: Binding) {
        if binding.slot == Slot::One && binding.generation > self.generation {
            self.generation = binding.generation;
            self.last_serial = 0;
        }
    }

    pub fn prepare(
        &mut self,
        binding: Binding,
        serial: u64,
        now_ns: u64,
        request: Request<'_>,
    ) -> Result<Intent, Unavailable> {
        if self.request.is_some() {
            return Err(InProgress);
        }
        if binding.slot != Slot::One || binding.generation == 0 {
            return Err(SimUnavailable);
        }
        self.note_generation(binding);
        if binding.generation != self.generation || serial <= self.last_serial {
            return Err(StaleRequest);
        }
        let registration = request.registration;
        let roaming = registration.roaming().ok_or(SimUnavailable)?;
        let profile = select_profile(registration.home, request.providers, request.apns, roaming)?;
        if !registration.distinct(&profile) {
            return Err(AmbiguousBearer);
        }
        self.old = request.existing.iter().copied().collect();
        self.held.retain(|file, _| self.old.contains(file));
        let intent = Intent { binding, serial };
        self.last_serial = serial;
        self.request = Some(Session {
            intent,
            profile,
            roaming,
            started_ns: now_ns,
        });
        Ok(intent)
    }

    fn reset(&mut self) -> Update {
        self.request = None;
        self.pending = None;
        self.old.clear();
        Update {
            withdraw: self.active.take().is_some(),
            change: Change::None,
        }
    }

    pub fn interrupt(&mut self, binding: Binding) -> Update {
        if self
            .intent()
            .is_some_and(|intent| intent.binding == binding)
        {
            self.reset()
        } else {
            Update::default()
        }
    }

    /// Check before scanning a spool, listing bearers, or at deadline.
    /// A stale callback for another slot or an old generation is inert.
    pub fn check(
        &mut self,
        binding: Binding,
        now_ns: u64,
        registration: Registration<'_>,
    ) -> Update {
        self.note_generation(binding);
        let Some(session) = &self.request else {
            return Update::default();
        };
        let owner = session.intent.binding;
        if binding.slot != owner.slot || binding.generation < owner.generation {
            return Update::default();
        }
        if binding != owner
            || registration.home != session.profile.home
            || !registration.distinct(&session.profile)
            || registration.roaming() != Some(session.roaming)
            || now_ns < session.started_ns
        {
            return self.reset();
        }
        if self
            .deadline_ns()
            .is_some_and(|deadline| now_ns >= deadline)
        {
            self.pending = None;
            return Update {
                withdraw: self.active.take().is_some(),
                change: Change::None,
            };
        }
        Update::default()
    }

    /// On a failed or stale Exported result the owner always removes its
    /// tentative export by its own token. Never remove a newer export.
    pub fn observe(
        &mut self,
        binding: Binding,
        now_ns: u64,
        event: Event<'_>,
    ) -> Result<Update, Rejection> {
        let stale = Rejection {
            reason: StaleRequest,
            withdraw: false,
        };
        match event {
            Event::Check(registration) => Ok(self.check(binding, now_ns, registration)),
            Event::Confirm {
                registration,
                link,
                internet,
                ims,
                path_in_use,
            } => {
                if self.intent() != Some(link.request) || binding != link.request.binding {
                    return Err(stale);
                }
                let mut update = self.check(binding, now_ns, registration);
                let reject = |reason| Rejection {
                    reason,
                    withdraw: update.withdraw,
                };
                let Some(session) = &self.request else {
                    return Err(reject(SimUnavailable));
                };
                if self.pending.is_some() {
                    return Err(reject(InProgress));
                }
                if self.context().is_some_and(|old| {
                    link.as_ref() != old && link.expires_at_ns <= old.expires_at_ns
                }) {
                    return Err(reject(StaleConfirmation));
                }
                if let Err(reason) = link.validate(session, now_ns, internet, ims) {
                    let reset = self.reset();
                    return Err(Rejection {
                        reason,
                        withdraw: reset.withdraw || update.withdraw,
                    });
                }
                if let Some(active) = &mut self.active {
                    if active.context.cid != link.cid || active.context.interface != link.interface
                    {
                        return Err(Rejection {
                            reason: LinkChanged,
                            withdraw: self.reset().withdraw,
                        });
                    }
                    active.context = link;
                    update.change = Change::Refresh;
                } else {
                    if path_in_use && !update.withdraw {
                        return Err(reject(PathInUse));
                    }
                    self.exports = self
                        .exports
                        .checked_add(1)
                        .ok_or_else(|| reject(ExportFailed))?;
                    let token = ExportToken {
                        intent: link.request,
                        sequence: self.exports,
                    };
                    self.pending = Some(Link {
                        token,
                        context: link,
                    });
                    update.change = Change::Export(token);
                }
                Ok(update)
            }
            Event::Exported {
                registration,
                token,
                success,
            } => {
                if binding != token.intent.binding
                    || self.pending.as_ref().map(|l| l.token) != Some(token)
                {
                    return Err(stale);
                }
                let mut update = self.check(binding, now_ns, registration);
                if self.request.is_none() {
                    return Err(Rejection {
                        reason: SimUnavailable,
                        withdraw: update.withdraw,
                    });
                }
                if self.pending.is_none() {
                    return Err(Rejection {
                        reason: ExpiredContext,
                        withdraw: update.withdraw,
                    });
                }
                if !success {
                    return Err(Rejection {
                        reason: ExportFailed,
                        withdraw: self.reset().withdraw,
                    });
                }
                self.active = self.pending.take();
                update.change = Change::Advertise;
                Ok(update)
            }
        }
    }

    /// Call after normal SMS decoding, before duplicate detection. Old
    /// sources must stay held across withdrawal until explicitly forgotten.
    pub fn collect<'a>(
        &mut self,
        binding: Binding,
        file: FileId,
        stamp: Stamp,
        raw: &'a [u8],
    ) -> Collection<'a> {
        if binding.slot != Slot::One {
            return Collection::Sms;
        }
        let current = self
            .intent()
            .is_some_and(|intent| intent.binding == binding);
        if !current && self.held.get(&file) != Some(&stamp) {
            return Collection::Sms;
        }
        let Some(chunk) = push_part(raw) else {
            return Collection::Sms;
        };
        if !current {
            return Collection::Held;
        }
        self.held.insert(file, stamp);
        if let Some(active) = self.active.as_ref().filter(|_| !self.old.contains(&file)) {
            return Collection::Part(Incoming {
                token: active.token,
                file,
                stamp,
                chunk,
            });
        }
        Collection::Held
    }

    pub fn deliver<'a>(
        &mut self,
        binding: Binding,
        now_ns: u64,
        registration: Registration<'_>,
        rows: Vec<Incoming<'a>>,
    ) -> (Update, Vec<Message<'a>>) {
        let update = self.check(binding, now_ns, registration);
        let Some(active) = self
            .active
            .as_ref()
            .filter(|link| link.token.intent.binding == binding)
        else {
            return (update, Vec::new());
        };
        let current = rows.into_iter().filter(|row| {
            row.token == active.token
                && self.held.get(&row.file) == Some(&row.stamp)
                && !self.old.contains(&row.file)
        });
        (
            update,
            messages(current.map(|row| (row.file, row.chunk, row.stamp.mtime_ns))).collect(),
        )
    }

    pub fn forget(&mut self, files: &[FileId]) {
        for file in files {
            self.held.remove(file);
            self.old.remove(file);
        }
    }
}
