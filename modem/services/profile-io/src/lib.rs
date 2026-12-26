// SPDX-License-Identifier: MIT
//! Descriptor-bound secondary profile I/O for a single MM owner.
//!
//! The owner supplies verified directories, a live card observation and one
//! registered connection. This library never opens a bus or a device, sends
//! a network action, or builds a modem command. Only the two typed callbacks
//! can transfer a service-authorized action to the owner.
#![deny(unsafe_op_in_unsafe_fn)]
mod codec;
mod inputs;
mod journal;
mod records;
mod settings;
mod sys;
#[cfg(test)]
mod tests;

use a22x_profile_home::{self as home, Flight, Inspection};
pub use a22x_profile_home::{Delivery, Source, PACKET_BYTES};
use a22x_profile_policy::{Decision, DevicePolicy};
use a22x_profile_service::operation;
pub use a22x_profile_service::{
    Binding, CardKey, Clocks, Completion, Effect, Error, Home, Inputs, Legacy, Lookup, Outcome,
    Pair, Permit, Recheck, Service, Slot, Snapshot as Observation, Ticket,
};
pub use codec::Stamp as SettingsStamp;
use dbus::{blocking::Connection, Message};
pub use inputs::{CardUse, Config, ExplicitApn, Storage};
pub use records::{open_records, HomeBinding};
pub use settings::Read;

pub type Result<T> = std::result::Result<T, Error>;

/// The file evidence is only a subset of the full MM observation.
pub struct Snapshot<'a> {
    pub binding: Binding,
    pub card: CardKey,
    pub clocks: Clocks,
    pub inputs: Inputs<'a>,
    pub lookup: Lookup,
    pub attach_exists: bool,
    pub data_enabled: bool,
}

impl Snapshot<'_> {
    pub fn fill_legacy(&self, legacy: &mut Legacy) {
        legacy.attach_exists = Some(self.attach_exists);
        legacy.no_apn_override = !self.inputs.override_exists;
        legacy.data_enabled = self.data_enabled;
    }
}

pub enum Request<'a> {
    Claim(Ticket),
    Build(Ticket),
    ReadSettings {
        ticket: Ticket,
        device: &'a str,
        home: Home,
    },
}

#[must_use]
pub struct Ready<'a> {
    pub ticket: Ticket,
    pub result: Completion<'a>,
}

// Never include the cut or any of its values in a refusal. Keep the
// full structural comparison in same_secondary_start when Cut gains fields.
fn counter_change(previous: home::Cut, fresh: home::Cut) -> &'static str {
    match () {
        _ if previous.run != fresh.run => "counters: run",
        _ if previous.source != fresh.source => "counters: source",
        _ if previous.control != fresh.control => "counters: control",
        _ if previous.cards[0] != fresh.cards[0] => "counters: first card",
        _ if previous.cards[1] != fresh.cards[1] => "counters: second card",
        _ if previous.receipts[0] != fresh.receipts[0] => "counters: first receipt",
        _ if previous.receipts[1] != fresh.receipts[1] => "counters: second receipt",
        _ if previous.ps != fresh.ps => "counters: PS state",
        _ if previous.ps_event != fresh.ps_event => "counters: PS event",
        _ if previous.head != fresh.head => "counters: head",
        _ => "counters: other",
    }
}

/// A card can disambiguate a catalogue prefix, but cannot supply a missing
/// modem receipt or introduce a network absent from the trusted catalogues.
#[derive(Clone, Copy, Default)]
enum CardHome {
    #[default]
    Unknown,
    Exact(Home),
    Conflict,
}

impl CardHome {
    fn allows(self, candidate: &str) -> bool {
        match self {
            Self::Unknown => true,
            Self::Exact(home) => home.as_str() == candidate,
            Self::Conflict => false,
        }
    }
}

pub struct Files {
    storage: Storage,
    binding: Option<Binding>,
    generation: u64,
    card: Option<CardKey>,
    card_home: CardHome,
    serial: u64,
    clocks: Clocks,
    settings: Option<(Ticket, Read)>,
    inspection: Option<Inspection>,
    flight: Option<(Ticket, Flight)>,
    claimed: Option<journal::Witness>,
    /// Why the last HOME request was not sent. Fixed text for the journal.
    refusal: Option<&'static str>,
    resolved: Option<(Home, Pair)>,
    paired: Option<journal::Identity>,
    uncertain: Option<Ticket>,
}

impl Files {
    pub fn open(config: Config) -> Result<Self> {
        Self::open_as(config, sys::Owner::root()?)
    }

    fn open_as(config: Config, owner: sys::Owner) -> Result<Self> {
        Ok(Self {
            storage: Storage::open_as(config, owner)?,
            binding: None,
            card: None,
            card_home: CardHome::Unknown,
            generation: 0,
            serial: 0,
            clocks: Clocks::default(),
            settings: None,
            inspection: None,
            flight: None,
            claimed: None,
            refusal: None,
            resolved: None,
            paired: None,
            uncertain: None,
        })
    }

    pub fn bind(&mut self, binding: Binding) -> Result<()> {
        if binding.slot != Slot::Two || binding.generation <= self.generation {
            return Err(Error::Stale);
        }
        if self.binding.is_some() {
            return Err(Error::InProgress);
        }
        self.binding = Some(binding);
        self.generation = binding.generation;
        self.serial = 0;
        Ok(())
    }

    /// The key comes from the current, independently validated profile observation.
    /// A different card requires interrupt and a strictly newer binding.
    pub fn select_card(&mut self, binding: Binding, card: CardKey) -> Result<()> {
        if self.binding != Some(binding)
            || self.card.is_some_and(|k| k != card)
            || matches!(card.run_ns, 0 | u64::MAX)
            || card.epoch == 0
            || card.card_event < card.epoch
            || card.card_event == u64::MAX
        {
            return Err(Error::Stale);
        }
        self.card = Some(card);
        Ok(())
    }

    /// Constrain a still outstanding SIM2 HOME resolution with an independent
    /// exact PLMN from this card's own files. Do not accept a guessed length.
    /// Late evidence never replaces a resolved pair or starts another lookup.
    pub fn constrain_home(&mut self, owner: Binding, card: CardKey, home: Home) -> Result<()> {
        if self.binding != Some(owner) || self.card != Some(card) || self.resolved.is_some() {
            return Err(Error::Stale);
        }
        match self.card_home {
            CardHome::Unknown => self.card_home = CardHome::Exact(home),
            CardHome::Exact(previous) if previous == home => (),
            _ => {
                self.card_home = CardHome::Conflict;
                return Err(Error::Stale);
            }
        }
        Ok(())
    }

    pub fn interrupt(&mut self, binding: Binding) -> Result<()> {
        if self.binding != Some(binding) {
            return Err(Error::Stale);
        }
        self.settings = None;
        self.close_reader();
        self.claimed = None;
        self.resolved = None;
        self.paired = None;
        self.binding = None;
        self.card = None;
        self.card_home = CardHome::Unknown;
        Ok(())
    }

    pub fn close_reader(&mut self) {
        self.inspection = None;
        if let Some((ticket, _)) = self.flight.take() {
            self.uncertain.get_or_insert(ticket);
        }
    }

    pub fn cancel(&mut self, ticket: Ticket) -> Result<()> {
        if self.settings.as_ref().map(|(t, _)| *t) != Some(ticket) {
            return Err(Error::Stale);
        }
        self.settings = None;
        Ok(())
    }

    pub fn uncertain(&self) -> Option<Ticket> {
        self.uncertain
    }

    /// The owner supplies independent proof. A spent serial and any on-disk
    /// marker remain spent regardless of the confirmed outcome.
    pub fn reconcile(&mut self, ticket: Ticket, outcome: Outcome) -> Result<()> {
        if self.uncertain != Some(ticket) || outcome == Outcome::Unknown {
            return Err(Error::Stale);
        }
        self.uncertain = None;
        Ok(())
    }

    fn check(&mut self, binding: Binding, now: Clocks) -> Result<CardKey> {
        let card = self.card.ok_or(Error::WrongState)?;
        if self.binding != Some(binding)
            || now.boottime_ns < card.run_ns
            || now.boottime_ns < self.clocks.boottime_ns
            || now.monotonic_ns < self.clocks.monotonic_ns
        {
            return Err(Error::Stale);
        }
        self.clocks = now;
        Ok(card)
    }

    /// Read profile inputs independently of the secondary ledger.
    pub fn inputs(&mut self) -> Result<(Inputs<'_>, bool)> {
        self.storage.snapshot()
    }

    pub fn snapshot(&mut self, binding: Binding, now: Clocks) -> Result<Snapshot<'_>> {
        let card = self.check(binding, now)?;
        let lookup = journal::lookup(&self.storage.run, binding, card)?;
        let attach_exists = journal::attached(&self.storage.run, card)?;
        let (inputs, data_enabled) = self.storage.snapshot()?;
        Ok(Snapshot {
            binding,
            card,
            clocks: now,
            inputs,
            lookup,
            attach_exists,
            data_enabled,
        })
    }

    fn consume(&mut self, ticket: Ticket, clocks: Clocks) -> Result<()> {
        if self.uncertain.is_some()
            || self.settings.is_some()
            || (self.flight.is_some() && ticket.effect() != Effect::Poll)
        {
            return Err(Error::InProgress);
        }
        if self.card != Some(ticket.card())
            || ticket.serial() <= self.serial
            || ticket.issued_ns() > clocks.boottime_ns
            || self.check(ticket.binding(), clocks)? != ticket.card()
        {
            return Err(Error::Stale);
        }
        self.serial = ticket.serial();
        Ok(())
    }

    /// Recheck the live secondary binding and the exact marker pair.
    /// This read-only observation grants no permit and consumes no ticket.
    pub fn confirmed(&self, binding: Binding) -> Result<Home> {
        if self.binding != Some(binding) {
            return Err(Error::Stale);
        }
        let card = self.card.ok_or(Error::Stale)?;
        let (home, pair) = self.resolved.ok_or(Error::Stale)?;
        let pinned = self.paired.ok_or(Error::Stale)?;
        let lookup = journal::lookup_pinned(&self.storage.run, binding, card, Some(pinned))?;
        if !matches!(lookup, Lookup::Existing(value) if value == pair) {
            return Err(Error::Stale);
        }
        Ok(home)
    }

    fn check_pair(&self, ticket: Ticket) -> Result<Home> {
        if self.card != Some(ticket.card()) {
            return Err(Error::Stale);
        }
        self.confirmed(ticket.binding())
    }

    fn record_claim(&mut self, ticket: Ticket) -> Result<()> {
        if matches!(ticket.effect(), Effect::ClaimPair(_)) {
            self.paired = Some(journal::identity(&self.storage.run, ticket.card())?);
            self.check_pair(ticket)?;
        } else {
            self.claimed = Some(journal::verified_claim(&self.storage.run, ticket)?);
        }
        Ok(())
    }

    pub fn apply(
        &mut self,
        binding: Binding,
        serial: u64,
        clocks: Clocks,
        request: Request<'_>,
    ) -> Result<Option<Ready<'_>>> {
        let ticket = match request {
            Request::Claim(t) | Request::Build(t) | Request::ReadSettings { ticket: t, .. } => t,
        };
        if (binding, serial) != (ticket.binding(), ticket.serial()) {
            return Err(Error::Stale);
        }
        match (ticket.effect(), request) {
            (
                Effect::ClaimLookup | Effect::ClaimPair(_) | Effect::ClaimAttach,
                Request::Claim(_),
            ) => {
                self.consume(ticket, clocks)?;
                self.claimed = None;
                let mut result = match ticket.effect() {
                    Effect::ClaimPair(pair) if self.resolved.map(|x| x.1) != Some(pair) => {
                        Outcome::Rejected
                    }
                    Effect::ClaimAttach if self.check_pair(ticket).is_err() => Outcome::Rejected,
                    _ => journal::claim(&self.storage.run, ticket)?,
                };
                if result == Outcome::Confirmed && self.record_claim(ticket).is_err() {
                    result = Outcome::Unknown;
                }
                if result == Outcome::Unknown {
                    self.uncertain = Some(ticket);
                }
                Ok(Some(Ready {
                    ticket,
                    result: Completion::Claimed(result),
                }))
            }
            (Effect::ReadSettings { roaming }, Request::ReadSettings { device, home, .. }) => {
                self.consume(ticket, clocks)?;
                if self.check_pair(ticket)? != home {
                    return Err(Error::Stale);
                }
                let mut read = Read::new_attach(
                    operation(ticket),
                    ticket.issued_ns(),
                    DevicePolicy {
                        device,
                        home: home.as_str(),
                        roaming,
                    },
                )?;
                if let Some(done) = read.expire(clocks.boottime_ns) {
                    return Ok(Some(Ready {
                        ticket,
                        result: Completion::Settings(done),
                    }));
                }
                self.settings = Some((ticket, read));
                Ok(None)
            }
            (Effect::Build, Request::Build(_)) => {
                self.consume(ticket, clocks)?;
                self.check_pair(ticket)?;
                let snapshot = self.snapshot(binding, clocks)?;
                if !snapshot.data_enabled || snapshot.attach_exists {
                    return Err(Error::Rejected);
                }
                Ok(Some(Ready {
                    ticket,
                    result: Completion::Build(snapshot.inputs),
                }))
            }
            _ => Err(Error::InvalidArgs),
        }
    }

    fn settings_step(
        &mut self,
        f: impl FnOnce(&mut Read) -> Option<Decision>,
    ) -> Option<Ready<'static>> {
        let (ticket, read) = self.settings.as_mut()?;
        let done = f(read)?;
        let ticket = *ticket;
        // Only the kind of the failure. No path, device or network name.
        #[cfg(not(test))]
        if let Err(error) = &done.result {
            eprintln!("a22x-modemd: SIM2 profile settings refused ({error:?})");
        }
        self.settings = None;
        Some(Ready {
            ticket,
            result: Completion::Settings(done),
        })
    }

    /// A successful call queues at most one read and never blocks on a reply.
    pub fn step(&mut self, conn: &Connection, now: Clocks) -> Option<Ready<'static>> {
        self.settings_step(|r| r.step(conn, now.boottime_ns))
    }

    /// Forward only messages from the connection passed to step. Call step
    /// again after dispatch to issue the next read, if any.
    pub fn dispatch(&mut self, now_ns: u64, message: &Message) -> Option<Ready<'static>> {
        self.settings_step(|r| r.dispatch(now_ns, message))
    }

    /// Also verify the actual connection supplying this callback. The owner
    /// must keep the original connection alive and in place until completion.
    pub fn dispatch_on(
        &mut self,
        bus: &Connection,
        now_ns: u64,
        message: &Message,
    ) -> Option<Ready<'static>> {
        self.settings_step(|r| r.dispatch_on(bus, now_ns, message))
    }

    /// On start and after an accepted reply, schedule the next admitted
    /// read immediately instead of waiting for its failure deadline.
    pub fn needs_step(&self) -> bool {
        self.settings
            .as_ref()
            .is_some_and(|(_, read)| read.needs_step())
    }

    pub fn poll(&mut self, now: Clocks) -> Option<Ready<'static>> {
        self.settings_step(|r| r.expire(now.boottime_ns))
    }

    /// NM deadlines only. The profile service schedules home reads and polls.
    pub fn deadline_ns(&self) -> Option<u64> {
        self.settings
            .as_ref()
            .and_then(|(_, read)| read.deadline_ns())
    }

    pub fn inspect(
        &mut self,
        ticket: Ticket,
        now: Clocks,
        source: &mut impl Source,
    ) -> Result<Ready<'static>> {
        if ticket.effect() != Effect::Inspect {
            return Err(Error::InvalidArgs);
        }
        self.refusal = Some("files");
        self.consume(ticket, now)?;
        let snap = self.snapshot(ticket.binding(), now)?;
        snap.inputs.networks()?;
        let lookup = snap.lookup;
        // The kernel gives no record while the modem is writing. That passes
        // by itself and says nothing against the record.
        let inspected = home::inspect_named(source, Slot::Two).map_err(|(error, name)| {
            self.refusal = Some(name);
            match error {
                home::Error::Stale => Error::Stale,
                home::Error::Unavailable => Error::Rejected,
                _ => Error::Protocol,
            }
        })?;
        self.refusal = Some("card");
        let cut = inspected.cut();
        if !source.current(&cut)
            || cut.run != ticket.card().run_ns
            || cut.cards[1].epoch != ticket.card().epoch
            || cut.cards[1].card_event != ticket.card().card_event
        {
            return Err(Error::Stale);
        }
        let lookup = match lookup {
            Lookup::Absent => lookup,
            Lookup::Existing(pair) if pair.matches(cut) => lookup,
            // The answer behind an own pair leaves the kernel's short ring as
            // well. Without this the card waited for the next start.
            _ if self.claimed.is_none()
                && cut.can_start()
                && (self.paired.is_none() || matches!(lookup, Lookup::Existing(_))) =>
            {
                journal::forget(&self.storage.run, ticket.card())?;
                self.paired = None;
                self.resolved = None;
                Lookup::Absent
            }
            _ => lookup,
        };
        self.inspection = Some(inspected);
        Ok(Ready {
            ticket,
            result: Completion::Inspected { cut, lookup },
        })
    }

    pub fn restore(
        &mut self,
        ticket: Ticket,
        now: Clocks,
        source: &mut impl Source,
    ) -> Result<Ready<'_>> {
        let Effect::Restore(pair) = ticket.effect() else {
            return Err(Error::InvalidArgs);
        };
        self.consume(ticket, now)?;
        let inspection = self.inspection.take().ok_or(Error::Stale)?;
        let cut = inspection.cut();
        let dir = &self.storage.run;
        let paired = journal::identity(dir, ticket.card())?;
        if !matches!(journal::lookup(dir,ticket.binding(),ticket.card())?, Lookup::Existing(value) if value == pair)
        {
            return Err(Error::Stale);
        }
        let (inputs, _) = self.storage.snapshot()?;
        let known = inputs.networks()?;
        let home = inspection
            .restore(source, pair, |name| {
                self.card_home.allows(name) && known.known(name)
            })
            .map_err(|_| Error::Stale)?;
        self.resolved = Some((home, pair));
        self.paired = Some(paired);
        Ok(Ready {
            ticket,
            result: Completion::Resolved { cut, home, inputs },
        })
    }

    fn spend_claim(&mut self, ticket: Ticket, expected: Effect) -> Result<()> {
        let witness = self.claimed.take().ok_or(Error::Stale)?;
        let claim = witness.ticket;
        if claim.binding() != ticket.binding()
            || claim.card() != ticket.card()
            || claim.effect() != expected
        {
            return Err(Error::Stale);
        }
        if journal::verified_claim(&self.storage.run, claim)? != witness {
            return Err(Error::Stale);
        }
        Ok(())
    }

    /// Invoke only after the external MM admission and durable reservation.
    /// A callback receives exactly one checked home packet. No access to a
    /// modem or other transport is provided by this crate.
    pub fn begin(
        &mut self,
        ticket: Ticket,
        now: Clocks,
        source: &mut impl Source,
        service: &mut Service,
        evidence: Observation,
        submit: impl FnOnce(&[u8; PACKET_BYTES]) -> Delivery,
    ) -> Result<Ready<'static>> {
        self.begin_with(
            ticket,
            now,
            source,
            (service, evidence),
            || Ok(submit),
            |submit, packet| submit(packet),
        )
    }

    /// Last refusal reason, without any information about the card.
    pub fn refusal(&self) -> Option<&'static str> {
        self.refusal
    }

    /// Reserve once and authorize before asking the owner for a handle.
    /// The HOME reader checks the live observation again after acquisition.
    /// On loss the handle is dropped without calling the owner's sender.
    pub fn begin_with<P>(
        &mut self,
        ticket: Ticket,
        now: Clocks,
        source: &mut impl Source,
        (service, evidence): (&mut Service, Observation),
        open: impl FnOnce() -> home::Result<P>,
        submit: impl FnOnce(P, &[u8; PACKET_BYTES]) -> Delivery,
    ) -> Result<Ready<'static>> {
        self.refusal = None;
        if ticket.effect() != Effect::Begin {
            return Err(Error::InvalidArgs);
        }
        self.consume(ticket, now)?;
        let mut refusal: Option<&'static str> = None;
        let attempt = || -> Result<home::Result<Flight>> {
            refusal = Some("claim");
            let held = self.claimed.is_some();
            let claim = self.spend_claim(ticket, Effect::ClaimLookup);
            let previous = self.inspection.take().ok_or(Error::Stale)?;
            // The marker alone is enough to repeat a request which the
            // kernel counters prove was never accepted in this run.
            if held || !previous.cut().untouched() {
                claim?;
            }
            refusal = Some("inspect");
            let fresh = home::inspect(source, Slot::Two).map_err(|_| Error::Stale)?;
            let (before, current) = (previous.cut(), fresh.cut());
            let checked = home::CheckedBegin::second(previous, fresh).map_err(|why| {
                refusal = Some(match why {
                    home::Error::Expired => "counters: clock",
                    _ => counter_change(before, current),
                });
                Error::Stale
            })?;
            if !source.current(&current) {
                refusal = Some("counters: secondary witness");
                return Err(Error::Stale);
            }
            refusal = Some("authorize");
            if !matches!(
                service.authorize(ticket, now, evidence, Recheck::FreshBegin(&checked))?,
                Permit::Begin
            ) {
                return Err(Error::Stale);
            }
            self.uncertain = Some(ticket);
            let sent = checked.begin_with(source, open, submit);
            refusal = match &sent {
                Ok(_) => None,
                Err(home::Error::Invalid) => Some("packet"),
                Err(home::Error::Unavailable) => Some("device"),
                Err(home::Error::Stale) => Some("late counters"),
                Err(home::Error::Expired) => Some("expired"),
                Err(home::Error::Unknown) => Some("unknown"),
            };
            Ok(sent)
        };
        let outcome = match attempt() {
            Ok(Ok(flight)) => {
                self.flight = Some((ticket, flight));
                Outcome::Confirmed
            }
            Ok(Err(home::Error::Unknown)) => Outcome::Unknown,
            Ok(Err(_)) | Err(_) => Outcome::Rejected,
        };
        self.refusal = refusal;
        if outcome != Outcome::Unknown {
            self.uncertain = None;
        }
        Ok(Ready {
            ticket,
            result: Completion::Begun(outcome),
        })
    }

    pub fn poll_home(
        &mut self,
        ticket: Ticket,
        now: Clocks,
        source: &mut impl Source,
    ) -> Result<Ready<'_>> {
        if ticket.effect() != Effect::Poll {
            return Err(Error::InvalidArgs);
        }
        self.refusal = None;
        self.consume(ticket, now)?;
        let (begin, flight) = self.flight.take().ok_or(Error::Stale)?;
        self.uncertain = Some(begin);
        let (inputs, _) = self.storage.snapshot()?;
        let known = inputs.networks()?;
        let result = match flight.poll_diagnosed(source, |name| {
            self.card_home.allows(name) && known.known(name)
        }) {
            Ok(home::Poll::Waiting(next)) => {
                self.flight = Some((begin, next));
                Completion::Waiting
            }
            Ok(home::Poll::Resolved { cut, home }) => {
                let r = cut.receipts[1];
                self.resolved = Some((
                    home,
                    Pair {
                        serial: r.serial,
                        event: r.event,
                        source: cut.source,
                        control: cut.control,
                    },
                ));
                Completion::Resolved { cut, home, inputs }
            }
            Ok(home::Poll::Unsent) => Completion::Unsent,
            Err((_, reason)) => {
                self.refusal = Some(reason);
                return Ok(Ready {
                    ticket,
                    result: Completion::Failed,
                });
            }
        };
        self.uncertain = None;
        Ok(Ready { ticket, result })
    }

    /// Exactly one call is possible and only with the bytes borrowed from a
    /// fresh, authorized service selection. The owner returns the final verdict.
    pub fn submit(
        &mut self,
        ticket: Ticket,
        now: Clocks,
        service: &mut Service,
        evidence: Observation,
        send: impl FnOnce(&[u8; 320]) -> Outcome,
    ) -> Result<Ready<'static>> {
        if !matches!(ticket.effect(), Effect::Submit(_)) {
            return Err(Error::InvalidArgs);
        }
        self.consume(ticket, now)?;
        let attempt = || -> Result<Outcome> {
            self.spend_claim(ticket, Effect::ClaimAttach)?;
            self.check_pair(ticket)?;
            let snapshot = self.snapshot(ticket.binding(), now)?;
            if !snapshot.data_enabled || !snapshot.attach_exists || snapshot.inputs.override_exists
            {
                return Err(Error::Rejected);
            }
            let Permit::Submit(body) =
                service.authorize(ticket, now, evidence, Recheck::Submit(snapshot.inputs))?
            else {
                return Err(Error::Rejected);
            };
            self.uncertain = Some(ticket);
            Ok(send(body))
        };
        let outcome = attempt().unwrap_or(Outcome::Rejected);
        if outcome != Outcome::Unknown {
            self.uncertain = None;
        }
        Ok(Ready {
            ticket,
            result: Completion::Submitted(outcome),
        })
    }
}
