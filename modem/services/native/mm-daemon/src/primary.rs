//! Profiles owns one Primary and borrows the same Files and Store as SIM2.
//! Bind only after Backend::line and the physical witness agree. A private
//! mm-sim-state reader can start later than Backend (e.g. after unlocking).
//! Pair its own ticket with the exact external binding, run and card event.
//! Its private generation is never used for publication or transport.
//!
//! Call observe once per primary sample. For a mutating ticket, the caller
//! verifies and reserves the public owner before complete with fresh inputs.
//! The callback spends that reservation once. Retain the Begin reservation
//! while reading(), settle only after a confirmed reply, and keep it blocked
//! on uncertain(). Interrupt before rebinding. Run project on every SIM2
//! recheck. advance_secondary has already called Service::observe on track.
use super::primary_home::Access;
use super::profile_apn::Selected;
use super::{
    home, io, profile, Apn, Binding, Clocks, Context, Error, Node, Outcome, ProfileWork, Result,
    Slot, Snapshot, Source, Witness, Work,
};
use crate::transport::Template;
use a22x_mm_sim_state as sim;
use a22x_profile_primary::{self as primary, owner};
use a22x_telephony::passive::healthy_run;
use std::sync::Weak;

#[cfg(test)]
#[path = "primary_tests.rs"]
mod tests;

pub(crate) struct View<'a> {
    pub secondary: &'a profile::Service,
    pub proof: Option<sim::PrimaryPair>,
    pub files: &'a mut io::Files,
    pub control: Option<primary::Control>,
    pub(super) paired: Option<Access>,
    pub(super) grant: Option<&'a dyn SessionGrant>,
    pub session: bool,
    pub allowed_modes: Option<u32>,
    /// The external owner has published this SIM interface.
    pub exposed: bool,
}

/// Separate from HOME, lane ownership and the read-only template match.
/// There is deliberately no implementation for the current transport.
pub(super) trait SessionGrant {
    fn approves(&self, ticket: primary::Ticket, set: u32, apn: &Apn<'_>, reopen: bool) -> bool;
}

type Policy<'a> = (u8, &'a str, &'a Weak<()>);

/// A memo for suppressing redundant reads. It neither contains the APN
/// nor substitutes for fresh evidence at a point of use.
struct Probe {
    key: Key,
    epoch: u32,
    pair: sim::PrimaryPair,
    revision: Weak<()>,
    // Historical read-only comparison. Suppress further work on a match,
    // never use this revision to confirm a later request.
    matched: Option<u32>,
}

impl Probe {
    fn current(&self, s: &Sample<'_>) -> bool {
        self.key == s.key
            && self.epoch == s.epoch
            && s.proof == Some(self.pair)
            && s.inputs.override_exists
            && s.inputs.initial.confirms(Some(&self.revision))
    }
}

struct Candidate {
    probe: Probe,
    build: primary::Ticket,
    snap: primary::Snapshot,
}

struct Manual<'a> {
    choice: primary::Explicit<'a>,
    control: primary::Control,
}

struct Verification<'a> {
    manual: Manual<'a>,
    grant: &'a dyn SessionGrant,
}

impl<'a> Manual<'a> {
    fn read(
        key: Key,
        inputs: primary::Inputs<'_>,
        policy: Policy<'a>,
        read: impl FnOnce() -> Option<Template>,
    ) -> Option<Self> {
        let (kind, name, revision) = policy;
        if !inputs.override_exists || !inputs.initial.confirms(Some(revision)) {
            return None;
        }
        // D18 compares the literal public spelling. Transport write
        // restrictions apply only after that comparison.
        if !a22x_n084_io::observable_apn(name.as_bytes()) {
            return None;
        }
        Apn::new(kind, name, "", "").ok()?;
        let t = read()?;
        if t.owner != key.owner || t.run_ns != key.run_ns {
            return None;
        }
        Some(Self {
            choice: primary::Explicit {
                policy,
                owner: t.owner,
                run_ns: t.run_ns,
                revision: t.revision,
            },
            control: t.control,
        })
    }

    fn matches(&self) -> bool {
        let (kind, name, _) = self.choice.policy;
        Apn::new(kind, name, "", "").is_ok_and(|apn| self.control.matches_apn(&apn))
    }

    fn encodable(&self, reopen: bool) -> bool {
        let (kind, name, _) = self.choice.policy;
        a22x_n084_io::ApnSet::new(kind, name, reopen).is_ok()
    }
}

fn template(ctx: &Context<'_>, work: &mut Work, access: Access, key: Key) -> Option<Template> {
    let t = work.io().ok()?.apn_control(key.owner).ok()?;
    (ctx.source.epoch() == Some(key.run_ns) && access.exposes(ctx)).then_some(t)
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct Key {
    owner: Binding,
    run_ns: u64,
    card_event: u32,
}

impl Key {
    fn radio(
        self,
        live: sim::Line,
        radio: Option<crate::source::Radio>,
        epoch: Option<u64>,
    ) -> Result<sim::Radio> {
        let r = radio.ok_or(Error::Stale)?;
        if live.owner != self.owner
            || live.state != r.status
            || !live.state.unlocked()
            || r.unlock != 1
            || epoch != Some(self.run_ns)
            || r.owner != Witness::Primary(self.card_event)
        {
            return Err(Error::Stale);
        }
        Ok(sim::Radio {
            status: r.status,
            unlock: r.unlock,
            registration: r.registration,
            access: r.access,
            packet: r.packet,
            circuit: r.circuit,
            quality: r.quality,
            modem_state: r.modem_state,
        })
    }

    fn matches(self, cut: &home::Cut, proof: Option<sim::PrimaryPair>) -> bool {
        let c = cut.cards[Slot::One as usize];
        cut.run == self.run_ns
            && c.status == 2
            && match proof {
                Some(p) => p.matches(self.card_event, cut),
                None => !cfg!(feature = "service") && c.card_event == u64::from(self.card_event),
            }
    }
}

struct Sample<'a> {
    key: Key,
    proof: Option<sim::PrimaryPair>,
    epoch: u32,
    radio: sim::Radio,
    exposed: bool,
    idle: primary::Idle,
    legacy: Option<primary::Legacy>,
    session: bool,
    inputs: primary::Inputs<'a>,
    control: Option<primary::Control>,
    secondary: &'a profile::Service,
}

impl<'a> View<'a> {
    fn sample(&mut self, ctx: &Context<'_>, work: &Work, key: Key) -> Result<Sample<'_>> {
        let radio = key.radio(
            ctx.core.line(Slot::One),
            ctx.lines[Slot::One as usize],
            ctx.source.epoch(),
        )?;
        let epoch = ctx
            .bus
            .unique_name()
            .strip_prefix(":1.")
            .and_then(|s| s.parse::<u32>().ok())
            .and_then(|n| n.checked_add(1))
            .ok_or(Error::Stale)?;
        let readiness = work.profile_ready(ctx.core, &ctx.profile_turn);
        let idle = ctx.available && ctx.current_bus() && readiness.idle;
        let (inputs, enabled) = self.files.inputs()?;
        let legacy = if self.control.is_some() {
            let raw = ctx.source.nodes.read(Node::State)?;
            if healthy_run(&raw, (key.run_ns / 1_000_000) as u32).ok() != Some(key.run_ns) {
                return Err(Error::Stale);
            }
            primary::Legacy::parse(&raw).ok()
        } else {
            None
        };
        Ok(Sample {
            key,
            proof: self.proof,
            epoch,
            radio,
            exposed: self.exposed,
            idle: primary::Idle {
                owns_bus_name: idle,
                radio_on: ctx.radio_on,
                data_enabled: enabled,
                no_call: readiness.no_call,
                ims_voice_free: readiness.ims_quiet,
                ims_unregistered: readiness.ims_unregistered[Slot::One as usize],
                ims_not_stopping: readiness.ims_quiet,
                voice_idle: idle,
                outbox_empty: readiness.outbox_empty,
                mms_idle: work.mms_idle(),
                no_ussd: readiness.no_ussd,
                no_ussi: readiness.no_ussi,
                ussd_state: readiness.ussd_state,
                allowed_modes: self.allowed_modes.unwrap_or(0),
            },
            legacy,
            session: self.session,
            inputs,
            control: self.control.take(),
            secondary: self.secondary,
        })
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Step {
    Home(sim::Ticket),
    Profile(primary::Ticket),
    Explicit(primary::Ticket, sim::PrimaryPair, u32),
}
#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) struct Ticket {
    key: Key,
    step: Step,
}
impl Ticket {
    pub(super) fn begin(self) -> bool {
        matches!(self.step,Step::Home(t) if t.effect() == sim::Effect::Begin)
    }

    pub(crate) fn owner(self) -> Binding {
        self.key.owner
    }
    pub(crate) fn mutating(self) -> bool {
        match self.step {
            Step::Home(t) => t.effect() == sim::Effect::Begin,
            Step::Profile(t) => t.effect() != primary::Effect::Build,
            Step::Explicit(..) => true,
        }
    }
}

pub(crate) enum Effect<'a> {
    HomeBegin(&'a [u8; home::PACKET_BYTES]),
    InitialSubmit(&'a [u8; 320]),
    Set { apn: Apn<'a>, reopen: bool },
}

#[derive(Default)]
pub(crate) struct Primary {
    key: Option<Key>,
    // Survives line retirement; an MM restart drops it.
    completed: Option<super::primary_home::Completed>,
    display: Option<super::primary_home::DisplayHome>,
    reader: sim::State,
    owner: owner::PrimaryState,
    profile: primary::Service,
    secondary: owner::SecondaryState,
    frame: Option<owner::Primary>,
    pending: Option<Ticket>,
    selected: Option<Selected>,
    probe: Option<Probe>,
    inspected: bool,
    reading: bool,
    held: bool,
    due: Option<u64>,
    /// A request of this card may have reached the modem.
    begun: bool,
    /// When a held lookup that sent nothing is tried again, and how often.
    again: Option<u64>,
    tries: u8,
    /// The run and card whose home is already kept in /run.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    kept: Option<crate::home_keep::Mark>,
    /// The kept home of this run and card, read once after a start of MM.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    restored: Option<(crate::home_keep::Mark, Option<sim::Home>)>,
    /// The home code of the card from its EF_IMSI and EF_AD, as Android
    /// has it. Can fill an empty lookup or corroborate an existing result
    /// after a change of the other line. Never overrides a modem result.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    card_home: Option<(Binding, sim::Home)>,
    /// Provenance for the read-only projection after an abandoned lookup.
    /// A restored value cannot authorize an APN comparison or a new Begin.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    recovered: Option<(Key, sim::Home)>,
}

impl Primary {
    /// Withdraw the borrowed selection while either side of the approved
    /// pair is missing. This does not rearm a prior HOME request.
    pub(super) fn suspend(&mut self) -> bool {
        self.probe = None;
        self.due = None;
        if self.inspected {
            // The aggregate owner and the reader must drop the same
            // inspection. Otherwise both rearm_lookup and restore_home
            // see an open lookup even though no Begin was ever issued.
            if let Some(line) = self.reader.line(Slot::One) {
                if self.reader.discard_primary_inspection(line.owner) {
                    crate::note("SIM1 home inspection withdrawn before Begin");
                }
            }
            self.inspected = false;
            self.held = true;
        }
        self.selected.take().is_some()
    }

    pub(crate) fn bind(&mut self, owner: Binding, run_ns: u64, card_event: u32) -> Result<()> {
        let key = Key {
            owner,
            run_ns,
            card_event,
        };
        if self.key == Some(key) {
            return Ok(());
        }
        if self.key.is_some() || owner.slot != Slot::One {
            return Err(Error::Stale);
        }
        if self.uncertain() {
            return Err(Error::InProgress);
        }
        let _ = self.profile.bind(owner, run_ns, card_event)?;
        let _ = self.reader.set_present(true, None)?;
        self.key = Some(key);
        self.due = Some(0);
        Ok(())
    }

    pub(crate) fn interrupt(&mut self, owner: Binding) -> Result<()> {
        // A locked line can disappear before its first qualifying sample.
        if self.key.is_none() && owner.slot == Slot::One {
            return Ok(());
        }
        if self.key.map(|k| k.owner) != Some(owner) {
            return Err(Error::Stale);
        }
        if let Some(v) = self.reader.line(Slot::One) {
            let _ = self.reader.interrupt(v.owner)?;
        }
        if self.frame.is_some() {
            let _ = self.owner.interrupt(&mut self.profile, owner)?;
        } else {
            let _ = self.profile.interrupt(owner)?;
        }
        self.key = None;
        #[cfg(all(feature = "service", not(feature = "guest")))]
        {
            self.recovered = None;
            self.card_home = None;
        }
        self.revoke_display_home();
        self.frame = None;
        self.pending = None;
        self.probe = None;
        self.selected = None;
        self.inspected = false;
        self.reading = false;
        self.held = false;
        self.due = None;
        self.begun = false;
        self.again = None;
        self.tries = 0;
        Ok(())
    }

    /// The other card's lookup or a moving registration ends an attempt
    /// before anything is sent. That says nothing about this card: without a
    /// later attempt it had no access point until the next start.
    fn release(&mut self, now: Clocks) -> Result<()> {
        // The request only reads the card. Once it was sent and its answer
        // got lost, wait until the kernel has given the old one up (5 s).
        let (pause, limit) = if self.begun {
            (8_000_000_000, 6)
        } else {
            (1_000_000_000, 60)
        };
        if !self.held || self.reading || self.pending.is_some() || self.uncertain() {
            self.again = None;
            return Ok(());
        }
        let at = *self
            .again
            .get_or_insert(now.boottime_ns.saturating_add(pause));
        if now.boottime_ns < at || self.tries >= limit {
            return Ok(());
        }
        self.again = None;
        let Some(line) = self.reader.line(Slot::One) else {
            return Ok(());
        };
        if self.reader.rearm_lookup(line.owner)? {
            self.tries += 1;
            self.held = false;
            self.inspected = false;
        }
        Ok(())
    }

    pub(crate) fn uncertain(&self) -> bool {
        self.profile.uncertain() || self.reader.uncertain(Slot::One).is_some()
    }
    pub(crate) fn reading(&self) -> bool {
        self.reading
    }

    /// Give up the one lookup in flight. Its request was written and reads
    /// only this card. False if anything else is in doubt.
    pub(super) fn abandon_reading(&mut self) -> bool {
        let clear = self.reader.abandon_reading(Slot::One);
        self.reading = false;
        self.inspected = false;
        self.held = true;
        self.begun = true;
        self.again = None;
        // The kernel keeps the spent request of this card until the modem
        // starts again, so another one cannot be answered. Asking again every
        // few seconds only kept the data of the other card waiting.
        self.tries = u8::MAX;
        self.pending = None;
        self.probe = None;
        self.selected = None;
        clear && !self.uncertain()
    }

    pub(super) fn revoke_display_home(&mut self) {
        self.display = None;
    }

    /// Only for the operator label. A missing proof never consults the
    /// records. Drop a proof permanently on a lost owner or failed read.
    pub(super) fn refresh_display_home(
        &mut self,
        ctx: &Context<'_>,
        store: &mut home::Store,
    ) -> Option<profile::Home> {
        let mut display = self.display.take()?;
        let key = self.key?;
        let live = ctx.core.line(Slot::One);
        key.radio(live, ctx.lines[0], ctx.source.epoch()).ok()?;
        let line = self.reader.line(Slot::One)?;
        if self.uncertain()
            || self.pending.is_some()
            || self.reading
            || self.held
            || self.profile.binding() != Some(key.owner)
            || line.run_ns != key.run_ns
            || line.witness != sim::Witness::Primary(key.card_event)
            || !line.sim_exposed
            || !line.unlocked()
            || !line.identity.received
        {
            return None;
        }
        let value = display.refresh(ctx, store, key.owner, line.identity.home?)?;
        self.display = Some(display);
        value
    }

    pub(super) fn confirmed_home(&self, owner: Binding) -> Option<profile::Home> {
        self.home_result(owner).ok()
    }

    /// The public projection and its refusal reason must use the same
    /// proof. Only the static reason may enter the service journal.
    pub(super) fn home_result(
        &self,
        owner: Binding,
    ) -> std::result::Result<profile::Home, &'static str> {
        let k = self.key.filter(|k| k.owner == owner).ok_or("binding")?;
        let f = self.frame.ok_or("frame")?;
        let v = self.reader.line(Slot::One).ok_or("reader")?;
        let owner::Lookup::Resolved(Some(home)) = f.lookup else {
            return Err("unresolved");
        };
        // A card can stay current while its packet attachment moves.
        if f.owner != owner || f.run_ns != k.run_ns || f.card_event != k.card_event {
            return Err("generation");
        }
        if !f.snapshot().ready || !f.exposed || !f.radio_on {
            return Err("readiness");
        }
        if v.witness != sim::Witness::Primary(k.card_event) || v.run_ns != k.run_ns {
            return Err("witness");
        }
        if !v.sim_exposed || !v.unlocked() || !v.identity.received || v.identity.home != Some(home)
        {
            return Err("identity");
        }
        if self.reading || self.held || self.pending.is_some() {
            return Err("lookup");
        }
        if self.profile.binding() != Some(owner) || self.uncertain() {
            return Err("profile");
        }
        Ok(home)
    }

    pub(super) fn preparing_begin(&self) -> bool {
        self.inspected && !self.reading && !self.held
    }

    pub(super) fn home_fenced(
        &self,
        ticket: Ticket,
        admission: &Result<super::primary_home::Begin>,
        was_reading: bool,
        result: &Result<()>,
        issued: Outcome,
    ) -> bool {
        use super::primary_home::Begin;
        if self.uncertain()
            || was_reading && result.is_err()
            || issued == Outcome::Unknown
            || issued == Outcome::Confirmed && (result.is_err() || !self.reading)
        {
            return true;
        }
        match admission {
            // Both cards share one radio. The other one took the transport
            // between the reservation and the handoff: nothing was sent, the
            // marker is retired and this card waits for its turn.
            Err(Error::InProgress | Error::Stale)
                if issued == Outcome::Rejected
                    && !was_reading
                    && ticket.begin()
                    && self.key == Some(ticket.key)
                    && self.profile.binding() == Some(ticket.owner())
                    && !self.inspected
                    && !self.reading
                    && self.pending.is_none()
                    && self.reader.pending(Slot::One).is_none() =>
            {
                false
            }
            Err(_) => true,
            Ok(Begin::Ready) => false,
            // Only a consumed, definitively unsent Begin may reach settle_home
            // after a transient observation. Never retire an earlier Flight.
            Ok(Begin::RefusedBeforeWrite) => {
                was_reading
                    || result.is_err()
                    || issued != Outcome::Rejected
                    || !ticket.begin()
                    || self.key != Some(ticket.key)
                    || self.profile.binding() != Some(ticket.owner())
                    || !self.held
                    || self.inspected
                    || self.reading
                    || self.pending.is_some()
                    || self.reader.pending(Slot::One).is_some()
            }
        }
    }

    pub(super) fn defer_begin(&mut self) {
        // The current inspection is checked in full again before the only
        // Begin. A busy port must not cause a tight loop on an expired timer.
        self.due = None;
    }
    pub(crate) fn deadline_ns(&self) -> Option<u64> {
        self.key?;
        if self.uncertain() {
            return None;
        }
        [
            self.due,
            self.again,
            self.profile.deadline_ns(),
            self.reader.deadline_ns(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn sync(&mut self, s: &Sample<'_>, now: Clocks) -> Result<owner::Primary> {
        let k = self.key.filter(|k| *k == s.key).ok_or(Error::Stale)?;
        self.reader.tick(now.boottime_ns)?;
        let input = sim::Input {
            run_ns: k.run_ns,
            witness: sim::Witness::Primary(k.card_event),
            status: sim::Status::Ready,
            radio: s.radio,
            ready: sim::Readiness::default(),
        };
        let observed = self.reader.observe_at(s.epoch, now, input)?;
        if let Some(inner) = observed.export_sim {
            if s.exposed {
                let _ = self.reader.confirm_export(inner, true)?;
            }
        } else if s.exposed && self.reader.line(Slot::One).is_some_and(|v| !v.sim_exposed) {
            let _ = self
                .reader
                .confirm_export(self.reader.line(Slot::One).ok_or(Error::Stale)?.owner, true)?;
        }
        let v = self.reader.line(Slot::One).ok_or(Error::Stale)?;
        if v.run_ns != k.run_ns
            || v.witness != input.witness
            || v.sim_exposed != s.exposed
            || !v.unlocked()
        {
            return Err(Error::Stale);
        }
        if self.uncertain() {
            return Err(Error::Aborted);
        }
        if s.radio.packet != 2 && self.inspected {
            self.inspected = false;
            self.held = true;
        }
        let lookup = if v.identity.received {
            owner::Lookup::Resolved(v.identity.home)
        } else if self.held {
            owner::Lookup::Held
        } else if self.reading {
            owner::Lookup::Reading
        } else if self.inspected {
            owner::Lookup::Inspecting
        } else {
            owner::Lookup::Idle
        };
        Ok(owner::Primary {
            owner: k.owner,
            run_ns: k.run_ns,
            card_event: k.card_event,
            status: v.status,
            unlocked: v.unlocked(),
            exposed: v.sim_exposed,
            packet_registered: v.radio.packet == 2,
            ussd_waiting: !s.idle.no_ussd,
            radio_on: s.idle.radio_on,
            lookup,
            session: s.session,
            idle: s.idle,
            legacy: s.legacy,
        })
    }

    pub(crate) fn observe(
        &mut self,
        ctx: &Context<'_>,
        work: &mut Work,
        mut view: View<'_>,
        now: Clocks,
    ) -> Result<Option<Ticket>> {
        let key = self.key.ok_or(Error::Stale)?;
        let result = (|| {
            let pair = view.paired;
            let grant = view.grant;
            let sample = view.sample(ctx, work, key)?;
            if let Some(candidate) = self.advance(sample, now, pair.is_some(), grant.is_some())? {
                // This point is unreachable for automatic choices and HOME.
                // Do not read an override until the ordinary snapshot, owner
                // and scheduler have produced an eligible Build ticket.
                let policy = view.files.explicit_policy().ok().flatten();
                let current = view.files.inputs().ok();
                let _ = self.compare(
                    candidate,
                    now,
                    current,
                    policy.as_ref().map(io::ExplicitApn::fields),
                    || template(ctx, work, pair?, key),
                    grant,
                )?;
            }
            Ok(self.pending)
        })();
        if result.is_err() {
            self.selected = None;
            self.probe = None;
        }
        #[cfg(all(feature = "service", not(feature = "guest")))]
        self.keep_home(ctx);
        result
    }

    /// SIM1's home code from its own files, bound to this card.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(super) fn card_home(&mut self, owner: Binding, home: sim::Home) {
        self.card_home = Some((owner, home));
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(super) fn recovered_for(&self, owner: Binding, run_ns: u64, card_event: u32) -> bool {
        let key = Key {
            owner,
            run_ns,
            card_event,
        };
        if self.key != Some(key) {
            return false;
        }
        let Ok(home) = self.home_result(owner) else {
            return false;
        };
        // A peer renewal invalidates the pair even after a successful
        // modem lookup. The file result of this SIM can independently
        // confirm that same home, but cannot confer the old pair's grant.
        match self.recovered {
            Some(saved) => saved == (key, home),
            None => self.card_home == Some((owner, home)),
        }
    }

    /// Keep a resolved home of SIM1 for this modem run, or take it back
    /// after a start of MM, when the kernel will not answer this card again.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    fn keep_home(&mut self, ctx: &Context<'_>) {
        let (Some(key), Some(v)) = (self.key, self.reader.line(Slot::One)) else {
            return;
        };
        // The line has its own binding generation: the card is the same
        // when the run and the card event match.
        if v.run_ns != key.run_ns || v.witness != sim::Witness::Primary(key.card_event) {
            return;
        }
        let profile = &ctx.policy.profile;
        let mark = (key.run_ns, key.card_event);
        if v.identity.received {
            if let Some(home) = v.identity.home.filter(|_| self.kept != Some(mark)) {
                if crate::home_keep::save(&profile.root, profile.uid(), mark, home.as_str()).is_ok()
                {
                    self.kept = Some(mark);
                }
            }
            return;
        }
        if self.reading || self.pending.is_some() || self.uncertain() {
            return;
        }
        if self.restored.as_ref().is_none_or(|(m, _)| *m != mark) {
            let home = crate::home_keep::load(&profile.root, profile.uid(), mark)
                .and_then(|h| sim::Home::new(&h).ok());
            self.restored = Some((mark, home));
        }
        if let Some((_, Some(home))) = self.restored {
            if self
                .reader
                .restore_home(v.owner, key.run_ns, v.witness, home)
                == Ok(true)
            {
                self.held = false;
                self.inspected = false;
                self.again = None;
                self.kept = Some(mark);
                self.recovered = Some((key, home));
                crate::note("SIM1 home network taken from the lookup of this modem run");
            }
            return;
        }
        if self.take_card_home().is_some() {
            crate::note("SIM1 home network confirmed from the card");
        }
    }

    /// The modem's lookup gave no home: it ended without one, or it cannot
    /// start while SIM1 is not attached for packets. Then the home code of
    /// this very card from its own files, never instead of a lookup result
    /// and never while a lookup is under way.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    fn take_card_home(&mut self) -> Option<sim::Home> {
        let key = self.key?;
        let v = self.reader.line(Slot::One)?;
        let (owner, home) = self.card_home?;
        if owner != key.owner
            || v.run_ns != key.run_ns
            || v.witness != sim::Witness::Primary(key.card_event)
            || v.identity.received
            || self.reading
            || self.pending.is_some()
            || self.uncertain()
            || !(self.held || v.radio.packet != 2)
        {
            return None;
        }
        (self
            .reader
            .restore_home(v.owner, key.run_ns, v.witness, home)
            == Ok(true))
        .then(|| {
            self.held = false;
            self.inspected = false;
            self.again = None;
            self.recovered = Some((key, home));
            home
        })
    }

    #[cfg(test)]
    fn plan(&mut self, s: Sample<'_>, now: Clocks) -> Result<Option<Ticket>> {
        let _ = self.advance(s, now, false, false)?;
        Ok(self.pending)
    }

    fn advance(
        &mut self,
        s: Sample<'_>,
        now: Clocks,
        paired: bool,
        granted: bool,
    ) -> Result<Option<Candidate>> {
        if self.pending.is_some() {
            return Err(Error::InProgress);
        }
        self.due = None;
        if s.secondary.uncertain() {
            self.selected = None;
            return Err(Error::Aborted);
        }
        self.release(now)?;
        let f = self.sync(&s, now)?;
        let update = self
            .owner
            .sim_identity(&mut self.profile, s.secondary, now, f)?;
        self.frame = Some(f);
        let snap = f.snapshot();
        if self.probe.as_ref().is_some_and(|p| !p.current(&s)) {
            self.probe = None;
        }
        if !snap.ready || !f.radio_on || !s.idle.data_enabled {
            self.selected = None;
        }
        if let Some(query) = update.query {
            if s.secondary.pending().is_some_and(|t| t.effect().mutating()) {
                return Ok(None);
            }
            if query != owner::Query::Drain && (!s.idle.owns_bus_name || !s.idle.mms_idle) {
                return Ok(None);
            }
            let v = self.reader.line(Slot::One).ok_or(Error::Stale)?;
            let Some(t) = self
                .reader
                .sim_identity(v.owner, f.ussd_waiting, now.boottime_ns)?
            else {
                if query == owner::Query::Start {
                    self.held = true
                }
                return Ok(None);
            };
            let expected = match query {
                owner::Query::Start => sim::Effect::Inspect,
                owner::Query::Continue => sim::Effect::Begin,
                owner::Query::Drain => sim::Effect::Drain,
            };
            if t.effect() != expected || t.witness() != v.witness || t.owner() != v.owner {
                return Err(Error::Protocol);
            }
            self.pending = Some(Ticket {
                key: s.key,
                step: Step::Home(t),
            });
        } else if let Some(build) = update.profile.ticket {
            if build.effect() != primary::Effect::Build {
                return Err(Error::Protocol);
            }
            let eligible = snap.ready && f.radio_on && f.packet_registered && s.idle.data_enabled;
            if paired
                && eligible
                && s.inputs.override_exists
                && s.idle.owns_bus_name
                && s.idle.mms_idle
                && s.secondary.pending().is_none()
                && self
                    .probe
                    .as_ref()
                    .is_none_or(|p| granted && p.matched.is_none())
                && self.confirmed_home(s.key.owner).is_some()
            {
                if let (Some(pair), Some(revision)) = (s.proof, s.inputs.initial.revision()) {
                    self.selected = None;
                    return Ok(Some(Candidate {
                        probe: Probe {
                            key: s.key,
                            epoch: s.epoch,
                            pair,
                            revision,
                            matched: None,
                        },
                        build,
                        snap,
                    }));
                }
            }
            // The automatic access point belongs to the card and its home:
            // it is chosen also while SIM2 has the data and SIM1 is not
            // attached, or the data could never move back. The manual
            // policy above and the initial profile below still need the
            // packet registration.
            let selectable = snap.ready && f.radio_on && s.idle.data_enabled;
            self.selected = if selectable {
                snap.home.and_then(|h| Selected::from(s.inputs, h))
            } else {
                None
            };
            let control = s.control.filter(|_| {
                eligible && self.selected.is_some() && s.idle.owns_bus_name && s.idle.mms_idle
            });
            let result = primary::Completion::Build {
                inputs: s.inputs,
                control,
            };
            let out = self.profile.complete(build, now, result, snap)?;
            self.pending = out.ticket.map(|t| Ticket {
                key: s.key,
                step: Step::Profile(t),
            });
        }
        Ok(None)
    }

    /// One comparison per observed policy and pair. A match is read-only
    /// evidence of the template revision, never a published data selection.
    fn compare(
        &mut self,
        candidate: Candidate,
        now: Clocks,
        current: Option<(primary::Inputs<'_>, bool)>,
        policy: Option<Policy<'_>>,
        read: impl FnOnce() -> Option<Template>,
        grant: Option<&dyn SessionGrant>,
    ) -> Result<Option<u32>> {
        let Candidate { probe, build, snap } = candidate;
        let key = probe.key;
        let epoch = probe.epoch;
        let pair = probe.pair;
        if self.profile.pending() != Some(build) || self.key != Some(key) {
            return Err(Error::Stale);
        }
        let current = current.filter(|(i, enabled)| {
            *enabled && i.override_exists && i.initial.confirms(Some(&probe.revision))
        });
        self.probe = Some(probe);
        let Some((inputs, _)) = current else {
            let _ = self
                .profile
                .complete(build, now, primary::Completion::Failed, snap)?;
            return Ok(None);
        };
        let manual = policy.and_then(|fields| Manual::read(key, inputs, fields, read));
        let matched = manual
            .as_ref()
            .filter(|m| m.matches())
            .map(|m| m.choice.revision);
        if let Some(probe) = &mut self.probe {
            probe.matched = matched;
        }
        let result = match manual {
            Some(m) if matched.is_none() && grant.is_some() && m.encodable(snap.session) => {
                self.profile.build_explicit(
                    build,
                    now,
                    snap,
                    primary::Recheck {
                        inputs,
                        control: m.control,
                    },
                    m.choice,
                )?
            }
            _ => self.profile.complete(
                build,
                now,
                primary::Completion::Build {
                    inputs,
                    control: None,
                },
                snap,
            )?,
        };
        if let Some(set) = result.ticket {
            if set.effect() != primary::Effect::Set || grant.is_none() {
                return Err(Error::Protocol);
            }
            self.pending = Some(Ticket {
                key,
                step: Step::Explicit(set, pair, epoch),
            });
        }
        Ok(matched)
    }

    // Keep the shared store borrow separate from the owner callback and fresh view.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn complete(
        &mut self,
        ticket: Ticket,
        now: Clocks,
        ctx: &Context<'_>,
        work: &mut Work,
        mut view: View<'_>,
        store: &mut home::Store,
        access: super::primary_home::Access,
        send: impl FnOnce(&mut Work, Effect<'_>) -> Outcome,
    ) -> Result<()> {
        self.require(ticket)?;
        let grant = view.grant;
        let policy = match ticket.step {
            Step::Explicit(_, pair, _)
                if grant.is_some()
                    && view.paired == Some(access)
                    && access.proof() == Some(pair) =>
            {
                view.files.explicit_policy().ok().flatten()
            }
            _ => None,
        };
        let checked = view.sample(ctx, work, ticket.key).and_then(|sample| {
            if !ticket.mutating() {
                ctx.verify(work, ticket.owner())?;
            }
            Ok(sample)
        });
        let sample = match checked {
            Ok(sample) => sample,
            Err(error) => {
                self.interrupt(ticket.owner())?;
                return Err(error);
            }
        };
        let verification = policy.as_ref().and_then(|policy| {
            let grant = grant?;
            if !self.probe.as_ref()?.current(&sample) {
                return None;
            }
            let manual = Manual::read(ticket.key, sample.inputs, policy.fields(), || {
                template(ctx, work, access, ticket.key)
            })?;
            Some(Verification { manual, grant })
        });
        let draining = self.reading;
        let completed = self.completed;
        let epoch = sample.epoch;
        let observed = std::cell::Cell::new(None);
        let mut src = home::Reader {
            store,
            root: || ctx.policy.profile.home_root(),
            clock: || super::clocks().unwrap_or_default(),
            guard: |cut: &home::Cut| {
                let accepted = ticket.key.matches(cut, access.proof())
                    && ctx.source.epoch() == Some(ticket.key.run_ns)
                    && ctx.core.line(Slot::One).owner == ticket.owner()
                    && access.current(ctx, cut, draining, completed);
                if accepted && draining {
                    observed.set(Some(*cut));
                }
                accepted
            },
        };
        let result = self.finish_checked(ticket, now, sample, verification, &mut src, |effect| {
            if ctx.verify(work, ticket.owner()).is_err() || !ctx.available_for_effect(work) {
                Outcome::Rejected
            } else {
                send(work, effect)
            }
        });
        if matches!(ticket.step, Step::Home(t) if t.effect() == sim::Effect::Drain) {
            self.display = None;
            if result.is_ok()
                && !self.reading
                && !self.held
                && !self.uncertain()
                && matches!(access, super::primary_home::Access::Paired(_))
            {
                if let Some(cut) = observed.get().filter(|_| {
                    self.reader
                        .line(Slot::One)
                        .is_some_and(|v| v.identity.received)
                }) {
                    self.completed = super::primary_home::Completed::resolved(
                        ticket.owner(),
                        ticket.key.card_event,
                        cut,
                    );
                }
                self.display = self.reader.line(Slot::One).and_then(|line| {
                    let identity = line.identity;
                    if !identity.received {
                        return None;
                    }
                    super::primary_home::DisplayHome::resolved(
                        ticket.owner(),
                        epoch,
                        identity.home?,
                        observed.get()?,
                    )
                });
            }
        }
        result
    }
    fn require(&self, t: Ticket) -> Result<()> {
        if self.pending == Some(t)
            && self.key == Some(t.key)
            && self.profile.binding() == Some(t.owner())
        {
            Ok(())
        } else {
            Err(Error::Stale)
        }
    }

    #[cfg(test)]
    fn finish(
        &mut self,
        t: Ticket,
        now: Clocks,
        s: Sample<'_>,
        src: &mut impl home::Source,
        send: impl FnOnce(Effect<'_>) -> Outcome,
    ) -> Result<()> {
        self.finish_checked(t, now, s, None, src, send)
    }

    fn finish_checked(
        &mut self,
        t: Ticket,
        now: Clocks,
        s: Sample<'_>,
        verification: Option<Verification<'_>>,
        src: &mut impl home::Source,
        send: impl FnOnce(Effect<'_>) -> Outcome,
    ) -> Result<()> {
        self.require(t)?;
        // An exact ticket is one-shot even if the second sample is stale.
        self.pending = None;
        let result = self.dispatch(t, now, s, verification, src, send);
        if result.is_err() {
            self.selected = None;
            if self.reader.pending(Slot::One).is_some() || self.profile.pending().is_some() {
                self.interrupt(t.owner())?;
            }
        }
        result
    }

    fn dispatch(
        &mut self,
        t: Ticket,
        now: Clocks,
        s: Sample<'_>,
        verification: Option<Verification<'_>>,
        src: &mut impl home::Source,
        send: impl FnOnce(Effect<'_>) -> Outcome,
    ) -> Result<()> {
        let f = self.sync(&s, now)?;
        if s.secondary.uncertain() {
            return Err(Error::Aborted);
        }
        if s.secondary.reading_home()
            || s.secondary.pending().is_some_and(|t| t.effect().mutating())
        {
            return Err(Error::InProgress);
        }
        self.frame = Some(f);
        let open = f.radio_on
            && f.exposed
            && f.packet_registered
            && f.idle.owns_bus_name
            && f.idle.mms_idle;
        match t.step {
            Step::Home(inner) => {
                let v = self.reader.current(inner.owner())?;
                if inner.witness() != v.witness
                    || inner.epoch() != s.epoch
                    || self.reader.pending(Slot::One) != Some(inner)
                {
                    return Err(Error::Stale);
                }
                let guard = sim::Guard {
                    owner: v.owner,
                    witness: v.witness,
                    run_ns: v.run_ns,
                    radio_off: !f.radio_on,
                    ussd_waiting: !open || f.ussd_waiting,
                    profile: None,
                };
                let known = s.inputs.networks()?;
                let sent = std::cell::Cell::new(false);
                let submit = |body: &[u8; home::PACKET_BYTES]| {
                    let outcome = send(Effect::HomeBegin(body));
                    sent.set(outcome != Outcome::Rejected);
                    match outcome {
                        Outcome::Confirmed => home::Delivery::Written,
                        Outcome::Rejected => home::Delivery::NotAttempted,
                        Outcome::Unknown => home::Delivery::Unknown,
                    }
                };
                let known = |home: &str| known.known(home);
                let result = match s.proof {
                    Some(proof) => self.reader.execute_paired_home(
                        proof,
                        inner,
                        guard,
                        src,
                        submit,
                        known,
                        |_| false,
                    ),
                    #[cfg(any(test, not(feature = "service")))]
                    None => self
                        .reader
                        .execute_home(inner, guard, src, submit, known, |_| false),
                    #[cfg(all(feature = "service", not(test)))]
                    None => return Err(Error::Stale),
                };
                if sent.get() && !self.begun {
                    self.begun = true;
                    self.tries = 0;
                }
                #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
                if let Err(error) = &result {
                    eprintln!(
                        "a22x-modemd: SIM1 home network {:?} ended ({error:?}) sent={}",
                        inner.effect(),
                        self.begun
                    );
                    // Which of the independent conditions did not hold.
                    let seen = a22x_profile_home::inspect(src, a22x_profile_home::Slot::One);
                    let pair = s.proof.zip(seen.as_ref().ok()).map(|(p, seen)| {
                        let cut = seen.cut();
                        (p.cards() == cut.cards, src.current(&cut))
                    });
                    eprintln!(
                        "a22x-modemd: SIM1 home network open={open} ussd={} read={:?} pair={pair:?}",
                        f.ussd_waiting,
                        seen.as_ref().err()
                    );
                }
                let Ok(u) = result else {
                    self.held = true;
                    self.inspected = false;
                    self.reading = false;
                    self.selected = None;
                    if self.uncertain() {
                        return Err(Error::Aborted);
                    }
                    // A missing or already spent receipt is a negative
                    // observation. No write can have left without a Flight
                    // or uncertainty. Do not retry on this card, and keep
                    // unrelated MM services available. A failed drain still
                    // aborts with the original journal entry intact.
                    if inner.effect() != sim::Effect::Drain {
                        return Ok(());
                    }
                    return result.map(|_| ());
                };
                let new = u.new.ok_or(Error::Stale)?;
                self.inspected = inner.effect() == sim::Effect::Inspect;
                self.reading = !self.inspected && !new.identity.received;
                if !self.reading {
                    self.due = Some(now.boottime_ns)
                }
            }
            Step::Explicit(inner, pair, epoch) => {
                let snapshot = f.snapshot();
                let Some(Verification { manual, grant }) = verification.filter(|_| {
                    open && f.idle.data_enabled
                        && inner.effect() == primary::Effect::Set
                        && s.epoch == epoch
                        && s.proof == Some(pair)
                        && self.probe.as_ref().is_some_and(|p| p.current(&s))
                        && s.secondary.pending().is_none()
                }) else {
                    let _ =
                        self.profile
                            .complete(inner, now, primary::Completion::Failed, snapshot)?;
                    return Err(Error::Rejected);
                };
                let permit = self.profile.authorize_explicit(
                    inner,
                    now,
                    snapshot,
                    primary::Recheck {
                        inputs: s.inputs,
                        control: manual.control,
                    },
                    manual.choice,
                    |ticket, set, apn, reopen| grant.approves(ticket, set, apn, reopen),
                )?;
                let primary::Permit::Set { apn, reopen } = permit else {
                    return Err(Error::Protocol);
                };
                let result = primary::Completion::Set(send(Effect::Set { apn, reopen }));
                let _ = self.profile.complete(inner, now, result, snapshot)?;
                if self.uncertain() {
                    return Err(Error::Aborted);
                }
            }
            Step::Profile(inner) => {
                let snapshot = f.snapshot();
                let Some(control) = s.control.filter(|_| {
                    open && f.idle.data_enabled
                        && snapshot.home.is_some_and(|home| {
                            self.selected
                                .as_ref()
                                .and_then(Selected::apn)
                                .is_some_and(|apn| Selected::confirms(s.inputs, home, &apn))
                        })
                }) else {
                    let _ =
                        self.profile
                            .complete(inner, now, primary::Completion::Failed, snapshot)?;
                    self.selected = None;
                    return Err(Error::Rejected);
                };
                let check = primary::Recheck {
                    inputs: s.inputs,
                    control,
                };
                let permit = self.profile.authorize(inner, now, snapshot, check)?;
                let result = match permit {
                    primary::Permit::Set { apn, reopen } => {
                        primary::Completion::Set(send(Effect::Set { apn, reopen }))
                    }
                    primary::Permit::Submit(body) => {
                        primary::Completion::Submitted(send(Effect::InitialSubmit(body)))
                    }
                };
                let _ = self.profile.complete(inner, now, result, snapshot)?;
                if self.uncertain() {
                    return Err(Error::Aborted);
                }
            }
        }
        Ok(())
    }
    pub(crate) fn status(&self, b: Binding) -> ProfileWork {
        if self.apn(b).is_some() {
            ProfileWork::Resolved(b)
        } else {
            ProfileWork::Pending
        }
    }
    pub(crate) fn apn(&self, b: Binding) -> Option<Apn<'_>> {
        let k = self.key.filter(|k| k.owner == b)?;
        let frame = self.frame?;
        if self.uncertain()
            || self.pending.is_some()
            || self.profile.binding() != Some(b)
            || frame.owner != b
            || frame.run_ns != k.run_ns
            || frame.card_event != k.card_event
            || !frame.snapshot().ready
            || !frame.radio_on
            || !frame.idle.data_enabled
        {
            return None;
        }
        self.selected.as_ref()?.apn()
    }
    fn checked(
        &self,
        b: Binding,
        run: u64,
        inputs: primary::Inputs<'_>,
        enabled: bool,
    ) -> Option<Apn<'_>> {
        let key = self.key.filter(|k| k.owner == b && k.run_ns == run)?;
        let approved = self.apn(b)?;
        let view = self.reader.line(Slot::One)?;
        if !enabled
            || !view.unlocked()
            || !view.sim_exposed
            || !view.identity.received
            || view.witness != sim::Witness::Primary(key.card_event)
            || view.run_ns != run
        {
            return None;
        }
        let home = view.identity.home?;
        if !inputs.networks().ok()?.known(home.as_str()) {
            return None;
        }
        Selected::confirms(inputs, home, &approved).then_some(approved)
    }
    pub(crate) fn checked_apn(
        &mut self,
        b: Binding,
        source: &Source,
        work: &mut Work,
        files: &mut io::Files,
    ) -> Option<Apn<'_>> {
        let run = source.epoch()?;
        let (inputs, enabled) = files.inputs().ok()?;
        let apn = self.checked(b, run, inputs, enabled)?;
        work.io().ok()?.confirm_line(b).ok()?;
        Some(apn)
    }
    pub(crate) fn project(&self, mut s: Snapshot) -> Snapshot {
        // The choice of networks and the registration of SIM2 are its own.
        // SIM1 on 2G, registered, locked or absent does not change them.
        let own = s.evidence.legacy;
        let e = &mut s.evidence;
        // A previous frame can only narrow the current CP observation. A
        // missing or replaced witness must never restore a withdrawn mode.
        let live = self.frame.filter(|f| {
            f.run_ns == s.current.key().run_ns
                && self.key.is_some_and(|k| {
                    f.owner == k.owner && f.run_ns == k.run_ns && f.card_event == k.card_event
                })
        });
        if let Some(frame) = live {
            e.mms_idle &= frame.idle.mms_idle;
            s = self.owner.project(&self.profile, s);
        } else if self.key.is_some() {
            e.primary_query_done = false;
            e.legacy.no_initial_pending = false;
            e.mms_idle = false;
        }
        s.evidence.primary_query_done &=
            !self.reading && !self.inspected && self.pending.is_none() && !self.uncertain();
        s.evidence.legacy.no_initial_pending &=
            !self.profile.initial_pending() && !self.uncertain();
        s.evidence.legacy.allowed_modes = own.allowed_modes;
        s.evidence.legacy.ims_unregistered = own.ims_unregistered;
        s
    }
    pub(crate) fn secondary_line(
        &self,
        service: &profile::Service,
    ) -> Option<primary::secondary::Line> {
        self.secondary.objects(service)
    }
    #[cfg(feature = "service")]
    pub(super) fn secondary_settings(
        &mut self,
        service: &profile::Service,
        b: Binding,
        event: profile::Observation,
        phase: owner::Settings,
    ) -> Result<()> {
        self.secondary.settings(service, b, event, phase)
    }
    pub(crate) fn secondary_deadline_ns(&self) -> Option<u64> {
        self.secondary.deadline_ns()
    }
    pub(crate) fn detach_secondary(
        &mut self,
        service: &mut profile::Service,
        b: Binding,
    ) -> Result<profile::Update> {
        self.secondary.detach(service, b)
    }
    pub(crate) fn advance_secondary(
        &mut self,
        service: &mut profile::Service,
        b: Binding,
        now: Clocks,
        s: Option<Snapshot>,
    ) -> Result<owner::SecondaryUpdate> {
        let s = s.map(|sample| self.project(sample));
        self.secondary.poll(service, b, now, s)
    }
}
