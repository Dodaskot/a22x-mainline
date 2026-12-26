// SPDX-License-Identifier: MIT
use super::*;
use a22x_profile_auto::{Card, Cut};
use a22x_profile_home::{Flight, Inspection};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Effect {
    Inspect,
    Begin,
    Drain,
    SmsDeviceReady,
    CallUnblock,
    RadioReselect,
    RadioBackOn,
}

impl Effect {
    fn lookup(self) -> bool {
        matches!(self, Self::Inspect | Self::Begin | Self::Drain)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Ticket {
    epoch: u32,
    owner: Binding,
    witness: Witness,
    serial: u64,
    effect: Effect,
}

impl Ticket {
    pub fn owner(self) -> Binding {
        self.owner
    }
    pub fn serial(self) -> u64 {
        self.serial
    }
    pub fn effect(self) -> Effect {
        self.effect
    }
    pub fn epoch(self) -> u32 {
        self.epoch
    }
    pub fn witness(self) -> Witness {
        self.witness
    }
}

/// A snapshot of the external profile owner. Supply a fresh value at
/// scheduling and again immediately before dispatch.
#[derive(Clone, Copy)]
pub struct Profile {
    pub owner: Binding,
    pub card: CardKey,
    pub home: Option<Home>,
    pub work: Work,
}

impl Profile {
    pub fn held(owner: Binding, profile: &a22x_profile_auto::State) -> Option<Self> {
        (owner.slot == Slot::Two
            && profile.work() == Work::Held
            && profile.home().is_none()
            && profile.pending().is_none()
            && profile.unresolved().is_none())
        .then_some(Self {
            owner,
            card: profile.card()?,
            home: profile.home(),
            work: profile.work(),
        })
    }

    fn accepts(self, v: View) -> bool {
        v.owner == self.owner
            && self.work == Work::Held
            && self.home.is_none()
            && matches!(v.witness,Witness::Secondary(g) if g.card == self.card)
    }
}

/// Fresh, independently admitted evidence from the owner. Never synthesize
/// an affirmative gate from a ticket.
#[derive(Clone, Copy)]
pub struct Guard {
    pub owner: Binding,
    pub witness: Witness,
    pub run_ns: u64,
    pub radio_off: bool,
    pub ussd_waiting: bool,
    pub profile: Option<Profile>,
}

/// The SIM1 status counter and the dual-channel card counters advance
/// independently. The owner brackets this dual sample with fresh status
/// and binding checks, and rechecks both sources in Source::current.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PrimaryPair {
    run_ns: u64,
    event: u32,
    cards: [Card; 2],
}

impl PrimaryPair {
    pub fn from_dual(status_event: u32, run_ns: u64, mono_ns: u64, raw: &[u8]) -> Result<Self> {
        if matches!(status_event, 0 | u32::MAX)
            || matches!(run_ns, 0 | u64::MAX)
            || !(run_ns..u64::MAX).contains(&mono_ns)
        {
            return Err(Error::Stale);
        }
        Ok(Self {
            run_ns,
            event: status_event,
            cards: a22x_profile_home::ready_pair(raw, run_ns, mono_ns).map_err(lookup_error)?,
        })
    }

    pub fn cards(&self) -> [Card; 2] {
        self.cards
    }

    pub fn matches(&self, event: u32, cut: &Cut) -> bool {
        self.event == event && self.run_ns == cut.run && self.cards == cut.cards
    }
}

#[derive(Default)]
pub(super) enum Lookup {
    #[default]
    Idle,
    Inspected(Inspection, Option<PrimaryPair>),
    Reading {
        flight: Flight,
        proof: Option<PrimaryPair>,
        begin: Ticket,
        expires: u64,
        due: u64,
    },
    Done,
}

#[derive(Default)]
pub(super) struct Service {
    sample: Option<Sample>,
    last: Option<(CardKey, u64)>,
    registered: bool,
    monotonic_ns: u64,
    next: bool,
}

#[derive(Default)]
pub(super) enum Restart {
    #[default]
    None,
    Needed,
    At(u64),
}

impl State {
    pub fn uncertain(&self, slot: Slot) -> Option<Ticket> {
        self.lanes[slot as usize].uncertain
    }

    pub fn pending(&self, slot: Slot) -> Option<Ticket> {
        self.lanes[slot as usize].pending
    }

    pub(super) fn retire(&mut self, slot: Slot) {
        let lane = &mut self.lanes[slot as usize];
        if let Some(t) = lane.dispatched.take() {
            lane.uncertain = Some(t);
        }
        if let Lookup::Reading { begin, .. } = lane.lookup {
            lane.uncertain = Some(begin);
        }
        lane.lookup = Lookup::Idle;
        lane.pending = None;
        lane.export.retire();
        match slot {
            Slot::One => self.restart = Restart::None,
            Slot::Two => {
                self.service.registered = false;
                self.service.next = false;
            }
        }
    }

    fn lost_registration(&mut self) {
        self.service.registered = false;
        self.service.next = false;
        if self.pending(Slot::Two).is_some_and(|t| !t.effect.lookup()) {
            self.lanes[1].pending = None;
        }
    }

    /// Withdraw only a finished SIM1 inspection whose peer is no longer
    /// current. No Begin may be pending, dispatched or in doubt. Keep the
    /// attempted witness so the owner alone decides whether to rearm it.
    pub fn discard_primary_inspection(&mut self, owner: Binding) -> bool {
        if owner.slot != Slot::One
            || !self.idle(Slot::One)
            || !self.current(owner).is_ok_and(|v| !v.identity.received)
        {
            return false;
        }
        let lane = &mut self.lanes[Slot::One as usize];
        if !matches!(lane.lookup, Lookup::Inspected(..)) {
            return false;
        }
        lane.lookup = Lookup::Done;
        true
    }

    /// Look at the same card again. Only for a caller that knows that its
    /// lookup never handed a request to the modem. An open ticket, a running
    /// read, an unknown result or a received identity stays as it is.
    pub fn rearm_lookup(&mut self, owner: Binding) -> Result<bool> {
        let v = self.current(owner)?;
        let lane = &mut self.lanes[owner.slot as usize];
        if v.identity.received
            || lane.uncertain.is_some()
            || lane.pending.is_some()
            || matches!(lane.lookup, Lookup::Reading { .. } | Lookup::Inspected(..))
        {
            return Ok(false);
        }
        lane.lookup = Lookup::Idle;
        lane.attempted = None;
        Ok(true)
    }

    /// The owner gives up a lookup whose request was written. It only reads
    /// the card, so a lost answer leaves nothing to reconcile. True if the
    /// slot holds no other doubt. A new one starts through `rearm_lookup`.
    pub fn abandon_reading(&mut self, slot: Slot) -> bool {
        let lane = &mut self.lanes[slot as usize];
        if matches!(lane.lookup, Lookup::Reading { .. }) {
            lane.lookup = Lookup::Done;
        }
        if lane.pending.is_some_and(|t| t.effect.lookup()) {
            lane.pending = None;
        }
        if lane
            .uncertain
            .is_some_and(|t| t.effect == Effect::Begin || t.effect == Effect::Drain)
        {
            lane.uncertain = None;
        }
        lane.uncertain.is_none()
    }

    fn abandon_lookup(&mut self, slot: Slot) {
        if self.pending(slot).is_some_and(|t| t.effect.lookup())
            || matches!(
                self.lanes[slot as usize].lookup,
                Lookup::Reading { .. } | Lookup::Inspected(..)
            )
        {
            self.expire(slot);
        }
    }

    pub(super) fn refresh_gates(&mut self, v: View) {
        if v.radio.packet != 2 {
            self.abandon_lookup(v.owner.slot);
            if v.owner.slot == Slot::Two && !v.radio.circuit {
                self.lost_registration();
            }
        }
    }

    /// Retire the durable claim after independent reconciliation. This
    /// never executes, resumes or requeues an earlier operation.
    pub fn reconcile(&mut self, ticket: Ticket, outcome: Outcome) -> Result<()> {
        let lane = &mut self.lanes[ticket.owner.slot as usize];
        if lane.uncertain != Some(ticket) {
            return Err(Error::Stale);
        }
        if outcome == Outcome::Unknown {
            return Err(Error::InProgress);
        }
        lane.uncertain = None;
        Ok(())
    }

    fn idle(&self, slot: Slot) -> bool {
        let lane = &self.lanes[slot as usize];
        lane.uncertain.is_none() && lane.pending.is_none() && lane.dispatched.is_none()
    }

    fn issue(&mut self, v: View, effect: Effect) -> Result<Option<Ticket>> {
        let slot = v.owner.slot;
        if !self.idle(slot) {
            return Err(Error::InProgress);
        }
        self.serial = self.serial.checked_add(1).ok_or(Error::TooMany)?;
        let ticket = Ticket {
            epoch: self.incarnation.ok_or(Error::Stale)?.0,
            owner: v.owner,
            witness: v.witness,
            serial: self.serial,
            effect,
        };
        self.lanes[slot as usize].pending = Some(ticket);
        Ok(Some(ticket))
    }

    /// Insertion restarts require two separate positive admissions. An
    /// earlier failure or a withdrawn owner can never schedule radio-on.
    pub fn reselect(
        &mut self,
        owner: Binding,
        radio_off: bool,
        now_ns: u64,
    ) -> Result<Option<Ticket>> {
        let v = self.current(owner)?;
        if owner.slot != Slot::One {
            return Err(Error::InvalidArgs);
        }
        self.clock(now_ns)?;
        if radio_off {
            if self
                .pending(Slot::One)
                .is_some_and(|t| matches!(t.effect, Effect::RadioReselect | Effect::RadioBackOn))
            {
                self.lanes[0].pending = None;
            }
            self.restart = Restart::None;
            return Ok(None);
        }
        if !self.idle(owner.slot) {
            return Ok(None);
        }
        let effect = match self.restart {
            Restart::Needed => Effect::RadioReselect,
            Restart::At(due) if now_ns >= due => Effect::RadioBackOn,
            _ => return Ok(None),
        };
        self.restart = Restart::None;
        self.issue(v, effect)
    }

    /// Receive the same checked v2 record as sim-observation. Service
    /// startup is edge-triggered. Merely crossing 30s never causes a send.
    pub fn sim2_service_ready(
        &mut self,
        owner: Binding,
        sample: Sample,
        now: Clocks,
    ) -> Result<Option<Ticket>> {
        let v = self.current(owner)?;
        let Witness::Secondary(g) = v.witness else {
            return Err(Error::InvalidArgs);
        };
        if g.card != sample.key()
            || sample.status() != v.status
            || self.service.sample.is_some_and(|s| !sample.follows(s))
            || now.monotonic_ns < self.service.monotonic_ns
            || now.monotonic_ns < v.run_ns
            || now.monotonic_ns > now.boottime_ns
        {
            return Err(Error::Stale);
        }
        let cs = sample
            .cs()
            .is_some_and(|d| d.registered() && d.event > g.card.card_event);
        let ps = sample
            .ps()
            .is_some_and(|d| d.registered() && d.event > g.card.card_event);
        if cs != v.radio.circuit || ps != (v.radio.packet == 2) {
            return Err(Error::Stale);
        }
        self.clock(now.boottime_ns)?;
        let registered = v.unlocked() && (cs || ps);
        let was = self.service.registered;
        self.service.sample = Some(sample);
        self.service.monotonic_ns = now.monotonic_ns;
        if !registered {
            self.lost_registration();
            return Ok(None);
        }
        self.service.registered = true;
        if !self.idle(owner.slot) || matches!(self.lanes[1].lookup, Lookup::Reading { .. }) {
            return Ok(None);
        }
        if std::mem::take(&mut self.service.next) {
            return self.issue(v, Effect::CallUnblock);
        }
        if self.service.last.is_some_and(|(key, then)| {
            key == g.card && (was || now.monotonic_ns - then < 30_000_000_000)
        }) {
            return Ok(None);
        }
        self.service.last = Some((g.card, now.monotonic_ns));
        self.issue(v, Effect::SmsDeviceReady)
    }

    fn preflight(&self, ticket: Ticket, guard: Guard) -> Result<View> {
        let v = self.current(ticket.owner)?;
        if self.pending(v.owner.slot) != Some(ticket)
            || guard.owner != v.owner
            || guard.witness != v.witness
            || guard.run_ns != v.run_ns
            || !self.present
        {
            return Err(Error::Stale);
        }
        if guard.radio_off {
            return Err(Error::WrongState);
        }
        match ticket.effect {
            Effect::Inspect | Effect::Begin | Effect::Drain => {
                if !v.unlocked()
                    || !v.sim_exposed
                    || v.radio.packet != 2
                    || v.owner.slot == Slot::One
                        && guard.ussd_waiting
                        && ticket.effect != Effect::Drain
                    || v.owner.slot == Slot::Two && !guard.profile.is_some_and(|p| p.accepts(v))
                {
                    return Err(Error::WrongState);
                }
            }
            Effect::SmsDeviceReady | Effect::CallUnblock => {
                if !v.unlocked()
                    || !self.service.registered
                    || !(v.radio.circuit || v.radio.packet == 2)
                {
                    return Err(Error::WrongState);
                }
            }
            Effect::RadioReselect | Effect::RadioBackOn => {}
        }
        Ok(v)
    }

    /// Spend the exact pending action immediately before the single
    /// external submission. Home effects use execute_home instead.
    pub fn authorize(&mut self, ticket: Ticket, guard: Guard) -> Result<Effect> {
        if ticket.effect.lookup() {
            return Err(Error::InvalidArgs);
        }
        let result = self.preflight(ticket, guard);
        let lane = &mut self.lanes[ticket.owner.slot as usize];
        if lane.pending == Some(ticket) {
            lane.pending = None;
        }
        result?;
        lane.dispatched = Some(ticket);
        Ok(ticket.effect)
    }

    pub fn complete(&mut self, ticket: Ticket, outcome: Outcome, now_ns: u64) -> Result<()> {
        let v = self.current(ticket.owner)?;
        let i = v.owner.slot as usize;
        if self.lanes[i].dispatched != Some(ticket) {
            return Err(Error::Stale);
        }
        self.lanes[i].dispatched = None;
        if let Err(e) = self.clock(now_ns) {
            self.lanes[i].uncertain = Some(ticket);
            return Err(e);
        }
        match outcome {
            Outcome::Unknown => self.lanes[i].uncertain = Some(ticket),
            Outcome::Rejected => {}
            Outcome::Confirmed => match ticket.effect {
                Effect::SmsDeviceReady => self.service.next = self.service.registered,
                Effect::RadioReselect => {
                    self.restart =
                        Restart::At(now_ns.checked_add(3_000_000_000).ok_or(Error::TooMany)?);
                }
                _ => {}
            },
        }
        Ok(())
    }

    /// Earliest CLOCK_BOOTTIME deadline. The caller cancels its own
    /// callbacks on retirement and keeps signal TTL in sim-observation.
    pub fn deadline_ns(&self) -> Option<u64> {
        self.lanes
            .iter()
            .filter_map(|l| match l.lookup {
                Lookup::Reading { expires, due, .. } => Some(if l.pending.is_some() {
                    expires
                } else {
                    due.min(expires)
                }),
                _ => None,
            })
            .chain(match self.restart {
                Restart::At(at) => Some(at),
                _ => None,
            })
            .min()
    }
}

const TIMEOUT_NS: u64 = 4_500_000_000;
const POLL_NS: u64 = 100_000_000;

fn same_card(v: View, cut: &Cut, proof: Option<PrimaryPair>) -> bool {
    let c = cut.cards[v.owner.slot as usize];
    cut.run == v.run_ns
        && c.status == 2
        && match (v.witness, proof) {
            (Witness::Primary(event), Some(pair)) => {
                v.owner.slot == Slot::One && pair.matches(event, cut)
            }
            (Witness::Primary(event), None) => c.card_event == u64::from(event),
            (Witness::Secondary(g), None) => {
                g.card.epoch == c.epoch && g.card.card_event == c.card_event
            }
            (Witness::Secondary(_), Some(_)) => false,
        }
}

fn lookup_error(err: a22x_profile_home::Error) -> Error {
    use a22x_profile_home::Error as Failure;
    match err {
        Failure::Invalid => Error::Protocol,
        Failure::Unavailable => Error::Rejected,
        Failure::Stale => Error::Stale,
        Failure::Expired => Error::Timeout,
        Failure::Unknown => Error::InProgress,
    }
}

impl State {
    pub fn sim_identity(
        &mut self,
        owner: Binding,
        ussd_waiting: bool,
        now_ns: u64,
    ) -> Result<Option<Ticket>> {
        if owner.slot != Slot::One {
            return Err(Error::InvalidArgs);
        }
        let v = self.current(owner)?;
        if !matches!(self.restart, Restart::None) {
            return Ok(None);
        }
        self.schedule(v, ussd_waiting, now_ns)
    }

    /// The home network of the primary card, as an earlier MM owner of the
    /// same modem run read it for the same card event. The kernel answers
    /// one lookup per card and modem run, so after a restart of MM alone
    /// this is the only way back to it. Nothing is sent. False if the line
    /// already knows its home, belongs to another run or card, or has a
    /// lookup of its own open.
    pub fn restore_home(
        &mut self,
        owner: Binding,
        run_ns: u64,
        witness: Witness,
        home: Home,
    ) -> Result<bool> {
        if owner.slot != Slot::One {
            return Err(Error::InvalidArgs);
        }
        let v = self.current(owner)?;
        let slot = Slot::One as usize;
        if v.identity.received
            || v.run_ns != run_ns
            || v.witness != witness
            || !v.unlocked()
            // Only an open lookup of this card stands in the way; an export
            // of its SIM object or another action does not.
            || [self.lanes[slot].uncertain, self.lanes[slot].pending, self.lanes[slot].dispatched]
                .iter()
                .flatten()
                .any(|t| t.effect.lookup())
            || !matches!(self.lanes[slot].lookup, Lookup::Idle | Lookup::Done)
        {
            return Ok(false);
        }
        let lane = &mut self.lanes[slot];
        lane.view = Some(View {
            identity: Identity {
                received: true,
                home: Some(home),
            },
            ..v
        });
        lane.lookup = Lookup::Done;
        lane.attempted = Some(witness);
        Ok(true)
    }

    pub fn sim2_home_fallback(
        &mut self,
        owner: Binding,
        profile: Profile,
        now_ns: u64,
    ) -> Result<Option<Ticket>> {
        let v = self.current(owner)?;
        if owner != profile.owner
            || !matches!(v.witness,Witness::Secondary(g) if g.card == profile.card)
        {
            return Err(Error::Stale);
        }
        if !profile.accepts(v) {
            self.abandon_lookup(Slot::Two);
            return Ok(None);
        }
        self.schedule(v, false, now_ns)
    }

    fn expire(&mut self, slot: Slot) {
        let lane = &mut self.lanes[slot as usize];
        if let Lookup::Reading { begin, .. } = lane.lookup {
            lane.uncertain = Some(begin);
        }
        lane.lookup = Lookup::Done;
        lane.pending = None;
    }

    /// The caller can expire work without reading another file. A lost
    /// answer holds the original Begin claim, even after card replacement.
    pub fn tick(&mut self, now_ns: u64) -> Result<()> {
        self.clock(now_ns)?;
        for slot in Slot::ALL {
            if matches!(self.lanes[slot as usize].lookup, Lookup::Reading{expires,..} if now_ns >= expires)
            {
                self.expire(slot)
            }
        }
        Ok(())
    }

    fn schedule(&mut self, v: View, ussd_waiting: bool, now_ns: u64) -> Result<Option<Ticket>> {
        self.tick(now_ns)?;
        let slot = v.owner.slot;
        let lane = &self.lanes[slot as usize];
        if !v.unlocked()
            || !v.sim_exposed
            || v.identity.received
            || v.radio.packet != 2
            || !self.idle(slot)
        {
            return Ok(None);
        }
        // One owner of the common SEC window. Never begin a second
        // request while an earlier outcome or a sibling lookup is open.
        if self.lanes.iter().enumerate().any(|(i, l)| {
            i != slot as usize
                && (l.uncertain.is_some_and(|t| t.effect.lookup())
                    || l.pending.is_some_and(|t| t.effect.lookup())
                    || matches!(l.lookup, Lookup::Reading { .. } | Lookup::Inspected(..)))
        }) {
            return Ok(None);
        }
        let effect = match lane.lookup {
            Lookup::Reading { due, .. } if now_ns >= due => Effect::Drain,
            Lookup::Idle
                if !ussd_waiting && !lane.attempted.is_some_and(|w| w.same_card(v.witness)) =>
            {
                Effect::Inspect
            }
            Lookup::Inspected(..) if !ussd_waiting => Effect::Begin,
            _ => return Ok(None),
        };
        self.issue(v, effect)
    }

    /// Execute a single profile-home step on the caller's checked port.
    /// The caller persists a no-replay claim before Begin and verifies its
    /// current authorization in Source::current, including before submit.
    /// No other step invokes submit. No subscriber data crosses this API.
    pub fn execute_home(
        &mut self,
        ticket: Ticket,
        guard: Guard,
        src: &mut impl Source,
        submit: impl FnOnce(&[u8; a22x_profile_home::PACKET_BYTES]) -> Delivery,
        known: impl Fn(&str) -> bool,
        allowed: impl FnOnce(Home) -> bool,
    ) -> Result<Update> {
        self.home_step(None, ticket, guard, src, submit, known, allowed)
    }

    /// SIM1 only. Use the same independent witnesses throughout the lookup.
    /// The caller retains all live checks and the no-replay claim of execute_home.
    #[allow(clippy::too_many_arguments)]
    pub fn execute_paired_home(
        &mut self,
        proof: PrimaryPair,
        ticket: Ticket,
        guard: Guard,
        src: &mut impl Source,
        submit: impl FnOnce(&[u8; a22x_profile_home::PACKET_BYTES]) -> Delivery,
        known: impl Fn(&str) -> bool,
        allowed: impl FnOnce(Home) -> bool,
    ) -> Result<Update> {
        self.home_step(Some(proof), ticket, guard, src, submit, known, allowed)
    }

    #[allow(clippy::too_many_arguments)]
    fn home_step(
        &mut self,
        proof: Option<PrimaryPair>,
        ticket: Ticket,
        guard: Guard,
        src: &mut impl Source,
        submit: impl FnOnce(&[u8; a22x_profile_home::PACKET_BYTES]) -> Delivery,
        known: impl Fn(&str) -> bool,
        allowed: impl FnOnce(Home) -> bool,
    ) -> Result<Update> {
        use a22x_profile_home::{inspect, Poll};
        let slot = ticket.owner.slot;
        if !ticket.effect.lookup() || self.pending(slot) != Some(ticket) {
            return Err(Error::Stale);
        }
        let result = self.preflight(ticket, guard).and_then(|v| {
            if proof.is_some_and(|p| {
                slot != Slot::One || v.witness != Witness::Primary(p.event) || v.run_ns != p.run_ns
            }) {
                return Err(Error::Stale);
            }
            Ok(v)
        });
        let now = src.clocks().boottime_ns;
        if let Err(error) = self.clock(now) {
            self.expire(slot);
            return Err(error);
        }
        if result.is_err() {
            self.expire(slot);
        }
        let v = result?;
        let i = slot as usize;
        let lane = &mut self.lanes[i];
        lane.pending = None;
        let mut new = v;
        let lookup = std::mem::replace(&mut lane.lookup, Lookup::Done);
        match (ticket.effect, lookup) {
            (Effect::Inspect, Lookup::Idle) => {
                let inspection = inspect(src, slot).map_err(lookup_error)?;
                if !same_card(v, &inspection.cut(), proof) || !src.current(&inspection.cut()) {
                    return Err(Error::Stale);
                }
                lane.lookup = Lookup::Inspected(inspection, proof);
            }
            (Effect::Begin, Lookup::Inspected(inspection, original)) => {
                if original != proof || !same_card(v, &inspection.cut(), proof) {
                    return Err(Error::Stale);
                }
                let expires = now.checked_add(TIMEOUT_NS).ok_or(Error::TooMany)?;
                lane.attempted = Some(v.witness);
                let mut entered = false;
                let flight = inspection
                    .begin(src, |packet| {
                        entered = true;
                        submit(packet)
                    })
                    .map_err(|e| {
                        if entered && e == a22x_profile_home::Error::Unknown {
                            lane.uncertain = Some(ticket);
                        }
                        lookup_error(e)
                    })?;
                lane.lookup = Lookup::Reading {
                    flight,
                    proof,
                    begin: ticket,
                    expires,
                    due: now + POLL_NS,
                };
            }
            (
                Effect::Drain,
                Lookup::Reading {
                    flight,
                    proof: original,
                    begin,
                    expires,
                    ..
                },
            ) => {
                lane.uncertain = Some(begin);
                if original != proof {
                    return Err(Error::Stale);
                }
                if now >= expires {
                    return Err(Error::Timeout);
                }
                let response = flight.poll(src, known).map_err(lookup_error)?;
                match response {
                    Poll::Waiting(flight) => {
                        lane.lookup = Lookup::Reading {
                            flight,
                            proof,
                            begin,
                            expires,
                            due: now.saturating_add(POLL_NS),
                        };
                    }
                    // As at the deadline, only without waiting for it.
                    Poll::Unsent => return Err(Error::Timeout),
                    Poll::Resolved { cut, home } => {
                        if !same_card(v, &cut, proof) || !src.current(&cut) {
                            return Err(Error::Stale);
                        }
                        if slot == Slot::One || allowed(home) {
                            new.identity = Identity {
                                received: true,
                                home: Some(home),
                            };
                        }
                    }
                }
                lane.uncertain = None;
            }
            _ => return Err(Error::Stale),
        }
        lane.view = Some(new);
        let mut out = Update::between(Some(v), Some(new));
        if slot == Slot::Two {
            out.publish_home = new.identity.home.map(|home| (v.owner, home));
        }
        Ok(out)
    }
}
