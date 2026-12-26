//! Registration controller. The owner executes each effect exactly once.
//! Only a correlated positive network grant followed by CP acceptance may
//! publish the registered state. The bearer and registration have distinct IDs.
use crate::{
    marker::{Bound, Marker, Store},
    session::{same_session, Network, Session},
    Binding, Clock, Error, SECOND,
};
use std::net::Ipv6Addr;

pub const EXPIRES: u32 = 7200;
/// Leave a full half-range for the lifetime of one worker, including
/// confirmations, refreshes and withdrawal. Reject an exhausted binding.
pub const MAX_TICKET_FLOOR: u64 = u64::MAX / 2;
pub const RETRY: [u64; 6] = [30, 60, 120, 300, 600, 900];
/// A card which the network has never accepted since the start of this
/// owner has these tries and then one an hour. Its operator may have no IMS
/// at all, or not for this card. A new bearer still starts at once.
pub const UNKNOWN_CARD: u64 = 3600;
pub const CHECK: u64 = 10 * SECOND;
pub const READY_RADIO_RECHECK: u64 = SECOND / 10;
const GRACE: u64 = 45;
const TRANSACTION: u64 = 32;

pub fn refresh_delay_ns(seconds: u32) -> Result<u64, Error> {
    if seconds == 0 {
        return Err(Error::Protocol);
    }
    let life = u64::from(seconds) * SECOND;
    Ok((life / 2).min(life.saturating_sub(600 * SECOND).max(60 * SECOND)))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Loss {
    Deactivated,
    Rejected,
    Unregistered,
}
impl Loss {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Deactivated => "deactivated",
            Self::Rejected => "rejected",
            Self::Unregistered => "unregistered",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reason {
    Stopped,
    NoRegistration,
    Expired,
    RefreshFailed,
    SessionChanged,
    SessionLost,
    Error,
    Removed(Loss),
}
impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::NoRegistration => "no-registration",
            Self::Expired => "registration-expired",
            Self::RefreshFailed => "refresh-failed",
            Self::SessionChanged => "session-changed",
            Self::SessionLost => "session-lost",
            Self::Error => "error",
            Self::Removed(Loss::Deactivated) => "reg-deactivated",
            Self::Removed(Loss::Rejected) => "reg-rejected",
            Self::Removed(Loss::Unregistered) => "reg-unregistered",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Initial,
    Refresh,
    Confirm,
    Withdraw,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Ticket {
    pub owner: Binding,
    pub serial: u64,
    pub kind: Kind,
}
#[derive(Clone, Copy)]
pub struct Grant {
    pub lifetime: u32,
    pub peer: Ipv6Addr,
    /// The registrar supplied one unambiguous public identity.
    pub sole_aor: bool,
    /// Presence of a valid default public identity enables reg-event.
    pub subscribe: bool,
}
#[derive(Clone, Copy)]
pub enum ResultOf {
    Granted(Grant),
    Confirmed,
    Withdrawn,
    Refused,
    /// This phone could not do it just now, and nothing has left it. What
    /// the network granted before still stands.
    Later,
    /// Ambiguous execution. Do not retry on the same bearer.
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Lease {
    Radio,
    Exchange,
    Release,
}

pub enum Action {
    ApplicationStart,
    ClearRegistered,
    /// A positive request has a durable unknown marker before this effect.
    Exchange {
        ticket: Ticket,
        session: Session,
        requested: u32,
        deadline_ns: u64,
    },
    /// Order is critical. SUBSCRIBE precedes the CP registration request.
    Subscribe {
        epoch: u64,
    },
    Confirm {
        ticket: Ticket,
        deadline_ns: u64,
    },
    Registered {
        epoch: u64,
    },
    Unregistered {
        epoch: u64,
        reason: Reason,
    },
    CancelExchange {
        ticket: Ticket,
    },
    /// Keep a removed binding's NOTIFY reader alive until drain closure.
    Close {
        epoch: u64,
        stopped: bool,
    },
    Lease(Lease),
    MarkerFault,
}

#[derive(Clone, Copy)]
enum Phase {
    Idle,
    Starting,
    Online,
    Drain { loss: Loss, until: u64 },
    Leaving(Reason),
    Stopped,
}
#[derive(Clone, Copy)]
struct Pending {
    ticket: Ticket,
    deadline_ns: u64,
}

/// All transitions are synchronous and pure apart from the injected marker.
/// A single pending registration operation never blocks dialog dispatch.
pub struct State<S> {
    owner: Binding,
    marker: Marker<S>,
    phase: Phase,
    serial: u64,
    epoch: u64,
    last: Clock,
    network: Network,
    session: Option<Session>,
    peer: Option<Ipv6Addr>,
    sole_aor: bool,
    pending: Option<Pending>,
    first: bool,
    until: u64,
    refresh: u64,
    /// How often in a row this phone itself has put the renewal off.
    put_off: u32,
    /// When a sleeping phone may be woken for it all the same.
    rouse: u64,
    cs_until: Option<u64>,
    radio_check: Option<u64>,
    marker_check: u64,
    lease: Option<Lease>,
    failures: usize,
    /// The network has accepted this card at least once.
    accepted: bool,
    retry: u64,
    checked: Option<u64>,
    hold: Option<Session>,
    /// An ambiguous operation remains fenced when only a backup proxy
    /// changes. A different local bearer is required for a new attempt.
    uncertain: bool,
    next_initial: u64,
    deactivations: usize,
    last_deactivation: Option<u64>,
    stopping: bool,
}

impl<S: Store> State<S> {
    pub fn new(owner: Binding, clock: Clock, store: S) -> std::io::Result<Self> {
        Self::after_ticket(owner, clock, store, 0)
    }

    pub(crate) fn after_ticket(
        owner: Binding,
        clock: Clock,
        store: S,
        floor: u64,
    ) -> std::io::Result<Self> {
        if owner.generation == 0 || floor > MAX_TICKET_FLOOR {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        Ok(Self {
            owner,
            marker: Marker::new(store, owner.slot, clock.boot_ns)?,
            phase: Phase::Idle,
            serial: floor,
            epoch: 0,
            last: clock,
            network: Network::default(),
            session: None,
            peer: None,
            sole_aor: false,
            pending: None,
            first: true,
            until: 0,
            refresh: 0,
            put_off: 0,
            rouse: 0,
            cs_until: None,
            radio_check: None,
            marker_check: 0,
            lease: None,
            failures: 0,
            accepted: false,
            retry: 0,
            checked: None,
            hold: None,
            uncertain: false,
            next_initial: 0,
            deactivations: 0,
            last_deactivation: None,
            stopping: false,
        })
    }

    pub fn owner(&self) -> Binding {
        self.owner
    }
    pub fn epoch(&self) -> u64 {
        self.epoch
    }
    pub fn marker(&self) -> &Marker<S> {
        &self.marker
    }
    pub fn online(&self) -> bool {
        matches!(self.phase, Phase::Online)
    }
    pub fn stopped(&self) -> bool {
        matches!(self.phase, Phase::Stopped)
    }
    pub fn stopping(&self) -> bool {
        self.stopping
    }
    pub fn binding_loss(&self) -> Option<Loss> {
        match self.phase {
            Phase::Drain { loss, .. } => Some(loss),
            _ => None,
        }
    }
    pub fn pending(&self) -> Option<Ticket> {
        self.pending.map(|p| p.ticket)
    }
    pub fn valid_until(&self) -> Option<u64> {
        self.online().then_some(self.until)
    }
    /// Arm on a durable positive grant, before the local registration
    /// receipt. This does not open the registration or call admission gates.
    pub fn alarm_ns(&self) -> Option<u64> {
        let granted = match self.pending {
            Some(p) => {
                p.ticket.kind == Kind::Confirm
                    && self.last.boot_ns < p.deadline_ns
                    && self.network.lte
                    && self.same()
            }
            None => self.online(),
        };
        // The short pauses after a "not now" are for a phone which is awake.
        let at = if self.put_off > 0 {
            self.rouse
        } else {
            self.refresh
        };
        (granted && at < self.until && at > self.last.boot_ns).then_some(at)
    }

    fn same(&self) -> bool {
        same_session(self.session, self.network.session, self.peer)
    }
    pub fn usable(&self) -> bool {
        self.online()
            && self.last.boot_ns < self.until
            && self.cs_until.is_none_or(|t| self.last.boot_ns < t)
            && self.network.lte
            && self.same()
    }
    fn radio_gap(&mut self, clock: Clock) {
        // The first missing LTE sample starts the bound. A renewal received
        // while offline can shorten that window but must never extend it.
        let deadline = self.cs_until.unwrap_or_else(|| clock.after(GRACE));
        self.cs_until = Some(deadline.min(self.until));
    }
    pub(crate) fn check(&mut self, binding: Binding, clock: Clock) -> Result<(), Error> {
        if binding != self.owner
            || clock.boot_ns < self.last.boot_ns
            || clock.mono_ns < self.last.mono_ns
        {
            return Err(Error::Stale);
        }
        self.last = clock;
        Ok(())
    }

    fn issue(&mut self, kind: Kind, deadline_ns: u64) -> Ticket {
        // At one exchange per nanosecond this cannot wrap within a u64 clock.
        self.serial += 1;
        let ticket = Ticket {
            owner: self.owner,
            serial: self.serial,
            kind,
        };
        self.pending = Some(Pending {
            ticket,
            deadline_ns,
        });
        ticket
    }
    fn exchange(&mut self, session: Session, kind: Kind, out: &mut Vec<Action>) {
        let deadline_ns = match kind {
            Kind::Initial => self.last.after(2 * TRANSACTION),
            Kind::Refresh => self.last.after(TRANSACTION).min(self.until),
            Kind::Withdraw => self.last.after(TRANSACTION),
            Kind::Confirm => unreachable!("confirmation is a local action"),
        };
        let ticket = self.issue(kind, deadline_ns);
        if kind == Kind::Initial {
            self.epoch = ticket.serial;
        }
        let requested = if kind == Kind::Withdraw { 0 } else { EXPIRES };
        out.push(Action::Exchange {
            ticket,
            session,
            requested,
            deadline_ns,
        });
    }
    fn wake(&mut self, wanted: Option<Lease>, out: &mut Vec<Action>) {
        if self.lease != wanted {
            self.lease = wanted;
            out.push(Action::Lease(wanted.unwrap_or(Lease::Release)));
        }
    }
    fn release(&mut self, out: &mut Vec<Action>) {
        self.wake(None, out);
        self.cs_until = None;
        self.radio_check = None;
        self.until = 0;
    }
    fn unregister(&mut self, reason: Reason, out: &mut Vec<Action>) {
        // A setup ticket must be revoked before reporting failed setup. An
        // online refresh instead follows the public loss and lease release.
        // Remove either ticket now, before any withdrawal can be issued.
        let refresh = self.pending.filter(|p| p.ticket.kind == Kind::Refresh);
        if refresh.is_some() {
            self.pending = None;
        } else {
            self.cancel_pending(out);
        }
        self.release(out);
        out.push(Action::Unregistered {
            epoch: self.epoch,
            reason,
        });
        if let Some(p) = refresh {
            out.push(Action::CancelExchange { ticket: p.ticket });
        }
    }

    fn finish_marker(&mut self, removed: bool, out: &mut Vec<Action>) {
        if self.marker.finish(self.last.boot_ns, removed).is_err() {
            out.push(Action::MarkerFault);
        }
    }

    fn close(&mut self, out: &mut Vec<Action>) {
        let reason = match self.phase {
            Phase::Leaving(reason) => Some(reason),
            _ => None,
        };
        self.cancel_pending(out);
        self.release(out);
        out.push(Action::Close {
            epoch: self.epoch,
            stopped: self.stopping,
        });
        self.phase = if self.stopping {
            Phase::Stopped
        } else {
            Phase::Idle
        };
        self.peer = None;
        self.session = None;
        self.sole_aor = false;
        // A bearer change detected by upkeep has just consumed a radio
        // sample. Keep its monotonic cadence across Close. Otherwise the
        // next tick could issue Initial before the MM owner sees cleanup.
        // Draining a removed binding explicitly resets the sample.
        if reason != Some(Reason::SessionChanged) {
            self.checked = None;
        }
        self.retry = 0;
        if let Some(reason) = reason {
            if !matches!(
                reason,
                Reason::SessionChanged | Reason::Expired | Reason::Stopped
            ) {
                let last = if self.accepted {
                    RETRY[RETRY.len() - 1]
                } else {
                    UNKNOWN_CARD
                };
                let delay = RETRY.get(self.failures).copied().unwrap_or(last);
                self.retry = self.last.after(delay);
            }
            self.failures = self.failures.saturating_add(1);
        }
    }

    fn lost(&mut self, reason: Reason, out: &mut Vec<Action>) {
        if matches!(self.phase, Phase::Drain { .. }) {
            self.close(out);
            return;
        }
        if !matches!(self.phase, Phase::Online | Phase::Starting) {
            return;
        }
        self.phase = Phase::Leaving(reason);
        self.unregister(reason, out);
        if self.marker.current() != Bound::Clear {
            if self.network.lte && self.same() {
                if let Some(session) = self.session {
                    self.exchange(session, Kind::Withdraw, out);
                    return;
                }
            }
            self.finish_marker(false, out);
        }
        self.close(out);
    }

    fn begin(&mut self, session: Session, kind: Kind, out: &mut Vec<Action>) {
        if kind == Kind::Initial {
            if self.first {
                self.first = false;
                out.push(Action::ApplicationStart);
            }
            out.push(Action::ClearRegistered);
            self.session = Some(session);
            self.phase = Phase::Starting;
        }
        if self.marker.begin(self.last.boot_ns).is_err() {
            out.push(Action::MarkerFault);
            self.lost(
                if kind == Kind::Initial {
                    Reason::NoRegistration
                } else {
                    Reason::RefreshFailed
                },
                out,
            );
            return;
        }
        self.exchange(session, kind, out);
        if kind == Kind::Refresh {
            self.wake(Some(Lease::Exchange), out);
        }
    }

    fn failed(&mut self, kind: Kind, unknown: bool, out: &mut Vec<Action>) {
        if unknown {
            self.uncertain = true;
            self.hold = self.session;
        }
        match kind {
            Kind::Initial | Kind::Confirm => self.lost(Reason::NoRegistration, out),
            Kind::Refresh => self.lost(Reason::RefreshFailed, out),
            Kind::Withdraw => {
                self.finish_marker(false, out);
                self.close(out);
            }
        }
    }

    // Timer delivery and a late completion can race in the owner's queue.
    // Neither may revive an expired grant or clear its uncertainty fence.
    fn timed_out(&mut self, kind: Kind, out: &mut Vec<Action>) {
        if kind == Kind::Refresh && self.last.boot_ns >= self.until {
            self.uncertain = true;
            self.hold = self.session;
            self.lost(Reason::Expired, out);
        } else {
            self.failed(kind, true, out);
        }
    }

    pub fn complete(
        &mut self,
        ticket: Ticket,
        clock: Clock,
        result: ResultOf,
        out: &mut Vec<Action>,
    ) -> Result<(), Error> {
        self.complete_for(ticket, clock, result, false, out)
    }

    pub(crate) fn complete_for(
        &mut self,
        ticket: Ticket,
        clock: Clock,
        result: ResultOf,
        voice: bool,
        out: &mut Vec<Action>,
    ) -> Result<(), Error> {
        let Some(pending) = self.pending.filter(|p| p.ticket == ticket) else {
            return Err(Error::Stale);
        };
        self.check(ticket.owner, clock)?;
        if clock.boot_ns >= pending.deadline_ns {
            self.timed_out(ticket.kind, out);
            return Ok(());
        }
        match (ticket.kind, result) {
            (Kind::Initial | Kind::Refresh, ResultOf::Granted(grant)) => {
                self.pending = None;
                if !self.session.is_some_and(|s| s.contains(grant.peer))
                    || grant.lifetime == 0
                    || (grant.sole_aor && !grant.subscribe)
                {
                    self.failed(ticket.kind, true, out);
                    return Ok(());
                }
                self.put_off = 0;
                let keep_idle = ticket.kind == Kind::Refresh
                    && !voice
                    && self.same()
                    && self.peer == Some(grant.peer);
                self.peer = Some(grant.peer);
                self.sole_aor = grant.sole_aor;
                self.until = clock.after(u64::from(grant.lifetime));
                self.refresh = clock
                    .boot_ns
                    .saturating_add(refresh_delay_ns(grant.lifetime)?);
                if self.marker.confirmed(clock.boot_ns, self.until).is_err() {
                    out.push(Action::MarkerFault);
                    self.failed(ticket.kind, false, out);
                    return Ok(());
                }
                self.wake(None, out);
                if !self.same()
                    || self.cs_until.is_some_and(|t| clock.boot_ns >= t)
                    || (!self.network.lte && !keep_idle)
                {
                    self.lost(Reason::SessionChanged, out);
                } else if !self.network.lte {
                    // This is a confirmed refresh of the current path. Keep
                    // the idle binding, with incoming admission still closed.
                    self.radio_gap(clock);
                } else if ticket.kind == Kind::Initial {
                    if grant.subscribe {
                        out.push(Action::Subscribe { epoch: self.epoch });
                    }
                    let deadline_ns = clock.after(TRANSACTION).min(self.until);
                    let ticket = self.issue(Kind::Confirm, deadline_ns);
                    out.push(Action::Confirm {
                        ticket,
                        deadline_ns,
                    });
                }
            }
            (Kind::Confirm, ResultOf::Confirmed) => {
                self.pending = None;
                if self.same() && self.network.lte {
                    self.phase = Phase::Online;
                    self.failures = 0;
                    self.accepted = true;
                    out.push(Action::Registered { epoch: self.epoch });
                } else {
                    self.lost(Reason::SessionChanged, out);
                }
            }
            (Kind::Withdraw, ResultOf::Withdrawn) => {
                self.pending = None;
                self.finish_marker(true, out);
                self.close(out);
            }
            // On 24.12. such a refusal of our own service ended a sound
            // registration, one hour old. It lasts until its own end, and
            // there is half of its time left for the renewal.
            (Kind::Refresh, ResultOf::Later) if clock.boot_ns < self.until => {
                self.pending = None;
                if self.marker.confirmed(clock.boot_ns, self.until).is_err() {
                    out.push(Action::MarkerFault);
                    self.failed(ticket.kind, false, out);
                    return Ok(());
                }
                self.wake(None, out);
                self.refresh = clock.after(1 << self.put_off.min(5));
                self.put_off = self.put_off.saturating_add(1);
                // Asleep, it waits for half of the time which is left. That
                // is a handful of wakes until the end of the grant.
                let left = self.until - clock.boot_ns;
                self.rouse = if left > 120 * SECOND {
                    clock.boot_ns + left / 2
                } else {
                    0
                };
            }
            (_, ResultOf::Unknown | ResultOf::Refused | ResultOf::Later) => {
                self.pending = None;
                self.failed(ticket.kind, matches!(result, ResultOf::Unknown), out);
            }
            _ => return Err(Error::Protocol),
        }
        Ok(())
    }

    fn cancel_pending(&mut self, out: &mut Vec<Action>) {
        if let Some(p) = self.pending.take() {
            out.push(Action::CancelExchange { ticket: p.ticket });
        }
    }

    /// The subscription engine has already answered NOTIFY and checked the
    /// normalized URI. Multiple public identities cannot revoke all calls.
    pub fn removed(
        &mut self,
        owner: Binding,
        epoch: u64,
        clock: Clock,
        event: Loss,
        aor_matches: bool,
        out: &mut Vec<Action>,
    ) -> Result<(), Error> {
        if epoch != self.epoch
            || !(self.online() || self.pending().is_some_and(|p| p.kind == Kind::Confirm))
        {
            return Err(Error::Stale);
        }
        self.check(owner, clock)?;
        if !self.sole_aor || !aor_matches {
            return Ok(());
        }
        self.phase = Phase::Drain {
            loss: event,
            until: clock.after(TRANSACTION),
        };
        self.unregister(Reason::Removed(event), out);
        self.finish_marker(true, out);
        if event == Loss::Deactivated {
            if self
                .last_deactivation
                .is_none_or(|t| clock.boot_ns - t >= 1800 * SECOND)
            {
                self.deactivations = 0;
            }
            self.next_initial = if self.deactivations == 0 {
                clock.boot_ns
            } else {
                clock.after(RETRY[(self.deactivations - 1).min(RETRY.len() - 1)])
            };
            self.deactivations = self.deactivations.saturating_add(1);
            self.last_deactivation = Some(clock.boot_ns);
        } else {
            self.hold = self.session;
        }
        Ok(())
    }

    /// Update the gate before processing commands, even when upkeep is not due.
    pub fn sample(&mut self, owner: Binding, clock: Clock, current: Network) -> Result<(), Error> {
        self.check(owner, clock)?;
        if self.network != current {
            self.checked = None;
        }
        self.network = current;
        if self.online() && self.same() && !current.lte {
            self.radio_gap(clock);
        }
        Ok(())
    }

    pub fn tick(
        &mut self,
        owner: Binding,
        clock: Clock,
        voice: bool,
        out: &mut Vec<Action>,
    ) -> Result<(), Error> {
        self.check(owner, clock)?;
        let now = clock.boot_ns;
        if self.radio_check.is_some_and(|t| t <= now) {
            self.radio_check = None;
        }
        // A failed prior-expiry write must not be overwritten by begin()
        // in this turn. Never hold up an existing transaction timeout or
        // a real loss. A due renewal gets the same bounded idle recheck.
        if now >= self.marker_check {
            self.marker_check = if self.marker.expire_prior(now).is_err() {
                out.push(Action::MarkerFault);
                now.saturating_add(if self.online() {
                    READY_RADIO_RECHECK
                } else {
                    CHECK / 2
                })
            } else {
                0
            };
        }
        if let Some(p) = self.pending.filter(|p| p.deadline_ns <= now) {
            self.timed_out(p.ticket.kind, out);
            return Ok(());
        }
        let interval = if voice { CHECK / 2 } else { CHECK };
        let since = self.checked.map_or(u64::MAX, |last| clock.mono_ns - last);
        match self.phase {
            Phase::Stopped | Phase::Leaving(_) => return Ok(()),
            Phase::Starting => {
                if !self.same() || !self.network.lte {
                    self.lost(Reason::SessionChanged, out);
                }
                return Ok(());
            }
            Phase::Drain { until, .. } => {
                if self.same() && self.network.lte && (voice || now < until) {
                    return Ok(());
                }
                self.close(out);
                if voice {
                    return Ok(());
                }
            }
            Phase::Online => {
                if now >= self.until {
                    self.lost(Reason::Expired, out);
                    return Ok(());
                }
                let due = now >= self.refresh.max(self.marker_check) && self.pending.is_none();
                if self.cs_until.is_some() || due || since >= interval {
                    self.checked = Some(clock.mono_ns);
                    if !self.same() || self.cs_until.is_some_and(|t| now >= t) {
                        self.lost(
                            if voice {
                                Reason::SessionLost
                            } else {
                                Reason::SessionChanged
                            },
                            out,
                        );
                        return Ok(());
                    }
                    if !self.network.lte {
                        if voice {
                            self.lost(Reason::SessionLost, out);
                            return Ok(());
                        }
                        self.radio_gap(clock);
                        if due {
                            self.wake(Some(Lease::Radio), out);
                        }
                        return Ok(());
                    }
                    self.cs_until = None;
                }
                if due {
                    if let Some(session) = self.session {
                        self.begin(session, Kind::Refresh, out);
                    }
                }
                return Ok(());
            }
            Phase::Idle => {}
        }
        if let Some(held) = self.hold {
            if self
                .network
                .session
                .is_none_or(|s| s == held || (self.uncertain && s.local() == held.local()))
            {
                return Ok(());
            }
            self.hold = None;
            self.uncertain = false;
        }
        if now < self.next_initial
            || now < self.marker_check
            || now < self.retry
            || (self.checked.is_some() && since < CHECK / 2)
        {
            return Ok(());
        }
        self.checked = Some(clock.mono_ns);
        if self.network.lte {
            if let Some(session) = self.network.session {
                self.begin(session, Kind::Initial, out);
            }
        }
        Ok(())
    }

    pub fn fail(
        &mut self,
        owner: Binding,
        clock: Clock,
        out: &mut Vec<Action>,
    ) -> Result<(), Error> {
        self.check(owner, clock)?;
        self.lost(Reason::Error, out);
        Ok(())
    }

    pub(crate) fn session_lost(
        &mut self,
        owner: Binding,
        clock: Clock,
        out: &mut Vec<Action>,
    ) -> Result<(), Error> {
        self.check(owner, clock)?;
        if self.online() {
            self.lost(Reason::SessionLost, out);
        }
        Ok(())
    }

    /// A readable input can precede LTE visibility. Mute the already-readable
    /// descriptor and wait only on control/timer until the 100 ms recheck.
    pub fn reader_ready(&mut self, owner: Binding, clock: Clock) -> Result<bool, Error> {
        self.check(owner, clock)?;
        let ready = self.usable() || self.binding_loss().is_some();
        self.radio_check = if !ready && self.online() {
            Some(clock.boot_ns.saturating_add(READY_RADIO_RECHECK))
        } else {
            None
        };
        Ok(ready)
    }

    pub fn stop(
        &mut self,
        owner: Binding,
        clock: Clock,
        out: &mut Vec<Action>,
    ) -> Result<(), Error> {
        self.check(owner, clock)?;
        self.stopping = true;
        match self.phase {
            Phase::Idle => self.phase = Phase::Stopped,
            Phase::Stopped | Phase::Leaving(_) => {}
            _ => self.lost(Reason::Stopped, out),
        }
        Ok(())
    }

    /// The loop takes the minimum with every companion engine's own deadline.
    pub fn deadline_ns(&self, voice: bool) -> Option<u64> {
        let clock = self.last;
        let now = clock.boot_ns;
        let next_check = |period: u64| {
            self.checked.map_or(now, |t| {
                now.saturating_add(period.saturating_sub(clock.mono_ns - t))
            })
        };
        let mut due = match self.phase {
            Phase::Stopped => return None,
            Phase::Idle if self.hold.is_some() => clock.after(5),
            Phase::Idle => next_check(CHECK / 2)
                .max(self.retry)
                .max(self.marker_check)
                .max(self.next_initial)
                .min(clock.after(5)),
            Phase::Starting | Phase::Leaving(_) => clock.after(10),
            Phase::Drain { until, .. } => {
                if voice {
                    clock.after(5)
                } else {
                    until.min(clock.after(10))
                }
            }
            Phase::Online => {
                let mut next = next_check(if voice { CHECK / 2 } else { CHECK }).min(self.until);
                if let Some(grace) = self.cs_until {
                    next = next.min(grace);
                    if self.lease == Some(Lease::Radio) {
                        next = next.min(clock.after(1));
                    } else if self.pending.is_none() {
                        next = next.min(self.refresh.max(self.marker_check));
                    }
                } else if self.pending.is_none() {
                    next = next.min(self.refresh.max(self.marker_check));
                }
                next
            }
        };
        if let Some(p) = self.pending {
            due = due.min(p.deadline_ns);
        }
        if let Some(t) = self.radio_check {
            due = due.min(t);
        }
        if let Bound::Until(t) = self.marker.prior() {
            if t > now {
                due = due.min(t);
            }
        }
        Some(due)
    }
}
