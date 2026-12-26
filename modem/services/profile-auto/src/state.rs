use crate::{
    home::Receipt, Binding, CardKey, Clocks, Cut, Diagnosis, Error, Gate, Home, Observation,
    Outcome, Pair, Profile, Registration, Slot, Snapshot, Status,
};
use a22x_telephony::registration::Observer;

/// Pause in seconds when only the registration moved during the preparation.
const MOVED: u64 = 1;
const SECOND: u64 = 1_000_000_000;
pub const FIRST_POLL_NS: u64 = 200_000_000;
pub const POLL_NS: u64 = 80_000_000;
pub const HOME_TIMEOUT_NS: u64 = 4_500_000_000;
pub const SETTINGS_TIMEOUT_NS: u64 = 3 * SECOND;
/// A hold without a home network and with nothing in flight is looked at
/// again after this pause. Longer than the 10 s fallback window of a hold.
pub const HELD_RETRY_NS: u64 = 30 * SECOND;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Work {
    #[default]
    Idle,
    Reading,
    Resolved,
    Policy,
    Unavailable,
    Held,
    Submitted,
    Uncertain,
}

impl Work {
    /// Gate for the separate, explicitly selected data route.
    pub fn resolved(self) -> bool {
        matches!(self, Self::Resolved | Self::Submitted)
    }
}

/// No side effects run here. The MM owner must consume each ticket once.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Effect {
    Inspect,
    ClaimLookup,
    Begin,
    Poll,
    Restore(Pair),
    ClaimPair(Pair),
    ReadSettings { roaming: bool },
    Build,
    ClaimAttach,
    Submit(Profile),
}

impl Effect {
    pub fn mutating(self) -> bool {
        matches!(
            self,
            Self::ClaimLookup
                | Self::Begin
                | Self::ClaimPair(_)
                | Self::ClaimAttach
                | Self::Submit(_)
        )
    }
    fn policy(self) -> bool {
        matches!(
            self,
            Self::ReadSettings { .. } | Self::Build | Self::ClaimAttach | Self::Submit(_)
        )
    }
    /// This result proves that the step asked nothing from the modem.
    fn unsent(self, result: Completion) -> bool {
        match self {
            Self::Inspect => true,
            Self::Restore(_) => !matches!(result, Completion::Failed),
            Self::ClaimLookup => !matches!(result, Completion::Claimed(Outcome::Unknown)),
            Self::Begin => matches!(result, Completion::Begun(Outcome::Rejected)),
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Ticket {
    binding: Binding,
    card: CardKey,
    serial: u64,
    issued_ns: u64,
    effect: Effect,
}

impl Ticket {
    pub fn binding(self) -> Binding {
        self.binding
    }
    pub fn card(self) -> CardKey {
        self.card
    }
    pub fn serial(self) -> u64 {
        self.serial
    }
    pub fn issued_ns(self) -> u64 {
        self.issued_ns
    }
    pub fn effect(self) -> Effect {
        self.effect
    }
}

#[derive(Clone, Copy)]
pub enum Lookup {
    Absent,
    Existing(Pair),
    /// The lookup marker exists but the paired receipt is missing or invalid.
    Unpaired,
}

#[derive(Clone, Copy)]
pub enum Completion {
    Inspected {
        cut: Cut,
        lookup: Lookup,
    },
    Claimed(Outcome),
    Begun(Outcome),
    Waiting,
    /// The kernel shows that the request was never transmitted.
    Unsent,
    Resolved {
        cut: Cut,
        home: Home,
        allowed: bool,
    },
    Settings(bool),
    Built(Option<Profile>),
    Submitted(Outcome),
    /// Failure with no proof of non-execution is uncertain for any write.
    Failed,
}

impl Completion {
    fn accepts(self, effect: Effect) -> bool {
        matches!(
            (self, effect),
            (Self::Inspected { .. }, Effect::Inspect)
                | (
                    Self::Claimed(_),
                    Effect::ClaimLookup | Effect::ClaimPair(_) | Effect::ClaimAttach
                )
                | (Self::Begun(_), Effect::Begin)
                | (Self::Waiting | Self::Unsent, Effect::Poll)
                | (Self::Resolved { .. }, Effect::Poll | Effect::Restore(_))
                | (Self::Settings(_), Effect::ReadSettings { .. })
                | (Self::Built(_), Effect::Build)
                | (Self::Submitted(_), Effect::Submit(_))
                | (Self::Failed, _)
        )
    }
}

#[derive(Clone, Copy)]
pub enum Recheck<'a> {
    Begin(Cut),
    /// The file owner holds two bracketed SIM2 inspections, both before
    /// dispatch. The ordinary Begin check above still needs exact equality.
    FreshBegin {
        previous: Cut,
        current: Cut,
    },
    /// Keep both bodies in the adapter until this synchronous comparison.
    Submit {
        profile: Profile,
        original: &'a [u8],
        rebuilt: &'a [u8],
        same_selection: bool,
    },
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub enum HomeChange {
    #[default]
    None,
    Publish(Home),
    Clear,
}

#[derive(Clone, Copy, Default)]
#[must_use]
pub struct Update {
    pub ticket: Option<Ticket>,
    pub cancel: Option<Ticket>,
    pub close_reader: bool,
    pub home: HomeChange,
    pub work: Option<Work>,
}

impl Update {
    /// Only actual transitions of the attached line carry a note. Clearing a
    /// line or re-observing an unchanged status produces no notification.
    pub fn profile_note(&self) -> Option<&'static str> {
        Some(match self.work? {
            Work::Idle => return None,
            Work::Reading => "profile-reading",
            Work::Resolved => "profile-resolved",
            Work::Policy => "profile-policy",
            Work::Unavailable => "profile-unavailable",
            Work::Held => "profile-held",
            Work::Submitted => "profile-submitted",
            Work::Uncertain => "profile-uncertain",
        })
    }
}

#[derive(Clone, Copy)]
struct Reading {
    begin: Ticket,
    due: u64,
    expires: u64,
}

// A diagnostic can report a packet registration during a CS/PS conflict.
// The same observation cannot make an earlier data selection current.
struct ObservedRegistration {
    via: Registration,
    apn_current: bool,
    nr_data_current: bool,
}

/// One secondary line per MM owner. Neither card removal nor a new line can
/// bypass a write whose result is still unknown.
pub struct State {
    enabled: bool,
    generation: u64,
    card: Option<CardKey>,
    observer: Observer,
    line_generation: Option<u32>,
    observed: Option<ObservedRegistration>,
    last: Option<Observation>,
    clock: Clocks,
    serial: u64,
    pending: Option<Ticket>,
    dispatch: Option<bool>,
    uncertain: Option<Ticket>,
    reading: Option<Reading>,
    origin: Option<Cut>,
    candidate: Option<Home>,
    selected: Option<Observation>,
    profile: Option<Profile>,
    next: Option<u64>,
    home: Option<Home>,
    work: Work,
    gate: Gate,
    diagnosis: Option<Diagnosis>,
    legacy_wait: Option<crate::LegacyWait>,
    /// HOME requests tried for this card.
    begins: u8,
    /// Unstable or incomplete local samples for this card.
    misses: u8,
    /// The receipt that stood before a request which was never transmitted.
    /// While it is unchanged, its marker alone does not forbid another one.
    unsent: Option<Receipt>,
    /// This owner's own confirmed lookup claim for this card, which no
    /// HOME request has been sent for yet. Its marker is the one the next
    /// inspection finds without a pair, so it may begin on it, as the
    /// owner's journal does with the witness it keeps for the claim.
    claim: Option<Ticket>,
    /// When a hold with nothing in flight and no home network is planned
    /// again. A hold is never permanent while no operation is outstanding.
    replan: Option<u64>,
}

/// A registering modem changes its event counters several times a second.
/// A request compared with an older count is refused before it is sent.
const BEGIN_TRIES: u8 = 10;
const INSPECT_TRIES: u8 = 30;

impl State {
    /// false selects home-only mode. true additionally permits initial attach.
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            generation: 0,
            card: None,
            observer: Observer::default(),
            line_generation: None,
            observed: None,
            last: None,
            clock: Clocks::default(),
            serial: 0,
            pending: None,
            dispatch: None,
            uncertain: None,
            reading: None,
            origin: None,
            candidate: None,
            selected: None,
            profile: None,
            next: None,
            home: None,
            work: Work::Idle,
            gate: Gate::Card,
            diagnosis: None,
            legacy_wait: None,
            unsent: None,
            begins: 0,
            misses: 0,
            claim: None,
            replan: None,
        }
    }

    pub fn card(&self) -> Option<CardKey> {
        self.card
    }
    pub fn home(&self) -> Option<Home> {
        self.home
    }
    pub fn work(&self) -> Work {
        self.work
    }
    pub fn gate(&self) -> Gate {
        self.gate
    }
    /// Detail of this observation only. No observation or registration
    /// interval is started by reading a reason.
    pub fn legacy_wait(&self) -> Option<crate::LegacyWait> {
        self.legacy_wait
    }
    pub fn registration(&self) -> Registration {
        self.observed.as_ref().map_or(Registration::Wait, |r| r.via)
    }

    /// Applicability of the cached selection only. Routing, dwell and the
    /// fresh policy comparison still belong to the caller.
    pub fn apn_current(&self) -> bool {
        self.observed.as_ref().is_some_and(|r| r.apn_current)
    }

    /// Reuse only the data selection for this exact, continuously observed
    /// PS NR report. This grants no profile work or registration prerequisite.
    pub fn nr_data_current(&self, current: Observation) -> bool {
        self.last == Some(current) && self.observed.as_ref().is_some_and(|r| r.nr_data_current)
    }

    pub fn line_generation(&self) -> Option<u32> {
        self.line_generation
    }

    /// A registration verdict belongs to one owner and the complete pair
    /// of domain reports. This does not replace the caller's admission gates.
    pub fn registration_for(&self, binding: Binding, s: Snapshot) -> Option<Registration> {
        if binding.slot != Slot::Two
            || binding.generation != self.generation
            || self.card != Some(s.current.key())
            || self.last != Some(s.current)
            || !s.evidence.same_bus_owned
            || !self.continuous(s)
        {
            return None;
        }
        self.observed.as_ref().map(|r| r.via)
    }

    // Both observed generations can change together. Agreement within the
    // new sample is insufficient until a new line owner has been installed.
    fn pinned(&self, mut s: Snapshot) -> Snapshot {
        if self
            .line_generation
            .is_some_and(|g| s.evidence.line_generation != Some(g))
        {
            s.evidence.observed_generation = None;
        }
        s
    }

    // A prior diagnostic reason, such as a busy client, must not hide an
    // interrupted observation. Busy clients alone do not break CS grace.
    fn continuous(&self, s: Snapshot) -> bool {
        let e = s.evidence;
        e.current_line
            && e.no_flight
            && e.awake
            && e.wake_offset_ns.is_some()
            && e.line_generation == self.line_generation
            && s.witness_gate() == Gate::Open
    }

    /// First reason from the most recent rejected evidence check. The
    /// diagnostic intentionally omits bus ownership, so only gate() and the
    /// issued ticket control admission.
    pub fn diagnosis(&self) -> Option<Diagnosis> {
        self.diagnosis
    }

    // A crosscheck and the MM sample can agree with each other before the
    // selected line has actually seen that event. Keep the witness check
    // in its original place after the higher-priority diagnostic gates.
    fn on_line(&self, mut s: Snapshot) -> Snapshot {
        if self.last != Some(s.current) {
            s.evidence.crosscheck = None;
        }
        s
    }

    /// AutomaticProfile.why for the line already observed by this owner.
    /// Reading a newer domain report cannot install it as line.last.
    pub fn why_observed(&self, key: CardKey, now: Clocks, s: Snapshot, legacy: bool) -> Diagnosis {
        self.why(key, now, self.on_line(s), legacy)
    }

    /// Preview a proposed observation without granting permission or changing
    /// CS grace, the clock, pending request or last live verdict. This allows
    /// a prospective report. Use why_observed for the selected MM line.
    pub fn why(&self, key: CardKey, now: Clocks, mut s: Snapshot, legacy: bool) -> Diagnosis {
        if self.card != Some(key) {
            return Diagnosis::Reason(Gate::Card);
        }
        // A changed crosscheck is a witness failure, after the line and
        // generation checks. The caller's owner key was already checked.
        if s.current.key() != key {
            s.evidence.crosscheck = None;
        }
        let via = if now.monotonic_ns < self.clock.monotonic_ns
            || now.boottime_ns < self.clock.boottime_ns
        {
            s.evidence.wake_offset_ns = None;
            Registration::Wait
        } else {
            self.observer
                .preview(now.monotonic_ns, s.current.sample())
                .unwrap_or_else(|_| {
                    s.evidence.crosscheck = None;
                    Registration::Wait
                })
        };
        self.pinned(s).why(s.current.key(), now, via, legacy)
    }
    pub fn origin(&self) -> Option<Cut> {
        self.origin
    }
    pub fn pending(&self) -> Option<Ticket> {
        self.pending
    }
    pub fn unresolved(&self) -> Option<Ticket> {
        self.uncertain
    }
    pub fn deadline_ns(&self) -> Option<u64> {
        let next = self.next.filter(|t| *t > self.clock.boottime_ns);
        if let Some(t) = self.pending {
            return match t.effect {
                Effect::ReadSettings { .. } => {
                    Some(t.issued_ns.saturating_add(SETTINGS_TIMEOUT_NS))
                }
                Effect::Begin => Some(t.issued_ns.saturating_add(HOME_TIMEOUT_NS)),
                Effect::Poll => self.reading.map(|r| r.expires),
                // A policy notification may arrive while inspection is
                // pending. Keep the quiet deadline visible to the owner.
                _ => next,
            };
        }
        if let Some(read) = self.reading {
            return Some(read.due.min(read.expires));
        }
        let replan = self
            .replan
            .filter(|t| self.work == Work::Held && *t > self.clock.boottime_ns);
        next.into_iter().chain(replan).min()
    }

    fn set_work(&mut self, work: Work, out: &mut Update) {
        if work != Work::Held {
            self.replan = None;
        }
        if self.work != work {
            self.work = work;
            out.work = Some(work);
        }
    }

    fn issue(&mut self, effect: Effect, out: &mut Update) -> Result<(), Error> {
        if self.pending.is_some() || self.uncertain.is_some() {
            return Err(Error::InProgress);
        }
        let card = self.card.ok_or(Error::Stale)?;
        self.serial = self.serial.checked_add(1).ok_or(Error::TooMany)?;
        let ticket = Ticket {
            binding: Binding {
                slot: Slot::Two,
                generation: self.generation,
            },
            card,
            serial: self.serial,
            issued_ns: self.clock.boottime_ns,
            effect,
        };
        self.pending = Some(ticket);
        self.dispatch = None;
        out.ticket = Some(ticket);
        self.gate = if effect.policy() {
            Gate::Waiting
        } else {
            Gate::Pending
        };
        Ok(())
    }

    fn stop(&mut self, out: &mut Update) {
        if let Some(t) = self.pending.take() {
            out.cancel = Some(t);
            let needs_permit = matches!(t.effect, Effect::Begin | Effect::Submit(_));
            if t.effect.mutating() && (!needs_permit || self.dispatch == Some(true)) {
                self.uncertain = Some(t);
            }
            out.close_reader |= !t.effect.policy();
        }
        self.dispatch = None;
        out.close_reader |= self.origin.take().is_some() || self.reading.is_some();
        self.reading = None;
        self.candidate = None;
        self.selected = None;
        self.profile = None;
        self.next = None;
    }

    fn hold(&mut self, out: &mut Update) {
        self.stop(out);
        if self.uncertain.is_some() {
            self.set_work(Work::Uncertain, out);
            self.gate = Gate::Uncertain;
        } else {
            self.set_work(Work::Held, out);
            self.gate = Gate::Held;
            // Without a home network the card would wait for the next start
            // of the phone. Nothing is outstanding here, so plan once more.
            self.replan = self
                .home
                .is_none()
                .then(|| self.clock.boottime_ns.saturating_add(HELD_RETRY_NS));
        }
    }

    fn repeatable(&self, effect: Effect, result: Completion) -> bool {
        effect.unsent(result) && (effect != Effect::Begin || self.begins < BEGIN_TRIES)
    }

    /// Nothing reached the modem. The line, the port or a local read moved
    /// in between, so look again after a pause instead of holding the card
    /// until the next start of the phone. The number of requests stays
    /// bounded by `begins`, and an earlier request by its receipt.
    fn postpone(&mut self, out: &mut Update) {
        self.misses = self.misses.saturating_add(1);
        let pause = if self.misses < INSPECT_TRIES { 1 } else { 30 };
        self.delay(pause, out, Work::Idle);
        out.close_reader = true;
    }

    fn unknown(&mut self, ticket: Ticket, out: &mut Update) {
        self.uncertain = Some(ticket);
        self.hold(out);
    }

    fn delay(&mut self, seconds: u64, out: &mut Update, work: Work) {
        self.stop(out);
        self.set_work(work, out);
        self.next = Some(self.clock.boottime_ns.saturating_add(seconds * SECOND));
        self.gate = Gate::Next;
    }

    fn reset(&mut self, out: &mut Update) {
        if let Some(read) = self.reading {
            // Between polls the request is still live even though its write
            // ticket has completed. Retire that request and keep its barrier.
            // An outstanding poll, if any, takes precedence in stop().
            out.cancel = Some(read.begin);
            self.uncertain = Some(read.begin);
        }
        self.stop(out);
        self.interrupt_registration();
        self.line_generation = None;
        self.card = None;
        self.begins = 0;
        self.unsent = None;
        self.misses = 0;
        self.claim = None;
        self.replan = None;
        if self.home.take().is_some() {
            out.home = HomeChange::Clear;
        }
        self.set_work(Work::Idle, out);
        self.gate = if self.uncertain.is_some() {
            Gate::Uncertain
        } else {
            Gate::Card
        };
    }

    pub fn interrupt_registration(&mut self) {
        self.observer.interrupt();
        self.last = None;
        self.observed = None;
        self.diagnosis = None;
        self.legacy_wait = None;
    }

    pub fn interrupt(&mut self, binding: Binding) -> Result<Update, Error> {
        if binding.slot != Slot::Two || self.generation != binding.generation || self.card.is_none()
        {
            return Err(Error::Stale);
        }
        let mut out = Update::default();
        self.reset(&mut out);
        Ok(out)
    }

    fn advance_clock(&mut self, now: Clocks) -> Result<(), Error> {
        if now.boottime_ns < self.clock.boottime_ns || now.monotonic_ns < self.clock.monotonic_ns {
            self.interrupt_registration();
            return Err(Error::Stale);
        }
        self.clock = now;
        Ok(())
    }

    fn registered(&mut self, snapshot: Snapshot) -> Result<Registration, Error> {
        self.diagnosis = None;
        self.legacy_wait = None;
        self.observed = None;
        // A failed observation invalidates the live witness. The observer
        // still retains its high-water mark to reject older reports.
        self.last = None;
        let via = self
            .observer
            .observe_snapshot(self.clock.monotonic_ns, snapshot.current.sample())
            .map_err(|_| Error::Stale)?;
        let e = self.pinned(snapshot).evidence;
        if e.current_line && e.crosscheck == Some(snapshot.current) {
            if let Some(generation) = e.generation() {
                self.last = Some(snapshot.current);
                self.line_generation = Some(generation);
            }
        }
        if self.continuous(snapshot) {
            self.observed = Some(ObservedRegistration {
                via,
                apn_current: snapshot.confirms_apn(self.clock, via),
                nr_data_current: snapshot.confirms_nr_data(self.clock),
            });
        } else {
            self.observer.interrupt();
        }
        // Preserve the first rejection (e.g. unknown wake offset), even
        // when this observation cannot be used to carry a verdict forward.
        Ok(via)
    }

    /// Apply the same registration interruptions at selection and at the
    /// owner's preflight check. HOME checks the live source again after open.
    fn checked_gate(&mut self, s: Snapshot, legacy: bool) -> Gate {
        let Some(key) = self.card else {
            return Gate::Card;
        };
        let s = self.pinned(self.on_line(s));
        let via = self.registration();
        let gate = s.guard(key, self.clock, via, legacy);
        // The owner signals a real suspend boundary via interrupt_registration.
        // A transient disagreement with a known wake offset denies this check,
        // but the same uninterrupted monotonic CS interval remains observable.
        if self.observed.is_some() && !self.continuous(s) {
            self.interrupt_registration();
        } else if let Some(seen) = &mut self.observed {
            // A recheck can withdraw a selection, never restore it.
            seen.apn_current &= s.confirms_apn(self.clock, via);
            seen.nr_data_current &= s.confirms_nr_data(self.clock);
        }
        self.diagnosis = (gate != Gate::Open).then(|| s.why(key, self.clock, via, legacy));
        self.legacy_wait =
            (gate == Gate::Legacy).then(|| s.evidence.legacy.detail(s.current.sample(), via));
        gate
    }

    /// The decision is tied to the exact card, packet and circuit evidence
    /// selected when the asynchronous settings query was issued.
    fn valid(&mut self, s: Snapshot, legacy: bool) -> bool {
        let gate = self.checked_gate(s, legacy);
        self.gate = gate;
        gate == Gate::Open
            && (!legacy || self.selected.is_none_or(|selected| selected == s.current))
    }

    // The marker must be absent up to the exclusive claim, and present
    // afterwards. Do not infer either value from a failed observation.
    fn attach_current(&mut self, s: Snapshot, claimed: bool) -> bool {
        self.checked_gate(s, true) == Gate::Open
            && self.selected == Some(s.current)
            && s.evidence.legacy.device_present
            && s.evidence.legacy.attach_exists == Some(claimed)
    }

    /// Everything still allows the profile and only the registration it was
    /// prepared for is no longer the newest one. Prepare it again at once:
    /// the half minute is for a policy or a device that does not allow it.
    fn moved(&mut self, s: Snapshot) -> bool {
        self.checked_gate(s, true) == Gate::Open
            && self.selected.is_some_and(|selected| selected != s.current)
            && s.evidence.legacy.device_present
            && s.evidence.legacy.attach_exists == Some(false)
    }

    /// Before dispatch, recheck the original home cut or original immutable
    /// profile. Only the first check on the pending ticket can authorize it.
    pub fn authorize(
        &mut self,
        ticket: Ticket,
        now: Clocks,
        snapshot: Snapshot,
        check: Recheck<'_>,
    ) -> bool {
        if self.pending != Some(ticket)
            || !matches!(ticket.effect, Effect::Begin | Effect::Submit(_))
            || self.dispatch.is_some()
            || self.uncertain.is_some()
        {
            return false;
        }
        self.dispatch = Some(false);
        if self.advance_clock(now).is_err() {
            return false;
        }
        if self.last != Some(snapshot.current) || self.card != Some(ticket.card) {
            self.interrupt_registration();
            return false;
        }
        let allowed = match (ticket.effect, check) {
            (Effect::Begin, Recheck::Begin(cut)) => {
                self.checked_gate(snapshot, false) == Gate::Open
                    && self.origin == Some(cut)
                    && cut.matches(snapshot.current)
                    && now.boottime_ns < ticket.issued_ns.saturating_add(HOME_TIMEOUT_NS)
            }
            (Effect::Begin, Recheck::FreshBegin { previous, current }) => {
                let allowed = self.checked_gate(snapshot, false) == Gate::Open
                    && self.origin == Some(previous)
                    && previous.same_secondary_start(current)
                    && current.matches(snapshot.current)
                    && now.boottime_ns < ticket.issued_ns.saturating_add(HOME_TIMEOUT_NS);
                if allowed {
                    // The response must follow the actual packet boundary.
                    self.origin = Some(current);
                }
                allowed
            }
            (
                Effect::Submit(expected),
                Recheck::Submit {
                    profile,
                    original,
                    rebuilt,
                    same_selection,
                },
            ) => {
                self.attach_current(snapshot, true)
                    && expected == profile
                    && same_selection
                    && original == rebuilt
                    && Profile::new(expected.token(), original).is_ok()
            }
            _ => false,
        };
        self.dispatch = Some(allowed);
        allowed
    }

    pub fn policy_changed(&mut self, now: Clocks) -> Result<Update, Error> {
        self.advance_clock(now)?;
        // Keep the paired HOME and observed CS interval. Only a fresh
        // sample can confirm the selection under the changed policy.
        if let Some(seen) = &mut self.observed {
            seen.apn_current = false;
            seen.nr_data_current = false;
        }
        let mut out = Update::default();
        if let Some(ticket) = self.pending.filter(|t| t.effect.policy()) {
            if matches!(ticket.effect, Effect::ClaimAttach | Effect::Submit(_)) {
                // Submit is issued only after a durable attach claim. A
                // policy change can cancel delivery, never spend that name
                // a second time or leave the previous profile usable.
                self.hold(&mut out);
                if self.uncertain.is_some() {
                    return Ok(out);
                }
            } else {
                self.stop(&mut out);
                self.gate = Gate::Next;
            }
        }
        // Restart the full quiet window even if an earlier notification
        // already cancelled the settings request. Terminal work still wins
        // in track() and no policy notification removes a write barrier.
        self.next = Some(now.boottime_ns.saturating_add(2 * SECOND));
        Ok(out)
    }

    /// An independent verdict can clear a barrier, never resume an old step.
    pub fn reconcile(&mut self, ticket: Ticket, outcome: Outcome) -> Result<Update, Error> {
        if self.uncertain != Some(ticket) || outcome == Outcome::Unknown {
            return Err(Error::Stale);
        }
        self.uncertain = None;
        let mut out = Update::default();
        if self.card == Some(ticket.card) && self.generation == ticket.binding.generation {
            if matches!(ticket.effect, Effect::Submit(_)) && outcome == Outcome::Confirmed {
                self.set_work(Work::Submitted, &mut out);
                self.gate = Gate::Submitted;
            } else {
                self.hold(&mut out);
            }
        }
        Ok(out)
    }

    /// The answer to the HOME request cannot be used any more. The request
    /// only reads the card, so nothing it may have done is in doubt. Look
    /// again after a pause; the next request needs a finished receipt.
    pub fn give_up(&mut self, ticket: Ticket) -> Result<Update, Error> {
        if self.uncertain != Some(ticket) || ticket.effect != Effect::Begin {
            return Err(Error::Stale);
        }
        self.uncertain = None;
        let mut out = Update::default();
        if self.card == Some(ticket.card) && self.generation == ticket.binding.generation {
            self.postpone(&mut out);
        }
        Ok(out)
    }

    pub fn track(&mut self, binding: Binding, now: Clocks, s: Snapshot) -> Result<Update, Error> {
        if binding.slot != Slot::Two
            || binding.generation == 0
            || binding.generation < self.generation
            || binding.generation == self.generation && self.card != Some(s.current.key())
        {
            return Err(Error::Stale);
        }
        self.advance_clock(now)?;
        let mut out = Update::default();
        if binding.generation != self.generation {
            self.reset(&mut out);
            self.observer = Observer::default();
            self.generation = binding.generation;
            self.card = Some(s.current.key());
        }
        // Even while waiting for an external callback, registration loss
        // must break a previously observed continuous CS interval.
        let observed = self.registered(s)?;
        let legacy = self.home.is_some();
        if self.uncertain.is_some()
            || self.reading.is_some()
            || self.pending.is_some_and(|t| !t.effect.policy())
        {
            // A cached READY sample alone cannot bridge an interruption of
            // the independent witness during an open HOME read.
            self.checked_gate(s, legacy);
        }
        if self.uncertain.is_some() {
            self.gate = Gate::Uncertain;
            return Ok(out);
        }
        if let Some(read) = self.reading {
            if now.boottime_ns >= read.expires {
                self.unknown(read.begin, &mut out);
            } else if self.pending.is_none() && now.boottime_ns >= read.due {
                self.issue(Effect::Poll, &mut out)?;
            }
            return Ok(out);
        }
        if let Some(t) = self.pending {
            match t.effect {
                Effect::ReadSettings { .. } | Effect::Build => {
                    // Stop the exchange before its next request. Building
                    // consumes the completed decision, not its read deadline.
                    let expired = matches!(t.effect, Effect::ReadSettings { .. })
                        && now.boottime_ns >= t.issued_ns.saturating_add(SETTINGS_TIMEOUT_NS);
                    if expired {
                        self.delay(30, &mut out, Work::Policy);
                    } else if !self.attach_current(s, false) {
                        let pause = if self.moved(s) { MOVED } else { 30 };
                        self.delay(pause, &mut out, Work::Policy);
                    }
                }
                Effect::ClaimAttach | Effect::Submit(_)
                    if !self.attach_current(s, matches!(t.effect, Effect::Submit(_))) =>
                {
                    // Cancellation alone cannot attest non-execution of an
                    // outstanding journal operation or a permitted write.
                    self.hold(&mut out);
                }
                Effect::Begin if now.boottime_ns >= t.issued_ns.saturating_add(HOME_TIMEOUT_NS) => {
                    if self.dispatch == Some(true) {
                        self.hold(&mut out);
                    } else {
                        self.postpone(&mut out);
                    }
                }
                _ => {}
            }
            return Ok(out);
        }
        // Nothing is pending, read or uncertain past this point. A hold
        // without a home network plans again: every step it may lead to
        // is checked as on the first look, and HOME requests stay bounded.
        if self.work == Work::Held
            && self.home.is_none()
            && self.replan.is_some_and(|due| now.boottime_ns >= due)
        {
            self.set_work(Work::Idle, &mut out);
        }
        self.gate = match self.work {
            Work::Held => Gate::Held,
            Work::Submitted => Gate::Submitted,
            Work::Uncertain => Gate::Uncertain,
            _ if s.current.sample().status() != Status::Ready => Gate::Status,
            _ if observed == Registration::Wait => Gate::Registration,
            _ if !s.quiet(now) => Gate::Quiet,
            _ if self.next.is_some_and(|due| now.boottime_ns < due) => Gate::Next,
            _ => Gate::Open,
        };
        if self.gate != Gate::Open {
            // In particular, a lost crosscheck inside the first twenty
            // seconds must restart CS grace even though no action is due.
            // A wait takes priority, but its underlying refusal still uses
            // the policy of the current line, including a restored HOME.
            self.checked_gate(s, legacy);
            return Ok(out);
        }
        if !self.valid(s, legacy) {
            return Ok(out);
        }
        self.next = None;
        if self.home.is_none() {
            self.issue(Effect::Inspect, &mut out)?;
        } else if !self.enabled {
            self.gate = Gate::Disabled;
        } else if s.current.sample().ps().is_some_and(|ps| ps.act == 33) {
            self.gate = Gate::PacketOnly;
        } else if s.evidence.legacy.attach_exists != Some(false) {
            self.hold(&mut out);
        } else if !s.evidence.legacy.device_present {
            self.gate = Gate::Device;
        } else {
            self.selected = Some(s.current);
            self.issue(
                Effect::ReadSettings {
                    roaming: s.current.roaming(),
                },
                &mut out,
            )?;
        }
        Ok(out)
    }

    fn publish(&mut self, home: Home, out: &mut Update) {
        self.home = Some(home);
        out.home = HomeChange::Publish(home);
        self.delay(1, out, Work::Resolved);
    }

    /// Publish an independently verified SIM2 home from the common MM
    /// identity owner. The caller retains the last failed lookup ticket and
    /// validates the fallback receipt and automatic APN before entering here.
    /// No new lookup, settings read, attach or claim is issued by this step.
    pub fn accept_fallback(
        &mut self,
        original: Ticket,
        now: Clocks,
        snapshot: Snapshot,
        home: Home,
    ) -> Result<Update, Error> {
        if original.binding.slot != Slot::Two
            || original.binding.generation != self.generation
            || original.serial != self.serial
            || Some(original.card) != self.card
            || original.effect.policy()
            || self.last != Some(snapshot.current)
            || now.monotonic_ns < self.clock.monotonic_ns
            || now.boottime_ns < self.clock.boottime_ns
        {
            return Err(Error::Stale);
        }
        if self.work != Work::Held
            || self.home.is_some()
            || self.pending.is_some()
            || self.reading.is_some()
            || self.uncertain.is_some()
            || !snapshot.quiet(now)
            || self
                .registration_for(original.binding, snapshot)
                .is_none_or(|via| snapshot.guard(original.card, now, via, false) != Gate::Open)
        {
            return Err(Error::WrongState);
        }
        self.advance_clock(now)?;
        let mut out = Update::default();
        self.publish(home, &mut out);
        Ok(out)
    }

    fn inspected(
        &mut self,
        s: Snapshot,
        cut: Cut,
        lookup: Lookup,
        out: &mut Update,
    ) -> Result<(), Error> {
        self.origin = Some(cut);
        if !cut.valid() {
            self.hold(out);
        } else if !cut.matches(s.current) || cut.receipts.iter().any(|r| r.phase == 2) {
            self.delay(2, out, Work::Idle);
        } else if !self.valid(s, false) {
            self.postpone(out);
        } else {
            match lookup {
                Lookup::Absent if cut.can_start() => {
                    self.claim = None;
                    self.issue(Effect::ClaimLookup, out)?
                }
                Lookup::Existing(pair) if pair.matches(cut) => {
                    self.issue(Effect::Restore(pair), out)?
                }
                // Only the marker of an unsent request is left behind: the
                // kernel has accepted none, or this owner claimed it itself
                // and no request has been sent on that claim.
                Lookup::Unpaired
                    if (cut.untouched()
                        || self.unsent == Some(cut.receipts[1])
                        || self.claim.is_some())
                        && cut.can_start()
                        && self.begins < BEGIN_TRIES =>
                {
                    self.begin(out)?
                }
                _ => self.hold(out),
            }
        }
        Ok(())
    }

    fn begin(&mut self, out: &mut Update) -> Result<(), Error> {
        self.begins = self.begins.saturating_add(1);
        self.issue(Effect::Begin, out)
    }

    fn claimed(&mut self, effect: Effect, s: Snapshot, out: &mut Update) -> Result<(), Error> {
        match effect {
            Effect::ClaimLookup
                if self.origin.is_some_and(|cut| cut.matches(s.current))
                    && self.valid(s, false) =>
            {
                self.begin(out)?;
            }
            // The marker of a request that was never sent. The next
            // inspection finds it without a pair and begins on the claim
            // kept in `claim`, whatever the kernel's receipt shows.
            Effect::ClaimLookup => self.postpone(out),
            Effect::ClaimPair(_) if self.selected == Some(s.current) && self.valid(s, false) => {
                if let Some(home) = self.candidate.take() {
                    self.publish(home, out);
                } else {
                    self.hold(out);
                }
            }
            // The answer is kept, only the registration moved meanwhile. The
            // next inspection reads the pair back, or asks again without it.
            Effect::ClaimPair(_) => {
                self.candidate = None;
                self.postpone(out);
            }
            Effect::ClaimAttach if self.attach_current(s, true) => {
                if let Some(profile) = self.profile.take() {
                    self.issue(Effect::Submit(profile), out)?;
                } else {
                    self.hold(out);
                }
            }
            _ => self.hold(out),
        }
        Ok(())
    }

    fn check_completion(&self, ticket: Ticket, result: Completion) -> Result<(), Error> {
        if self.pending != Some(ticket) {
            return Err(Error::Stale);
        }
        if !result.accepts(ticket.effect) {
            return Err(Error::Protocol);
        }
        Ok(())
    }

    fn unknown_result(&self, ticket: Ticket, result: Completion) -> bool {
        matches!(
            result,
            Completion::Claimed(Outcome::Unknown)
                | Completion::Begun(Outcome::Unknown)
                | Completion::Submitted(Outcome::Unknown)
        ) || matches!(result, Completion::Failed) && ticket.effect.mutating()
            || matches!(
                result,
                Completion::Begun(Outcome::Confirmed) | Completion::Submitted(Outcome::Confirmed)
            ) && self.dispatch != Some(true)
    }

    /// The owner observed withdrawal while returning the exact result. A
    /// known rejection is conclusive. A started HOME request still needs its
    /// receipt. Do not issue a follow-up ticket or publish to the old line.
    pub fn retire_completed(
        &mut self,
        ticket: Ticket,
        result: Completion,
    ) -> Result<Update, Error> {
        self.check_completion(ticket, result)?;
        if self.unknown_result(ticket, result)
            || matches!(result, Completion::Begun(Outcome::Confirmed))
        {
            self.uncertain = Some(ticket);
        }
        self.pending = None;
        let mut out = Update {
            close_reader: !ticket.effect.policy(),
            ..Update::default()
        };
        self.reset(&mut out);
        // A poll supersedes its underlying request as the active callback.
        // ReadSettings already closed its reader to return this decision.
        // Asking the owner to cancel it again would reject the withdrawal.
        out.cancel = (!matches!(ticket.effect, Effect::ReadSettings { .. })).then_some(ticket);
        Ok(out)
    }

    /// Consume exactly the issued ticket. A wrong phase, stale generation,
    /// or duplicate completion never consumes another operation.
    pub fn complete(
        &mut self,
        ticket: Ticket,
        now: Clocks,
        s: Snapshot,
        result: Completion,
    ) -> Result<Update, Error> {
        self.check_completion(ticket, result)?;
        let mut out = Update::default();
        // A bad timestamp must not erase the only evidence of uncertainty.
        let advanced = self.advance_clock(now);
        self.pending = None;
        // Keep the own claim until a HOME request may have been sent on it.
        // A refused Begin may not have reached the journal, which then
        // still holds the claim: the next inspection begins on it again.
        match (ticket.effect, result) {
            (Effect::ClaimLookup, Completion::Claimed(Outcome::Confirmed)) => {
                self.claim = Some(ticket)
            }
            (Effect::Begin, Completion::Begun(Outcome::Rejected)) => {}
            (Effect::Begin, _) => self.claim = None,
            _ => {}
        }
        if self.unknown_result(ticket, result) {
            self.unknown(ticket, &mut out);
            return Ok(out);
        }
        if let Some(read) = self.reading {
            if advanced.is_err()
                || now.boottime_ns >= read.expires
                || matches!(result, Completion::Failed)
            {
                self.unknown(read.begin, &mut out);
                return Ok(out);
            }
        }
        if advanced.is_err() || ticket.card != s.current.key() || self.registered(s).is_err() {
            self.interrupt_registration();
            // A successful write or an intermediate poll has no terminal
            // receipt. Losing its observation must keep the original ticket,
            // even though the current callback has already been consumed.
            let outstanding = match result {
                Completion::Begun(Outcome::Confirmed) => Some(ticket),
                Completion::Waiting => self.reading.map(|r| r.begin),
                _ => None,
            };
            if let Some(begin) = outstanding {
                out.cancel = Some(begin);
                self.unknown(begin, &mut out);
            } else if advanced.is_ok() && self.repeatable(ticket.effect, result) {
                self.postpone(&mut out);
            } else {
                self.hold(&mut out);
            }
            out.close_reader |= !ticket.effect.policy();
            return Ok(out);
        }
        match result {
            Completion::Inspected { cut, lookup } => self.inspected(s, cut, lookup, &mut out)?,
            Completion::Claimed(Outcome::Confirmed) => self.claimed(ticket.effect, s, &mut out)?,
            Completion::Begun(Outcome::Confirmed) => {
                let read = Reading {
                    begin: ticket,
                    due: now.boottime_ns.saturating_add(FIRST_POLL_NS),
                    expires: ticket.issued_ns.saturating_add(HOME_TIMEOUT_NS),
                };
                if now.boottime_ns >= read.expires {
                    self.unknown(ticket, &mut out);
                } else {
                    self.reading = Some(read);
                    self.set_work(Work::Reading, &mut out);
                }
            }
            Completion::Unsent => {
                self.reading = None;
                self.unsent = self.origin.map(|cut| cut.receipts[1]);
                if self.begins < BEGIN_TRIES {
                    self.delay(3, &mut out, Work::Idle);
                } else {
                    self.hold(&mut out);
                }
                out.close_reader = true;
            }
            Completion::Waiting => {
                let read = self.reading.as_mut().ok_or(Error::WrongState)?;
                read.due = now.boottime_ns.saturating_add(POLL_NS);
            }
            Completion::Resolved { cut, home, allowed } => {
                let origin = self.origin.ok_or(Error::WrongState)?;
                if !allowed || !cut.matches(s.current) || !self.valid(s, false) {
                    self.hold(&mut out);
                } else if matches!(ticket.effect, Effect::Restore(_)) && cut == origin {
                    self.publish(home, &mut out);
                } else if ticket.effect == Effect::Poll && cut.follows(origin) {
                    self.reading = None;
                    self.candidate = Some(home);
                    self.selected = Some(s.current);
                    self.issue(Effect::ClaimPair(Pair::from_cut(cut)), &mut out)?;
                } else {
                    self.hold(&mut out);
                }
            }
            Completion::Settings(granted) => {
                if !granted
                    || now.boottime_ns >= ticket.issued_ns.saturating_add(SETTINGS_TIMEOUT_NS)
                {
                    self.delay(30, &mut out, Work::Policy);
                } else if !self.attach_current(s, false) {
                    let pause = if self.moved(s) { MOVED } else { 30 };
                    self.delay(pause, &mut out, Work::Policy);
                } else {
                    self.issue(Effect::Build, &mut out)?;
                }
            }
            Completion::Built(None) => self.delay(120, &mut out, Work::Unavailable),
            Completion::Built(Some(profile)) => {
                if self.attach_current(s, false) {
                    self.profile = Some(profile);
                    self.issue(Effect::ClaimAttach, &mut out)?;
                } else if self.moved(s) {
                    // Nothing has been claimed or sent yet.
                    self.delay(MOVED, &mut out, Work::Policy);
                } else {
                    self.hold(&mut out);
                }
            }
            Completion::Submitted(Outcome::Confirmed) => {
                self.stop(&mut out);
                self.set_work(Work::Submitted, &mut out);
                self.gate = Gate::Submitted;
            }
            Completion::Begun(Outcome::Rejected)
                if self.begins < BEGIN_TRIES && self.origin.is_some_and(|cut| cut.untouched()) =>
            {
                // Definitely not sent. Take a new sample and try again.
                self.checked_gate(s, ticket.effect.policy());
                self.delay(3, &mut out, Work::Idle);
                out.close_reader = true;
            }
            Completion::Failed if ticket.effect == Effect::Inspect => {
                // A modem event between the paired local reads, or a card
                // without a packet registration yet. Nothing was asked from
                // the modem, so a new sample is always allowed.
                self.misses = self.misses.saturating_add(1);
                let pause = if self.misses < INSPECT_TRIES { 2 } else { 30 };
                self.checked_gate(s, ticket.effect.policy());
                self.delay(pause, &mut out, Work::Idle);
                out.close_reader = true;
            }
            Completion::Failed if matches!(ticket.effect, Effect::ReadSettings { .. }) => {
                self.delay(30, &mut out, Work::Policy);
            }
            _ if self.repeatable(ticket.effect, result) => {
                self.checked_gate(s, ticket.effect.policy());
                self.postpone(&mut out);
            }
            _ => {
                // MM can reject a claim or a request before authorize() runs.
                // The completion's cached sample must not preserve a CS
                // interval when its independent registration witness failed.
                if ticket.effect.mutating() {
                    self.checked_gate(s, ticket.effect.policy());
                }
                self.hold(&mut out);
                out.close_reader |= !ticket.effect.policy();
            }
        }
        Ok(out)
    }
}
