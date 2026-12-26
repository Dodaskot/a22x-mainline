//! Bring a dormant second line online once per confirmed driver run.
//! No operation in this module selects a data SIM, enters a PIN, changes a
//! setting, or publishes registration. Only new observations can do that.
use super::{
    clocks, primary::Primary, profile::Service, Binding, Clocks, Context, Error, Node, Observation,
    Result, Slot, Snapshot, Wake, Work,
};
use crate::transport::{Exclusive, Secondary};
use a22x_profile_primary::owner::Settings;
use a22x_profile_primary::secondary::{
    normal::{Check, Normal},
    DomainChange, Initial, Line, BOOT_NS, QUIET_NS,
};
use a22x_sim_settings::{
    start::{Facility, Start, Step, Witness},
    Query, Status,
};

#[cfg(test)]
#[path = "secondary_start_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "secondary_flight_tests.rs"]
mod emit_tests;

#[cfg(test)]
#[path = "secondary_start_late.rs"]
mod late;

#[cfg(test)]
#[path = "secondary_start_recheck.rs"]
mod recheck_tests;

/// The only in-flight state between callbacks is for reads. The boot claim
/// outlives the async exchange. Neither cancellation nor timeout re-arms it.
#[cfg_attr(test, derive(Default))]
pub(super) struct Startup {
    flight: Flight,
    normal: Normal,
    spent: Option<(u64, u64)>,
    /// The boot claim held by this owner, and how often its first request
    /// was refused before it could be sent.
    claimed: Option<((u64, u64), u8)>,
    /// Attempts of one card, and the time before which none may follow.
    attempts: Option<((u64, u64), u8, u64)>,
    pending: Option<Box<Inspection>>,
    facility: Option<Facility>,
}

const OPEN_TRIES: u8 = 20;
const OPEN_PAUSE_NS: u64 = 4_500_000_000;
/// Most collisions are with a request of some 10 ms.
const FIRST_PAUSE_NS: u64 = 400_000_000;

#[derive(Default)]
struct Flight {
    wake: Wake,
    held: Option<u64>,
}

impl Flight {
    fn hold(&mut self, run: u64) {
        self.held = Some(self.held.map_or(run, |old| old.max(run)));
    }

    fn record(&mut self, run: u64, awake: Option<bool>) -> bool {
        if awake == Some(false) {
            self.hold(run);
        }
        !matches!(run, 0 | u64::MAX) && awake == Some(true) && self.held.is_none_or(|old| run > old)
    }

    fn observe(&mut self, ctx: &Context<'_>, run: u64, now: Clocks) -> bool {
        let awake = self
            .wake
            .observe(&ctx.policy.profile.root, now.monotonic_ns);
        self.record(run, awake) && ctx.radio_on
    }
}

struct Inspection {
    start: Start,
    pending: Option<Query>,
    line: Line,
    contact: Contact,
    /// Ended by a passing condition, not by an answer about the card.
    ended: bool,
}

// A secondary event alone cannot establish that the peer which owned the
// first inspection is still present. A replacement can keep the same run
// and even the same public registration state.
#[derive(Clone, Copy, Eq, PartialEq)]
struct PrimaryWitness {
    owner: Binding,
    event: u32,
}

impl PrimaryWitness {
    fn current(ctx: &Context<'_>) -> Option<Self> {
        let owner = ctx.core.line(Slot::One).owner;
        let super::Witness::Primary(event) = ctx.lines[Slot::One as usize]?.owner else {
            return None;
        };
        (owner.slot == Slot::One && !matches!(owner.generation, 0 | u64::MAX) && event != 0)
            .then_some(Self { owner, event })
    }

    fn observed(ctx: &Context<'_>, owner: Binding, current: Observation) -> Option<Self> {
        super::Owners::observe(ctx)?
            .observes(owner, current)
            .then_some(())?;
        Self::current(ctx)
    }
}

fn bus_epoch(ctx: &Context<'_>) -> Option<u32> {
    ctx.bus
        .unique_name()
        .strip_prefix(":1.")?
        .parse::<u32>()
        .ok()?
        .checked_add(1)
}

// Keep the pair across exactly one passive read. The live MM bindings
// must never be recreated to recover from an advancing domain event.
pub(super) struct Recheck {
    owner: Binding,
    primary: PrimaryWitness,
    epoch: u32,
    change: DomainChange,
}

impl Recheck {
    fn schedule(now: Clocks, s: Snapshot, line: Line) -> Option<DomainChange> {
        match s.evidence.crosscheck {
            Some(_) => DomainChange::begin(now, s, line, super::SAMPLE),
            None => DomainChange::deferred(now, s, line),
        }
    }

    pub(super) fn begin(
        ctx: &Context<'_>,
        owners: super::Owners,
        owner: Binding,
        now: Clocks,
        s: Snapshot,
        line: impl Into<Option<Line>>,
    ) -> Option<Self> {
        let epoch = bus_epoch(ctx)?;
        let change = match line.into() {
            Some(line) => Self::schedule(now, s, line),
            None if owner.slot == Slot::Two
                && !matches!(owner.generation, 0 | u64::MAX)
                && !matches!(epoch, 0 | u32::MAX) =>
            {
                DomainChange::first(now, s)
            }
            None => None,
        }?;
        owners.observes(owner, s.current).then_some(())?;
        Some(Self {
            owner,
            primary: PrimaryWitness::current(ctx)?,
            epoch,
            change,
        })
    }

    pub(super) fn deadline(&self) -> u64 {
        self.change.deadline_ns()
    }

    pub(super) fn current(&self, ctx: &Context<'_>, owner: Binding) -> bool {
        self.owner == owner
            && ctx.current_bus()
            && ctx.policy.operational()
            && ctx.radio_on
            && ctx.primary_exposed
            && ctx.core.line(Slot::Two).owner == owner
            && bus_epoch(ctx) == Some(self.epoch)
            && PrimaryWitness::current(ctx) == Some(self.primary)
    }

    pub(super) fn confirm(self, now: Clocks, s: Snapshot) -> Option<Snapshot> {
        self.change.confirm(now, s)
    }
}

#[derive(Clone, Copy)]
struct Contact {
    owner: Binding,
    primary: PrimaryWitness,
    epoch: u32,
    current: Observation,
    selected_at: Clocks,
    wake: i64,
    quiet: u64,
}

struct Tick {
    snapshot: Snapshot,
    now: Clocks,
    epoch: u32,
    owner: Binding,
    primary: PrimaryWitness,
}

trait Port {
    type Record;
    /// No step is possible at this moment, whatever the card says.
    fn busy(&mut self) -> bool {
        false
    }
    /// The one switch of this card was claimed.
    fn switched(&self) -> bool {
        false
    }
    fn observe(&mut self, writing: bool) -> Result<Tick>;
    fn claim(&mut self, key: (u64, Option<u64>)) -> Result<()>;
    fn receive(&mut self) -> Result<Vec<u8>>;
    fn reserve(&mut self) -> Result<Self::Record>;
    fn finish(&mut self, record: Self::Record, command: Option<Secondary>) -> Result<bool>;
    fn check(&mut self) -> Result<()>;
}

// Never turn an ambiguous handoff into an ordinary failed inspection.
// The transport owns its journal even after this contact has been closed.
fn stopped(port: &mut impl Port, cause: Error) -> Result<()> {
    if matches!(cause, Error::Aborted) {
        return Err(cause);
    }
    port.check()
}

// Each reserved record must be settled once, even when the last check
// fails. Only an explicit local rejection is conclusive. Neither a failed
// settlement nor a successful local write reports a network transition.
fn emit<T>(
    prepared: Result<(Secondary, T)>,
    finish: impl FnOnce(Option<Secondary>) -> Result<bool>,
) -> Result<T> {
    let (command, receipt) = match prepared {
        Ok(item) => item,
        Err(cause) => {
            finish(None).map_err(|_| Error::Aborted)?;
            return Err(cause);
        }
    };
    match finish(Some(command)) {
        Ok(true) => Ok(receipt),
        Ok(false) => Err(Error::Rejected),
        Err(_) => Err(Error::Aborted),
    }
}

struct Live<'a, 'b> {
    claimed: bool,
    ctx: &'a Context<'b>,
    work: &'a mut Work,
    owner: Binding,
    flight: &'a mut Flight,
}

/// The card may be as before, only the modem or its reader is at work.
fn passing(s: &Snapshot) -> bool {
    let e = &s.evidence;
    !e.query_idle || !e.idle || !e.mms_idle || !e.port_ready || e.crosscheck.is_none()
}

impl Live<'_, '_> {
    fn available(&self) -> bool {
        let ctx = self.ctx;
        ctx.policy.operational() && ctx.primary_exposed && ctx.available_for_effect(self.work)
    }
}

impl Port for Live<'_, '_> {
    type Record = Exclusive;
    fn busy(&mut self) -> bool {
        if !self.available() {
            return true;
        }
        // A request of the other SIM, or a reading that is being repeated.
        self.ctx
            .evidence(self.work, self.owner)
            .is_ok_and(|s| passing(&s))
    }
    fn observe(&mut self, writing: bool) -> Result<Tick> {
        let ctx = self.ctx;
        if !self.available() {
            return Err(Error::InProgress);
        }
        let primary = if writing {
            ctx.policy.verify_writer(ctx.bus).map_err(|_| {
                #[cfg(not(test))]
                eprintln!("a22x-modemd: SIM2 start: the inputs of the service changed");
                Error::Aborted
            })?;
            ctx.verify_pair(self.work, self.owner).inspect_err(|_e| {
                #[cfg(not(test))]
                eprintln!("a22x-modemd: SIM2 start: pair check {_e:?}");
            })?;
            PrimaryWitness::current(ctx)
        } else {
            PrimaryWitness::observed(
                ctx,
                self.owner,
                ctx.source.profile_sample.ok_or(Error::Stale)?,
            )
        }
        .ok_or(Error::Stale)?;
        let epoch = self.work.io()?.owner_epoch();
        if bus_epoch(ctx) != Some(epoch) {
            return Err(Error::Stale);
        }
        let snapshot = ctx.evidence(self.work, self.owner)?;
        let current = clocks()?;
        if !self
            .flight
            .observe(ctx, snapshot.current.key().run_ns, current)
            || !ctx.current_bus()
            || !ctx.policy.operational()
        {
            return Err(Error::Stale);
        }
        Ok(Tick {
            snapshot,
            now: clocks()?,
            epoch,
            owner: self.owner,
            primary,
        })
    }
    fn switched(&self) -> bool {
        self.claimed
    }
    fn claim(&mut self, (run, epoch): (u64, Option<u64>)) -> Result<()> {
        self.ctx
            .policy
            .profile
            .claim_secondary(run, epoch)
            .map_err(|_| Error::InProgress)?;
        self.claimed = true;
        Ok(())
    }
    fn receive(&mut self) -> Result<Vec<u8>> {
        // The kernel defers a reading while it updates the record, as for
        // the PIN setting of SIM2. A reading still deferred after that is
        // InProgress: the start is put off, never ended as lost.
        for _ in 0..3 {
            match self.ctx.source.nodes.read(Node::SecondaryResult) {
                Err(Error::InProgress) => std::thread::sleep(std::time::Duration::from_millis(5)),
                other => return other,
            }
        }
        let last = self.ctx.source.nodes.read(Node::SecondaryResult);
        #[cfg(not(test))]
        if last == Err(Error::InProgress) {
            eprintln!("a22x-modemd: SIM2 start reply deferred by the kernel, start put off");
        }
        last
    }
    fn reserve(&mut self) -> Result<Exclusive> {
        let serial = self.work.next_serial()?;
        self.work.io()?.reserve_secondary(self.owner, serial)
    }
    fn finish(&mut self, claim: Exclusive, command: Option<Secondary>) -> Result<bool> {
        self.work.io()?.finish_secondary(claim, command)
    }
    fn check(&mut self) -> Result<()> {
        self.work.io()?.ready()
    }
}

impl Contact {
    fn first(
        owner: Binding,
        primary: Option<PrimaryWitness>,
        epoch: u32,
        now: Clocks,
        snapshot: Snapshot,
        line: Line,
    ) -> Option<Self> {
        let primary = primary?;
        if line.contact || line.dormant.is_some() {
            return None;
        }
        let contact = Self {
            owner,
            primary,
            epoch,
            current: snapshot.current,
            selected_at: now,
            wake: snapshot.evidence.wake_offset_ns?,
            quiet: snapshot.evidence.quiet_since_monotonic_ns?,
        };
        contact
            .verify(
                Tick {
                    owner,
                    primary,
                    epoch,
                    now,
                    snapshot,
                },
                line,
            )
            .ok()?;
        Some(contact)
    }

    // The local inspection has its own dormant proof and one-shot claim.
    // Only its read phase is reflected in the MM line, never those grants.
    fn report(self, primary: &mut Primary, service: &Service, phase: Settings) -> Result<()> {
        primary.secondary_settings(service, self.owner, self.current, phase)
    }

    fn selected(self, primary: &Primary, service: &Service) -> bool {
        service.binding() == Some(self.owner)
            && primary.secondary_line(service).is_some_and(|line| {
                line.selection == self.current.key()
                    && line.last == Some(self.current)
                    && line.contact
                    && !line.closed
                    && !line.spent
            })
    }

    fn verify(self, t: Tick, line: Line) -> Result<(Witness, Check)> {
        const DRIFT_NS: u128 = 100_000_000;
        let mut s = t.snapshot;
        let e = &mut s.evidence;
        let key = self.current.key();
        let event = self.current.sample();
        let generation = (key.run_ns / 1_000_000) as u32;
        let offset = i128::from(t.now.boottime_ns) - i128::from(t.now.monotonic_ns);
        // Pair confirmation precedes Start's reply window. Both clocks must
        // still describe the same awake interval before the first claim.
        let selected_offset =
            i128::from(self.selected_at.boottime_ns) - i128::from(self.selected_at.monotonic_ns);
        if self.owner != t.owner
            || self.primary != t.primary
            || line.selection != key
            || line.last != Some(self.current)
            || line.closed
            || line.spent
            || self.owner.slot != Slot::Two
            || matches!(self.owner.generation, 0 | u64::MAX)
            || self.epoch != t.epoch
            || matches!(t.epoch, 0 | u32::MAX)
            || t.now.monotonic_ns > t.now.boottime_ns
            || t.now.boottime_ns == u64::MAX
            || t.now.boottime_ns < self.selected_at.boottime_ns
            || t.now.monotonic_ns < self.selected_at.monotonic_ns
            || offset.abs_diff(selected_offset) >= DRIFT_NS
            || s.current != self.current
            || e.crosscheck != Some(self.current)
            || event.status() != Status::Ready
            || event.cs().is_some()
            || event.ps().is_some()
            || !e.current_line
            || !e.no_flight
            || !e.same_bus_owned
            || !e.awake
            || !e.query_idle
            || !e.objects
            || !e.idle
            || !e.port_ready
            || !e.mms_idle
            || generation == 0
            || e.observed_generation != Some(generation)
            || e.observed_generation != e.line_generation
            || e.registration_count != Some(0)
            || e.lost != Some(0)
            || offset.abs_diff(i128::from(self.wake)) >= DRIFT_NS
            || t.now.monotonic_ns.saturating_sub(self.quiet) < QUIET_NS
            || t.now.monotonic_ns.saturating_sub(key.run_ns) < BOOT_NS
        {
            #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
            eprintln!(
                "a22x-modemd: SIM2 start witness primary={} line={} event={} cross={} cs={} ps={} \
                 flight={} query={} objects={} idle={} port={} mms={} count={:?} lost={:?}",
                self.primary == t.primary,
                line.selection == key && line.last == Some(self.current) && !line.closed,
                s.current == self.current,
                e.crosscheck == Some(self.current),
                event.cs().is_none(),
                event.ps().is_none(),
                e.no_flight,
                e.query_idle,
                e.objects,
                e.idle,
                e.port_ready,
                e.mms_idle,
                e.registration_count,
                e.lost,
            );
            return Err(Error::Stale);
        }
        e.wake_offset_ns = Some(self.wake);
        e.quiet_since_monotonic_ns = Some(self.quiet);
        Ok((
            Witness::new(
                self.owner,
                t.epoch,
                self.current,
                t.now,
                e.awake && e.no_flight,
            ),
            Check {
                now: t.now,
                snapshot: s,
                binding: self.owner,
                owner_epoch: t.epoch,
                ready_key: line.last.map(|o| o.key()),
                unattempted: !line.spent,
                interrupted: line.closed,
                flight_run_clear: s.evidence.no_flight && s.evidence.awake,
            },
        ))
    }
}

impl Inspection {
    fn open(
        port: &mut impl Port,
        mut line: Line,
        contact: Contact,
        serial: u64,
        claimed: bool,
    ) -> Result<Self> {
        let key = contact.current.key();
        if line.closed
            || line.contact
            || line.spent
            || line.dormant.is_some()
            || line.selection != key
            || line.last != Some(contact.current)
        {
            return Err(Error::Stale);
        }
        let (w, _) = contact.verify(port.observe(true)?, line)?;
        let start = Start::new(w, serial)?;
        if !claimed {
            port.claim((key.run_ns, Some(key.epoch)))?;
        }
        line.contact = true;
        let mut job = Self {
            start,
            pending: None,
            line,
            contact,
            ended: false,
        };
        job.send(port)?;
        Ok(job)
    }

    fn send(&mut self, port: &mut impl Port) -> Result<()> {
        let mark = port.reserve()?;
        // Obtain the issued timestamp only after journal fsync, bus
        // authorization and a fresh observation of both actual owners.
        let prepared = port
            .observe(true)
            .and_then(|t| self.contact.verify(t, self.line))
            .and_then(|(w, _)| self.start.take(w))
            .map(|req| {
                let query = req.query;
                (Secondary::Inspect(req, self.contact.current), query)
            });
        let query =
            emit(prepared, |cmd| port.finish(mark, cmd)).inspect_err(|_| self.start.abort())?;
        let (after, _) = self.contact.verify(port.observe(false)?, self.line)?;
        self.start.sent(after, query, true)?;
        self.pending = Some(query);
        Ok(())
    }

    // Close the selected contact even when the journal has to stay fenced.
    // Only a completed reader can yield a facility observation.
    fn poll(
        &mut self,
        now: Clocks,
        port: &mut impl Port,
        normal: &mut Normal,
        primary: &mut Primary,
        service: &Service,
    ) -> Result<bool> {
        // Check the original reply window before touching the port. An
        // early callback still advances both clocks for the next turn.
        let result = match self.start.read_due(now) {
            Ok(false) => return Ok(true),
            // Another request of either SIM is open right now. The answer is
            // kept by the kernel, and read_due ends the wait by its own time.
            Ok(true) if port.busy() => return Ok(true),
            Ok(true) => self.advance(port, normal),
            Err(error) => Err(error),
        };
        match result {
            Ok(true) => return Ok(true),
            Ok(false) => self.contact.report(primary, service, Settings::Complete)?,
            Err(error) => {
                #[cfg(not(test))]
                eprintln!("a22x-modemd: SIM2 start ended ({error:?})");
                self.start.abort();
                self.ended = !port.switched()
                    && matches!(error, Error::InProgress | Error::Stale | Error::Timeout);
                let phase = if self.ended {
                    Settings::Postponed
                } else {
                    Settings::Failed
                };
                let failed = self.contact.report(primary, service, phase);
                stopped(port, error)?;
                failed?;
            }
        }
        Ok(false)
    }

    fn advance(&mut self, port: &mut impl Port, normal: &mut Normal) -> Result<bool> {
        let (before, _) = self.contact.verify(port.observe(false)?, self.line)?;
        let query = self.pending.take().ok_or(Error::Stale)?;
        self.start.before_read(before, query)?;
        let raw = port.receive()?;
        let (w, _) = self.contact.verify(port.observe(false)?, self.line)?;
        match self.start.receive(w, query, &raw)? {
            Step::Wait(_) => self.pending = Some(query),
            Step::Next => self.send(port)?,
            Step::Complete(None) => return Ok(false),
            Step::Complete(Some(p)) => {
                // Both negative observations belong to the same three-read
                // exchange. A facility value by itself is never sufficient.
                let mode = Some(u8::from(p.enabled));
                self.line.dormant = Initial {
                    op: query.op().ok_or(Error::Protocol)?,
                    enabled: mode,
                    unfenced: true,
                    domains_current: p.event == self.contact.current,
                    cs: Some(p.cs),
                    ps: Some(p.ps),
                    mode,
                    open: !self.line.closed,
                    query_idle: self.pending.is_none(),
                }
                .dormant(
                    p.event,
                    Clocks {
                        boottime_ns: p.boot_ns,
                        monotonic_ns: p.monotonic_ns,
                    },
                );
                let (w, initial) = self.contact.verify(port.observe(true)?, self.line)?;
                if self.start.proof(w) != Some(p) {
                    return Err(Error::Stale);
                }
                let Some(claim) = normal.enable(&mut self.line, initial) else {
                    #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
                    eprintln!(
                        "a22x-modemd: SIM2 start needs no switch (enabled={})",
                        p.enabled
                    );
                    return Err(Error::Stale);
                };
                port.claim((claim.run_ns(), None))?;
                let record = port.reserve()?;
                let prepared = port
                    .observe(true)
                    .and_then(|t| self.contact.verify(t, self.line))
                    .and_then(|(w, fresh)| {
                        if self.start.proof(w) != Some(p) {
                            return Err(Error::Stale);
                        }
                        claim.confirm(true, self.line, fresh).ok_or(Error::Stale)
                    })
                    .map(|permit| (Secondary::Normal(permit, self.contact.current), ()));
                emit(prepared, |cmd| port.finish(record, cmd))?;
                return Ok(false);
            }
        }
        Ok(true)
    }
}

impl Startup {
    /// One pinned R1 choice for the automatic line and its profile state.
    /// Keep the read and Normal fences for the lifetime of this MM owner.
    pub(super) fn configured() -> Result<(Self, Service)> {
        let initial =
            crate::engine::radio_adapter::secondary_follow::AutomaticSecond::initial_profile()?;
        Ok((
            Self {
                flight: Flight::default(),
                normal: Normal::default(),
                spent: None,
                claimed: None,
                attempts: None,
                pending: None,
                facility: None,
            },
            Service::new(initial),
        ))
    }

    /// Only a completed facility read from this MM owner may supply the
    /// public mask. A missing result remains distinct from confirmed zero.
    pub(super) fn facility(&self, owner: Binding, epoch: u32, current: Observation) -> Option<u32> {
        self.facility.as_ref()?.mask(owner, epoch, current)
    }

    pub(super) fn display_domains(
        &mut self,
        owner: Binding,
        epoch: u32,
        current: Observation,
        superseded: bool,
    ) -> Option<a22x_sim_settings::start::DisplayDomains> {
        let receipt = self.facility.as_mut()?;
        if superseded {
            receipt.clear_display();
            return None;
        }
        receipt.observe_display(owner, epoch, current, clocks().unwrap_or_default())
    }

    // The independently read domain already supersedes the display even
    // while the MM line still holds the previous READY row. Never issue an
    // initial request for that epoch if the domain subsequently disappears.
    pub(super) fn domain_changed(&mut self, current: Observation) {
        let key = current.key();
        let token = (key.run_ns, key.epoch);
        self.spent = Some(self.spent.map_or(token, |old| old.max(token)));
        if let Some(receipt) = &mut self.facility {
            receipt.clear_display();
        }
    }

    /// Called on every MM turn, including turns before the next profile
    /// deadline. Loss of the pair or a card boundary revokes the old bit.
    pub(super) fn refresh(&mut self, ctx: &Context<'_>, service: &Service) {
        let Some(mut receipt) = self.facility.take() else {
            return;
        };
        let (Some(owner), Some(current)) = (service.binding(), ctx.source.profile_sample) else {
            return;
        };
        let Some(epoch) = bus_epoch(ctx) else {
            return;
        };
        if ctx.current_bus()
            && ctx.policy.operational()
            && ctx.primary_exposed
            && ctx.radio_on
            && ctx.source.epoch() == Some(current.key().run_ns)
            && ctx.core.line(Slot::Two).owner == owner
            && ctx
                .lines
                .iter()
                .all(|l| l.is_some_and(|r| r.status.unlocked() && r.unlock == 1))
            && receipt.observe(owner, epoch, current).is_some()
        {
            // A suspend or a lost clock revokes the initial domain reading
            // independently of the card's confirmed facility mask.
            let _ = receipt.observe_display(owner, epoch, current, clocks().unwrap_or_default());
            self.facility = Some(receipt);
        }
    }

    pub(super) fn observe(&mut self, ctx: &Context<'_>, current: Observation, now: Clocks) {
        // A flight edge may occur while the line is registered, long before
        // the first eligible inspection. A later loss of both domains must
        // not restore the run's initial admission.
        let key = current.key();
        if self.flight.held.is_none_or(|old| key.run_ns > old)
            && ctx.policy.operational()
            && !self.flight.observe(ctx, key.run_ns, now)
        {
            self.facility = None;
        }
    }

    pub(super) fn deadline(&self) -> Option<u64> {
        self.pending.as_ref()?.start.wake_ns()
    }
    pub(super) fn busy(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn interrupt(&mut self, primary: &mut Primary, service: &Service) -> Result<()> {
        self.facility = None;
        if let Some(mut item) = self.pending.take() {
            item.start.abort();
            item.contact.report(primary, service, Settings::Failed)?;
        }
        Ok(())
    }

    /// The MM radio observer can see a confirmed off edge between profile
    /// polls. A sleep boundary cancels the read but is not a flight verdict.
    /// Neither path resets the boot claim or the spent inspection key.
    pub(super) fn radio_boundary(
        &mut self,
        primary: &mut Primary,
        service: &Service,
        flight_run: Option<u64>,
    ) -> Result<()> {
        if let Some(run) = flight_run {
            self.flight.hold(run);
        }
        self.interrupt(primary, service)
    }

    // The exported MM pair can precede a matching transport observation.
    // Stale here is a passive inventory mismatch before any serial, writer
    // check, claim or command. No outcome after this point can re-arm it.
    fn admit(
        &mut self,
        contact: Contact,
        confirm: impl FnMut(Binding) -> Result<()>,
    ) -> Result<bool> {
        let key = contact.current.key();
        let token = (key.run_ns, key.epoch);
        if self.busy() || self.spent.is_some_and(|p| p >= token) {
            return Ok(false);
        }
        let pair = [contact.primary.owner, contact.owner]
            .into_iter()
            .try_for_each(confirm);
        if matches!(pair, Err(Error::Stale)) {
            return Ok(false);
        }
        self.facility = None;
        self.spent = Some(token);
        pair.map(|()| true)
    }

    pub(super) fn begin(
        &mut self,
        ctx: &Context<'_>,
        work: &mut Work,
        primary: &mut Primary,
        service: &Service,
        sample: Snapshot,
        now: Clocks,
    ) -> Result<()> {
        let Some(line) = primary.secondary_line(service) else {
            return Ok(());
        };
        let owner = service.binding().ok_or(Error::Stale)?;
        let key = sample.current.key();
        let token = (key.run_ns, key.epoch);
        if self.busy()
            || self.spent.is_some_and(|p| p >= token)
            || self
                .attempts
                .is_some_and(|(key, _, at)| key == token && now.boottime_ns < at)
            || self.flight.held.is_some_and(|run| key.run_ns <= run)
            || sample.current.sample().cs().is_some()
            || sample.current.sample().ps().is_some()
            || line.closed
            || line.spent
            || line.contact
            || !sample.evidence.port_ready
            || !sample.evidence.idle
            || sample.evidence.registration_count != Some(0)
            || !ctx.policy.operational()
            || !ctx.primary_exposed
        {
            return Ok(());
        }
        if !self.flight.observe(ctx, key.run_ns, now) {
            return Ok(());
        }
        // An early MM turn can see READY before the other owner is usable.
        // Wait passively for the first confirmed pair. No serial, claim or
        // writer check has been spent. Once admitted, open() is one-shot.
        let epoch = work.io()?.owner_epoch();
        if bus_epoch(ctx) != Some(epoch) {
            return Err(Error::Stale);
        }
        let Some(contact) = Contact::first(
            owner,
            PrimaryWitness::observed(ctx, owner, sample.current),
            epoch,
            now,
            sample,
            line,
        ) else {
            return Ok(());
        };
        let io = work.io()?;
        match io.journal_idle() {
            Err(Error::InProgress) => return Ok(()),
            other => other?,
        }
        if !self.admit(contact, |binding| io.confirm_line(binding))? {
            return Ok(());
        }
        let serial = work.next_serial()?;
        let mut port = Live {
            claimed: false,
            ctx,
            work,
            owner,
            flight: &mut self.flight,
        };
        let held = self.claimed.is_some_and(|(key, _)| key == token);
        match Inspection::open(&mut port, line, contact, serial, held) {
            Ok(mut job) => {
                if let Err(error) = job.contact.report(primary, service, Settings::Started) {
                    job.start.abort();
                    port.check()?;
                    return Err(error);
                }
                self.pending = Some(Box::new(job));
            }
            Err(error) => {
                let claimed = held || port.claimed;
                stopped(&mut port, error)?;
                // These are reads of the card state, and the kernel keeps at
                // most one of them open. Another query, a fresh event or a
                // busy writer only postpones them. One silent failure left
                // SIM2 without a network until the next boot.
                #[cfg(not(test))]
                eprintln!("a22x-modemd: SIM2 start postponed ({error:?})");
                let _ = error;
                self.again(contact, claimed, now);
            }
        }
        Ok(())
    }

    /// Allow one more inspection of the same card after a pause.
    fn again(&mut self, contact: Contact, claimed: bool, now: Clocks) {
        let key = contact.current.key();
        let token = (key.run_ns, key.epoch);
        let tries = match self.attempts {
            Some((key, n, _)) if key == token => n + 1,
            _ => 1,
        };
        if tries < OPEN_TRIES {
            let pause = if tries < 4 {
                FIRST_PAUSE_NS
            } else {
                OPEN_PAUSE_NS
            };
            self.attempts = Some((token, tries, now.boottime_ns + pause));
            self.claimed = claimed.then_some((token, tries));
            self.spent = None;
        }
    }

    pub(super) fn poll(
        &mut self,
        ctx: &Context<'_>,
        work: &mut Work,
        primary: &mut Primary,
        service: &Service,
        now: Clocks,
    ) -> Result<()> {
        let Some(job) = self.pending.as_ref() else {
            return self.interrupt(primary, service);
        };
        let owner = ctx.core.line(Slot::Two).owner;
        let contact = job.contact;
        if owner != contact.owner
            || PrimaryWitness::current(ctx) != Some(contact.primary)
            || bus_epoch(ctx) != Some(contact.epoch)
            || !contact.selected(primary, service)
            || !ctx.primary_exposed
            || !ctx.current_bus()
            || !ctx.policy.operational()
            || !ctx.radio_on
            || ctx.source.profile_sample != Some(contact.current)
        {
            return self.interrupt(primary, service);
        }
        let mut job = self.pending.take().ok_or(Error::Stale)?;
        let mut port = Live {
            claimed: false,
            ctx,
            work,
            owner,
            flight: &mut self.flight,
        };
        let more = job.poll(now, &mut port, &mut self.normal, primary, service)?;
        if more {
            self.pending = Some(job);
            return Ok(());
        }
        let ended = job.ended;
        self.facility = job.start.into_facility();
        // A read that met another request is no verdict about the card. Once
        // it left SIM2 without a radio until the next start of the phone.
        if ended {
            self.again(contact, true, now);
        }
        Ok(())
    }
}

#[cfg(test)]
mod contact_tests {
    use super::*;
    use a22x_profile_service::Evidence;

    fn clock(seconds: u64) -> Clocks {
        Clocks {
            boottime_ns: seconds * 1_000_000_000,
            monotonic_ns: seconds * 1_000_000_000,
        }
    }

    pub(super) fn ready() -> (Primary, Service, Contact, Snapshot) {
        let current = Observation::parse(b"version=2 run_ns=8000000 channel=195 boundary=1 card_event=2 cs_event=0 ps_event=0 epoch=1 events=2 status=READY cs=-1 ps=-1 cs_act=-1 ps_act=-1\n").unwrap();
        let owner = Binding {
            slot: Slot::Two,
            generation: 7,
        };
        let mut service = Service::new(true);
        let _ = service.bind(owner).unwrap();
        let mut primary = Primary::default();
        let s = Snapshot {
            current,
            evidence: Evidence {
                current_line: true,
                same_bus_owned: true,
                no_flight: true,
                awake: true,
                idle: true,
                objects: true,
                query_idle: true,
                primary_query_done: true,
                mms_idle: true,
                port_ready: true,
                observed_generation: Some(8),
                line_generation: Some(8),
                registration_count: Some(0),
                lost: Some(0),
                crosscheck: Some(current),
                ..Default::default()
            },
        };
        let _ = primary
            .advance_secondary(&mut service, owner, clock(20), Some(s))
            .unwrap();
        assert!(primary.secondary_line(&service).is_none());
        let update = primary
            .advance_secondary(&mut service, owner, clock(22), Some(s))
            .unwrap();
        let e = update.after.track.unwrap().evidence;
        let contact = Contact {
            owner,
            primary: PrimaryWitness {
                owner: Binding {
                    slot: Slot::One,
                    generation: 1,
                },
                event: 1,
            },
            current,
            epoch: 3,
            selected_at: clock(22),
            quiet: e.quiet_since_monotonic_ns.unwrap(),
            wake: e.wake_offset_ns.unwrap(),
        };
        (primary, service, contact, s)
    }

    #[test]
    fn completed_read_stays_on_its_selected_line_until_withdrawal() {
        let (mut primary, mut service, contact, _) = ready();
        assert!(!contact.selected(&primary, &service));
        contact
            .report(&mut primary, &service, Settings::Started)
            .unwrap();
        assert!(contact.selected(&primary, &service));
        let mut other = contact;
        other.owner.generation += 1;
        assert!(!other.selected(&primary, &service));
        assert!(other
            .report(&mut primary, &service, Settings::Complete)
            .is_err());
        contact
            .report(&mut primary, &service, Settings::Complete)
            .unwrap();
        let line = primary.secondary_line(&service).unwrap();
        assert!(line.contact && !line.closed && !line.spent && line.dormant.is_none());
        assert!(contact
            .report(&mut primary, &service, Settings::Started)
            .is_err());
        let lost = primary
            .advance_secondary(&mut service, contact.owner, clock(23), None)
            .unwrap();
        assert!(lost.plan.detach && lost.after.track.is_none());
        assert!(primary.secondary_line(&service).is_none());
        assert!(contact
            .report(&mut primary, &service, Settings::Complete)
            .is_err());
    }

    #[test]
    fn interrupted_inspection_closes_contact_without_rearming_its_epoch() {
        let (mut primary, service, contact, _) = ready();
        let w = Witness::new(
            contact.owner,
            contact.epoch,
            contact.current,
            clock(22),
            true,
        );
        let mut start = Start::new(w, 12).unwrap();
        let query = start.take(w).unwrap().query;
        let _ = start.sent(w, query, true).unwrap();
        contact
            .report(&mut primary, &service, Settings::Started)
            .unwrap();
        let token = Some((contact.current.key().run_ns, contact.current.key().epoch));
        let mut startup = Startup {
            spent: token,
            pending: Some(Box::new(Inspection {
                ended: false,
                start,
                pending: Some(query),
                line: primary.secondary_line(&service).unwrap(),
                contact,
            })),
            ..Default::default()
        };
        assert!(startup.busy() && startup.deadline().is_some());
        startup
            .radio_boundary(&mut primary, &service, None)
            .unwrap();
        assert!(startup.flight.held.is_none());
        assert!(!startup.busy() && startup.deadline().is_none());
        assert_eq!(startup.spent, token);
        assert!(!contact.selected(&primary, &service));
        let line = primary.secondary_line(&service).unwrap();
        assert!(line.contact && line.closed && line.dormant.is_none());
        let run = contact.current.key().run_ns;
        startup
            .radio_boundary(&mut primary, &service, Some(run))
            .unwrap();
        assert!(!startup.flight.record(run, Some(true)));
        assert!(startup.flight.record(run + 1, Some(true)));
        assert_eq!(startup.spent, token);
        assert!(contact
            .report(&mut primary, &service, Settings::Complete)
            .is_err());
    }
}
