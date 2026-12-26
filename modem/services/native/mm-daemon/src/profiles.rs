//! Automatic profile admission with one shared HOME store and transport.
//! The primary lookup requires either the private adapter fixture or a
//! confirmed live R1 pair, with the original journal and bound transport.
//! The caller owns the bus and transport. A confirmed local write is distinct
//! from a positive HOME observation and never enables a second lookup.
use crate::{
    admission::Admission,
    engine::{profile_readiness::Turn, Work},
    nodes::Node,
    source::{Lines, Source, Witness},
    transport::{Attempt, HomeClaim, Output},
};
use a22x_n084_io::{clock, Delivery};
use a22x_network_core::{Apn, ProfileWork, DEVICE_IDS};
use a22x_profile_home as home;
use a22x_profile_io as io;
#[path = "primary.rs"]
mod primary;
#[path = "primary_home.rs"]
mod primary_home;
#[path = "profile_apn.rs"]
mod profile_apn;
#[cfg(feature = "service")]
#[path = "secondary_flight.rs"]
mod secondary_flight;
#[cfg(feature = "service")]
pub(crate) use secondary_flight::Wake;
#[cfg(feature = "service")]
#[path = "secondary_start.rs"]
mod secondary_start;
use a22x_profile_service::{
    self as profile, Binding, Clocks, Completion, Effect, Error, Evidence, Legacy, Observation,
    Outcome, Slot, Snapshot, Ticket, Update,
};
use a22x_telephony::{backend::Backend, passive::healthy_run};
use dbus::{blocking::Connection, Message};
use profile_apn::{Owners, Selected};

type Result<T> = std::result::Result<T, Error>;
const SAMPLE: u64 = 150_000_000;
#[cfg(feature = "service")]
const UNSETTLED_NS: u64 = 3_000_000_000;

/// See `Profiles::renewal_due`. `orphaned` is the line without an owner, and
/// since when.
#[cfg(all(feature = "service", not(feature = "guest")))]
fn renewal(
    orphaned: &mut Option<(Binding, u64)>,
    detached: Option<Binding>,
    now: u64,
    flight: bool,
) -> bool {
    let Some(owner) = detached else {
        *orphaned = None;
        return false;
    };
    match *orphaned {
        Some((b, since)) if b == owner && since <= now => !flight && now - since >= UNSETTLED_NS,
        _ => {
            *orphaned = Some((owner, now));
            false
        }
    }
}
const LIMIT: u64 = 100_000_000;

/// Only a HOME request whose own record is still open. A request which may
/// never have been handed over is no such case.
fn lookup_in_doubt(unresolved: Option<Ticket>, waiting: bool) -> bool {
    waiting && unresolved.is_some_and(|t| t.effect() == Effect::Begin)
}

/// Recheck the health record after the descriptor has been opened. Even a
/// registration with no published domain event cancels a dormant request.
#[cfg(feature = "service")]
pub(crate) fn secondary_port(raw: &[u8], run: u64) -> bool {
    working_port(raw, run) && {
        let status = a22x_profile_primary::secondary::status(raw, run, healthy_run);
        status.is_ok_and(|s| s.number("d17q_reg1") == Some(0))
    }
}

/// The same for a card that has registered already. `secondary_port` is
/// about a card before its first registration and never holds afterwards.
pub(crate) fn working_port(raw: &[u8], run: u64) -> bool {
    let Ok(s) = a22x_profile_primary::secondary::status(raw, run, healthy_run) else {
        return false;
    };
    s.number("d17d_lost") == Some(0)
        && a22x_radio_core::flight::port_ready(|k| s.number(k).map(i64::from))
}

fn clocks() -> Result<Clocks> {
    let c = clock()?;
    Ok(Clocks {
        boottime_ns: c.boot_ns,
        monotonic_ns: c.monotonic_ns,
    })
}

pub struct Context<'a> {
    pub bus: &'a Connection,
    pub policy: &'a Admission,
    pub source: &'a Source,
    pub core: &'a Backend,
    pub profile_turn: Turn,
    pub lines: Lines,
    pub available: bool,
    pub radio_on: bool,
    pub primary_session: bool,
    pub primary_modes: Option<u32>,
    pub primary_exposed: bool,
}

// Only the 2G branch of Legacy can issue an initial profile. There,
// re-read the saved choice of SIM2 at every observation, including the
// post-reservation check. A missing or malformed file cannot add any
// permission. The choice of SIM1, and whether there is a SIM1, is no part of
// it. Other RATs need no extra file read, they are refused for the RAT.
fn secondary_modes(current: Observation, saved: impl FnOnce() -> Option<[u32; 2]>) -> u32 {
    if !current
        .sample()
        .cs()
        .is_some_and(|cs| matches!(cs.act, 1..=3))
    {
        return 30;
    }
    saved().map_or(0, |pair| pair[Slot::Two as usize])
}

// Only a WouldBlock from the pinned secondary read can produce None.
// Malformed bytes and open errors must never reach the no-write branch.
fn secondary_crosscheck(raw: Result<Vec<u8>>, allow_deferred: bool) -> Result<Option<Observation>> {
    match raw {
        Ok(raw) => Observation::parse(&raw).map(Some),
        Err(Error::InProgress) if allow_deferred => Ok(None),
        Err(error) => Err(error),
    }
}

impl Context<'_> {
    fn current_bus(&self) -> bool {
        self.bus.channel().is_connected()
    }

    fn available_for_effect(&self, work: &Work) -> bool {
        self.available
            && self.radio_on
            && self.current_bus()
            && work.profile_ready(self.core, &self.profile_turn).idle
    }

    fn verify_pair(&self, work: &mut Work, owner: Binding) -> Result<()> {
        if !self.policy.permit_write(self.bus, None) {
            return Err(Error::Aborted);
        }
        Owners::observe(self)
            .and_then(|pair| pair.current(owner, self.source, work))
            .ok_or(Error::Stale)
    }

    fn selection_quiet(core: &Backend, work: &Work, turn: &Turn, owner: Binding) -> bool {
        let line = core.line(owner.slot);
        owner.generation != 0
            && line.owner == owner
            && line.state.unlocked()
            && (work.profile_ready(core, turn).idle || work.data_in_call(core, owner))
    }

    /// The data controller owns the outstanding switch. Reuse this turn's
    /// foreground and IMS observation without opening another turn. A new
    /// call or replacement on either SIM invalidates the original decision.
    pub(crate) fn switch_ready(&self, work: &mut Work, owner: Binding) -> bool {
        self.radio_on
            && self.current_bus()
            && Self::selection_quiet(self.core, work, &self.profile_turn, owner)
            && (!cfg!(feature = "service") || self.verify_cards(work, owner).is_ok())
    }

    /// Both cards of a pair, or the one card that can be used.
    fn verify_cards(&self, work: &mut Work, owner: Binding) -> Result<()> {
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if self.lines[1 - owner.slot as usize].is_none_or(|peer| !peer.status.unlocked()) {
            if !self.policy.permit_write(self.bus, None) {
                return Err(Error::Aborted);
            }
            return profile_apn::Only::current(self, owner, work).ok_or(Error::Stale);
        }
        self.verify_pair(work, owner)
    }

    fn verify(&self, work: &mut Work, owner: Binding) -> Result<()> {
        self.policy.current(self.bus).map_err(|_| Error::Aborted)?;
        if self.core.line(owner.slot).owner != owner || !self.radio_on || !self.current_bus() {
            return Err(Error::Stale);
        }
        if cfg!(feature = "service") && owner.slot == Slot::Two {
            // Also of a card which is alone. Each lookup of its home network
            // ended here with "claim-lookup ... Stale", every 30 s.
            return self.verify_cards(work, owner);
        }
        let transport = work.io()?;
        transport.ready()?;
        for slot in Slot::ALL {
            let line = self.core.line(slot);
            if line.state.unlocked() {
                transport.confirm_line(line.owner)?
            }
        }
        Ok(())
    }
    fn evidence(&self, work: &Work, owner: Binding) -> Result<Snapshot> {
        self.observation(work, owner, false)
    }

    fn observation(&self, work: &Work, owner: Binding, allow_deferred: bool) -> Result<Snapshot> {
        let source = self.source;
        let current = source.profile_sample.ok_or(Error::Stale)?;
        let key = current.key();
        let radio = self.lines[Slot::Two as usize].ok_or(Error::Stale)?;
        if !matches!(radio.owner,Witness::Secondary(g) if g.card==key)
            || source.epoch() != Some(key.run_ns)
            || self.core.line(Slot::Two).owner != owner
        {
            return Err(Error::Stale);
        }
        let first = (key.run_ns / 1_000_000) as u32;
        let raw = source.nodes.read(Node::State)?;
        let state = a22x_profile_primary::secondary::StatusRecord::from_health(
            &raw,
            key.run_ns,
            healthy_run,
        )?;
        let num = |name: &str| state.number(name);
        let port_ready = a22x_radio_core::flight::port_ready(|k| num(k).map(i64::from));
        let check = secondary_crosscheck(source.nodes.read(Node::Secondary), allow_deferred)?;
        let readiness = work.profile_ready(self.core, &self.profile_turn);
        let idle = self.available && readiness.idle;
        let line = self.core.line(Slot::Two);
        let evidence = Evidence {
            current_line: owner.slot == Slot::Two
                && line.owner == owner
                && line.state == radio.status,
            no_flight: self.radio_on,
            same_bus_owned: self.current_bus(), // full policy recheck precedes every effect
            awake: true, // AutomaticSecond checks the two clock domains on every observation
            query_idle: idle,
            objects: line.state.unlocked() && radio.unlock == 1,
            idle,
            primary_query_done: true, // intersected with primary.project below
            port_ready,
            observed_generation: num("t_first"),
            line_generation: Some(first),
            registration_count: num("d17q_reg1"),
            lost: num("d17d_lost"),
            crosscheck: check,
            mms_idle: work.mms_idle(),
            legacy: Legacy {
                // Bits 1 to 4 are the IMS session and the access point of
                // SIM1. They have no say in the attach profile of SIM2:
                // Samsung's RIL gives each SIM its own without a look at
                // the other one. The rest shows that the record is there.
                flags: num("d17d_flags").map(|flags| flags & !30),
                d_run: Some(key.run_ns),
                e_run: Some(key.run_ns),
                ims_unregistered: readiness.ims_unregistered[Slot::Two as usize],
                no_initial_pending: true,
                device_present: self.lines[0].is_some(),
                // No allowed radio modes are inferred from the current RAT.
                allowed_modes: secondary_modes(current, || self.policy.profile.saved_networks()),
                ..Default::default()
            },
            ..Default::default()
        };
        Ok(Snapshot { current, evidence })
    }
}

// A generation that was already detached during a secondary recheck
// cannot be interrupted twice. Its MM owner still needs to release the
// matching Files binding even when the profile engine has no active line.
fn end_secondary(
    primary: &mut primary::Primary,
    service: &mut profile::Service,
    detached: &mut Option<Binding>,
    owner: Binding,
) -> Result<Update> {
    match *detached {
        Some(retired) if retired == owner && service.binding().is_none() => {
            *detached = None;
            Ok(Update::default())
        }
        Some(_) => Err(Error::Stale),
        None => primary.detach_secondary(service, owner),
    }
}

// Use exactly the existing two checks. A short category is safe for the
// refusal journal even if the record is malformed or belongs to a new card.
fn secondary_witness(
    cut: &home::Cut,
    sample: Observation,
    read: impl FnOnce() -> Result<Vec<u8>>,
) -> std::result::Result<(), &'static str> {
    if !cut.matches(sample) {
        return Err("counters: dual mismatch");
    }
    let bytes = read().map_err(|error| match error {
        Error::InProgress => "counters: secondary busy",
        Error::Stale => "counters: secondary stale",
        _ => "counters: secondary read",
    })?;
    let live = Observation::parse(&bytes).map_err(|_| "counters: secondary invalid")?;
    if live != sample {
        return Err("counters: secondary changed");
    }
    Ok(())
}

/// A row of the kernel may change between its two reads. That passes at once.
fn settled_evidence(ctx: &Context<'_>, work: &mut Work, b: Binding) -> Result<Snapshot> {
    for _ in 0..4 {
        match ctx.evidence(work, b) {
            Err(Error::Stale) => std::thread::sleep(std::time::Duration::from_millis(1)),
            other => return other,
        }
    }
    ctx.evidence(work, b)
}

// Only an already resolved, pinned pair can outlive a temporarily closed
// publication gate. No subscriber data, HOME value or transport capability.
struct HeldPair {
    owner: Binding,
    primary: Binding,
    current: Observation,
    pair: profile::Pair,
    serial: u64,
    at: Clocks,
}

impl HeldPair {
    fn confirmed(effect: Effect, done: &Completion<'_>) -> Option<profile::Pair> {
        match (effect, done) {
            (Effect::Restore(pair), Completion::Resolved { cut, .. }) if pair.matches(*cut) => {
                Some(pair)
            }
            (Effect::ClaimPair(pair), Completion::Claimed(Outcome::Confirmed)) => Some(pair),
            _ => None,
        }
    }

    fn current(&self, owner: Binding, primary: Binding, event: Observation, now: Clocks) -> bool {
        let Some(boot) = now.boottime_ns.checked_sub(self.at.boottime_ns) else {
            return false;
        };
        let Some(elapsed) = now.monotonic_ns.checked_sub(self.at.monotonic_ns) else {
            return false;
        };
        self.owner == owner
            && owner.slot == Slot::Two
            && owner.generation != 0
            && primary.slot == Slot::One
            && primary.generation != 0
            && self.primary == primary
            && self.current == event
            && event.sample().ps().is_some_and(|ps| ps.registered())
            && elapsed <= 10_000_000_000
            && boot.abs_diff(elapsed) < 100_000_000
    }

    fn deliver(
        self,
        service: &mut profile::Service,
        home: profile::Home,
        file: io::Snapshot<'_>,
        now: Clocks,
        sample: Snapshot,
    ) -> Result<Option<Update>> {
        if !matches!(file.lookup, profile::Lookup::Existing(pair) if pair == self.pair)
            || !self.current(file.binding, self.primary, sample.current, file.clocks)
            || file.clocks.monotonic_ns > now.monotonic_ns
            || file.clocks.boottime_ns > now.boottime_ns
            || !self.current(file.binding, self.primary, sample.current, now)
        {
            return Ok(None);
        }
        let Some(selected) = file.inputs.select(home.as_str(), false).apn else {
            return Ok(None);
        };
        let (kind, name, user, password) = selected.fields();
        if !user.is_empty() || !password.is_empty() {
            return Ok(None);
        }
        let Ok(apn) = Apn::new(kind, name, "", "") else {
            return Ok(None);
        };
        if !Selected::secondary(&file, self.owner, self.current.key(), home, &apn) {
            return Ok(None);
        }
        let Some(request) = service.begin_fallback(self.owner, now, sample)? else {
            return Ok(None);
        };
        let answer = (request.binding() == self.owner
            && request.card() == sample.current.key()
            && request.serial() == self.serial)
            .then_some(home);
        service
            .complete_fallback(request, now, sample, answer, file.inputs)
            .map(Some)
    }
}

#[cfg(all(feature = "service", not(feature = "guest")))]
pub(crate) struct Access {
    pub home: String,
    pub apn: Option<(u8, String, String, String)>,
    pub body: Option<[u8; 320]>,
}

// One machine per MM owner. Losing a card does not erase its pending record.
pub struct Profiles {
    #[cfg(feature = "service")]
    startup: secondary_start::Startup,
    #[cfg(feature = "service")]
    recheck: Option<secondary_start::Recheck>,
    service: profile::Service,
    primary: primary::Primary,
    primary_key: Option<Binding>,
    // A faster profile recheck can retire this owner before the MM inventory
    // sees a physical change. Consume its withdrawal exactly once.
    detached: Option<Binding>,
    /// Since when the SIM2 home network is known without an LTE profile.
    resolved: Option<(Binding, u64)>,
    /// Since when the two passive samples of SIM2 disagree.
    unsettled: Option<u64>,
    /// This sample of SIM2 was only a moment between two reports.
    postponed: bool,
    /// SIM2 has packet service over LTE, so no profile is left to send.
    on_lte: bool,
    /// SIM2 may still get its last access point. Its radio waits for that.
    pub(crate) hold_radio: bool,
    pub(crate) given: Option<Box<[u8; 320]>>,
    /// Since when a present SIM2 has no profile owner.
    orphaned: Option<(Binding, u64)>,
    primary_waiting: Option<HomeClaim>,
    #[cfg(all(feature = "service", not(feature = "guest")))]
    lone: Option<(u8, String, String, String)>,
    primary_origin: Option<primary_home::Access>,
    /// A newly witnessed pair for a verified card or run-cache readback.
    /// Never appears in View::paired or the lookup/command paths.
    primary_readback: Option<primary_home::Access>,
    primary_current: bool,
    // One-poll readback for display when the peer is explicitly absent.
    // Never consult it for APN selection, a command or an IMS grant.
    display_home: Option<(Binding, profile::Home)>,
    owners: Option<Owners>,
    held_pair: Option<HeldPair>,
    primary_next: u64,
    files: io::Files,
    store: home::Store,
    pending: Option<Ticket>,
    waiting: Option<Attempt>,
    settings: Option<io::Ready<'static>>,
    next: u64,
    valid: bool,
    invalid: Option<&'static str>,
    #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
    reported: String,
    #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
    reports: u16,
}

impl Profiles {
    pub fn new(files: io::Files, store: home::Store) -> Result<Self> {
        #[cfg(feature = "service")]
        let (startup, service) = secondary_start::Startup::configured()?;
        #[cfg(not(feature = "service"))]
        let service = profile::Service::new(true);
        Ok(Self {
            #[cfg(feature = "service")]
            startup,
            #[cfg(feature = "service")]
            recheck: None,
            service,
            primary: Default::default(),
            primary_key: None,
            detached: None,
            resolved: None,
            unsettled: None,
            postponed: false,
            on_lte: false,
            hold_radio: false,
            given: None,
            orphaned: None,
            primary_waiting: None,
            #[cfg(all(feature = "service", not(feature = "guest")))]
            lone: None,
            primary_origin: None,
            primary_readback: None,
            primary_current: false,
            display_home: None,
            owners: None,
            held_pair: None,
            primary_next: 0,
            files,
            store,
            pending: None,
            waiting: None,
            settings: None,
            next: 0,
            valid: false,
            invalid: None,
            #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
            reported: String::new(),
            #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
            reports: 0,
        })
    }
    pub fn bind(&mut self, work: &mut Work, owner: Binding) -> Result<()> {
        if owner.slot != Slot::Two {
            return Ok(());
        }
        if self.detached.is_some() {
            return Err(Error::Stale);
        }
        self.files.bind(owner)?;
        let update = self.service.bind(owner)?;
        self.next = 0;
        self.accept(work, update)
    }
    /// The profile owner was retired while the card stayed in place. Its
    /// generation cannot be used again, so the inventory has to withdraw the
    /// line once and publish it as a new one. In flight mode every owner is
    /// retired at once, as there is nothing to prepare for the radio. A new
    /// line would only end what the present one does over Wi-Fi, so it comes
    /// with the end of flight mode.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub fn renewal_due(&mut self, now: u64, flight: bool) -> bool {
        renewal(&mut self.orphaned, self.detached, now, flight)
    }

    /// The other card moved, or the answer got lost, while SIM1's home
    /// network was being read. This ends the lookup, not the service.
    fn abandon_primary(&mut self, work: &mut Work, _why: &str) -> Result<()> {
        let Some(claim) = self.primary_waiting.take() else {
            return Ok(());
        };
        #[cfg(all(feature = "service", not(test)))]
        eprintln!("a22x-modemd: SIM1 home network lookup given up ({_why})");
        self.primary_origin = None;
        self.primary_readback = None;
        self.primary_current = false;
        if !self.primary.abandon_reading() {
            work.io()?.data_unknown();
            return Err(Error::Aborted);
        }
        work.io()?.settle_home(claim)
    }

    /// The card of SIM2 left while its home network was being read, or the
    /// answer cannot be used. As for SIM1: the request only reads this card.
    /// Every other step in doubt still ends the service.
    fn abandon_secondary(&mut self, work: &mut Work, _why: &str) -> Result<()> {
        let Some(begun) = self.waiting.take() else {
            return Ok(());
        };
        if let Some(ticket) = self
            .service
            .unresolved()
            .filter(|t| t.effect() == Effect::Begin)
        {
            if self.files.uncertain() == Some(ticket) {
                self.files.reconcile(ticket, Outcome::Rejected)?;
            }
            let _ = self.service.give_up(ticket)?;
        }
        #[cfg(all(feature = "service", not(test)))]
        eprintln!("a22x-modemd: SIM2 home network lookup given up ({_why})");
        work.io()?.settle(begun)
    }

    pub fn interrupt(&mut self, work: &mut Work, owner: Binding) -> Result<()> {
        self.clear_display();
        // An inspection depends on both owners. Settle that contact even
        // on SIM1 loss, without skipping any outstanding journal checks.
        #[cfg(feature = "service")]
        let interrupted = self.startup.interrupt(&mut self.primary, &self.service);
        #[cfg(not(feature = "service"))]
        let interrupted = Ok(());
        self.owners = None;
        self.held_pair = None;
        self.primary_current = false;
        self.primary_origin = None;
        self.primary_readback = None;
        // Both cards were part of the issued HOME cut. No answer can be
        // attributed after either generation has been withdrawn.
        self.abandon_primary(work, "another card")?;
        if owner.slot != Slot::Two {
            self.primary.interrupt(owner)?;
            self.primary_key = None;
            self.primary_next = 0;
            if self.primary.uncertain() {
                work.io()?.data_unknown();
                return Err(Error::Aborted);
            }
            self.policy_changed(work)?;
            return interrupted;
        }
        self.valid = false;
        #[cfg(feature = "service")]
        {
            self.recheck = None;
        }
        self.settings = None;
        self.pending = None;
        let update = end_secondary(
            &mut self.primary,
            &mut self.service,
            &mut self.detached,
            owner,
        )?;
        self.files.interrupt(owner)?;
        self.abandon_secondary(work, "another card")?;
        self.check(work)?;
        if self.waiting.is_some() || update.ticket.is_some() {
            work.io()?.data_unknown();
            return Err(Error::Aborted);
        }
        interrupted
    }
    // R1 HOME is a local observation, not an instruction to switch lanes.
    // Keep the existing primary service behavior until a distinct approval.
    pub fn lane_status(&self, b: Binding) -> ProfileWork {
        if cfg!(feature = "service") && b.slot == Slot::One {
            return ProfileWork::Disabled;
        }
        self.status(b)
    }

    /// Which condition keeps SIM2 data waiting, for the refusal journal.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub fn pending_reason(&self, b: Binding) -> &'static str {
        if self.service.binding() != Some(b) {
            "profile owner"
        } else if !self.valid {
            self.invalid.unwrap_or("profile invalid: no sample")
        } else if self.waiting.is_some() {
            "profile waiting"
        } else if self.service.home().is_none() {
            let current = self
                .primary
                .secondary_line(&self.service)
                .and_then(|line| line.last)
                .filter(|&seen| self.owners.is_some_and(|o| o.observes_nr(b, seen)));
            self.service.pending_home_reason(b, current)
        } else if self.service.uncertain() {
            "profile uncertain"
        } else {
            "profile work"
        }
    }

    pub fn status(&self, b: Binding) -> ProfileWork {
        if b.slot == Slot::One {
            return if self.primary_key == Some(b) {
                self.primary.status(b)
            } else {
                ProfileWork::Disabled
            };
        }
        if self.service.binding() != Some(b)
            || !self.valid
            || self.waiting.is_some()
            || self.service.home().is_none()
            || self.service.uncertain()
        {
            return ProfileWork::Pending;
        }
        match self.service.work() {
            profile::Work::Submitted => ProfileWork::Submitted(b),
            // As in D18, only an unfinished first turn blocks data. A card
            // attached by an earlier MM process is restored as held, and a
            // refused policy must not leave the SIM without any network.
            profile::Work::Resolved
            | profile::Work::Held
            | profile::Work::Policy
            | profile::Work::Unavailable => ProfileWork::Resolved(b),
            _ => ProfileWork::Pending,
        }
    }
    /// Give a resolved SIM2 its own turn first, as D18 did. A connection
    /// over 2G occupies the line before the LTE profile can be sent. The
    /// turn starts with the home network, not with the first request.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub fn settling(&self, b: Binding, now: u64, packet: impl FnOnce() -> Option<u32>) -> bool {
        const TURN_NS: u64 = 20_000_000_000;
        self.service.work() == profile::Work::Resolved
            && !self.on_lte
            && self.resolved.is_some_and(|(owner, since)| {
                // Keep the original EDGE interval, including on clock rollback.
                // A proven SA session can proceed to normal MM admission.
                owner == b
                    && now.checked_sub(since).is_none_or(|age| {
                        age < TURN_NS
                            && !packet().is_some_and(|code| self.retained_sa_data(b, code))
                    })
            })
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    fn retained_sa_data(&self, b: Binding, code: u32) -> bool {
        let Some(current) = self
            .primary
            .secondary_line(&self.service)
            .and_then(|line| line.last)
        else {
            return false;
        };
        self.valid
            && !self.postponed
            && self.resting()
            && self.files.uncertain().is_none()
            && self.service.gate() == profile::Gate::Registration
            && self.owners.is_some_and(|o| o.observes_nr(b, current))
            && current
                .sample()
                .ps()
                .is_some_and(|ps| u32::from(ps.code) == code)
            && self.service.retained_nr_apn(b, current).is_some()
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    fn mark_resolved(&mut self, now: u64) {
        let Some(owner) = self.service.binding().filter(|_| {
            self.service.home().is_some()
                && !matches!(self.service.gate(), profile::Gate::PacketOnly)
        }) else {
            self.resolved = None;
            return;
        };
        if self.resolved.is_none_or(|(b, _)| b != owner) {
            self.resolved = Some((owner, now));
        }
    }

    /// Validate the selection again on every use. The primary lookup and
    /// the secondary journal have different proofs of the resolved HOME.
    pub fn checked_apn(&mut self, b: Binding, source: &Source, work: &mut Work) -> Option<Apn<'_>> {
        self.checked_selection(b, source, work).ok()
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn lone_choice(&mut self, home: profile::Home) -> Option<&str> {
        let (inputs, enabled) = self.files.inputs().ok()?;
        let selected = inputs
            .select(home.as_str(), false)
            .apn
            .filter(|_| enabled)?;
        let (kind, name, user, password) = selected.fields();
        self.lone = Some((kind, name.into(), user.into(), password.into()));
        self.lone.as_ref().map(|(_, name, ..)| name.as_str())
    }

    /// The access point for the only ready card, by the home network which
    /// the card itself names. The same tables as for a pair decide.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn lone_apn(
        &mut self,
        b: Binding,
        home: profile::Home,
        source: &Source,
        work: &mut Work,
    ) -> Option<Apn<'_>> {
        self.lone = None;
        if self.pending.is_some() || self.files.uncertain().is_some() {
            return None;
        }
        source.epoch()?;
        self.lone_choice(home)?;
        work.io().ok()?.confirm_line(b).ok()?;
        let (kind, name, user, password) = self.lone.as_ref()?;
        Apn::new(*kind, name, user, password).ok()
    }

    /// The same reads and checks, in the same order. Only static categories
    /// leave this method. No failed read is repeated for a diagnostic.
    pub(crate) fn checked_selection(
        &mut self,
        b: Binding,
        source: &Source,
        work: &mut Work,
    ) -> std::result::Result<Apn<'_>, &'static str> {
        if !self.idle() || self.service.pending().is_some() || self.files.uncertain().is_some() {
            return Err("profile busy");
        }
        if cfg!(feature = "service") {
            self.owners
                .ok_or("owner unavailable")?
                .current(b, source, work)
                .ok_or("owner changed")?;
        }
        if b.slot == Slot::One {
            if cfg!(feature = "service") {
                self.primary_home(b).ok_or("primary home")?;
            }
            return self
                .primary
                .checked_apn(b, source, work, &mut self.files)
                .ok_or("primary policy");
        }
        if matches!(self.status(b), ProfileWork::Pending | ProfileWork::Disabled) {
            return Err("unresolved profile");
        }
        let current = source.profile_sample.ok_or("no current line")?;
        if source.epoch() != Some(current.key().run_ns) {
            return Err("run changed");
        }
        if self
            .primary
            .secondary_line(&self.service)
            .and_then(|line| line.last)
            != Some(current)
        {
            return Err("line changed");
        }
        if !current.sample().ps().is_some_and(|ps| ps.registered()) {
            return Err("packet domain");
        }
        let home = self.service.home().ok_or("no home")?;
        let approved = self
            .service
            .apn(b)
            .or_else(|| {
                self.owners?.observes_nr(b, current).then_some(())?;
                self.service.retained_nr_apn(b, current)
            })
            .ok_or("no approved selection")?;
        let s = self
            .files
            .snapshot(b, clocks().map_err(|_| "clock")?)
            .map_err(|_| "file observation")?;
        if !Selected::secondary(&s, b, current.key(), home, &approved) {
            return Err("selection recheck");
        }
        if self.files.confirmed(b).ok() != Some(home) {
            return Err("home recheck");
        }
        let row = source
            .nodes
            .read(Node::Secondary)
            .map_err(|_| "radio observation")?;
        if Observation::parse(&row).ok() != Some(current) {
            return Err("radio changed");
        }
        work.io()
            .and_then(|io| io.confirm_line(b))
            .map_err(|_| "transport recheck")?;
        Ok(approved)
    }

    fn check(&self, work: &mut Work) -> Result<()> {
        if self.files.uncertain().is_some() || self.service.uncertain() {
            work.io()?.data_unknown();
            return Err(Error::Aborted);
        }
        Ok(())
    }
    fn accept(&mut self, work: &mut Work, u: Update) -> Result<()> {
        if let Some(t) = u.cancel {
            if self.pending == Some(t) {
                self.pending = None
            } else if self.settings.as_ref().is_some_and(|r| r.ticket == t) {
                self.settings = None
            } else if matches!(t.effect(), Effect::ReadSettings { .. }) {
                self.files.cancel(t)?
            }
        }
        if u.close_reader {
            self.files.close_reader()
        }
        if let Some(t) = u.ticket {
            if self.pending.replace(t).is_some() {
                return Err(Error::Protocol);
            }
        }
        // The peer's request, a registration or the time went in between.
        // This used to end the service, and with it the lines of both SIMs.
        if lookup_in_doubt(self.service.unresolved(), self.waiting.is_some()) {
            self.abandon_secondary(work, "answer not usable")?;
        }
        self.check(work)
    }
    #[cfg(feature = "service")]
    pub(crate) fn facility(
        &mut self,
        owner: Binding,
        epoch: u32,
        current: Observation,
        superseded: bool,
    ) -> Option<(u32, Option<a22x_sim_settings::start::DisplayDomains>)> {
        if self.service.binding() != Some(owner) || self.detached.is_some() {
            return None;
        }
        let mask = self.startup.facility(owner, epoch, current)?;
        let display = self
            .startup
            .display_domains(owner, epoch, current, superseded);
        Some((mask, display))
    }

    #[cfg(feature = "service")]
    pub(crate) fn radio_boundary(&mut self, work: &mut Work, flight: Option<u64>) -> Result<()> {
        self.startup
            .radio_boundary(&mut self.primary, &self.service, flight)?;
        if let Some(binding) = self.service.binding() {
            self.service.interrupt_registration(binding)?;
        }
        self.policy_changed(work)
    }

    fn completed_for(&mut self, owner: Binding) -> Result<()> {
        match (self.service.binding(), self.detached) {
            (Some(current), None) if current == owner => Ok(()),
            (None, None) => {
                self.detached = Some(owner);
                Ok(())
            }
            _ => Err(Error::Stale),
        }
    }

    pub fn policy_changed(&mut self, work: &mut Work) -> Result<()> {
        self.clear_display();
        self.owners = None;
        self.held_pair = None;
        #[cfg(feature = "service")]
        if self.recheck.take().is_some() {
            let owner = self.service.binding().ok_or(Error::Stale)?;
            return self
                .track_secondary(work, owner, clocks()?, None)
                .map(|_| ());
        }
        if self.service.binding().is_some() {
            let u = self.service.policy_changed(clocks()?)?;
            self.accept(work, u)?;
        }
        Ok(())
    }

    /// A step of an attach profile whose result nobody knows.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn in_doubt(&self) -> bool {
        self.service.uncertain() || self.primary.uncertain() || self.files.uncertain().is_some()
    }
    // Both service and private mode must check profile work before retirement.
    pub(crate) fn idle(&self) -> bool {
        #[cfg(feature = "service")]
        if self.startup.busy() || self.recheck.is_some() {
            return false;
        }
        !self.awaiting()
            && self.settings.is_none()
            && self.pending.is_none()
            && self.waiting.is_none()
            && self.primary_waiting.is_none()
            && !self.primary.reading()
            && !self.service.uncertain()
            && !self.primary.uncertain()
    }

    /// No lookup, settings read or attach is under way for either SIM.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn resting(&self) -> bool {
        self.idle()
            && self.held_pair.is_none()
            && self.detached.is_none()
            && self.unsettled.is_none()
            && !self.files.needs_step()
            && !self.primary.preparing_begin()
            && !self.service.reading_home()
    }

    /// SIM2 is still on its way to LTE, where every step waits for the last.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn attaching(&self) -> bool {
        self.service.binding().is_some()
            && matches!(
                self.service.work(),
                profile::Work::Idle | profile::Work::Resolved | profile::Work::Reading
            )
            && !matches!(
                self.service.gate(),
                profile::Gate::PacketOnly | profile::Gate::Legacy
            )
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn step_deadline_ns(&self) -> Option<u64> {
        self.service
            .binding()
            .and(self.service.deadline_ns())
            .into_iter()
            .chain(self.files.deadline_ns())
            .min()
    }

    pub fn awaiting(&self) -> bool {
        self.files.deadline_ns().is_some()
    }

    pub(crate) fn awaiting_primary(&self) -> bool {
        self.primary_waiting.is_some()
    }

    /// Test both possible home codes against one validated provider catalogue.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn catalogue_knows(&mut self, codes: [&str; 2]) -> [bool; 2] {
        self.files
            .inputs()
            .ok()
            .and_then(|(inputs, _)| inputs.networks().ok())
            .map_or([false; 2], |n| codes.map(|code| n.known(code)))
    }

    /// A choice which changes no selection leaves all work under way alone.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn card_apn(
        &mut self,
        slot: Slot,
        card: Option<profile::CardApn>,
        work: &mut Work,
    ) -> Result<(io::CardUse, Option<String>)> {
        let (used, name, changed) = self.files.card_apn(slot, card)?;
        if changed {
            self.policy_changed(work)?;
        }
        Ok((used, name))
    }

    /// The home network code derived from SIM1's own files, for when the
    /// modem's lookup gives none.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn sim1_card_home(&mut self, owner: Binding, home: profile::Home) {
        self.primary.card_home(owner, home);
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn constrain_secondary_home(&mut self, owner: Binding, home: profile::Home) {
        if owner.slot != Slot::Two
            || self.detached.is_some()
            || self.service.binding() != Some(owner)
            || self.service.home().is_some()
        {
            return;
        }
        if let Some(key) = self.service.card() {
            // This evidence is optional. Files ignores a late or stale card
            // and keeps contradictory evidence closed until withdrawal.
            let _ = self.files.constrain_home(owner, key, home);
        }
    }

    pub(crate) fn primary_home(&self, owner: Binding) -> Option<profile::Home> {
        self.primary_result(owner).ok()
    }

    fn primary_result(&self, owner: Binding) -> std::result::Result<profile::Home, &'static str> {
        if !self.primary_current {
            return Err(if self.primary_origin.is_some() {
                "pair"
            } else {
                "origin"
            });
        }
        if self.primary_key != Some(owner) {
            return Err("owner");
        }
        if self.primary_waiting.is_some() {
            return Err("waiting");
        }
        if self.service.uncertain() || self.files.uncertain().is_some() {
            return Err("uncertain");
        }
        self.primary.home_result(owner)
    }

    /// The same choice for a card which has just been put in, from the first
    /// digits of its own number. No line exists yet, and nothing is kept: the
    /// home network of the line is still confirmed in the ordinary way.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn new_card_access(&mut self, digits: [u8; 6]) -> Option<Access> {
        let key = std::str::from_utf8(&digits).ok()?;
        let (inputs, _) = self.files.inputs().ok()?;
        let networks = inputs.networks().ok()?;
        let home = match (networks.known(&key[..5]), networks.known(key)) {
            (true, false) => &key[..5],
            (false, true) => key,
            _ => return None,
        };
        Some(Self::access(&inputs, home))
    }

    /// The automatic choice for a home network. A manual file is the
    /// caller's business and leaves both results empty here.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn home_access(&mut self, home: profile::Home) -> Option<Access> {
        let (inputs, _) = self.files.inputs().ok()?;
        Some(Self::access(&inputs, home.as_str()))
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    fn access(inputs: &a22x_profile_service::Inputs<'_>, home: &str) -> Access {
        let selected = inputs.select(home, true);
        let apn = selected.apn.map(|apn| {
            let (kind, name, user, password) = apn.fields();
            (kind, name.to_owned(), user.to_owned(), password.to_owned())
        });
        Access {
            home: home.to_owned(),
            apn,
            body: selected.body,
        }
    }

    pub(crate) fn clear_display(&mut self) {
        self.display_home = None;
    }

    pub(crate) fn display_home(&self, owner: Binding) -> Option<profile::Home> {
        let (expected, home) = self.display_home?;
        (expected == owner
            && self.primary_key == Some(owner)
            && self.idle()
            && self.files.uncertain().is_none())
        .then_some(home)
    }

    /// Require the last tracked line from this MM turn and the exact durable
    /// lookup pair. Never substitute the visited network for the home network.
    pub(crate) fn secondary_home(&self, owner: Binding) -> Option<profile::Home> {
        if owner.slot != Slot::Two
            || self.service.binding() != Some(owner)
            || self.detached.is_some()
            || !self.valid
            || self.waiting.is_some()
            || self.service.uncertain()
            || self.primary.uncertain()
            || self.files.uncertain().is_some()
            || !self
                .owners?
                .observes(owner, self.primary.secondary_line(&self.service)?.last?)
        {
            return None;
        }
        let home = self.service.home()?;
        (self.files.confirmed(owner).ok()? == home).then_some(home)
    }

    /// Reuse parsed public metadata only while the matching files are live.
    /// No label is evidence for an automatic profile choice.
    pub(crate) fn operator_plan(
        &mut self,
        previous: Option<&std::sync::Arc<a22x_ims_live_ports::DialPlan>>,
    ) -> Option<std::sync::Arc<a22x_ims_live_ports::DialPlan>> {
        self.files
            .with_catalogues(|mbpi, android, seal| {
                a22x_ims_live_ports::DialPlan::shared(previous, mbpi, android, seal)
            })
            .ok()
    }

    pub(crate) fn primary_deadline(&self) -> u64 {
        self.primary
            .deadline_ns()
            .map_or(self.primary_next, |d| d.min(self.primary_next))
    }
    pub fn dispatch(&mut self, bus: &Connection, msg: &Message) -> Result<()> {
        if let Some(done) = self.files.dispatch_on(bus, clocks()?.boottime_ns, msg) {
            if self.settings.replace(done).is_some() {
                return Err(Error::Protocol);
            }
        }
        Ok(())
    }
    pub fn deadline_ns(&self) -> Option<u64> {
        #[cfg(feature = "service")]
        if let Some(check) = &self.recheck {
            return Some(check.deadline());
        }
        #[cfg(feature = "service")]
        if let Some(deadline) = self.startup.deadline() {
            return Some(deadline);
        }
        let primary = self
            .primary_key
            .map(|_| self.primary_next)
            .into_iter()
            .chain(self.primary.deadline_ns())
            .min();
        if self.service.binding().is_none() {
            return primary;
        }
        if self.files.needs_step() || self.pending.is_some() || self.settings.is_some() {
            return Some(0);
        }
        [
            Some(self.next),
            self.files.deadline_ns(),
            self.primary
                .secondary_line(&self.service)
                .and_then(|_| self.service.deadline_ns()),
            self.primary.secondary_deadline_ns(),
            primary,
        ]
        .into_iter()
        .flatten()
        .min()
    }
    #[cfg(feature = "service")]
    fn may_recheck(&self) -> bool {
        self.idle()
            && !self.primary.preparing_begin()
            && self.files.uncertain().is_none()
            && self.service.work() == profile::Work::Idle
            && self.service.pending().is_none()
            && !self.service.reading_home()
            && self.service.home().is_none()
            && self.held_pair.is_none()
            && self.detached.is_none()
    }

    fn sample(
        &mut self,
        work: &mut Work,
        ctx: &Context<'_>,
        owner: Binding,
        now: Clocks,
    ) -> Result<Option<Snapshot>> {
        // Only a missing passive observation is a withdrawal. Preserve
        // every verification, transport and file error from a present pair.
        let sample =
            if ctx.source.profile_sample.is_none() || ctx.lines[Slot::Two as usize].is_none() {
                None
            } else {
                #[cfg(feature = "service")]
                let may_defer = self.may_recheck() && self.owners.is_some();
                #[cfg(not(feature = "service"))]
                let may_defer = false;
                let mut sample = ctx.observation(work, owner, may_defer)?;
                #[cfg(feature = "service")]
                self.startup.observe(ctx, sample.current, now);
                let key = sample.current.key();
                self.files.select_card(owner, key)?;
                self.files
                    .snapshot(owner, now)?
                    .fill_legacy(&mut sample.evidence.legacy);
                Some(sample)
            };
        #[cfg(feature = "service")]
        if let Some(s) = sample.filter(|s| s.evidence.crosscheck != Some(s.current)) {
            let line = self.primary.secondary_line(&self.service);
            // Before the very first agreement there is no Line. Never
            // carry a partial quiet interval or an earlier service card
            // across this cold-start exception.
            let first = s.evidence.crosscheck.is_none()
                && self.service.card().is_none()
                && self.primary.secondary_deadline_ns().is_none();
            if (line.is_some() || first) && self.may_recheck() {
                if let Some(check) = self.owners.and_then(|owners| {
                    secondary_start::Recheck::begin(ctx, owners, owner, now, s, line)
                }) {
                    self.service.interrupt_registration(owner)?;
                    if s.evidence.crosscheck.is_some() {
                        self.startup.domain_changed(s.current);
                    }
                    self.recheck = Some(check);
                    return Ok(None);
                }
            }
        }
        // Several events arrive within one turn while SIM2 moves to LTE. The
        // same card in both samples is still the same line, so compare again
        // on the next turn. Only a lasting difference retires the owner.
        #[cfg(feature = "service")]
        match sample {
            Some(s)
                if s.evidence
                    .crosscheck
                    .is_some_and(|c| c != s.current && c.key() == s.current.key()) =>
            {
                let since = *self.unsettled.get_or_insert(now.boottime_ns);
                if now.boottime_ns.saturating_sub(since) < UNSETTLED_NS {
                    self.postponed = true;
                    return Ok(None);
                }
            }
            // One unreadable sample while the line itself is still published.
            // A card that really leaves comes through interrupt().
            None if self.service.binding() == Some(owner)
                && ctx.core.line(Slot::Two).owner == owner
                && ctx.core.line(Slot::Two).state.unlocked() =>
            {
                let since = *self.unsettled.get_or_insert(now.boottime_ns);
                if now.boottime_ns.saturating_sub(since) < UNSETTLED_NS {
                    self.postponed = true;
                    return Ok(None);
                }
            }
            _ => self.unsettled = None,
        }
        let out = self.track_secondary(work, owner, now, sample)?;
        #[cfg(feature = "service")]
        if out.plan.poll == a22x_profile_primary::secondary::Poll::Settings
            && self.idle()
            && self.service.pending().is_none()
            && !self.hold_radio
        {
            if let Some(sample) = out.after.track {
                self.startup
                    .begin(ctx, work, &mut self.primary, &self.service, sample, now)?;
            }
        }
        Ok(out.after.track)
    }

    fn track_secondary(
        &mut self,
        work: &mut Work,
        owner: Binding,
        now: Clocks,
        sample: Option<Snapshot>,
    ) -> Result<a22x_profile_primary::owner::SecondaryUpdate> {
        let out = self
            .primary
            .advance_secondary(&mut self.service, owner, now, sample)?;
        if out.plan.detach || out.after.detach {
            if self.service.binding().is_some() || self.detached.replace(owner).is_some() {
                return Err(Error::Stale);
            }
            #[cfg(not(feature = "service"))]
            crate::stage("profile-detached");
            #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
            eprintln!(
                "a22x-modemd: SIM2 profile owner retired (sample={} crosscheck={:?} objects={:?})",
                sample.is_some(),
                sample.map(|s| s.evidence.crosscheck == Some(s.current)),
                sample.map(|s| s.evidence.objects)
            );
        }
        self.accept(work, out.profile)?;
        Ok(out)
    }

    fn primary_poll(
        &mut self,
        work: &mut Work,
        ctx: &Context<'_>,
        now: Clocks,
        data: &mut a22x_data_files::Files,
    ) -> Result<bool> {
        if now.boottime_ns < self.primary_next
            && self
                .primary
                .deadline_ns()
                .is_none_or(|d| d > now.boottime_ns)
        {
            return Ok(false);
        }
        self.primary_next = now.boottime_ns.saturating_add(SAMPLE);
        let Some(access) = primary_home::Access::read(ctx, work) else {
            self.abandon_primary(work, "no access")?;
            if self.primary_waiting.is_some() || self.primary.reading() || self.primary.uncertain()
            {
                #[cfg(feature = "service")]
                eprintln!(
                    "a22x-modemd: primary_poll_abort reason=access_none waiting={} reading={} uncertain={}",
                    self.primary_waiting.is_some(),
                    self.primary.reading(),
                    self.primary.uncertain()
                );
                work.io()?.data_unknown();
                return Err(Error::Aborted);
            }
            return Ok(self.primary.suspend() && !cfg!(feature = "service"));
        };
        let b = ctx.core.line(Slot::One).owner;
        let Some(r) = ctx.lines[0].filter(|r| r.status.unlocked()) else {
            return Ok(false);
        };
        let Witness::Primary(event) = r.owner else {
            return Err(Error::Stale);
        };
        let run = ctx.source.epoch().ok_or(Error::Stale)?;
        self.primary.bind(b, run, event)?;
        let before = self.lane_status(b);
        self.primary_key = Some(b);
        // Only a previously confirmed, still identical live pair can be
        // considered for a read-only comparison. HOME is not a Set grant.
        let paired = (self.primary_origin == Some(access)
            && access.proof().is_some()
            && self.idle()
            && self.service.pending().is_none()
            && self.files.uncertain().is_none())
        .then_some(access);
        macro_rules! view {
            () => {
                primary::View {
                    secondary: &self.service,
                    proof: access.proof(),
                    files: &mut self.files,
                    control: None,
                    paired,
                    grant: None,
                    session: ctx.primary_session,
                    allowed_modes: ctx.primary_modes,
                    exposed: ctx.primary_exposed && r.status.unlocked() && r.unlock == 1,
                }
            };
        }
        let reading = self.primary.reading();
        if self.primary_waiting.is_some() && self.primary_origin != Some(access) {
            self.abandon_primary(work, "cards changed")?;
            return Ok(false);
        }
        if reading && self.primary_origin != Some(access) {
            #[cfg(feature = "service")]
            eprintln!("a22x-modemd: primary_poll_abort reason=origin_changed");
            work.io()?.data_unknown();
            return Err(Error::Aborted);
        }
        let preparing = self.primary.preparing_begin();
        if preparing {
            // Keep the pair admitted by Inspect through the only Begin.
            // A replacement may not inherit a partially observed lookup.
            if self.primary_origin != Some(access) {
                self.primary.suspend();
                return Ok(false);
            }
            if self.pending.is_some()
                || self.waiting.is_some()
                || self.awaiting()
                || self.settings.is_some()
                || self.service.pending().is_some()
            {
                self.primary.defer_begin();
                return Ok(false);
            }
            ctx.verify(work, b)?;
            match access.verify(ctx, work, data, None) {
                Err(Error::InProgress) => {
                    self.primary.defer_begin();
                    return Ok(false);
                }
                Ok(primary_home::Begin::Ready) => {}
                Ok(primary_home::Begin::RefusedBeforeWrite) => return Err(Error::Protocol),
                Err(error) => return Err(error),
            }
        }
        let initial = view!();
        let ticket = match self.primary.observe(ctx, work, initial, now) {
            Ok(t) => t,
            Err(_) if self.primary_waiting.is_some() => {
                self.abandon_primary(work, "no answer")?;
                return Ok(false);
            }
            Err(_err) if reading || self.primary.uncertain() => {
                #[cfg(feature = "service")]
                eprintln!(
                    "a22x-modemd: primary_poll_abort reason=observe_err reading={reading} uncertain={} err={_err:?}",
                    self.primary.uncertain()
                );
                work.io()?.data_unknown();
                return Err(Error::Aborted);
            }
            Err(error) => return Err(error),
        };
        // A failed Drain or renewal of SIM2 drops primary_origin. A SIM1
        // file read can fill a missing result or corroborate a completed
        // one. Recheck both cards and publish only a readback. The paired
        // comparison above still requires the original live access.
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if self.primary_origin.is_none() && self.primary_waiting.is_none() && ticket.is_none() {
            if self.primary.recovered_for(b, run, event) && access.same_cards(ctx) {
                if self.primary_readback.is_none() {
                    crate::note("SIM1 restored home witnessed by current pair");
                }
                self.primary_readback = Some(access);
            } else {
                self.primary_readback = None;
            }
        }
        if let Some(ticket) = ticket {
            if ticket.owner() != b || self.primary_waiting.is_some() && ticket.mutating() {
                return Err(Error::Stale);
            }
            let attempt = if ticket.mutating() {
                // This profile never grants APN_CTL or InitialSubmit.
                if !preparing || !ticket.begin() {
                    return Err(Error::Unsupported);
                }
                ctx.verify(work, b)?;
                let serial = work.next_serial()?;
                Some(work.io()?.reserve_home(b, serial)?)
            } else {
                None
            };
            // Hold the original descriptor across the new card and profile
            // observations. Failure to acquire it cannot trigger a reopen.
            let request = match attempt {
                Some(_) => match ctx.source.nodes.open(Node::HomeRequest) {
                    Ok(file) => Some(file),
                    Err(_err) => {
                        #[cfg(feature = "service")]
                        eprintln!("a22x-modemd: home_open err={_err:?}");
                        None
                    }
                },
                None => None,
            };
            let view = view!();
            let mut issued = Outcome::Rejected;
            let mut admission = Ok(primary_home::Begin::Ready);
            let result = self.primary.complete(
                ticket,
                clocks()?,
                ctx,
                work,
                view,
                &mut self.store,
                access,
                |work, e| {
                    let Some(a) = attempt else {
                        return Outcome::Rejected;
                    };
                    match e {
                        primary::Effect::HomeBegin(body) => {
                            let Some(file) = request else {
                                return Outcome::Rejected;
                            };
                            admission = access.verify(ctx, work, data, Some(a));
                            issued = primary_home::Begin::handoff(&admission, || {
                                let Some(deadline) = clock()
                                    .ok()
                                    .and_then(|c| home::submission_deadline(body, c.boot_ns))
                                else {
                                    #[cfg(feature = "service")]
                                    eprintln!("a22x-modemd: home_deadline_none");
                                    return Outcome::Rejected;
                                };
                                match work.io().and_then(|io| {
                                    io.write(a.attempt, Output::HomeBegin(file, body), deadline)
                                }) {
                                    Ok(Delivery::Written) => Outcome::Confirmed,
                                    Ok(Delivery::Unknown) => {
                                        #[cfg(feature = "service")]
                                        eprintln!("a22x-modemd: home_io_write delivery=Unknown");
                                        Outcome::Unknown
                                    }
                                    Err(_err) => {
                                        #[cfg(feature = "service")]
                                        eprintln!("a22x-modemd: home_io_write err={_err:?}");
                                        Outcome::Rejected
                                    }
                                }
                            });
                            issued
                        }
                        // No verified APN_CTL or CP write authority in this profile.
                        primary::Effect::Set { apn, reopen } => {
                            let _ = (apn, reopen);
                            Outcome::Rejected
                        }
                        primary::Effect::InitialSubmit(_body) => Outcome::Rejected,
                    }
                },
            );
            if self.primary_waiting.is_some() && (result.is_err() || self.primary.uncertain()) {
                self.abandon_primary(work, "answer not usable")?;
                return Ok(false);
            }
            if self
                .primary
                .home_fenced(ticket, &admission, reading, &result, issued)
            {
                #[cfg(feature = "service")]
                {
                    let issued_tag = match issued {
                        Outcome::Confirmed => "Confirmed",
                        Outcome::Rejected => "Rejected",
                        Outcome::Unknown => "Unknown",
                    };
                    eprintln!(
                        "a22x-modemd: home_fenced reading={reading} uncertain={} admission={admission:?} issued={issued_tag} result={result:?}",
                        self.primary.uncertain()
                    );
                }
                work.io()?.data_unknown();
                return Err(Error::Aborted);
            }
            if let Some(a) = attempt {
                if self.primary.reading() {
                    self.primary_origin = Some(access);
                    if self.primary_waiting.replace(a).is_some() {
                        return Err(Error::Protocol);
                    }
                } else {
                    work.io()?.settle_home(a)?
                }
            }
            result?;
            if self.primary.preparing_begin() {
                self.primary_origin = Some(access);
            }
            if reading && !self.primary.reading() {
                work.io()?.settle_home(
                    self.primary_waiting
                        .take()
                        .filter(|a| a.attempt.owner == b)
                        .ok_or(Error::Stale)?,
                )?;
            }
        }
        Ok(before != self.lane_status(b))
    }

    fn execute(
        &mut self,
        work: &mut Work,
        ctx: &Context<'_>,
        ticket: Ticket,
        mut sample: Snapshot,
    ) -> Result<()> {
        let b = ticket.binding();
        let card = ticket.card();
        let effect = ticket.effect();
        if self.service.pending() != Some(ticket)
            || self.service.binding() != Some(b)
            || sample.current.key() != card
        {
            return Err(Error::Stale);
        }
        // A step without a reservation ends as rejected. Leaving through an
        // error here would lose its ticket, and the card would wait for it.
        let admitted = match ctx.verify(work, b) {
            Ok(()) => true,
            Err(Error::Stale | Error::InProgress) => false,
            Err(e) => return Err(e),
        };
        let attempt = if effect.mutating() && admitted && ctx.available_for_effect(work) {
            let serial = work.next_serial()?;
            let op_kind = match effect {
                Effect::ClaimLookup => crate::transport::OpKind::ProfileLookup,
                Effect::Begin => crate::transport::OpKind::ProfileHomeBegin,
                Effect::ClaimPair(_) => crate::transport::OpKind::ProfilePair,
                Effect::ClaimAttach => crate::transport::OpKind::ProfileAttach,
                Effect::Submit(_) => crate::transport::OpKind::ProfileSubmit,
                _ => crate::transport::OpKind::Generic,
            };
            Some(work.io()?.reserve_op(b, serial, 0, op_kind)?)
        } else {
            None
        };
        // A fresh profile and both owners must be checked after opening
        // the command descriptor and before submitting the initial APN.
        let initial_fd = if attempt.is_some() && matches!(effect, Effect::Submit(_)) {
            ctx.source.nodes.open(Node::Command).ok()
        } else {
            None
        };
        let now = clocks()?;
        // Never allow a pre-fsync observation to authorize a later action.
        let mut permitted = !effect.mutating() || attempt.is_some();
        if let Some(a) = attempt {
            let check = ctx.evidence(work, b).map(|s| self.primary.project(s));
            permitted = check.is_ok_and(|s| {
                let mut left = s.evidence;
                left.wake_offset_ns = sample.evidence.wake_offset_ns;
                left.quiet_since_monotonic_ns = sample.evidence.quiet_since_monotonic_ns;
                left.legacy.attach_exists = sample.evidence.legacy.attach_exists;
                left.legacy.no_apn_override = sample.evidence.legacy.no_apn_override;
                left.legacy.data_enabled = sample.evidence.legacy.data_enabled;
                left == sample.evidence && s.current == sample.current
            }) && ctx.verify(work, a.owner).is_ok()
                && ctx.available_for_effect(work)
                && sample.evidence.idle
                && sample.evidence.port_ready;
        }
        if permitted && attempt.is_some() {
            let mut legacy = sample.evidence.legacy;
            let attach = matches!(effect, Effect::ClaimAttach | Effect::Submit(_));
            let paired = self
                .service
                .home()
                .filter(|h| !attach || self.files.confirmed(b).ok() == Some(*h));
            permitted = self.files.snapshot(b, now).is_ok_and(|s| {
                s.fill_legacy(&mut legacy);
                s.card == card
                    && legacy == sample.evidence.legacy
                    && (!attach
                        || paired.zip(self.service.apn(b)).is_some_and(|(home, apn)| {
                            Selected::secondary(&s, b, card, home, &apn)
                        }))
            }) && ctx.verify(work, b).is_ok()
                && ctx.available_for_effect(work);
        }
        #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
        let witness_refusal = std::cell::Cell::new(None);
        let mut source = home::Reader {
            store: &mut self.store,
            root: || ctx.policy.profile.home_root(),
            clock: || clocks().unwrap_or_default(),
            guard: |cut: &home::Cut| {
                let check = secondary_witness(cut, sample.current, || {
                    ctx.source.nodes.read(Node::Secondary)
                });
                #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
                witness_refusal.set(check.err());
                check.is_ok()
            },
        };
        let mut write = |request: Output<'_>| -> io::Delivery {
            let Some(a) = attempt else {
                return io::Delivery::NotAttempted;
            };
            if ctx.verify(work, b).is_err() || !ctx.available_for_effect(work) {
                return io::Delivery::NotAttempted;
            }
            // The profile snapshot predates the independent HOME recheck.
            // Both slots must spend exactly the interval on that packet.
            let deadline = match &request {
                Output::HomeBegin(_, body) => {
                    let Some(until) = clock()
                        .ok()
                        .and_then(|c| home::submission_deadline(body, c.boot_ns))
                    else {
                        return io::Delivery::NotAttempted;
                    };
                    until
                }
                _ => now.boottime_ns.saturating_add(LIMIT),
            };
            match work.io().and_then(|io| io.write(a, request, deadline)) {
                Ok(Delivery::Written) => io::Delivery::Written,
                Ok(Delivery::Unknown) => io::Delivery::Unknown,
                Err(_) => io::Delivery::NotAttempted,
            }
        };
        #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
        let mut begin_refusal = None;
        #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
        let mut inspect_refusal = None;
        let output = if !permitted {
            Err(Error::Stale)
        } else {
            match effect {
                Effect::Inspect => match self.files.inspect(ticket, now, &mut source) {
                    Ok(ready) => Ok(Some(ready)),
                    Err(error) => {
                        #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
                        {
                            inspect_refusal = self.files.refusal();
                        }
                        Err(error)
                    }
                },
                Effect::Restore(_) => self.files.restore(ticket, now, &mut source).map(Some),
                Effect::Poll => self.files.poll_home(ticket, now, &mut source).map(Some),
                Effect::Begin => {
                    let sent = self.files.begin_with(
                        ticket,
                        now,
                        &mut source,
                        (&mut self.service, sample),
                        || {
                            ctx.source
                                .nodes
                                .open(Node::HomeRequest)
                                .map_err(|_| home::Error::Unavailable)
                        },
                        |file, body| write(Output::HomeBegin(file, body)),
                    );
                    #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
                    {
                        begin_refusal = witness_refusal.get().or_else(|| self.files.refusal());
                    }
                    sent.map(Some)
                }
                Effect::Submit(_) => self
                    .files
                    .submit(ticket, now, &mut self.service, sample, |body| {
                        let Some(file) = initial_fd else {
                            return Outcome::Rejected;
                        };
                        match write(Output::InitialSubmit(file, body)) {
                            io::Delivery::NotAttempted => Outcome::Rejected,
                            io::Delivery::Written => {
                                self.given = Some(Box::new(*body));
                                Outcome::Confirmed
                            }
                            io::Delivery::Unknown => Outcome::Unknown,
                        }
                    })
                    .map(Some),
                Effect::ReadSettings { .. } => self.files.apply(
                    b,
                    ticket.serial(),
                    now,
                    io::Request::ReadSettings {
                        ticket,
                        device: DEVICE_IDS[Slot::Two as usize],
                        home: self.service.home().ok_or(Error::Stale)?,
                    },
                ),
                Effect::Build => {
                    self.files
                        .apply(b, ticket.serial(), now, io::Request::Build(ticket))
                }
                Effect::ClaimLookup | Effect::ClaimPair(_) | Effect::ClaimAttach => self
                    .files
                    .apply(b, ticket.serial(), now, io::Request::Claim(ticket)),
            }
        };
        #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
        if effect != Effect::Poll || output.is_err() {
            // The step and a fixed error name. No profile or home network.
            let name = match effect {
                Effect::Inspect => "inspect",
                Effect::Restore(_) => "restore",
                Effect::Poll => "poll",
                Effect::Begin => "begin",
                Effect::Submit(_) => "submit",
                Effect::ReadSettings { .. } => "settings",
                Effect::Build => "build",
                Effect::ClaimLookup => "claim-lookup",
                Effect::ClaimPair(_) => "claim-pair",
                Effect::ClaimAttach => "claim-attach",
            };
            eprintln!(
                "a22x-modemd: SIM2 profile step {name} attempt={} permitted={permitted} {}{}",
                attempt.is_some(),
                match &output {
                    Ok(Some(ready)) => match ready.result {
                        Completion::Failed => "failed",
                        Completion::Claimed(Outcome::Confirmed)
                        | Completion::Begun(Outcome::Confirmed)
                        | Completion::Submitted(Outcome::Confirmed) => "confirmed",
                        Completion::Claimed(_)
                        | Completion::Begun(_)
                        | Completion::Submitted(_) => "rejected",
                        _ => "done",
                    }
                    .to_owned(),
                    Ok(None) => "waiting".to_owned(),
                    Err(e) => format!("error {e:?}"),
                },
                if effect == Effect::Inspect {
                    inspect_refusal.map_or_else(String::new, |r| format!(" ({r})"))
                } else if effect == Effect::Begin {
                    begin_refusal.map_or_else(String::new, |r| format!(" ({r})"))
                } else {
                    String::new()
                }
            );
        }
        let done = match output {
            Ok(Some(ready)) if ready.ticket == ticket => ready.result,
            Ok(None) if matches!(effect, Effect::ReadSettings { .. }) => return Ok(()),
            Ok(_) => return Err(Error::Protocol),
            Err(_) => match effect {
                Effect::ClaimLookup | Effect::ClaimPair(_) | Effect::ClaimAttach => {
                    Completion::Claimed(Outcome::Rejected)
                }
                Effect::Begin => Completion::Begun(Outcome::Rejected),
                Effect::Submit(_) => Completion::Submitted(Outcome::Rejected),
                _ => Completion::Failed,
            },
        };
        let began = matches!(done, Completion::Begun(Outcome::Confirmed));
        let replied = matches!(done, Completion::Resolved { .. } | Completion::Unsent)
            && effect == Effect::Poll;
        let paired = HeldPair::confirmed(effect, &done);
        if matches!(done, Completion::Claimed(Outcome::Confirmed)) && effect == Effect::ClaimAttach
        {
            sample.evidence.legacy.attach_exists = Some(true);
        }
        let previous = sample.evidence;
        let check = self.primary.project(match settled_evidence(ctx, work, b) {
            Ok(fresh) => fresh,
            // The step is done, its result must not get lost. Without a
            // witness it authorizes nothing that follows.
            Err(Error::Stale | Error::InProgress) => {
                let mut unseen = sample;
                unseen.evidence.crosscheck = None;
                unseen.evidence.idle = false;
                unseen
            }
            Err(e) => return Err(e),
        });
        sample.evidence = Evidence {
            wake_offset_ns: previous.wake_offset_ns,
            quiet_since_monotonic_ns: previous.quiet_since_monotonic_ns,
            // Only these three observations came from Files. Do not copy
            // an earlier IMS or primary-policy decision over a fresh check.
            legacy: Legacy {
                attach_exists: previous.legacy.attach_exists,
                no_apn_override: previous.legacy.no_apn_override,
                data_enabled: previous.legacy.data_enabled,
                ..check.evidence.legacy
            },
            ..check.evidence
        };
        let update = self.service.complete(ticket, clocks()?, done, sample)?;
        #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
        if effect == Effect::Poll && self.service.uncertain() {
            let reason = self.files.refusal().unwrap_or("poll: completion");
            eprintln!("a22x-modemd: SIM2 profile answer not confirmed ({reason})");
        }
        self.completed_for(b)?;
        let poll_lost = self.service.uncertain();
        self.accept(work, update)?;
        if let Some(a) = attempt {
            if began {
                if self.waiting.replace(a).is_some() {
                    return Err(Error::Protocol);
                }
            } else {
                work.io()?.settle(a)?;
            }
        }
        // Given up above, its record is settled already.
        if replied && !(poll_lost && self.waiting.is_none()) {
            let a = self
                .waiting
                .take()
                .filter(|a| a.owner == b)
                .ok_or(Error::Stale)?;
            work.io()?.settle(a)?;
        }
        // The successful claim or restore may have encountered a changed
        // guard in complete(). Do not retry that operation. Keep only the
        // original opportunity for a read-only handoff on the next sample.
        if let Some(pair) = paired.filter(|_| {
            self.service.work() == profile::Work::Held
                && self.service.home().is_none()
                && self.idle()
                && self.owners.is_some_and(|o| o.observes(b, sample.current))
        }) {
            self.held_pair = Some(HeldPair {
                owner: b,
                primary: ctx.core.line(Slot::One).owner,
                current: sample.current,
                pair,
                serial: ticket.serial(),
                at: now,
            });
        }
        Ok(())
    }

    /// D18 sim2_home_fallback, restricted to an independent, verified local
    /// pair for the same SIM2. Never issue another HOME request, even on a
    /// busy port, missing pair, rejected profile or ambiguous receipt.
    fn sim2_home_fallback(
        &mut self,
        work: &mut Work,
        ctx: &Context<'_>,
        owner: Binding,
        sample: Snapshot,
    ) -> Result<()> {
        let Some(proof) = self.held_pair.take() else {
            return Ok(());
        };
        let peer = ctx.core.line(Slot::One).owner;
        let now = clocks()?;
        if !self.valid
            || !self.idle()
            || !ctx.available_for_effect(work)
            || self.files.uncertain().is_some()
            || self.service.work() != profile::Work::Held
            || self.service.binding() != Some(owner)
            || self.service.card() != Some(sample.current.key())
            || self.service.reading_home()
            || self.service.pending().is_some()
            || self.service.home().is_some()
            || !self
                .owners
                .is_some_and(|o| o.observes(owner, sample.current))
            || !proof.current(owner, peer, sample.current, now)
            || !sample.quiet(now)
            || sample.guard(
                sample.current.key(),
                now,
                self.service
                    .registration_for(owner, sample)
                    .unwrap_or(profile::Registration::Wait),
                false,
            ) != profile::Gate::Open
        {
            return Ok(());
        }
        let Ok(home) = self.files.confirmed(owner) else {
            return Ok(());
        };
        let file = self.files.snapshot(owner, now)?;
        ctx.verify(work, owner)?;
        let mut fresh = self.primary.project(ctx.evidence(work, owner)?);
        file.fill_legacy(&mut fresh.evidence.legacy);
        fresh.evidence.quiet_since_monotonic_ns = sample.evidence.quiet_since_monotonic_ns;
        fresh.evidence.wake_offset_ns = sample.evidence.wake_offset_ns;
        let checked = clocks()?;
        if fresh != sample || !proof.current(owner, peer, fresh.current, checked) {
            return Ok(());
        }
        if let Some(update) = proof.deliver(&mut self.service, home, file, checked, fresh)? {
            self.accept(work, update)?;
        }
        Ok(())
    }

    pub fn poll(
        &mut self,
        work: &mut Work,
        ctx: &Context<'_>,
        data: &mut a22x_data_files::Files,
    ) -> Result<bool> {
        self.reopen(ctx);
        let result = self.turn(work, ctx, data);
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if let Ok(now) = clocks() {
            self.mark_resolved(now.boottime_ns);
        }
        #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
        self.report(result.as_ref().err());
        result
    }

    /// A failed read closes the record store for good. Open a new one, with
    /// every check repeated, as long as no request depends on the old one.
    fn reopen(&mut self, ctx: &Context<'_>) {
        if !self.store.is_closed() || self.waiting.is_some() || self.primary_waiting.is_some() {
            return;
        }
        if let Some(store) = ctx
            .policy
            .profile
            .home_root()
            .ok()
            .and_then(|root| home::Store::open(root).ok())
        {
            self.store = store;
            crate::note("modem records reopened");
        }
    }

    /// One journal line when the reason SIM2 waits changes, as D18 had.
    /// Only states and registration codes, never an identity or an APN.
    #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
    fn report(&mut self, error: Option<&Error>) {
        let mut text = format!(
            "SIM2 profile gate {:?} {:?} work {:?} via {:?}{} SIM1 gate {}",
            self.service.gate(),
            self.service.diagnosis(),
            self.service.work(),
            self.service.registration(),
            error.map_or_else(String::new, |e| format!(" error {e:?}")),
            self.primary_key.map_or("unbound", |owner| {
                self.primary_result(owner)
                    .map_or_else(|reason| reason, |_| "confirmed")
            }),
        );
        if let Some(detail) = self.service.legacy_wait() {
            use std::fmt::Write;
            let _ = write!(text, " {detail:?}");
        }
        // A sample may flicker while the modem registers. Bound the volume.
        if text != self.reported && self.reports < 400 {
            self.reports += 1;
            eprintln!("a22x-modemd: {text}");
            self.reported = text;
        }
    }

    fn turn(
        &mut self,
        work: &mut Work,
        ctx: &Context<'_>,
        data: &mut a22x_data_files::Files,
    ) -> Result<bool> {
        self.clear_display();
        self.primary_current = false;
        #[cfg(feature = "service")]
        self.startup.refresh(ctx, &self.service);
        // A deferred or advancing report allows one passive check. Do not
        // dispatch HOME, settings, Normal or data work on this callback.
        #[cfg(feature = "service")]
        if let Some(check) = self.recheck.take() {
            self.owners = None;
            let mut now = clocks()?;
            let owner = self.service.binding().ok_or(Error::Stale)?;
            let live = self.may_recheck() && check.current(ctx, owner);
            if live && now.boottime_ns < check.deadline() {
                self.recheck = Some(check);
                return Ok(false);
            }
            let sample = if live && Owners::observe(ctx).is_some() {
                match ctx.observation(work, owner, true) {
                    Ok(s) => {
                        if self.service.card().is_none() {
                            // Time spent obtaining the first positive
                            // reading does not count towards stabilization.
                            now = clocks()?;
                        }
                        check.confirm(now, s)
                    }
                    Err(error) => {
                        let _ = self.track_secondary(work, owner, now, None)?;
                        return Err(error);
                    }
                }
            } else {
                None
            };
            self.next = now.boottime_ns.saturating_add(SAMPLE);
            let _ = self.track_secondary(work, owner, now, sample)?;
            return Ok(false);
        }
        self.owners = Owners::observe(ctx);
        if self.owners.is_none() {
            self.held_pair = None;
        }
        #[cfg(feature = "service")]
        if self.startup.busy() {
            self.startup
                .poll(ctx, work, &mut self.primary, &self.service, clocks()?)?;
            if !self.startup.busy() {
                self.next = 0;
            }
            return Ok(false);
        }
        let primary_changed = self.primary_poll(work, ctx, clocks()?, data)?;
        // The home stays with the two cards it was read for, also while
        // SIM1 is not attached for packets (the SIM without data in DSDS).
        self.primary_current = self
            .primary_origin
            .is_some_and(|access| access.exposes(ctx) || access.same_cards(ctx))
            || (self.primary_origin.is_none()
                && self
                    .primary_readback
                    .is_some_and(|access| access.same_cards(ctx)));
        if self.primary_waiting.is_some() {
            return Ok(primary_changed);
        }
        if self.primary.uncertain() || self.service.uncertain() || self.files.uncertain().is_some()
        {
            self.primary.revoke_display_home();
        } else if self.idle() && ctx.available {
            self.display_home = self
                .primary_key
                .zip(self.primary.refresh_display_home(ctx, &mut self.store));
        }
        let Some(owner) = self.service.binding() else {
            return Ok(primary_changed);
        };
        let before = self.status(owner);
        let now = clocks()?;
        if cfg!(feature = "service") && !ctx.policy.operational() {
            if self.waiting.is_some()
                || self.service.uncertain()
                || self.files.uncertain().is_some()
            {
                work.io()?.data_unknown();
                return Err(Error::Aborted);
            }
            if self.awaiting()
                || self.settings.is_some()
                || self
                    .pending
                    .is_some_and(|t| matches!(t.effect(), Effect::ReadSettings { .. }))
            {
                // A reply may already be queued. Retire the ticket as well
                // as the reader so needs_step cannot keep returning zero.
                self.policy_changed(work)?;
            }
            self.valid = false;
            self.next = now.boottime_ns.saturating_add(SAMPLE);
            return Ok(primary_changed || self.status(owner) != before);
        }
        // Keep a completed NM read indexed until advance has had a chance
        // to cancel that ticket. Its bus-side reader has already closed.
        self.settings = self.settings.take().or_else(|| self.files.poll(now));
        if self.settings.is_none() && self.deadline_ns().is_some_and(|at| at > now.boottime_ns) {
            return Ok(primary_changed);
        }
        self.next = now.boottime_ns.saturating_add(SAMPLE);
        self.valid = false;
        let sampled = self.sample(work, ctx, owner, now)?;
        // Nothing was decided about this moment. An open step and its ticket
        // stay as they are: taking them back here would leave a record whose
        // outcome nobody knows, and end the service.
        if std::mem::take(&mut self.postponed) {
            return Ok(primary_changed || self.status(owner) != before);
        }
        self.on_lte = sampled
            .and_then(|s| s.current.sample().ps())
            .is_some_and(|ps| ps.act == 33 && matches!(ps.code, 2 | 6));
        let Some(sample) = sampled else {
            self.held_pair = None;
            if self.waiting.is_some() {
                work.io()?.data_unknown();
                return Err(Error::Aborted);
            }
            // No pending read or effect can be transferred across a lost
            // selection. Never spin on a ready reply that cannot be applied.
            if self.awaiting() || self.settings.is_some() {
                self.policy_changed(work)?;
            }
            if self.awaiting() || self.settings.is_some() || self.pending.is_some() {
                return Err(Error::Stale);
            }
            return Ok(primary_changed || self.status(owner) != before);
        };
        // The first condition which does not hold, for the journal.
        self.invalid = [
            (sample.evidence.port_ready, "profile invalid: port"),
            (
                sample.evidence.crosscheck == Some(sample.current),
                "profile invalid: second reading differs",
            ),
            (sample.evidence.no_flight, "profile invalid: radio off"),
            (
                sample.evidence.registration_count.is_some_and(|n| n > 0),
                "profile invalid: no registration seen",
            ),
            (
                sample.evidence.lost == Some(0),
                "profile invalid: lost reports",
            ),
        ]
        .into_iter()
        .find_map(|(holds, why)| (!holds).then_some(why));
        self.valid = self.invalid.is_none();
        self.sim2_home_fallback(work, ctx, owner, sample)?;
        // Only a current sample can release the first or the next NM read.
        // advance_secondary above may already have cancelled this ticket.
        if self.awaiting() || self.settings.is_some() {
            let now = clocks()?;
            let ready = self.files.advance_settings(
                ctx.bus,
                now,
                &self.service,
                sample,
                self.settings.take(),
            )?;
            if let Some(done) = ready {
                let u = self
                    .service
                    .complete(done.ticket, now, done.result, sample)?;
                self.completed_for(owner)?;
                self.accept(work, u)?;
            }
        }
        if let Some(ticket) = self.pending.take() {
            self.execute(work, ctx, ticket, sample)?;
        }
        Ok(primary_changed || self.status(owner) != before)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secondary_legacy_lte_follows_the_choice_of_sim2_alone() {
        let row = |act| {
            let text = format!("version=2 run_ns=1000000000 channel=195 boundary=7 card_event=9 cs_event=10 ps_event=11 epoch=2 events=11 status=READY cs=2 ps=2 cs_act={act} ps_act={act}\n");
            Observation::parse(text.as_bytes()).unwrap()
        };
        for act in [1, 2, 3] {
            for first in [0, 2, 6, 14, 30] {
                for second in [2, 6, 14, 30] {
                    let allowed = secondary_modes(row(act), || Some([first, second]));
                    assert_eq!(allowed, second);
                }
            }
        }
        let edge = row(3);
        assert_eq!(secondary_modes(edge, || None), 0);
        assert_eq!(secondary_modes(row(33), || panic!()), 30);
        // An intervening narrowing withdraws a prior observation.
        let mut saved = [[14, 30], [14, 6]].into_iter();
        let before = secondary_modes(edge, || saved.next());
        let after = secondary_modes(edge, || saved.next());
        assert_ne!(before, after);
        assert_eq!(after & 8, 0);
    }

    #[test]
    fn secondary_witness_requires_the_same_registered_second_card() {
        let row = b"version=2 run_ns=1000000000 channel=195 boundary=13 card_event=13 cs_event=15 ps_event=16 epoch=7 events=16 status=READY cs=6 ps=6 cs_act=33 ps_act=33\n";
        let current = Observation::parse(row).unwrap();
        let card = home::Card {
            epoch: 7,
            boundary: 13,
            card_event: 13,
            card_ns: 2_000_000_000,
            status: 2,
        };
        let mut cut = home::Cut {
            run: 1_000_000_000,
            source: 1_000_000_000,
            control: 1,
            head: 12,
            cards: [card; 2],
            receipts: [
                home::Receipt {
                    serial: 1,
                    phase: 3,
                    event: 10,
                },
                home::Receipt {
                    serial: 1,
                    phase: 4,
                    event: 0,
                },
            ],
            ps: 6,
            ps_event: 16,
        };
        assert_eq!(
            secondary_witness(&cut, current, || Ok(row.to_vec())),
            Ok(())
        );
        for (error, why) in [
            (Error::InProgress, "counters: secondary busy"),
            (Error::Stale, "counters: secondary stale"),
            (Error::Aborted, "counters: secondary read"),
        ] {
            assert_eq!(secondary_witness(&cut, current, || Err(error)), Err(why));
        }
        assert_eq!(
            secondary_witness(&cut, current, || Ok(Vec::new())),
            Err("counters: secondary invalid")
        );
        let changed = std::str::from_utf8(row)
            .unwrap()
            .replace("cs_act=33", "cs_act=3");
        assert_eq!(
            secondary_witness(&cut, current, || Ok(changed.into_bytes())),
            Err("counters: secondary changed")
        );
        cut.ps_event += 1;
        assert_eq!(
            secondary_witness(&cut, current, || panic!("stale dual read")),
            Err("counters: dual mismatch")
        );
    }

    #[test]
    fn held_home_never_promotes_a_write_or_an_uncertain_pair() {
        let pair = profile::Pair {
            serial: 1,
            event: 9,
            source: 1_000_000_000,
            control: 1,
        };
        let effect = Effect::ClaimPair(pair);
        assert!(
            HeldPair::confirmed(effect, &Completion::Claimed(Outcome::Confirmed)) == Some(pair)
        );
        for result in [
            Completion::Claimed(Outcome::Rejected),
            Completion::Claimed(Outcome::Unknown),
            Completion::Begun(Outcome::Confirmed),
            Completion::Failed,
        ] {
            assert!(HeldPair::confirmed(effect, &result).is_none());
        }
        assert!(
            HeldPair::confirmed(Effect::Begin, &Completion::Begun(Outcome::Confirmed)).is_none()
        );
        assert!(HeldPair::confirmed(
            Effect::ClaimLookup,
            &Completion::Claimed(Outcome::Confirmed)
        )
        .is_none());
    }

    /// 24.12.: in flight mode SIM2 became a new line every three seconds, and
    /// its tunnel to the operator never lived long enough to register.
    #[cfg(feature = "service")]
    #[test]
    fn a_line_without_a_radio_is_renewed_only_after_flight_mode() {
        const SEC: u64 = 1_000_000_000;
        let line = |generation| Binding {
            slot: Slot::Two,
            generation,
        };
        let mut orphaned = None;
        // Without flight mode as before.
        for (at, due) in [(1, false), (2, false), (4, true)] {
            let now = renewal(&mut orphaned, Some(line(2)), at * SEC, false);
            assert_eq!(now, due, "{at}");
        }
        assert!(!renewal(&mut orphaned, None, 5 * SEC, false));
        // The owner is retired with the radio.
        for at in 6..600 {
            assert!(!renewal(&mut orphaned, Some(line(3)), at * SEC, true));
        }
        // The radio is on again: the line gets its owner at once, and once.
        assert!(renewal(&mut orphaned, Some(line(3)), 600 * SEC, false));
        assert!(!renewal(&mut orphaned, None, 601 * SEC, false));
        // Another card in flight mode waits as well.
        assert!(!renewal(&mut orphaned, Some(line(4)), 700 * SEC, true));
        assert!(!renewal(&mut orphaned, Some(line(5)), 702 * SEC, false));
        assert!(renewal(&mut orphaned, Some(line(5)), 705 * SEC, false));
    }

    /// The restore returned a paired result just as the idle gate closed.
    /// No driver, journal, bus or subscriber data is involved in this test.
    #[test]
    fn gated_restore_can_release_only_the_same_fresh_pair_once() {
        const SEC: u64 = 1_000_000_000;
        let owner = Binding {
            slot: Slot::Two,
            generation: 2,
        };
        let primary = Binding {
            slot: Slot::One,
            generation: 3,
        };
        let current=Observation::parse(b"version=2 run_ns=1000000000 channel=195 boundary=1 card_event=3 cs_event=4 ps_event=5 epoch=1 events=5 status=READY cs=2 ps=2 cs_act=3 ps_act=3\n").unwrap();
        let now = Clocks {
            monotonic_ns: 3 * SEC,
            boottime_ns: 3 * SEC,
        };
        let sample = Snapshot {
            current,
            evidence: Evidence {
                current_line: true,
                no_flight: true,
                same_bus_owned: true,
                awake: true,
                query_idle: true,
                objects: true,
                idle: true,
                primary_query_done: true,
                wake_offset_ns: Some(0),
                quiet_since_monotonic_ns: Some(SEC),
                port_ready: true,
                observed_generation: Some(1),
                line_generation: Some(1),
                registration_count: Some(1),
                lost: Some(0),
                crosscheck: Some(current),
                mms_idle: true,
                ..Default::default()
            },
        };
        let card = profile::Card {
            epoch: 1,
            boundary: 1,
            card_event: 3,
            card_ns: SEC,
            status: 2,
        };
        let pair = profile::Pair {
            serial: 1,
            event: 9,
            source: SEC,
            control: 1,
        };
        let cut = profile::Cut {
            run: SEC,
            source: SEC,
            control: 1,
            head: 9,
            cards: [card; 2],
            receipts: [
                profile::Receipt {
                    serial: 0,
                    phase: 0,
                    event: 0,
                },
                profile::Receipt {
                    serial: 1,
                    phase: 3,
                    event: 9,
                },
            ],
            ps: 2,
            ps_event: 5,
        };
        let inputs = profile::Inputs {
            data: profile::File::Bytes(br#"{"data_profiles_v1":{"00101":["ipv4v6","data.test"]}}"#),
            initial: profile::File::Missing,
            mbpi: br#"<r><network-id mcc="001" mnc="01"/></r>"#,
            android:
                br#"<apns><apn mcc="001" mnc="01" apn="data.test" type="default,supl"/></apns>"#,
            override_exists: false,
        };
        let home = profile::Home::new("00101").unwrap();
        let mut service = profile::Service::new(true);
        let _ = service.bind(owner).unwrap();
        let inspect = service.observe(owner, now, sample).unwrap().ticket.unwrap();
        let lookup = profile::Lookup::Existing(pair);
        let restore = service
            .complete(inspect, now, Completion::Inspected { cut, lookup }, sample)
            .unwrap()
            .ticket
            .unwrap();
        assert!(matches!(restore.effect(),Effect::Restore(p) if p==pair));
        let done = Completion::Resolved { cut, home, inputs };
        assert!(HeldPair::confirmed(restore.effect(), &done) == Some(pair));
        assert!(
            HeldPair::confirmed(Effect::Restore(profile::Pair { event: 8, ..pair }), &done)
                .is_none()
        );
        let mut busy = sample;
        busy.evidence.idle = false;
        let _ = service.complete(restore, now, done, busy).unwrap();
        assert!(service.work() == profile::Work::Held && service.home().is_none());
        let _ = service.observe(owner, now, sample).unwrap();
        let proof = || HeldPair {
            owner,
            primary,
            current,
            pair,
            serial: restore.serial(),
            at: now,
        };
        let file = || io::Snapshot {
            binding: owner,
            card: current.key(),
            clocks: now,
            inputs,
            lookup,
            attach_exists: false,
            data_enabled: true,
        };
        assert!(!proof().current(
            owner,
            Binding {
                generation: 4,
                ..primary
            },
            current,
            now
        ));
        assert!(!proof().current(
            Binding {
                generation: 4,
                ..owner
            },
            primary,
            current,
            now
        ));
        assert!(proof().current(
            owner,
            primary,
            current,
            Clocks {
                monotonic_ns: 13 * SEC,
                boottime_ns: 13 * SEC
            }
        ));
        for t in [
            Clocks {
                monotonic_ns: 13 * SEC + 1,
                boottime_ns: 13 * SEC + 1,
            },
            Clocks {
                boottime_ns: 3 * SEC + 100_000_000,
                ..now
            },
            Clocks {
                monotonic_ns: 3 * SEC - 1,
                ..now
            },
        ] {
            assert!(!proof().current(owner, primary, current, t));
        }
        for fault in 0..6 {
            let mut bad = file();
            match fault {
                0 => bad.lookup = profile::Lookup::Unpaired,
                1 => bad.lookup = profile::Lookup::Existing(profile::Pair { serial: 2, ..pair }),
                2 => bad.binding = primary,
                3 => bad.data_enabled = false,
                4 => bad.inputs.override_exists = true,
                5 => bad.inputs.data = profile::File::Missing,
                _ => unreachable!(),
            }
            assert!(proof()
                .deliver(&mut service, home, bad, now, sample)
                .unwrap()
                .is_none());
            assert!(service.home().is_none() && !service.reading_home());
        }
        let update = proof()
            .deliver(&mut service, home, file(), now, sample)
            .unwrap()
            .unwrap();
        assert!(matches!(update.home,profile::HomeChange::Publish(h) if h==home));
        assert!(update.ticket.is_none() && service.home() == Some(home));
        assert!(proof()
            .deliver(&mut service, home, file(), now, sample)
            .unwrap()
            .is_none());
    }

    #[test]
    fn early_profile_retirement_consumes_only_the_original_mm_generation() {
        let mut service = profile::Service::new(true);
        let mut primary = primary::Primary::default();
        let old = Binding {
            slot: Slot::Two,
            generation: 1,
        };
        let next = Binding {
            generation: 2,
            ..old
        };
        let _ = service.bind(old).unwrap();
        let _ = primary.detach_secondary(&mut service, old).unwrap();
        let mut detached = Some(old);
        assert!(matches!(
            end_secondary(&mut primary, &mut service, &mut detached, next),
            Err(Error::Stale)
        ));
        assert_eq!(detached, Some(old));
        let _ = end_secondary(&mut primary, &mut service, &mut detached, old).unwrap();
        assert_eq!(detached, None);
        assert!(matches!(
            end_secondary(&mut primary, &mut service, &mut detached, old),
            Err(Error::Stale)
        ));
        let _ = service.bind(next).unwrap();
        assert!(matches!(
            end_secondary(&mut primary, &mut service, &mut detached, old),
            Err(Error::Stale)
        ));
        assert_eq!(service.binding(), Some(next));
        let _ = end_secondary(&mut primary, &mut service, &mut detached, next).unwrap();
        assert_eq!(service.binding(), None);
    }
}
