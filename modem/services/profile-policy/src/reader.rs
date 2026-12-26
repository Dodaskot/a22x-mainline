use crate::{
    Binding, Choice, DevicePolicy, Error, Operation, Profile, Ranking, Row, MAX_CONNECTIONS,
};
use a22x_network_core::{nm::nm_caller, Slot, DEVICE_IDS};

pub const CALL_NS: u64 = 500_000_000;
pub const READ_NS: u64 = 3_000_000_000;
pub const DBUS: &str = "org.freedesktop.DBus";
pub const NM: &str = "org.freedesktop.NetworkManager";
pub const SETTINGS: &str = "/org/freedesktop/NetworkManager/Settings";

/// Tickets identify both the enclosing owner operation and one particular call.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Ticket {
    op: Operation,
    ordinal: u16,
}

impl Ticket {
    pub fn operation(self) -> Operation {
        self.op
    }
}

/// Dispatch each ticket once, always with NO_AUTO_START. Only the bus daemon
/// receives a well-known destination. All NM calls go to its observed owner.
pub enum Effect<'a> {
    GetNameOwner,
    ListConnections { owner: &'a str },
    GetSettings { owner: &'a str, path: &'a str },
}

pub struct Call<'a> {
    pub ticket: Ticket,
    pub deadline_ns: u64,
    pub effect: Effect<'a>,
}

/// Identity of the bus used for this callback, plus the actual reply sender.
pub enum Source<'a> {
    SameBus(&'a str),
    DifferentBus,
}

pub enum Reply<'a, S> {
    Owner(&'a str),
    Paths(&'a [&'a str]),
    Settings { profile: &'a Profile<'a>, stamp: S },
    Failed(Error),
}

pub struct Accepted {
    pub owner: Box<str>,
    pub choice: Choice<Box<str>>,
}

pub struct Decision {
    pub op: Operation,
    pub result: Result<Accepted, Error>,
}

impl Decision {
    /// Feed this to the matching pending ReadSettings completion exactly once.
    pub fn allowed(&self) -> bool {
        self.result.is_ok()
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Phase {
    Initial,
    Listing,
    Reading,
    Confirm,
    Closed,
}

struct Policy {
    device: Box<str>,
    home: Box<str>,
    roaming: bool,
}

impl Policy {
    fn view(&self) -> DevicePolicy<'_> {
        DevicePolicy {
            device: &self.device,
            home: &self.home,
            roaming: self.roaming,
        }
    }
}

/// A one-shot, timed ReadSettings operation. S must witness equality of the
/// complete typed GetSettings dictionary, including fields outside Profile.
/// Use a caller-held opaque equality token. Never substitute VersionId, the
/// projection, or a token that is constant across different replies.
pub struct ReadSettings<S> {
    ticket: Ticket,
    policy: Policy,
    pinned: Option<Slot>,
    attach: bool,
    phase: Phase,
    stop: u64,
    last: u64,
    owner: Box<str>,
    paths: Vec<Box<str>>,
    baseline: Vec<(Box<str>, S)>,
    first: Option<Choice<Option<usize>>>,
    changed: bool,
    count: usize,
    ranking: Ranking<usize>,
}

impl<S: Eq> ReadSettings<S> {
    /// Supply BOOTTIME nanoseconds and a fresh nonzero operation serial.
    pub fn start(op: Operation, now_ns: u64, policy: DevicePolicy<'_>) -> Result<Self, Error> {
        if op.binding.generation == 0 || op.serial == 0 || !policy.valid() {
            return Err(Error::InvalidArgs);
        }
        Ok(Self {
            ticket: Ticket { op, ordinal: 1 },
            policy: Policy {
                device: policy.device.into(),
                home: policy.home.into(),
                roaming: policy.roaming,
            },
            pinned: None,
            attach: false,
            phase: Phase::Initial,
            stop: now_ns.checked_add(READ_NS).ok_or(Error::Timeout)?,
            last: now_ns,
            owner: Box::default(),
            paths: Vec::new(),
            baseline: Vec::new(),
            first: None,
            changed: false,
            count: 0,
            ranking: Ranking::default(),
        })
    }

    /// Read both complete GSM snapshots, admitting only an explicitly
    /// matched device and interface pair for this operation's slot.
    pub fn start_pinned(
        op: Operation,
        now_ns: u64,
        policy: DevicePolicy<'_>,
    ) -> Result<Self, Error> {
        if policy.device != DEVICE_IDS[op.binding.slot as usize] {
            return Err(Error::InvalidArgs);
        }
        let mut read = Self::start(op, now_ns, policy)?;
        read.pinned = Some(op.binding.slot);
        Ok(read)
    }

    /// As `start_pinned`, for the attach profile of the carrier table. The
    /// connections can forbid it, but the card needs none of its own.
    pub fn start_attach(
        op: Operation,
        now_ns: u64,
        policy: DevicePolicy<'_>,
    ) -> Result<Self, Error> {
        let mut read = Self::start_pinned(op, now_ns, policy)?;
        read.attach = true;
        Ok(read)
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        (self.phase != Phase::Closed).then_some(self.last.saturating_add(CALL_NS).min(self.stop))
    }

    pub fn effect(&self) -> Option<Call<'_>> {
        let deadline_ns = self.deadline_ns()?;
        let owner = &self.owner;
        let effect = match self.phase {
            Phase::Initial | Phase::Confirm => Effect::GetNameOwner,
            Phase::Listing => Effect::ListConnections { owner },
            Phase::Reading => Effect::GetSettings {
                owner,
                path: self.paths.last()?,
            },
            Phase::Closed => return None,
        };
        Some(Call {
            ticket: self.ticket,
            deadline_ns,
            effect,
        })
    }

    pub fn close(&mut self) {
        self.phase = Phase::Closed;
        self.baseline.clear();
        self.paths.clear();
        self.policy.device = Box::default();
        self.policy.home = Box::default();
        self.owner = Box::default();
        self.first = None;
        self.ranking = Ranking::default();
    }

    pub fn interrupt(&mut self, binding: Binding) {
        if binding == self.ticket.op.binding {
            self.close()
        }
    }

    fn complete(&mut self, result: Result<Accepted, Error>) -> Decision {
        self.close();
        Decision {
            op: self.ticket.op,
            result,
        }
    }

    /// Call when the timer fires. Reversed clock observations are terminal.
    pub fn expire(&mut self, now_ns: u64) -> Option<Decision> {
        let deadline = self.deadline_ns()?;
        if now_ns < self.last {
            Some(self.complete(Err(Error::Stale)))
        } else if now_ns >= deadline {
            Some(self.complete(Err(Error::Timeout)))
        } else {
            None
        }
    }

    /// A mismatched or replayed ticket has no effect. Every other failure
    /// terminates the operation and yields a single negative decision.
    pub fn advance(
        &mut self,
        ticket: Ticket,
        now_ns: u64,
        source: Source<'_>,
        reply: Reply<'_, S>,
    ) -> Result<Option<Decision>, Error> {
        if self.phase == Phase::Closed || ticket != self.ticket {
            return Err(Error::Stale);
        }
        if let Some(done) = self.expire(now_ns) {
            return Ok(Some(done));
        }
        match self.receive(source, reply) {
            Ok(None) => {
                self.last = now_ns;
                // Two lists, at most 2 * 128 reads and three owner checks.
                self.ticket.ordinal += 1;
                Ok(None)
            }
            Ok(Some(accepted)) => Ok(Some(self.complete(Ok(accepted)))),
            Err(e) => Ok(Some(self.complete(Err(e)))),
        }
    }

    fn receive(
        &mut self,
        source: Source<'_>,
        reply: Reply<'_, S>,
    ) -> Result<Option<Accepted>, Error> {
        let Source::SameBus(sender) = source else {
            return Err(Error::Stale);
        };
        if let Reply::Failed(e) = reply {
            return Err(e);
        }
        match self.phase {
            Phase::Initial | Phase::Confirm if sender != DBUS => return Err(Error::Stale),
            Phase::Listing | Phase::Reading if !nm_caller(sender, &self.owner) => {
                return Err(Error::Stale)
            }
            _ => (),
        }
        match (self.phase, reply) {
            (Phase::Initial, Reply::Owner(owner)) if owner.starts_with(':') => {
                self.owner = owner.into();
                self.phase = Phase::Listing;
            }
            (Phase::Listing, Reply::Paths(paths)) => {
                if paths.len() > MAX_CONNECTIONS {
                    return Err(Error::TooMany);
                }
                if paths.is_empty() && !self.attach {
                    return Err(Error::Protocol);
                }
                self.paths
                    .extend(paths.iter().map(|&p| Box::<str>::from(p)));
                self.paths.sort_unstable_by(|a, b| b.cmp(a));
                if self.paths.windows(2).any(|p| p[0] == p[1]) {
                    return Err(Error::Protocol);
                }
                self.phase = if self.paths.is_empty() {
                    Phase::Confirm
                } else {
                    Phase::Reading
                };
            }
            (Phase::Reading, Reply::Settings { profile, stamp }) => {
                let path = self.paths.pop().ok_or(Error::Protocol)?;
                if profile.connection.kind.ok_or(Error::Protocol)? == "gsm" {
                    self.ranking.push(
                        self.count,
                        Row {
                            path: &path,
                            profile: *profile,
                        },
                        self.policy.view().context(),
                        self.pinned,
                    );
                    if self.first.is_none() {
                        self.baseline.push((path, stamp));
                    } else if !self
                        .baseline
                        .get(self.count)
                        .is_some_and(|(p, s)| p == &path && s == &stamp)
                    {
                        // Match policy_read's full second traversal and final
                        // owner check even if a changed row cannot be selected.
                        self.changed = true;
                    }
                    self.count += 1;
                }
                if self.paths.is_empty() {
                    self.phase = Phase::Confirm
                }
            }
            (Phase::Confirm, Reply::Owner(owner)) => {
                if owner != self.owner.as_ref() || self.changed {
                    return Err(Error::Stale);
                }
                let ranking = std::mem::take(&mut self.ranking);
                let ctx = self.policy.view().context();
                let choice = if self.attach {
                    ranking.finish_attach(ctx)
                } else {
                    ranking.finish(ctx, true).map(Choice::some)
                }
                .map_err(|_| Error::Rejected)?;
                if let Some(first) = self.first {
                    if self.count != self.baseline.len() || first != choice {
                        return Err(Error::Stale);
                    }
                    let path = match choice.path {
                        Some(row) => {
                            let (path, _) = self.baseline.get_mut(row).ok_or(Error::Protocol)?;
                            std::mem::take(path)
                        }
                        None => Box::default(),
                    };
                    return Ok(Some(Accepted {
                        owner: std::mem::take(&mut self.owner),
                        choice: Choice {
                            kind: choice.kind,
                            path,
                            home_only: choice.home_only,
                        },
                    }));
                }
                self.first = Some(choice);
                self.count = 0;
                self.phase = Phase::Listing;
            }
            _ => return Err(Error::Protocol),
        }
        if self.phase == Phase::Reading && !self.paths.last().is_some_and(|p| valid_path(p)) {
            return Err(Error::Protocol);
        }
        Ok(None)
    }
}

fn valid_path(path: &str) -> bool {
    path.strip_prefix(SETTINGS)
        .and_then(|s| s.strip_prefix('/'))
        .is_some_and(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
}
