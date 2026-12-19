//! Engine-side MM radio policy. C supplies the verified directory, current
//! Authority, Binding and clocks. Use Work::next_serial for each new request.
//! Enable changes mobile data only. Re-evaluate Flight separately with fresh
//! IMS and secondary policy. Only Action::Switch may reach Work::io.
//! Process retire and clear flags before publication. Keep the Due edge for
//! Follow/Restore, recheck owner, generation and port at dispatch. A delivery
//! receipt never constitutes an independently confirmed power change.

use super::{Completion, Delivery, Error, Response, Result, Transport, Work};
use a22x_radio_core::modes::{
    n086::{GetReceipt, VerifiedSet},
    Modes, Pair,
};
use a22x_radio_service::{
    Action, Attempt, Authority, Binding, Callbacks, Due, Effects, Error as RadioError, Evidence,
    Fence, FileError, Ims, Observation, Outcome, Power, Reason, Request, Service, Slot, Tile,
};
use std::fs::File;

#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "secondary_follow.rs"]
pub(crate) mod secondary_follow;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Method {
    Enable(bool),
    SetPowerState(u32),
}

/// One synchronous, authorized MM call. Never create an NM signal for a
/// direct method, or retain the caller identity beyond this dispatch.
#[cfg(all(feature = "service", not(feature = "guest")))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Enable<'a> {
    pub(crate) sender: &'a str,
    pub(crate) request: u32,
    pub(crate) epoch: u32,
    pub(crate) cards: [Option<Binding>; 2],
    pub(crate) enabled: bool,
}

#[cfg(all(feature = "service", not(feature = "guest")))]
impl Work {
    /// Recheck the sole MM journal while the data callback also owns Work.
    /// Keep the transport private to the engine during that shared borrow.
    pub(crate) fn confirms_enable(
        &self,
        event: Enable<'_>,
        claim: crate::transport::HomeClaim,
        serial: u64,
    ) -> bool {
        self.io.as_ref().is_some_and(|io| {
            io.owner_epoch() == event.epoch
                && event.cards[0] == Some(claim.attempt.owner)
                && claim.attempt.matches_serial(serial)
                && io.journal_home(claim).is_ok()
                && event
                    .cards
                    .into_iter()
                    .flatten()
                    .all(|b| io.confirm_line(b).is_ok())
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ModeRequest {
    pub(crate) owner: Binding,
    pub(crate) serial: u64,
    pub(crate) pair: Pair,
    pub(crate) save: bool,
}

pub(crate) enum ModeFailure {
    Rejected,
    Unknown,
}

/// Only a separately authorized mode owner may implement this port. The
/// current GET-only MM profile is not such an owner. Authorization covers
/// both slots, the active lane, current radio state and the reserved journal.
/// A selection consumes the grant once, with an ACK and independent GET
/// verified by Modes::verify_set_n086. A successful write is insufficient.
pub(crate) trait ModePort {
    fn current(&self, request: ModeRequest) -> Option<(&Modes, u64)>;
    fn authorized(&self, request: ModeRequest, base: GetReceipt) -> bool;
    fn select(
        &mut self,
        request: ModeRequest,
        base: GetReceipt,
    ) -> std::result::Result<VerifiedSet, ModeFailure>;
    fn save_preference(&mut self, request: ModeRequest, line: &[u8]) -> Result<()>;
    fn publish(&mut self, request: ModeRequest, actual: Pair) -> Result<()>;
}

fn mode_receipt(port: &impl ModePort, request: ModeRequest) -> Option<GetReceipt> {
    let (modes, boot_ns) = port.current(request)?;
    modes.get_receipt_n086(request.owner, boot_ns)
}

/// Local policy visible to the publisher. The flight marker is not a CP
/// PowerState reading, nor is data_off proof of an unavailable voice line.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Visibility {
    Keep,
    Withdraw,
    Observed {
        data_off: bool,
        radio: Power,
    },
    /// Only the current, independently bound SIM2 can consume this poll.
    /// It cannot establish a primary soft block or a writable data tile.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    Secondary(Binding),
}

#[must_use]
pub(crate) struct Update {
    pub(crate) effects: Effects,
    /// D18 ims_stop resets USSI even if a previous quit is still pending.
    /// Process this before StopIms, Wait or the eventual Switch. Only
    /// StopIms requests a new quit.
    pub(crate) reset_ussi: bool,
    pub(crate) visibility: Visibility,
    pub(crate) reply: Option<Completion>,
}

#[cfg(all(feature = "service", not(feature = "guest")))]
impl Update {
    /// Proof for the synchronous MM reply. All enable callbacks have
    /// already run and no radio or data operations may be replayed.
    pub(crate) fn confirms_enable(&self, owner: Binding, serial: u64, enabled: bool) -> bool {
        use a22x_radio_service::{DataChange, Scope};
        let change = if enabled {
            DataChange::Enable
        } else {
            DataChange::Disable
        };
        let e = &self.effects;
        e.action
            == (Action::DataChanged {
                scope: Scope::Line(owner),
                serial,
                change,
            })
            && e.snapshot.is_some_and(|s| {
                s.radio == Power::On
                    && s.data_off != enabled
                    && s.change == change
                    && !s.blocked
                    && s.idle
            })
            && self.visibility
                == (Visibility::Observed {
                    radio: Power::On,
                    data_off: !enabled,
                })
            && !e.resumed
            && !e.suspended
            && !e.clear_registration
            && !e.stop_receivers
            && !e.forget_data_recovery
            && !e.cancel_data_prepare
            && !e.disconnect_data
            && !e.rescan
            && e.follow.is_none()
            && e.restore.is_none()
            && !self.reset_ussi
            && e.retire.iter().all(Option::is_none)
            && e.uncertain.is_none()
            && self.reply.as_ref().is_some_and(|r| {
                r.owner == owner && r.serial == serial && matches!(r.result, Ok(Response::Empty))
            })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Handoff {
    Ready,
    Unavailable,
    Ambiguous,
    Written,
}

pub(crate) struct Controller {
    service: Service,
    epoch: u32,
    serial: u64,
    handoff: Handoff,
    lost: Option<Update>,
    retired: bool,
    callbacks: Callbacks,
    // A resume frame and samples taken before a flight timer is spent
    // are not fresh passive observations of the primary line.
    awaiting_primary: bool,
    restore: Option<(Binding, Due)>,
    mode_fence: Option<ModeRequest>,
}

fn error(e: RadioError) -> Error {
    match e {
        RadioError::Policy(e) => e,
        RadioError::Unauthorized => Error::Rejected,
        RadioError::OwnerLost | RadioError::File(FileError::OwnerLost) => Error::Aborted,
        RadioError::InProgress => Error::InProgress,
        RadioError::Stale
        | RadioError::Clock
        | RadioError::File(FileError::Stale | FileError::Clock) => Error::Stale,
        RadioError::File(FileError::Io | FileError::Root | FileError::Marker) => Error::Protocol,
        RadioError::Uncertain
        | RadioError::Suspended
        | RadioError::Conflict
        | RadioError::File(_) => Error::WrongState,
    }
}

fn reply(owner: Binding, serial: u64, result: Result<()>) -> Completion {
    Completion {
        owner,
        serial,
        result: result.map(|()| Response::Empty),
    }
}

impl Controller {
    pub(crate) fn open(markers: File, epoch: u32) -> Result<Self> {
        Ok(Self::with_service(
            Service::open(markers, epoch).map_err(error)?,
            epoch,
        ))
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn admitted_run(markers: File, epoch: u32) -> Result<Self> {
        let service = Service::admitted_run(markers, epoch).map_err(error)?;
        Ok(Self::with_service(service, epoch))
    }

    fn with_service(service: Service, epoch: u32) -> Self {
        Self {
            service,
            epoch,
            serial: 0,
            handoff: Handoff::Unavailable,
            lost: None,
            retired: false,
            callbacks: Callbacks::default(),
            awaiting_primary: false,
            restore: None,
            mode_fence: None,
        }
    }

    pub(crate) fn binding(&self, slot: Slot) -> Option<Binding> {
        self.service.binding(slot)
    }

    pub(crate) fn data_only(&self) -> bool {
        self.service.data_only()
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn flight_sample(
        &self,
        owners: [Option<Binding>; 2],
        obs: Observation,
    ) -> Option<a22x_radio_service::Snapshot> {
        if self.retired
            || self.awaiting_primary
            || self.mode_fence.is_some()
            || self.handoff != Handoff::Unavailable
        {
            return None;
        }
        self.service.flight_sample(owners, obs)
    }

    pub(crate) fn blocked(&self) -> Option<bool> {
        (!self.awaiting_primary && self.mode_fence.is_none())
            .then(|| self.service.blocked())
            .flatten()
    }

    pub(crate) fn uncertain(&self) -> Option<Fence> {
        self.service.uncertain()
    }

    pub(crate) fn deadline_ns(&self) -> Option<u64> {
        self.mode_fence
            .is_none()
            .then(|| self.service.deadline_ns())
            .flatten()
    }

    pub(crate) fn mode_uncertain(&self) -> Option<ModeRequest> {
        self.mode_fence
    }

    /// Optional D18 call-history reader. Only the current owner installs
    /// Callbacks::new, mirrors its one timer and supplies history results.
    pub(crate) fn callbacks(&mut self, auth: Authority) -> Result<&mut Callbacks> {
        self.check(auth)?;
        Ok(&mut self.callbacks)
    }

    // Preserve the withdrawal even when name loss is first noticed during
    // another method. The manager drains this Update through owner_lost().
    fn check(&mut self, auth: Authority) -> Result<()> {
        if auth.epoch != self.epoch {
            return Err(Error::Stale);
        }
        if self.retired {
            return Err(Error::Aborted);
        }
        if !auth.owns_name {
            self.lost = Some(self.owner_lost());
            return Err(Error::Aborted);
        }
        if !auth.authorized {
            return Err(Error::Rejected);
        }
        Ok(())
    }

    fn admit(&mut self, auth: Authority, owner: Binding, serial: u64) -> Result<()> {
        self.check(auth)?;
        if self.service.binding(owner.slot) != Some(owner) || serial <= self.serial {
            return Err(Error::Stale);
        }
        if self.uncertain().is_some() || self.mode_fence.is_some() || !auth.journal_clear {
            return Err(Error::WrongState);
        }
        if self.service.pending().is_some() {
            return Err(Error::InProgress);
        }
        self.serial = serial;
        Ok(())
    }

    /// D18 set_modes ordering, with the n086 grant and receipt requirements.
    /// Preserve the operation key on every ambiguous exit, including a failed
    /// preference write. The durable journal belongs to the mode owner.
    pub(crate) fn set_modes(
        &mut self,
        auth: Authority,
        request: ModeRequest,
        port: &mut impl ModePort,
    ) -> Result<()> {
        self.admit(auth, request.owner, request.serial)?;
        if self.data_only()
            || request.owner.slot != Slot::One
            || request.serial == u64::MAX
            || !matches!(request.pair, (14, 0) | (30, 0))
        {
            return Err(Error::Unsupported);
        }
        let before = mode_receipt(port, request).ok_or(Error::Stale)?;
        // n086 can report the legacy 2G and 3G pairs, but only validates
        // changes between LTE and NR. Do not invent a write for other pairs.
        if !matches!(
            (before.pair, request.pair),
            ((14, 0), (30, 0)) | ((30, 0), (14, 0))
        ) {
            return Err(Error::Unsupported);
        }
        if self.blocked() != Some(false)
            || self.restore.is_some()
            || !port.authorized(request, before)
            || mode_receipt(port, request) != Some(before)
        {
            return Err(Error::WrongState);
        }
        self.mode_fence = Some(request);
        let proof = match port.select(request, before) {
            Ok(proof) => proof,
            Err(ModeFailure::Rejected) => {
                self.mode_fence = None;
                return Err(Error::Rejected);
            }
            Err(ModeFailure::Unknown) => return Err(Error::Aborted),
        };
        if proof.set.serial != request.serial
            || proof.set.before != before
            || proof.set.witness != before.witness
            || proof.after.witness != before.witness
            || proof.after.pair != request.pair
            || mode_receipt(port, request) != Some(proof.after)
        {
            return Err(Error::Aborted);
        }
        if request.save {
            let line = format!("{}\n", request.pair.0);
            port.save_preference(request, line.as_bytes())?;
            if mode_receipt(port, request) != Some(proof.after) {
                return Err(Error::Aborted);
            }
        }
        port.publish(request, proof.after.pair)?;
        self.mode_fence = None;
        Ok(())
    }

    fn update(&mut self, effects: Effects, prior: Option<Attempt>) -> Update {
        self.awaiting_primary |=
            effects.suspended || effects.resumed || self.service.pending_follow().is_some();
        if effects.retire[0].is_some() || effects.uncertain.is_some() {
            self.restore = None;
        }
        if let (
            Some(due),
            Action::Settled {
                attempt,
                outcome: Outcome::Confirmed,
            },
        ) = (effects.restore, effects.action)
        {
            if attempt.reason == Reason::Reselect && attempt.owner.slot == Slot::One {
                self.restore = Some((attempt.owner, due));
            }
        }
        let pending = self.service.pending();
        let visibility = if effects.suspended
            || effects.uncertain.is_some()
            || pending.is_some()
            || self.blocked().is_none()
        {
            Visibility::Withdraw
        } else if let Some(view) = effects.snapshot {
            Visibility::Observed {
                data_off: view.data_off,
                radio: view.radio,
            }
        } else {
            Visibility::Keep
        };
        let reply = match effects.action {
            Action::Switch(_) => {
                self.handoff = Handoff::Ready;
                None
            }
            // The first leg only arms a callback. It cannot acknowledge
            // completion of a paired flight transition to a caller.
            Action::Settled { .. } if effects.follow.is_some() => None,
            Action::Settled { attempt, outcome } => {
                let result = match outcome {
                    Outcome::Confirmed => Ok(()),
                    Outcome::Rejected => Err(Error::Rejected),
                    Outcome::Unknown => Err(Error::Aborted),
                };
                Some(reply(attempt.owner, attempt.serial, result))
            }
            _ if effects.uncertain.is_some() => {
                prior.map(|a| reply(a.owner, a.serial, Err(Error::Aborted)))
            }
            _ => None,
        };
        if pending.is_none() {
            self.handoff = Handoff::Unavailable;
        }
        Update {
            effects,
            reset_ussi: false,
            visibility,
            reply,
        }
    }

    pub(crate) fn bind(&mut self, auth: Authority, owner: Binding) -> Result<()> {
        self.check(auth)?;
        self.service.bind(auth, owner).map_err(error)
    }

    pub(crate) fn sample(
        &mut self,
        auth: Authority,
        owner: Binding,
        obs: Observation,
    ) -> Result<Update> {
        self.check(auth)?;
        let prior = self.service.pending();
        let effects = self.service.sample(auth, owner, obs).map_err(error)?;
        if owner.slot == Slot::One && effects.uncertain.is_none() {
            self.awaiting_primary = false;
        }
        let update = self.update(effects, prior);
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if !auth.journal_clear
            && owner.slot == Slot::Two
            && self.binding(Slot::One).is_none()
            && self.binding(Slot::Two) == Some(owner)
            && prior.is_none()
            && self.mode_fence.is_none()
            && self.restore.is_none()
            && self.handoff == Handoff::Unavailable
            && effects.action == Action::None
            && !effects.resumed
            && !effects.suspended
            && effects.uncertain.is_none()
            && effects.deadline_ns.is_none()
            && effects.snapshot.is_some_and(|s| {
                s.monotonic_ns == obs.monotonic_ns && s.blocked == obs.blocked && s.idle == obs.idle
            })
        {
            return Ok(Update {
                visibility: Visibility::Secondary(owner),
                ..update
            });
        }
        Ok(update)
    }

    pub(crate) fn prepare(
        &mut self,
        auth: Authority,
        owner: Binding,
        serial: u64,
        obs: Observation,
        method: Method,
    ) -> Result<Update> {
        self.admit(auth, owner, serial)?;
        // The global data tile belongs to the primary MM object. Never
        // translate SetPowerState or a SIM2 method into a primary flight.
        let (Slot::One, Method::Enable(enabled)) = (owner.slot, method) else {
            return Err(Error::Unsupported);
        };
        let effects = self
            .service
            .set_data(auth, owner, serial, obs, enabled)
            .map_err(error)?;
        Ok(self.data_reply(owner, serial, enabled, effects))
    }

    /// The NM owner retains its exact WwanEvent token across this call.
    /// Tile::current compares the MM binding and journal before returning
    /// the current NM event. Never authorize a write from a cached boolean.
    pub(crate) fn wwan_enabled<T: Tile>(
        &mut self,
        auth: Authority,
        owner: Binding,
        serial: u64,
        obs: Observation,
        event: &T::Event,
        tile: &mut T,
    ) -> Result<Update> {
        self.enable_tile(auth, owner, serial, obs, event, tile)
    }

    /// Only the admitted primary data marker is writable in R1. A direct
    /// method has a different identity and approval from an NM event.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn direct_enable<'a, T: Tile<Event = Enable<'a>>>(
        &mut self,
        auth: Authority,
        owner: Binding,
        serial: u64,
        obs: Observation,
        event: &Enable<'a>,
        tile: &mut T,
    ) -> Result<Update> {
        if owner.slot != Slot::One || !self.data_only() {
            return Err(Error::Unsupported);
        }
        if !obs.idle || obs.blocked || self.blocked() != Some(false) {
            return Err(Error::WrongState);
        }
        if event.epoch != auth.epoch
            || event.request == 0
            || !event.sender.starts_with(':')
            || event.enabled != T::enabled(event)
            || event.cards != Slot::ALL.map(|s| self.binding(s))
        {
            return Err(Error::Stale);
        }
        self.enable_tile(auth, owner, serial, obs, event, tile)
    }

    fn enable_tile<T: Tile>(
        &mut self,
        auth: Authority,
        owner: Binding,
        serial: u64,
        obs: Observation,
        event: &T::Event,
        tile: &mut T,
    ) -> Result<Update> {
        self.admit(auth, owner, serial)?;
        let effects = self
            .service
            .enable(auth, owner, serial, obs, event, tile)
            .map_err(error)?;
        Ok(self.data_reply(owner, serial, T::enabled(event), effects))
    }

    fn data_reply(
        &mut self,
        owner: Binding,
        serial: u64,
        enabled: bool,
        effects: Effects,
    ) -> Update {
        let mut update = self.update(effects, None);
        let result = if effects.uncertain.is_some() || effects.resumed {
            Err(Error::Aborted)
        } else if effects.snapshot.is_some_and(|s| s.data_off != enabled) {
            Ok(())
        } else {
            Err(Error::WrongState)
        };
        update.reply = Some(reply(owner, serial, result));
        update
    }

    /// A data-only change never implies a power request. Feed fresh IMS
    /// state after the marker and cancellation/disconnect callbacks.
    pub(crate) fn radio(
        &mut self,
        auth: Authority,
        owner: Binding,
        serial: u64,
        obs: Observation,
        ims: Ims,
        automatic_second: bool,
    ) -> Result<Update> {
        self.request(
            auth,
            owner,
            serial,
            obs,
            Request::Flight {
                ims,
                automatic_second,
            },
        )
    }

    /// Consume the exact timer once. Sleep can move the due time, but the
    /// original reselection edge and binding cannot pass to another SIM.
    pub(crate) fn radio_back_on(
        &mut self,
        auth: Authority,
        owner: Binding,
        serial: u64,
        obs: Observation,
        due: Due,
    ) -> Result<Update> {
        self.admit(auth, owner, serial)?;
        if self.restore != Some((owner, due)) || obs.boot_ns < due.at_ns {
            return Err(Error::Stale);
        }
        self.restore = None;
        let mut effects = self
            .service
            .prepare(
                auth,
                owner,
                serial,
                obs,
                Request::Restore { edge: due.edge },
            )
            .map_err(error)?;
        let next = match effects.action {
            Action::Wait { until_ns, .. } => Some(until_ns),
            _ if effects.resumed => effects.deadline_ns,
            _ => None,
        };
        if let Some(at_ns) = next {
            let rescheduled = Due {
                edge: due.edge,
                at_ns,
            };
            self.restore = Some((owner, rescheduled));
            effects.restore = Some(rescheduled);
        }
        Ok(self.update(effects, None))
    }

    /// The caller supplies verified internal policy (including IMS status).
    /// Wait/StopIms require a new evaluation, never a transport submission.
    pub(crate) fn request(
        &mut self,
        auth: Authority,
        owner: Binding,
        serial: u64,
        obs: Observation,
        request: Request,
    ) -> Result<Update> {
        if let Request::Restore { edge } = request {
            self.check(auth)?;
            let (bound, due) = self.restore.ok_or(Error::Stale)?;
            if owner != bound || due.edge != edge {
                return Err(Error::Stale);
            }
            return self.radio_back_on(auth, owner, serial, obs, due);
        }
        self.admit(auth, owner, serial)?;
        let effects = self
            .service
            .prepare(auth, owner, serial, obs, request)
            .map_err(error)?;
        let mut update = self.update(effects, None);
        update.reset_ussi = matches!(
            request,
            Request::Flight {
                ims: Ims::Running | Ims::Stopping { .. },
                ..
            }
        ) && matches!(
            effects.action,
            Action::StopIms { .. }
                | Action::Wait { .. }
                | Action::Switch(Attempt {
                    reason: Reason::Flight,
                    power: Power::Off,
                    ..
                })
        );
        Ok(update)
    }

    /// One handoff only. The caller verifies the current backend witness,
    /// reserves and retains the transport ticket, then rechecks before write.
    /// Always call complete with the exact attempt and independent verdict,
    /// including Unknown for an ambiguous dispatch.
    pub(crate) fn dispatch(
        &mut self,
        work: &mut Work,
        auth: Authority,
        attempt: Attempt,
        obs: Observation,
        submit: impl FnOnce(&mut Transport, Attempt) -> Result<Delivery>,
    ) -> Result<Delivery> {
        self.check(auth)?;
        if self.handoff != Handoff::Ready || self.service.pending() != Some(attempt) {
            return Err(Error::Stale);
        }
        self.handoff = Handoff::Unavailable;
        if !auth.journal_clear {
            return Err(Error::WrongState);
        }
        let io = work.io()?;
        io.ready()?;
        io.confirm_line(attempt.owner)?;
        self.service
            .check_handoff(auth, attempt, obs)
            .map_err(error)?;
        self.handoff = Handoff::Ambiguous;
        let delivery = submit(io, attempt)?;
        if delivery == Delivery::Written {
            self.handoff = Handoff::Written;
        }
        Ok(delivery)
    }

    pub(crate) fn complete(
        &mut self,
        auth: Authority,
        attempt: Attempt,
        obs: Observation,
        outcome: Outcome,
        marker_serial: u64,
    ) -> Result<Update> {
        self.check(auth)?;
        // A failed or ambiguous submission cannot be turned into success
        // by a late reply. A primary confirmation also needs a fresh marker
        // token and journal clearance before the local file may change.
        let marker_ready =
            attempt.reason != Reason::Flight || (auth.journal_clear && marker_serial != 0);
        let outcome = if self.handoff == Handoff::Ambiguous
            || outcome == Outcome::Confirmed && (self.handoff != Handoff::Written || !marker_ready)
        {
            Outcome::Unknown
        } else {
            outcome
        };
        let effects = self
            .service
            .complete(auth, attempt, obs, outcome, marker_serial)
            .map_err(error)?;
        Ok(self.update(effects, Some(attempt)))
    }

    pub(crate) fn reconcile(
        &mut self,
        auth: Authority,
        fence: Fence,
        obs: Observation,
        evidence: Evidence,
    ) -> Result<Update> {
        self.check(auth)?;
        let effects = self
            .service
            .reconcile(auth, fence, obs, evidence)
            .map_err(error)?;
        Ok(self.update(effects, None))
    }

    pub(crate) fn suspend(&mut self, auth: Authority, boot_ns: u64) -> Result<Update> {
        self.check(auth)?;
        let prior = self.service.pending();
        let effects = self.service.suspend(auth, boot_ns).map_err(error)?;
        Ok(self.update(effects, prior))
    }

    pub(crate) fn resume(&mut self, auth: Authority, obs: Observation) -> Result<Update> {
        self.check(auth)?;
        let effects = self.service.resume(auth, obs).map_err(error)?;
        Ok(self.update(effects, None))
    }

    pub(crate) fn interrupt(&mut self, owner: Binding) -> Result<Update> {
        let prior = self.service.pending();
        let effects = self.service.interrupt(owner).map_err(error)?;
        Ok(self.update(effects, prior))
    }

    pub(crate) fn owner_lost(&mut self) -> Update {
        self.retired = true;
        self.callbacks.stop();
        self.restore = None;
        if let Some(update) = self.lost.take() {
            return update;
        }
        let prior = self.service.pending();
        let effects = self.service.owner_lost();
        self.update(effects, prior)
    }
}

#[cfg(all(test, feature = "service", not(feature = "guest")))]
mod tests {
    use super::*;
    use a22x_radio_service::flight::{FOLLOW_NS, IMS_GRACE_NS, RESELECT_NS};

    const AUTH: Authority = Authority {
        epoch: 9,
        owns_name: true,
        authorized: true,
        journal_clear: true,
    };
    const LINE: Binding = Binding {
        slot: Slot::One,
        generation: 1,
    };
    const OBS: Observation = Observation {
        boot_ns: 31_000_000_000,
        monotonic_ns: 30_000_000_000,
        idle: true,
        blocked: false,
    };

    fn later(mut sample: Observation, delta: u64) -> Observation {
        sample.boot_ns += delta;
        sample.monotonic_ns += delta;
        sample
    }

    fn fixture() -> (Controller, Work) {
        // This fixture has a journal and a synthetic binding only. Its
        // transport rejects device operations, and no socket is created.
        let (io, root) = Transport::interface_fixture(LINE);
        let mut controller = Controller::open(File::open(root).unwrap(), AUTH.epoch).unwrap();
        controller.bind(AUTH, LINE).unwrap();
        let _ = controller.sample(AUTH, LINE, OBS).unwrap();
        (controller, Work::new(Some(io)))
    }

    const CALL: Enable<'static> = Enable {
        sender: ":1.31",
        request: 17,
        epoch: AUTH.epoch,
        cards: [Some(LINE), None],
        enabled: false,
    };

    struct Direct {
        event: Enable<'static>,
        revoke: bool,
        log: Vec<&'static str>,
    }

    impl Tile for Direct {
        type Event = Enable<'static>;
        fn current(&self, owner: Binding, serial: u64) -> Option<Self::Event> {
            (owner == LINE && serial != 0).then_some(self.event)
        }
        fn enabled(event: &Self::Event) -> bool {
            event.enabled
        }
        fn forget_recovery(&mut self) {
            self.log.push("forget");
            if self.revoke {
                self.event.request += 1;
            }
        }
        fn cancel_prepare(&mut self) {
            self.log.push("cancel");
        }
        fn disconnect(&mut self) {
            self.log.push("disconnect");
        }
        fn radio(&mut self) {
            self.log.push("radio");
        }
        fn poll(&mut self) {
            self.log.push("poll");
        }
    }

    #[test]
    fn primary_enable_orders_callbacks_and_acknowledges_each_change_once() {
        let (mut c, _) = fixture();
        let mut tile = Direct {
            event: CALL,
            revoke: false,
            log: vec![],
        };
        // The isolated marker directory must never acquire live permission.
        assert!(matches!(
            c.direct_enable(AUTH, LINE, 1, OBS, &CALL, &mut tile),
            Err(Error::Unsupported)
        ));
        for (i, enabled) in [true, false, false, true, true].into_iter().enumerate() {
            tile.log.clear();
            let serial = (i + 1) as u64;
            let event = Enable {
                enabled,
                request: i as u32 + 1,
                ..CALL
            };
            tile.event = event;
            let mut u = c
                .enable_tile(AUTH, LINE, serial, OBS, &event, &mut tile)
                .unwrap();
            if i == 1 || i == 3 {
                let expected: &[&str] = if enabled {
                    &["forget", "radio", "poll"]
                } else {
                    &["forget", "cancel", "disconnect", "radio", "poll"]
                };
                assert_eq!(tile.log, expected);
                assert!(u.confirms_enable(LINE, serial, enabled));
                assert!(!u.confirms_enable(LINE, serial + 1, enabled));
                assert!(!u.confirms_enable(LINE, serial, !enabled));
                u.effects.disconnect_data = true;
                assert!(!u.confirms_enable(LINE, serial, enabled));
            } else {
                assert_eq!(u.effects.action, Action::None);
                assert!(tile.log.is_empty());
                assert!(matches!(u.reply.unwrap().result, Ok(Response::Empty)));
            }
            assert!(matches!(
                c.enable_tile(AUTH, LINE, serial, OBS, &event, &mut tile),
                Err(Error::Stale)
            ));
        }
    }

    #[test]
    fn stale_direct_request_cannot_write_after_recovery_is_forgotten() {
        let (mut c, _) = fixture();
        let mut tile = Direct {
            event: CALL,
            revoke: true,
            log: vec![],
        };
        for event in [
            Enable {
                sender: ":1.35",
                ..CALL
            },
            Enable { epoch: 10, ..CALL },
        ] {
            assert!(matches!(
                c.enable_tile(AUTH, LINE, u64::from(event.epoch), OBS, &event, &mut tile),
                Err(Error::Stale)
            ));
        }
        assert!(tile.log.is_empty());
        assert!(matches!(
            c.enable_tile(AUTH, LINE, 11, OBS, &CALL, &mut tile),
            Err(Error::Stale)
        ));
        assert_eq!(tile.log, ["forget"]);
        let update = c.sample(AUTH, LINE, OBS).unwrap();
        assert_eq!(
            update.visibility,
            Visibility::Observed {
                radio: Power::On,
                data_off: false
            }
        );
        assert!(c.uncertain().is_none());
    }

    #[test]
    fn direct_enable_requires_the_exclusive_primary_claim_and_current_cards() {
        let (_, mut work) = fixture();
        let claim = work.io().unwrap().reserve_home(LINE, 17).unwrap();
        assert!(work.confirms_enable(CALL, claim, 17));
        assert!(!work.confirms_enable(CALL, claim, 18));
        assert!(!work.confirms_enable(Enable { epoch: 10, ..CALL }, claim, 17));
        let replaced = Binding {
            generation: 2,
            ..LINE
        };
        let peer = Binding {
            slot: Slot::Two,
            ..LINE
        };
        for cards in [
            [Some(replaced), None],
            [Some(LINE), Some(peer)],
            [None, None],
        ] {
            assert!(!work.confirms_enable(Enable { cards, ..CALL }, claim, 17));
        }
        work.io().unwrap().unknown();
        assert!(!work.confirms_enable(CALL, claim, 17));
        assert!(work.io().unwrap().reserve_home(LINE, 18).is_err());
    }

    fn inserted(c: &mut Controller) -> Attempt {
        let update = c.request(AUTH, LINE, 1, OBS, Request::Inserted).unwrap();
        let Action::Switch(a) = update.effects.action else {
            panic!()
        };
        assert_eq!((a.reason, a.power), (Reason::Reselect, Power::Off));
        a
    }

    #[test]
    fn passive_resume_waits_for_a_fresh_primary_even_without_a_peer() {
        let passive = Authority {
            journal_clear: false,
            ..AUTH
        };
        let cards = [Some(LINE), None];
        let wake = Observation {
            boot_ns: OBS.boot_ns + a22x_radio_service::flight::SLEEP_NS,
            ..OBS
        };
        for explicit in [false, true] {
            let (mut c, _) = fixture();
            assert!(c.flight_sample(cards, OBS).is_some());
            let boundary = if explicit {
                let sleep = c.suspend(passive, OBS.boot_ns).unwrap();
                assert_eq!(sleep.visibility, Visibility::Withdraw);
                assert!(sleep.reply.is_none() && c.blocked().is_none());
                c.resume(passive, wake).unwrap()
            } else {
                c.sample(passive, LINE, wake).unwrap()
            };
            assert!(boundary.effects.resumed && boundary.effects.rescan);
            assert_eq!(boundary.visibility, Visibility::Withdraw);
            assert_eq!(boundary.effects.action, Action::None);
            assert!(boundary.reply.is_none() && c.blocked().is_none());
            assert!(c.flight_sample(cards, wake).is_none());
            let wrong = Binding {
                generation: 2,
                ..LINE
            };
            assert!(matches!(c.sample(passive, wrong, wake), Err(Error::Stale)));
            assert!(c.flight_sample(cards, wake).is_none() && c.blocked().is_none());
            let now = later(wake, 1);
            let fresh = c.sample(passive, LINE, now).unwrap();
            assert_eq!(
                fresh.visibility,
                Visibility::Observed {
                    radio: Power::On,
                    data_off: false
                }
            );
            assert_eq!(c.flight_sample(cards, now), fresh.effects.snapshot);
            assert_eq!(c.blocked(), Some(false));
            assert!(fresh.reply.is_none() && c.deadline_ns().is_none());
        }
    }

    #[test]
    fn reselect_timer_is_one_shot_and_sleep_does_not_spend_its_delay() {
        let (mut c, mut work) = fixture();
        let a = inserted(&mut c);
        c.dispatch(&mut work, AUTH, a, OBS, |_, _| Ok(Delivery::Written))
            .unwrap();
        let done = c.complete(AUTH, a, OBS, Outcome::Confirmed, 0).unwrap();
        let due = done.effects.restore.unwrap();
        assert_eq!(due.at_ns, OBS.boot_ns + RESELECT_NS);
        let wake = Observation {
            boot_ns: due.at_ns,
            ..OBS
        };
        let rescheduled = c.radio_back_on(AUTH, LINE, 2, wake, due).unwrap();
        assert!(rescheduled.effects.resumed);
        let next = rescheduled.effects.restore.unwrap();
        assert_eq!(next.at_ns, wake.boot_ns + RESELECT_NS);
        assert_eq!(next.edge, due.edge);
        let awake = later(wake, RESELECT_NS);
        assert!(matches!(
            c.radio_back_on(AUTH, LINE, 3, awake, due),
            Err(Error::Stale)
        ));
        let restore = c.radio_back_on(AUTH, LINE, 4, awake, next).unwrap();
        let Action::Switch(on) = restore.effects.action else {
            panic!()
        };
        assert_eq!((on.reason, on.power), (Reason::Restore, Power::On));
        c.dispatch(&mut work, AUTH, on, awake, |_, _| Ok(Delivery::Written))
            .unwrap();
        let result = c.complete(AUTH, on, awake, Outcome::Rejected, 0).unwrap();
        assert!(matches!(result.reply.unwrap().result, Err(Error::Rejected)));
        assert!(matches!(
            c.radio_back_on(AUTH, LINE, 5, awake, next),
            Err(Error::Stale)
        ));
    }

    #[test]
    fn no_second_handoff_after_unknown_or_after_owner_retirement() {
        let (mut c, mut work) = fixture();
        *c.callbacks(AUTH).unwrap() = Callbacks::new(true);
        let a = inserted(&mut c);
        c.dispatch(&mut work, AUTH, a, OBS, |_, _| Ok(Delivery::Unknown))
            .unwrap();
        assert_eq!(
            c.dispatch(&mut work, AUTH, a, OBS, |_, _| panic!()),
            Err(Error::Stale)
        );
        let done = c.complete(AUTH, a, OBS, Outcome::Confirmed, 0).unwrap();
        assert!(done.effects.restore.is_none());
        let fence = done.effects.uncertain.unwrap();
        let _ = c.owner_lost();
        assert_eq!(c.uncertain(), Some(fence));
        assert!(matches!(c.callbacks(AUTH), Err(Error::Aborted)));
        assert!(matches!(c.bind(AUTH, LINE), Err(Error::Aborted)));
        let (mut c, _) = fixture();
        let lost = Authority {
            owns_name: false,
            ..AUTH
        };
        assert!(matches!(c.callbacks(lost), Err(Error::Aborted)));
        assert_eq!(c.owner_lost().effects.retire[0], Some(LINE));
        assert!(matches!(c.callbacks(AUTH), Err(Error::Aborted)));
    }

    #[test]
    fn paired_flight_waits_once_then_confirms_before_sim2_follow() {
        let (mut c, mut work) = fixture();
        let blocked = Observation {
            blocked: true,
            ..OBS
        };
        let disabled = c
            .prepare(AUTH, LINE, 1, blocked, Method::Enable(false))
            .unwrap();
        assert!(disabled.effects.disconnect_data);
        let stop = c.radio(AUTH, LINE, 2, blocked, Ims::Running, true).unwrap();
        assert!(stop.reset_ussi);
        let due = OBS.boot_ns + IMS_GRACE_NS;
        assert!(matches!(stop.effects.action, Action::StopIms { until_ns, .. } if until_ns == due));
        let wait = c
            .radio(
                AUTH,
                LINE,
                3,
                later(blocked, IMS_GRACE_NS - 1),
                Ims::Running,
                true,
            )
            .unwrap();
        assert!(matches!(wait.effects.action, Action::Wait { until_ns, .. } if until_ns == due));
        assert!(wait.reset_ussi);
        let now = later(blocked, IMS_GRACE_NS);
        let flight = c.radio(AUTH, LINE, 4, now, Ims::Running, true).unwrap();
        let Action::Switch(a) = flight.effects.action else {
            panic!()
        };
        assert!(flight.effects.follow.is_none());
        assert!(flight.reset_ussi);
        assert_eq!((a.reason, a.power), (Reason::Flight, Power::Off));
        c.dispatch(&mut work, AUTH, a, now, |_, _| Ok(Delivery::Written))
            .unwrap();
        let done = c.complete(AUTH, a, now, Outcome::Confirmed, 2).unwrap();
        assert_eq!(done.effects.follow.unwrap().at_ns, due + FOLLOW_NS);
        assert!(done.reply.is_none());
        assert_eq!(done.effects.retire[0], Some(LINE));
        assert_eq!(done.effects.snapshot.unwrap().radio, Power::Off);

        // A sample taken before cancellation must not become publishable
        // merely because the pending timer is now gone.
        let next = Binding {
            generation: 2,
            ..LINE
        };
        c.bind(AUTH, next).unwrap();
        let waiting = c.sample(AUTH, next, now).unwrap();
        assert_eq!(waiting.visibility, Visibility::Withdraw);
        assert!(c
            .service
            .cancel_follow(AUTH.epoch, done.effects.follow.unwrap()));
        assert!(c.blocked().is_none() && c.flight_sample([Some(next), None], now).is_none());
        let fresh = c.sample(AUTH, next, later(now, 1)).unwrap();
        assert_eq!(
            fresh.visibility,
            Visibility::Observed {
                radio: Power::Off,
                data_off: true
            }
        );
        assert_eq!(c.blocked(), Some(true));
        assert!(fresh.reply.is_none() && c.deadline_ns().is_none());
    }

    use a22x_radio_core::modes::n086::{AuthorizedSet, Boundary, Sample, Witness};

    struct SyntheticMode {
        modes: Modes,
        now: u64,
        case: u8,
        log: Vec<&'static str>,
    }

    fn record(id: u64, op: u8, request: u8, value: i32) -> String {
        let (phase, sent, active, received) = if id == 0 {
            (0, 0, 0, 0)
        } else {
            let at = OBS.boot_ns + id * 100;
            (2, at, at + 1, at + 2)
        };
        format!("version=1 slot=1 channel=193 run_ns=9 card_epoch=3 card_event=4 id={id} seq={id} phase={phase} type={op} requested={request} value={value} sent_ns={sent} active_ns={active} received_ns={received} faults=0\n")
    }

    fn sample(line: &str) -> Sample<'_> {
        Sample {
            witness: Witness {
                owner: LINE,
                run_ns: 9,
                card_epoch: 3,
                card_event: 4,
            },
            line: line.as_bytes(),
        }
    }

    impl SyntheticMode {
        fn new(case: u8, prior: i32) -> Self {
            let mut modes = Modes::new(LINE).unwrap();
            let now = OBS.boot_ns + 110;
            modes
                .observe_n086(
                    sample(&record(0, 0, 0, -1)),
                    sample(&record(1, 2, 0, prior)),
                    now,
                    Boundary::InitialOrGet,
                )
                .result
                .unwrap();
            Self {
                modes,
                now,
                case,
                log: vec![],
            }
        }
    }

    impl ModePort for SyntheticMode {
        fn current(&self, _: ModeRequest) -> Option<(&Modes, u64)> {
            Some((&self.modes, self.now))
        }
        fn authorized(&self, _: ModeRequest, _: GetReceipt) -> bool {
            self.case != 1
        }
        fn select(
            &mut self,
            req: ModeRequest,
            base: GetReceipt,
        ) -> std::result::Result<VerifiedSet, ModeFailure> {
            self.log.push("select");
            match self.case {
                2 => return Err(ModeFailure::Rejected),
                3 => return Err(ModeFailure::Unknown),
                _ => {}
            }
            let target = if req.pair == (14, 0) { 11 } else { 75 };
            let grant = AuthorizedSet {
                witness: base.witness,
                serial: req.serial,
                base_id: base.record.id,
                expected: u8::try_from(base.record.value.unwrap()).unwrap(),
                requested: target,
                approved_ns: self.now,
            };
            let ack = record(2, 3, target, 32768);
            let get = record(3, 2, 0, i32::from(target));
            self.now = OBS.boot_ns + 210;
            self.modes
                .observe_set_n086(grant, sample(&ack), self.now)
                .unwrap();
            self.now = OBS.boot_ns + 310;
            let mut proof = self
                .modes
                .verify_set_n086(req.serial, sample(&ack), sample(&get), self.now)
                .unwrap();
            if self.case == 4 {
                proof.set.serial += 1;
            }
            Ok(proof)
        }
        fn save_preference(&mut self, req: ModeRequest, line: &[u8]) -> Result<()> {
            assert_eq!(line, format!("{}\n", req.pair.0).as_bytes());
            self.log.push("save");
            if self.case == 5 {
                return Err(Error::Aborted);
            }
            if self.case == 6 {
                self.now += 6_000_000_000;
            }
            Ok(())
        }
        fn publish(&mut self, req: ModeRequest, actual: Pair) -> Result<()> {
            assert_eq!(req.pair, actual);
            self.log.push("publish");
            Ok(())
        }
    }

    fn mode_cases(mut next: impl FnMut() -> Controller) {
        for case in 0..=7 {
            let mut controller = next();
            let mut port = SyntheticMode::new(case, if case == 7 { 75 } else { 11 });
            let req = ModeRequest {
                owner: LINE,
                serial: 1,
                pair: if case == 7 { (14, 0) } else { (30, 0) },
                save: case != 7,
            };
            let outcome = controller.set_modes(AUTH, req, &mut port);
            match case {
                0 => {
                    assert_eq!(outcome, Ok(()));
                    assert_eq!(port.log, ["select", "save", "publish"]);
                }
                1 => {
                    assert_eq!(outcome, Err(Error::WrongState));
                    assert!(port.log.is_empty());
                }
                2 => {
                    assert_eq!(outcome, Err(Error::Rejected));
                    assert_eq!(port.log, ["select"]);
                }
                7 => {
                    assert_eq!(outcome, Ok(()));
                    assert_eq!(port.log, ["select", "publish"]);
                }
                _ => {
                    assert_eq!(outcome, Err(Error::Aborted));
                    assert_eq!(controller.mode_uncertain(), Some(req));
                    assert_eq!(
                        controller.set_modes(AUTH, ModeRequest { serial: 2, ..req }, &mut port),
                        Err(Error::WrongState)
                    );
                    assert!(!port.log.contains(&"publish"));
                    assert_eq!(port.log.iter().filter(|&&s| s == "select").count(), 1);
                }
            }
        }
        let mut controller = next();
        let mut port = SyntheticMode::new(0, 11);
        for (i, pair) in [(0, 0), (2, 0), (6, 0), (14, 0), (14, 1), (30, 1)]
            .into_iter()
            .enumerate()
        {
            let request = ModeRequest {
                owner: LINE,
                serial: i as u64 + 1,
                pair,
                save: true,
            };
            assert_eq!(
                controller.set_modes(AUTH, request, &mut port),
                Err(Error::Unsupported)
            );
        }
        assert!(port.log.is_empty());
    }

    #[test]
    fn mode_publication_requires_a_fresh_matching_reply_and_successful_optional_save() {
        mode_cases(|| fixture().0);
    }
}
