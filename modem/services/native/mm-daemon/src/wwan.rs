//! R1 only. A single MM writer, the existing NM client and the radio
//! controller's data marker. No radio power, profile or NM write here.
use super::{
    clock, recovery,
    service::{self, nm::WwanEvent, WwanChange},
    stale, Admission, Binding, Connection, Controller, Error, Lines, Result, Slot, Work,
};
use crate::{
    api::Response,
    engine::radio_adapter as radio,
    transport::{HomeClaim, Transport},
};
use a22x_radio_service::{Action, Authority, DataChange, Observation, Scope, Tile};

struct Turn<'a> {
    io: &'a Transport,
    claim: HomeClaim,
    cards: [Option<Binding>; 2],
    service: &'a service::Service,
    recovery: &'a mut recovery::Controller,
    policy: &'a Admission,
    bus: &'a Connection,
    change: &'a WwanChange,
    retired: bool,
    withdrawn: bool,
    resample: bool,
}

impl Tile for Turn<'_> {
    type Event = WwanEvent;

    fn current(&self, owner: Binding, serial: u64) -> Option<Self::Event> {
        if self.cards[0] != Some(owner)
            || self.claim.attempt.owner != owner
            || !self.claim.attempt.matches_serial(serial)
            || !self.policy.operational()
            || !self.bus.channel().is_connected()
            || !self
                .service
                .confirms_wwan(self.bus, self.change, clock().ok()?.boot_ns)
        {
            return None;
        }
        self.policy.confirm_idle().ok()?;
        self.io.journal_home(self.claim).ok()?;
        for b in self.cards.into_iter().flatten() {
            self.io.confirm_line(b).ok()?;
        }
        self.service.wwan_event()
    }

    fn enabled(event: &Self::Event) -> bool {
        event.enabled()
    }

    fn forget_recovery(&mut self) {
        self.recovery.foreground();
        self.retired = true;
    }

    // The data owner's ordered notification already cancelled the retained
    // request and withdrew its projections. Check those exact results here,
    // without initiating a second disconnect.
    fn cancel_prepare(&mut self) {
        self.withdrawn = self.service.retained().is_none();
    }

    fn disconnect(&mut self) {
        self.withdrawn &= Slot::ALL
            .into_iter()
            .all(|slot| !self.service.bearer().connected(slot));
    }

    fn radio(&mut self) {
        // The manager receives this turn's radio update. Only its separate
        // flight owner may ask for a power operation.
        self.resample = self.retired;
    }

    fn poll(&mut self) {
        self.resample &= self.change.event().enabled() || self.withdrawn;
    }
}

impl Controller {
    pub(crate) fn before_poll(&self, bus: &Connection, message: &dbus::Message) -> bool {
        self.service.before_poll(bus, message)
    }

    pub(crate) fn paired_choice_deadline_ns(&self) -> Option<u64> {
        if self.settling.is_some() || !self.retiring_idle() {
            return None;
        }
        self.service.paired_choice_deadline_ns()
    }

    /// Call immediately after data.poll and before publishing the next
    /// view. Feed the returned radio update to the normal manager handler.
    /// A signal is not a D-Bus request and has no external method reply.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn apply_wwan(
        &mut self,
        work: &mut Work,
        bus: &Connection,
        policy: &Admission,
        lines: Lines,
        radio: &mut radio::Controller,
        blocked: Option<bool>,
        idle: bool,
    ) -> Result<Option<radio::Update>> {
        let Some(blocked) = blocked else {
            return Ok(None);
        };
        if !self.service.wwan_pending()
            || !idle
            || !self.idle_except(None)
            || self.files.uncertain().is_some()
            || self.link.uncertain().is_some()
            || radio.uncertain().is_some()
            || radio.mode_uncertain().is_some()
            || !work.completed.is_empty()
            || !policy.operational()
        {
            return Ok(None);
        }
        let Some(change) = self.service.take_wwan(clock()?.boot_ns)? else {
            return Ok(None);
        };
        let Some(owner) = self.bindings[0] else {
            return Ok(None);
        };
        if !bus.channel().is_connected()
            || !policy.permit_write(bus, None)
            || policy.verify_writer(bus).is_err()
            || !self.service.confirms_wwan(bus, &change, clock()?.boot_ns)
        {
            return Ok(None);
        }
        let enabled = change.event().enabled();
        let c = clock()?;
        let before = self
            .files
            .snapshot(c.boot_ns, c.monotonic_ns)
            .map_err(stale)?;
        if before.mobile_enabled == enabled {
            self.resample = true;
            return Ok(None);
        }
        let serial = work.next_serial()?;
        let io = work.io()?;
        io.ready()?;
        for b in self.bindings.into_iter().flatten() {
            if !lines[b.slot as usize].is_some_and(|r| r.status.unlocked()) {
                return Ok(None);
            }
            io.confirm_line(b)?;
        }
        io.journal_idle()?;
        let auth = Authority {
            epoch: io.owner_epoch(),
            owns_name: true,
            authorized: true,
            journal_clear: true,
        };
        let c = clock()?;
        let obs = Observation {
            boot_ns: c.boot_ns,
            monotonic_ns: c.monotonic_ns,
            blocked,
            idle,
        };
        let claim = io.reserve_home(owner, serial)?;
        let mut turn = Turn {
            io,
            claim,
            cards: self.bindings,
            service: &self.service,
            recovery: &mut self.recovery,
            policy,
            bus,
            change: &change,
            retired: false,
            withdrawn: false,
            resample: false,
        };
        let result = radio.wwan_enabled(auth, owner, serial, obs, change.event(), &mut turn);
        if radio.uncertain().is_some() {
            io.unknown();
            return Err(Error::Aborted);
        }
        let Ok(mut update) = result else {
            // radio-files reports any failure after entering commit as
            // Unknown. A plain error therefore precedes the mutation.
            io.settle_home(claim)?;
            return Ok(None);
        };
        let reply = update.reply.take();
        if update.effects.action == Action::None {
            // Includes an observed resume and a marker already at target.
            io.settle_home(claim)?;
            self.resample = true;
            return Ok(Some(update));
        }
        let expected = Action::DataChanged {
            scope: Scope::Line(owner),
            serial,
            change: if enabled {
                DataChange::Enable
            } else {
                DataChange::Disable
            },
        };
        let proven = update.effects.action == expected
            && update.effects.uncertain.is_none()
            && update
                .effects
                .snapshot
                .is_some_and(|s| s.data_off != enabled)
            && reply.is_some_and(|r| {
                r.owner == owner && r.serial == serial && matches!(r.result, Ok(Response::Empty))
            })
            && turn.resample
            && turn.current(owner, serial).as_ref() == Some(change.event())
            && clock().is_ok_and(|t| {
                self.files
                    .snapshot(t.boot_ns, t.monotonic_ns)
                    .is_ok_and(|s| s.mobile_enabled == enabled && s.radio_on == before.radio_on)
            });
        if !proven {
            io.unknown();
            return Err(Error::Aborted);
        }
        io.settle_home(claim)?;
        self.resample = true;
        self.refresh(work, lines)?;
        Ok(Some(update))
    }
}
