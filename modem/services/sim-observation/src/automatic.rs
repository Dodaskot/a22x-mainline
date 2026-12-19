// SPDX-License-Identifier: MIT
//! A single passive view of a selected second card. The settings owner can
//! supply the observations it already made. No exchange or timer is created.
use super::{ReceiverPort, ReceiverTurn, Sidecar};
use crate::{
    crosscheck, drift_mark, Binding, CardKey, Context, DomainReply, Error, Health, Interface,
    Layer, Layers, Mode, Objects, Publisher, Signal, Slot, Slot2Domains, Snapshot, Source, Status,
    MAX_CLOCK_DRIFT_NS,
};
use std::num::NonZeroU32;

// Local observations require an independent status crosscheck. Do not
// inherit the settings surface's methods, service layers or authority.
struct Passive<'a, P>(&'a mut P, Option<bool>);
impl<P: Publisher> Publisher for Passive<'_, P> {
    fn layers(&self) -> Layers {
        Layers {
            plane: self.1.is_some(),
            services: false,
        }
    }
    fn overlay(&mut self, _: Layer, objects: &mut Objects, _: bool) -> Result<(), Error> {
        objects.set_facility(self.1.ok_or(Error::Protocol)?);
        Ok(())
    }
    fn register(
        &mut self,
        bus: u64,
        i: &Interface,
        _: &str,
        _: Layers,
    ) -> Result<NonZeroU32, Error> {
        self.0.register(bus, i, &i.xml(false), Layers::default())
    }
    fn unregister(&mut self, bus: u64, id: NonZeroU32) {
        self.0.unregister(bus, id)
    }
    fn emit(&mut self, bus: u64, signal: Signal<'_>) -> Result<(), Error> {
        self.0.emit(bus, signal)
    }
}

/// Expectations on the existing stream of replies, never requests for work.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InitialState {
    Inactive,
    AwaitingPacket,
    AwaitingCircuit,
    AwaitingSetting,
    Available(bool),
    Closed,
}
impl InitialState {
    fn op(self) -> Option<u8> {
        match self {
            Self::AwaitingPacket => Some(3),
            Self::AwaitingCircuit => Some(2),
            Self::AwaitingSetting => Some(1),
            _ => None,
        }
    }
}

/// A property dictionary remains borrowed from the independent incoming
/// observer. Only the exact current event and its owning connection qualify.
pub struct PublishedVoice<'a, V> {
    pub owner: Binding,
    pub bus: u64,
    pub event: Snapshot,
    pub properties: &'a V,
}

pub struct AutomaticView<'a, V> {
    pub objects: Objects,
    pub voice: Option<&'a V>,
}

/// Supplied anew on every receiver pass by the actual MM owner.
#[derive(Clone, Copy)]
pub struct DisplayOwner {
    pub context: Context,
    pub bus: u64,
    pub candidate: Option<CardKey>,
    pub fence: Option<(u64, u64)>,
    pub last: Option<Snapshot>,
}

struct Lease {
    event: Snapshot,
    bus: u64,
    start: Context,
    last: Context,
    observed: Option<u64>,
    // Set only by successful, ordered Slot2Domains::receive calls.
    idle_pair: bool,
}
impl Lease {
    fn current(&self, ctx: Context, bus: u64) -> bool {
        let t = ctx.clocks;
        ctx.radio_on
            && self.start.binding == ctx.binding
            && self.bus == bus
            && t.boottime_ns >= self.last.clocks.boottime_ns
            && t.monotonic_ns >= self.last.clocks.monotonic_ns
            && (drift_mark(t) - drift_mark(self.start.clocks)).abs()
                < i128::from(MAX_CLOCK_DRIFT_NS)
    }
}

/// The observer and its settings/display window are retired together.
/// Neither a diagnostic observation nor a display is a service witness.
pub struct AutomaticCard {
    line: Sidecar,
    domains: Slot2Domains,
    state: InitialState,
    lease: Option<Lease>,
    signal: bool,
    incoming: bool,
    start: u64,
    dormant: Option<(Snapshot, u64)>,
}
impl AutomaticCard {
    /// Flags are supplied by the owning adapter. The clock is sampled just
    /// once, and only if either read-only observation is enabled.
    pub fn new(
        selected: &str,
        signal: Option<&str>,
        incoming: Option<&str>,
        clock: impl FnOnce() -> u64,
    ) -> Self {
        let line = Sidecar::new(Mode::Local, selected);
        let signal = signal == Some("1");
        let incoming = line.state().selection().is_some()
            && incoming.and_then(|s| s.strip_prefix("one:")) == Some(selected);
        let start = if signal || incoming { clock() } else { 0 };
        Self {
            line,
            domains: Slot2Domains::default(),
            state: InitialState::Inactive,
            lease: None,
            signal,
            incoming,
            start,
            dormant: None,
        }
    }

    pub fn line(&self) -> &Sidecar {
        &self.line
    }
    pub fn state(&self) -> InitialState {
        self.state
    }
    pub fn signal_on(&self) -> bool {
        self.signal
    }
    pub fn incoming_enabled(&self) -> bool {
        self.incoming
    }
    pub fn started_boot_ns(&self) -> u64 {
        self.start
    }
    /// Presentation suppression only. No action may be inferred from it.
    pub fn dormant_since(&self) -> Option<(Snapshot, u64)> {
        self.dormant
    }

    fn close(&mut self) {
        self.domains.clear();
        self.lease = None;
        self.dormant = None;
        self.incoming = false;
        self.state = InitialState::Closed;
    }
    fn current(&self, ctx: Context, bus: u64) -> Option<Snapshot> {
        let lease = self.lease.as_ref()?;
        let event = self.line.state().selected()?.sample();
        (lease.current(ctx, bus)
            && self.line.state().bus() == bus
            && self.line.output().bus() == bus
            && self.line.output().published()
            && event.key() == lease.event.key()
            && event.status() == Status::Ready)
            .then_some(event)
    }

    /// Validate the selection before Sidecar publishes even the first view.
    /// An interrupted or superseded selection never reopens.
    pub fn observe(
        &mut self,
        ctx: Context,
        bus: u64,
        health: Health,
        source: &mut impl Source,
        sink: &mut impl ReceiverPort,
    ) {
        if self.state == InitialState::Closed && self.lease.is_none() {
            return;
        }
        if ctx.binding.slot != Slot::Two
            || ctx.binding.generation == 0
            || !ctx.radio_on
            || bus == 0
            || ctx.clocks.boottime_ns < self.start
            || self.lease.as_ref().is_some_and(|s| !s.current(ctx, bus))
        {
            let _ = self.withdraw(sink);
            return;
        }
        let Some((startup, found)) = health.generation(true).and_then(|startup| {
            crosscheck(source, health)
                .ok()
                .flatten()
                .map(|o| (startup, o))
        }) else {
            let _ = self.withdraw(sink);
            return;
        };
        let event = found.sample();
        if self.line.state().selection() != Some(found.key())
            || event.status() != Status::Ready
            || self
                .lease
                .as_ref()
                .is_some_and(|p| self.state.op().is_some() && p.event != event)
        {
            let _ = self.withdraw(sink);
            return;
        }
        let update = self.line.state.local_sample(bus, startup, found);
        let mode = match self.state {
            InitialState::Available(enabled) => Some(enabled),
            _ => None,
        };
        if self.line.state().selected() != Some(found)
            || self.line.apply(update, &mut Passive(sink, mode)).is_err()
            || !self.line.output().published()
        {
            let _ = self.withdraw(sink);
            return;
        }
        self.line.verified_health = Some(health);
        if self.state == InitialState::Inactive && self.domains.begin(event, ctx) {
            self.lease = Some(Lease {
                event,
                bus,
                start: ctx,
                last: ctx,
                observed: None,
                idle_pair: true,
            });
            self.state = InitialState::AwaitingPacket;
            return;
        }
        if let Some(lease) = &mut self.lease {
            lease.last = ctx;
            if lease.event != event {
                lease.event = event;
                self.domains.clear();
                self.dormant = None;
            }
        }
    }

    /// Consume one reply which was already obtained by the settings owner.
    /// A failed witness, wrong order or lost result ends this window. A late
    /// duplicate cannot restart the observer or produce a second refresh.
    /// A confirmed mode revises the registered display exactly once.
    pub fn initial(
        &mut self,
        ctx: Context,
        bus: u64,
        reply: Option<DomainReply>,
        source: &mut impl Source,
        port: &mut impl ReceiverPort,
    ) -> Option<InitialState> {
        let op = self.state.op()?;
        if !self.consume(ctx, bus, op, reply, source) {
            let _ = self.withdraw(port);
        } else if let InitialState::Available(enabled) = self.state {
            if self.refresh(ctx, bus, enabled, port).is_err() {
                let _ = self.withdraw(port);
            }
        }
        Some(self.state)
    }
    fn refresh(
        &mut self,
        ctx: Context,
        bus: u64,
        enabled: bool,
        port: &mut impl ReceiverPort,
    ) -> Result<(), Error> {
        let event = self.current(ctx, bus).ok_or(Error::Stale)?;
        let mut display = self.line.state().display().ok_or(Error::Stale)?;
        let shown = self.line.state().shown().ok_or(Error::Stale)?;
        self.domains.decorate_view(&mut display, event, ctx, shown);
        self.line
            .output
            .revise(display, false, &mut Passive(port, Some(enabled)))
    }
    fn consume(
        &mut self,
        ctx: Context,
        bus: u64,
        op: u8,
        reply: Option<DomainReply>,
        source: &mut impl Source,
    ) -> bool {
        let Some(e) = self.current(ctx, bus) else {
            return false;
        };
        let now = ctx.clocks.boottime_ns;
        let Some(lease) = &mut self.lease else {
            return false;
        };
        let Some(health) = self.line.verified_health else {
            return false;
        };
        if crosscheck(source, health).ok().flatten() != self.line.state().selected() {
            return false;
        }
        let Some(r) = reply else {
            // The same independently confirmed card can keep its plain
            // display after losing a diagnostic reply. No further settings
            // replies are admitted, even on a later observation.
            self.domains.clear();
            self.incoming = false;
            self.state = InitialState::Closed;
            return true;
        };
        if r.op != op
            || e != lease.event
            || !self.domains.current(e, ctx)
            || r.version != 1
            || r.channel != 195
            || r.key != e.key()
            || r.phase != 2
            || r.fenced != 0
            || r.issued < lease.start.clocks.boottime_ns
            || lease.observed.is_some_and(|n| n >= r.issued)
            || r.observed < r.issued
            || r.observed > now
            || now - r.issued >= 4_000_000_000
        {
            return false;
        }
        lease.last = ctx;
        lease.observed = Some(r.observed);
        if op != 1 {
            if !self.domains.receive(e, ctx, r) {
                return false;
            }
            lease.idle_pair &= (r.reg, r.act) == (1, 255);
            self.state = if op == 3 {
                InitialState::AwaitingCircuit
            } else {
                InitialState::AwaitingSetting
            };
            return true;
        }
        if !matches!(r.enabled, 0 | 1) || r.reg != -1 || r.act != -1 {
            return false;
        }
        // Confirmation intentionally forgets a non-registered domain table.
        let idle = lease.idle_pair && e.cs().is_none() && e.ps().is_none();
        self.domains.confirm(e, ctx);
        self.state = InitialState::Available(r.enabled == 1);
        self.dormant = idle.then_some((e, now));
        true
    }

    /// Fresh local settings view, retaining only an already published
    /// incoming-call dictionary. Its owner keeps all handles and authority.
    pub fn decorate<'a, V>(
        &self,
        ctx: Context,
        bus: u64,
        voice: Option<PublishedVoice<'a, V>>,
    ) -> AutomaticView<'a, V> {
        let mut result = AutomaticView {
            objects: Objects::default(),
            voice: None,
        };
        let Some(event) = self.current(ctx, bus) else {
            return result;
        };
        result.objects = self.line.output().objects().clone();
        if self.incoming {
            result.voice = voice
                .filter(|v| v.owner == ctx.binding && v.bus == bus && v.event == event)
                .map(|v| v.properties);
        }
        result
    }

    /// Drive the same signal publisher as the standalone sidecar. A caller
    /// cannot re-enable a spent incoming observer using a later observation.
    pub fn receivers(&mut self, owner: DisplayOwner, port: &mut impl ReceiverPort) {
        let Some(lease) = &self.lease else { return };
        let bound = lease.current(owner.context, owner.bus)
            && owner.candidate == Some(lease.event.key())
            && owner.fence == Some((lease.event.key().run_ns, lease.event.key().epoch));
        let mt = port.incoming();
        if !self.incoming && (mt.listening || mt.published || mt.tracking) {
            let _ = self.withdraw(port);
            return;
        }
        let turn = ReceiverTurn {
            context: owner.context,
            active: bound.then_some(lease.start.binding),
            owner_bus: Some(owner.bus),
            contact: Some(lease.bus),
            candidate: owner.candidate,
            fence: owner.fence,
            ready: Some(lease.event.key()),
            last: owner.last,
            closed: self.state == InitialState::Closed,
            query_pending: self.state.op().is_some(),
            dormant: self.dormant.is_some(),
            signal_on: self.signal,
            started_boot_ns: self.start,
            domains: &self.domains,
        };
        self.line.receivers(&turn, port);
        if mt.listening && !port.incoming().listening {
            self.incoming = false;
        }
        if !bound {
            self.close();
            let _ = self.line.interrupt(&mut Passive(port, None));
        } else if let Some(lease) = &mut self.lease {
            lease.last = owner.context;
        }
    }

    /// Withdraw this display once, including after a lost settings reply.
    pub fn withdraw(&mut self, port: &mut impl ReceiverPort) -> Result<(), Error> {
        if self.line.output().published() {
            self.line.stop_receivers(self.signal, port);
        }
        self.close();
        self.line.interrupt(&mut Passive(port, None))
    }
}
