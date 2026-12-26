//! IMS signaling state for exactly one worker. The worker's Written receipt
//! confirms a private pipe only. No external operation is handed off on a
//! suspended, unverified or expired path.
use super::{
    air, live, rt, scheduler, Binding, Error, Network, Process, Result, Sample, ACTIVE_NS,
};
use crate::engine::ims_ingress::Ingress;
use crate::engine::ims_signaling::Scope;
use a22x_ims_channel_native::registration::{RefreshCompletion, RefreshEnd};
use a22x_ims_line_native::{Line, Retained};
use std::collections::VecDeque;
use std::os::fd::RawFd;
#[path = "ims_cp.rs"]
mod control;
#[path = "ims_handoff.rs"]
mod handoff;
#[path = "ims_cp_issue.rs"]
mod issue;
#[path = "ims_media.rs"]
mod media;
#[cfg(test)]
pub(super) use media::nothing;
#[path = "ims_provider.rs"]
pub(super) mod provider;
#[path = "ims_wire.rs"]
mod wire;
use scheduler::{Dispatch, Feed, Handoff, Record, Transport};
use wire::{CopyOut, Wire};

pub(super) type Ports = live::LivePorts<'static, live::LinuxEntropy, Wires>;

/// The call adapters and registration table are already indexed by slot.
/// An inline reply must use that slot's own active wire and epoch.
pub(in crate::service::ims_live) struct Wires([Wire; 2]);

impl live::Inline for Wires {
    fn submit(
        &mut self,
        key: rt::Key,
        epoch: u64,
        source: live::Source,
        answer: bool,
        packet: &str,
    ) -> rt::Outcome {
        self.0[key.binding.slot as usize].submit(key, epoch, source, answer, packet)
    }
}

/// One scheduler serializes both routes. Return a record to its actual
/// worker even when servicing the other line happened to cause the event.
pub(super) struct Both<'a> {
    pub(super) here: &'a mut Routes,
    pub(super) other: &'a mut Routes,
    pub(super) slot: rt::Slot,
}

impl Both<'_> {
    /// One turn of the common scheduler, which serves both lines. `later`
    /// says that the other line has yet to look at its radio in this pass.
    ///
    /// Until it has, nothing can be done for it, and the scheduler would
    /// refuse in its name what is due just now. On 24.12. at 00:40:20 SIM1
    /// was first after a sleep, and the renewal of SIM2, one hour old, was
    /// refused that way. The worker took it for the end of its registration.
    /// The other line follows in this same pass and runs the turn for both.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn turn(
        &mut self,
        later: bool,
        scheduler: &mut scheduler::Scheduler,
        work: &mut super::Work,
        b: &mut super::Backend,
        ports: &mut Ports,
        circuit: [Option<Binding>; 2],
        at: u64,
    ) -> Result<scheduler::Progress> {
        if later && self.other.unobserved(at) {
            return Ok(scheduler::Progress::default());
        }
        scheduler.turn(work, b, ports, circuit, at, self)
    }

    /// A turn may reserve at most one CP command. The scheduler picks the
    /// queue head, irrespective of which line caused this turn to run.
    pub(super) fn control_owner(&self) -> Result<Option<rt::Slot>> {
        match (
            self.here.control.has_reservation(),
            self.other.control.has_reservation(),
        ) {
            (false, false) => Ok(None),
            (true, false) => Ok(Some(self.slot)),
            (false, true) => Ok(Some(super::peer_slot(self.slot))),
            (true, true) => Err(Error::Protocol),
        }
    }
}

impl Transport for Both<'_> {
    fn needs_observation(&self, work: &super::Work) -> bool {
        self.here.needs_observation(work) || self.other.needs_observation(work)
    }
    fn occupied(&self) -> [bool; 2] {
        let mut lines = [false; 2];
        lines[self.slot as usize] = self.here.wire.occupied();
        lines[super::peer_slot(self.slot) as usize] = self.other.wire.occupied();
        lines
    }
    fn input(&mut self) -> Result<Option<Feed<'_>>> {
        if let Some(first) = self.here.input()? {
            return Ok(Some(first));
        }
        self.other.input()
    }
    fn handoff(&mut self, d: Dispatch) -> Handoff {
        if d.action.stamp.binding != d.notice.binding {
            return Handoff::Rejected;
        }
        if d.action.stamp.binding.slot == self.slot {
            self.here.handoff(d)
        } else {
            self.other.handoff(d)
        }
    }
    fn record(&mut self, record: Record) {
        if record.slot() == self.slot {
            self.here.record(record);
        } else {
            self.other.record(record);
        }
    }
}

/// One admitted line owns the only publication cache. Pump iterations
/// cannot renew an observation's lifetime without a fresh MM sample.
struct Lane {
    owner: Binding,
    worker: u64,
    line: Retained,
    sampled_ns: Option<u64>,
    witness: Option<super::observation::Witness>,
    air: Option<air::Shared>,
}

impl Lane {
    fn network(&self, at: u64) -> Option<Network> {
        let age = at.checked_sub(self.sampled_ns?)?;
        self.line
            .sent()
            .filter(|n| age < ACTIVE_NS && n.lte && n.session.is_some())
    }

    /// Packet access in the current sample. None is not evidence of a loss.
    fn lte(&self, at: u64) -> Option<bool> {
        let age = at.checked_sub(self.sampled_ns?)?;
        self.line
            .sent()
            .filter(|_| age < ACTIVE_NS)
            .map(|network| network.lte)
    }
}

/// Identity of the profile actually installed in Ports. A lease deadline
/// limits access but does not identify a registration change.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Published {
    scope: Scope,
    ticket: u64,
    until: u64,
}

impl Published {
    fn accepted(
        reg: &live::Registration,
        scope: Scope,
        session: live::Session,
        at: u64,
    ) -> Result<(Self, live::ProfileView<'_>)> {
        let (ticket, view) =
            reg.accepted_profile(scope.binding, scope.registration_epoch, session, at)?;
        Ok((
            Self {
                scope,
                ticket: ticket.serial,
                until: view.until_ns,
            },
            view,
        ))
    }

    fn changed_from(self, prior: Self) -> Result<bool> {
        if self == prior {
            return Ok(false);
        }
        if self.scope != prior.scope || self.ticket <= prior.ticket {
            return Err(Error::Stale);
        }
        Ok(true)
    }

    fn current(self, active: &wire::Active, session: live::Session, at: u64) -> bool {
        at < self.until
            && active.available(at)
            && active.live(at) == Some(self.scope)
            && Self::accepted(active.signal.parts().0, self.scope, session, at)
                .is_ok_and(|(value, _)| value == self)
    }

    // Only the owner of the published profile can collect a completed
    // refresh. Registration checks its ticket before transferring the
    // single unused path. Retained dialog paths have independent deadlines.
    fn collect_refresh(
        self,
        owner: Scope,
        poll: impl FnOnce(Binding) -> Result<Option<RefreshCompletion>>,
        release: impl FnOnce(u64),
    ) -> Result<()> {
        if self.scope != owner {
            return Err(Error::Stale);
        }
        if let Some(done) = poll(owner.binding)? {
            if done.result == RefreshEnd::Unknown {
                return Err(Error::Aborted);
            }
            if let Some(path) = done.release_path {
                release(path);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "ims_routes_refresh_tests.rs"]
mod refresh_tests;

pub(super) enum Dial {
    Installed(u64),
    NoLocalMedia(u64),
}

#[derive(Default)]
pub(super) struct Routes {
    now: u64,
    current: Option<Process>,
    lane: Option<Lane>,
    failed: bool,
    outputs: Vec<rt::Output>,
    /// Orders of the message owner, and what the dispatcher says to it.
    messages: VecDeque<rt::service::dispatch::SmsCommand>,
    news: Vec<rt::service::dispatch::sms::engine::Event>,
    control: control::Pending,
    /// The last end of a sound of this line.
    stopped: Option<u64>,
    claims: crate::transport::control::Claims,
    wire: Wire,
    source: handoff::Source,
    access: Option<provider::Access>,
    copy: CopyOut,
    grant: Option<Published>,
    voice: media::Installation,
    ingress: Ingress,
    fds: Vec<RawFd>,
    buffered: bool,
    /// What the dispatcher was refused, for the tests.
    #[cfg(test)]
    declined: Vec<String>,
}

impl Routes {
    pub(super) fn idle(&self) -> bool {
        !self.failed
            && self.current.is_none()
            && self.lane.is_none()
            && self.outputs.is_empty()
            && self.control.idle()
            && self.claims.idle()
            && self.wire.idle()
            && self.grant.is_none()
            && self.voice == media::Installation::Waiting
            && !self.ingress.pending()
    }

    pub(super) fn same_network(&self, worker: u64, sample: &Sample) -> bool {
        !self.failed
            && self
                .current
                .is_some_and(|p| p.accepts(sample.owner(), worker))
            && self.lane.as_ref().is_some_and(|lane| {
                lane.owner == sample.owner()
                    && lane.worker == worker
                    && lane
                        .witness
                        .as_ref()
                        .is_some_and(|w| w.unchanged_for_idle(sample))
            })
    }

    pub(super) fn ports(&self, peer: &Self, slot: rt::Slot) -> Result<Ports> {
        let wires = match slot {
            rt::Slot::One => [self.wire.clone(), peer.wire.clone()],
            rt::Slot::Two => [peer.wire.clone(), self.wire.clone()],
        };
        live::linux(Wires(wires))
    }

    /// An installed media profile is specific to the active registration.
    /// Neither a pump turn nor a refresh extends the radio observation.
    pub(super) fn dial_until(
        &self,
        ports: &Ports,
        p: Process,
        sampled_ns: u64,
        now: u64,
    ) -> Option<Dial> {
        let lane = self.lane.as_ref()?;
        let grant = self.grant?;
        let owner = grant.scope.binding;
        let epoch = grant.scope.registration_epoch;
        let session = lane.network(now)?.session?;
        if self.failed
            || self.current != Some(p)
            || !p.accepts(lane.owner, lane.worker)
            || !p.registered
            || (p.owner, p.registration) != (owner, Some(epoch))
            || p.worker != grant.scope.worker_epoch
            || lane.sampled_ns != Some(sampled_ns)
            || lane.witness.is_none()
            || self.voice == media::Installation::Waiting
            || !ports.usable(owner, epoch)
            || ports.uncertain(owner).is_some()
        {
            return None;
        }
        let end = grant.until.min(sampled_ns.checked_add(ACTIVE_NS)?);
        if now >= end {
            return None;
        }
        let ready = self
            .wire
            .with(|active| Ok(active.accepts_inbound(now) && grant.current(active, session, now)))
            .ok()??;
        if !ready {
            return None;
        }
        match self.voice {
            media::Installation::Installed => Some(Dial::Installed(end)),
            media::Installation::Unavailable => Some(Dial::NoLocalMedia(end)),
            _ => None,
        }
    }

    // Neither a missing media profile nor a non-IMS number grants CS
    // permission. Both must stay behind the same transaction fence.
    pub(super) fn initial_cs_clear(&self) -> bool {
        !self.failed
            && self.control.idle()
            && self.claims.idle()
            && self.outputs.is_empty()
            && !self.ingress.pending()
            && !self.buffered
    }

    /// The way of this lane from its first step to its last.
    pub(super) fn through(&mut self, air: Option<air::Shared>) {
        if let Some(lane) = &mut self.lane {
            self.control.carried_out_here(air.is_some());
            lane.air = air;
        }
    }

    pub(super) fn attach(&mut self, line: Line, worker: u64) -> Result<()> {
        if !self.idle() {
            return Err(Error::InProgress);
        }
        let owner = line.binding();
        let line = Retained::new(line, worker)?;
        handoff::bind(&mut self.source, owner, worker)?;
        self.lane = Some(Lane {
            owner,
            worker,
            line,
            sampled_ns: None,
            witness: None,
            air: None,
        });
        Ok(())
    }

    /// Supply the registration owner before attach binds it to this worker.
    pub(super) fn provide(&mut self, mut access: provider::Access, worker: u64) -> Result<()> {
        if !self.idle() {
            return Err(Error::InProgress);
        }
        // Left over only if the previous attach has failed.
        self.access = None;
        access.bind(&mut self.source, worker)?;
        self.access = Some(access);
        Ok(())
    }

    /// The bearer is offered to the worker only once REGISTER can be built.
    /// A line without an owner keeps its earlier, unavailable behavior.
    pub(super) fn prepared(&self) -> bool {
        self.access.as_ref().is_none_or(provider::Access::ready)
    }

    /// Move packets, SIM answers and timers of the registration owner. A
    /// replaced line closes it for good. A worker which ends leaves a
    /// binding behind, which its owner then withdraws without a dispatcher.
    pub(super) fn drive(
        &mut self,
        process: Option<Process>,
        line: Binding,
        modem: &mut dyn a22x_ims_access::Modem,
    ) -> Result<()> {
        let Some(access) = &self.access else {
            return Ok(());
        };
        let (owner, worker) = access.owner();
        if line != owner {
            access.revoke();
            return Ok(());
        }
        if !process.is_some_and(|p| (p.owner, p.worker) == (owner, worker) && !p.closing()) {
            access.leaving();
        }
        let at = super::now()?;
        let lte = self.lane.as_ref().and_then(|lane| lane.lte(at));
        let air = self.lane.as_ref().and_then(|lane| lane.air.as_ref());
        // The place of the device is its access point, never a cell.
        access.poll(air.map_or(lte, |_| Some(false)), modem)?;
        if let Some(air) = air {
            air.borrow_mut().refused = access.refused();
        }
        Ok(())
    }

    pub(super) fn bearer_released(&self, owner: Binding, worker: u64, now: u64) {
        if let Some(access) = self
            .access
            .as_ref()
            .filter(|a| a.owner() == (owner, worker))
        {
            access.bearer_released(now);
        }
    }

    /// After release. The caller polls it until it has withdrawn.
    pub(super) fn expect_call(&self) {
        if let Some(access) = &self.access {
            access.expect_call();
        }
    }

    pub(super) fn place_pending(&self, now_ns: u64) -> bool {
        self.access
            .as_ref()
            .is_some_and(|access| access.place_pending(now_ns))
    }

    /// Since when an INVITE of this line has no answer at all.
    pub(super) fn unanswered(&self) -> Option<u64> {
        self.access.as_ref()?.unanswered()
    }

    /// See `Agent::give_up`.
    pub(super) fn give_up(&self) -> bool {
        self.access.as_ref().is_some_and(|access| access.give_up())
    }

    pub(super) fn hurry(&self) {
        if let Some(access) = &self.access {
            access.hurry();
        }
    }

    pub(super) fn doubted(&self) -> bool {
        self.access.as_ref().is_some_and(|access| access.doubted())
    }

    pub(super) fn take_unheard(&self) -> bool {
        self.access.as_ref().is_some_and(|a| a.take_unheard())
    }

    pub(super) fn invite_terms(&self, words: &str) {
        if let Some(access) = &self.access {
            access.invite_terms(words);
        }
    }

    pub(super) fn follow(&self, wish: &super::Wish) {
        if let Some(access) = &self.access {
            access.follow(wish);
        }
    }

    /// Hand over what the last turn said about messages of this line.
    pub(super) fn tell(&mut self, work: &mut super::Work, slot: rt::Slot) -> Result<()> {
        let news = self.news();
        if news.is_empty() {
            return Ok(());
        }
        let process = work.ims_process_for(slot)?;
        let Some(p) = self.current.or(process) else {
            return Ok(());
        };
        for event in news {
            // A line which is gone keeps nothing. The network asks again.
            let _ = work.ims_sms_event(p.owner, p.worker, event, self.now);
        }
        Ok(())
    }

    pub(super) fn sms(&self) -> a22x_ims_access::Sms {
        self.access.as_ref().map(|a| a.sms()).unwrap_or_default()
    }

    /// A turn takes one order. The others stay in their queue.
    pub(super) fn messages_free(&self) -> bool {
        self.messages.is_empty() && !self.failed
    }

    #[cfg(test)]
    pub(super) fn has_news(&self) -> bool {
        !self.news.is_empty()
    }

    pub(super) fn message(&mut self, command: rt::service::dispatch::SmsCommand) {
        self.messages.push_back(command);
    }

    pub(super) fn news(&mut self) -> Vec<rt::service::dispatch::sms::engine::Event> {
        std::mem::take(&mut self.news)
    }

    /// What the registration owner has done since the last question.
    pub(super) fn entries(&self) -> Vec<(super::history::Entry, u64)> {
        self.access
            .as_ref()
            .map(provider::Access::entries)
            .unwrap_or_default()
    }

    pub(super) fn take_access(&mut self) -> Option<provider::Access> {
        self.access.take()
    }

    /// The sound has answered a step which still waits for it.
    fn answered(&self) -> bool {
        let air = self.lane.as_ref().and_then(|l| l.air.as_ref());
        air.is_some_and(|a| a.borrow().verdict.is_some()) && self.control.waits()
    }

    pub(super) fn deadline(&self) -> Option<u64> {
        (!self.outputs.is_empty()
            || self.answered()
            || self.ingress.pending()
            || self.buffered
            || self.control.ready())
        .then_some(self.now)
        .into_iter()
        .chain(self.wire.deadline())
        .chain(self.access.as_ref().and_then(provider::Access::deadline))
        .min()
    }

    pub(super) fn interrupt(&mut self, owner: Binding) -> Result<()> {
        self.suspend();
        if self.lane.as_ref().is_some_and(|lane| lane.owner != owner) {
            return Err(Error::Stale);
        }
        if let Some(access) = &self.access {
            access.revoke();
        }
        Ok(())
    }

    pub(super) fn suspend(&mut self) {
        self.control.suspend();
        if let Some(lane) = &mut self.lane {
            lane.sampled_ns = None;
            lane.witness = None;
            lane.line.suspend();
        }
        self.fds.clear();
        self.buffered = false;
        if self.wire.suspend().is_err() {
            self.failed = true;
        }
    }

    /// A line with a client whose last look at the radio is too old to act.
    fn unobserved(&self, at: u64) -> bool {
        self.lane.as_ref().is_some_and(|lane| {
            lane.sampled_ns
                .and_then(|seen| at.checked_sub(seen))
                .is_none_or(|age| age >= ACTIVE_NS)
        })
    }

    pub(super) fn fds(&self) -> &[RawFd] {
        &self.fds
    }

    /// Sockets of the registration owner. They are quiet after its poll.
    pub(super) fn access_fds(&self) -> Vec<RawFd> {
        self.access
            .as_ref()
            .map(provider::Access::fds)
            .unwrap_or_default()
    }

    /// One packet at most per MM iteration. The private pipes and all
    /// pending submissions take precedence over a readable channel.
    pub(super) fn read(&mut self, t: &mut super::Turn<'_>, ports: &mut Ports) -> Result<()> {
        let circuit = t.circuit();
        self.read_one(t.scheduler, t.work, t.b, ports, circuit)
    }

    fn read_one(
        &mut self,
        scheduler: &mut scheduler::Scheduler,
        work: &mut super::Work,
        backend: &mut super::Backend,
        ports: &mut Ports,
        circuit: [Option<Binding>; 2],
    ) -> Result<()> {
        self.fds.clear();
        self.buffered = false;
        if self.failed {
            return Ok(());
        }
        self.wire.with(|active| {
            let at = super::now()?;
            let Some(scope) = active.live(at) else {
                return Ok(());
            };
            if active.pending() || !scheduler.reader_available(work, scope.binding) {
                return Ok(());
            }
            if !self.ingress.pending() {
                if active.accepts_inbound(at) {
                    let b = scope.binding;
                    let line = backend.line(b.slot);
                    if line.owner != b
                        || !line.state.unlocked()
                        || !work.ims_process_for(b.slot)?.is_some_and(|p| {
                            p.accepts(b, scope.worker_epoch)
                                && p.registered
                                && p.registration == Some(scope.registration_epoch)
                        })
                    {
                        return Err(Error::Stale);
                    }
                    let source = self.source.as_mut().ok_or(Error::Rejected)?;
                    // A refused renewal leaves no ticket for a short time.
                    // Without a grant there is only no new stream reader.
                    if let Ok(Some(grant)) = source.inbound(scope, active.session) {
                        let at = super::now()?;
                        if !active.accepts_inbound(at) || active.live(at) != Some(scope) {
                            return Err(Error::Stale);
                        }
                        // A refused grant closes its descriptors. The peer may
                        // fall back to datagrams or try another stream.
                        if let Err(error) = self.ingress.admit(
                            &mut active.signal,
                            Some(scope),
                            active.session,
                            at,
                            grant,
                        ) {
                            crate::engine::ims_ingress::dropped(b, "connection", error);
                            if error == Error::Aborted {
                                return Err(error);
                            }
                        }
                    }
                }
                let at = super::now()?;
                if active.live(at) != Some(scope) {
                    return Ok(());
                }
                self.ingress.read(
                    &mut active.signal,
                    Some(scope),
                    active.session,
                    at,
                    scheduler,
                    work,
                    backend,
                    ports,
                    circuit,
                )?;
            }
            let at = super::now()?;
            let current = active.live(at);
            if current.is_some() {
                let ready =
                    self.ingress
                        .interests(&mut active.signal, current, active.session, at)?;
                self.fds = ready.fds;
                self.buffered = ready.buffered;
            }
            Ok(())
        })?;
        // A response can replace or withdraw the profile during read().
        // Recheck the epoch before any publication in finish().
        let process = self
            .lane
            .as_ref()
            .map(|l| work.ims_process_for(l.owner.slot))
            .transpose()?
            .flatten();
        self.advance(super::now()?, process)
    }

    /// The callback owns one reserved local observation. None means it
    /// could not be issued this turn. Never restore an unrelated receipt.
    pub(super) fn observe(
        &mut self,
        sample: Sample,
        worker: u64,
        home: &str,
        sampled_ns: u64,
        publish: impl FnOnce(Network) -> Result<Option<rt::Receipt>>,
    ) -> Result<()> {
        self.suspend();
        if self.failed {
            // The driver ends this client. The other line goes on.
            return Ok(());
        }
        if sampled_ns == 0 || sampled_ns < self.now {
            return Err(Error::Stale);
        }
        let lane = self.lane.as_mut().ok_or(Error::Stale)?;
        let witness = sample.witness();
        let network = sample.network(&mut lane.line, worker, home)?;
        if lane.line.sent() != Some(network) {
            let Some(receipt) = publish(network)? else {
                lane.line.suspend();
                return Ok(());
            };
            if lane
                .line
                .publish(network, receipt.key, receipt.serial, receipt.delivery)
                .is_err()
            {
                self.failed = true;
                return Err(Error::Aborted);
            }
            self.control.reconfigured();
        }
        lane.sampled_ns = Some(sampled_ns);
        lane.witness = Some(witness);
        Ok(())
    }

    pub(super) fn advance(&mut self, at: u64, process: Option<Process>) -> Result<()> {
        if at < self.now {
            return Err(Error::Stale);
        }
        self.now = at;
        self.current = process;
        if self.failed {
            return Ok(());
        }
        self.control.advanced(process);
        if let Some(lane) = &self.lane {
            if !process.is_some_and(|p| p.accepts(lane.owner, lane.worker)) {
                self.suspend();
            }
        }
        self.wire.update(at, process, self.lane.as_mut())
    }

    fn sync_registration(
        &mut self,
        ports: &mut Ports,
        owner: Option<media::Selected<'_>>,
    ) -> Result<()> {
        let at = super::now()?;
        let network = self
            .lane
            .as_ref()
            .and_then(|lane| lane.network(at))
            .unwrap_or_default();
        let air = self.lane.as_ref().and_then(|lane| lane.air.clone());
        self.wire.with(|active| {
            let (reg, _) = active.signal.parts();
            let scope = active.signal.scope();
            let b = scope.binding;
            let epoch = scope.registration_epoch;
            if let Some(prior) = self.grant.filter(|prior| prior.scope != scope) {
                let old = prior.scope;
                if (old.binding, old.worker_epoch) != (b, scope.worker_epoch)
                    || old.registration_epoch >= epoch
                {
                    return Err(Error::Stale);
                }
                // The worker has closed that epoch and registers again.
                live::close(ports, b, old.registration_epoch)?;
                self.grant = None;
                self.voice = media::Installation::default();
            }
            if reg.epoch() != Some(epoch) {
                if self.grant.is_some() {
                    live::close(ports, b, epoch)?;
                    self.grant = None;
                    self.voice = media::Installation::default();
                }
                return Ok(());
            }
            if !active.available(at) || network.session.is_none() {
                if self.grant.is_some() {
                    live::availability(ports, b, epoch, at, live::Availability::default())?;
                }
                return Ok(());
            }
            let observed = live::Availability {
                network,
                registered: self.current.is_some_and(|p| {
                    p.accepts(b, scope.worker_epoch)
                        && p.registration == Some(epoch)
                        && p.registered
                }),
                cs_return_until_ns: None,
            };
            let session = network.session.ok_or(Error::Stale)?;
            let (next, view) = Published::accepted(reg, scope, session, at)?;
            match self.grant {
                None => {
                    // This is the only point before the worker consumes the
                    // USSI policy. Registered is itself a later publication.
                    let row = owner
                        .as_ref()
                        .filter(|_| air.is_none())
                        .map(|m| m.ussi(scope.worker_epoch, view))
                        .transpose()?
                        .flatten();
                    let checked = super::now()?;
                    if checked < at
                        || !next.current(active, session, checked)
                        || self.lane.as_ref().and_then(|l| l.network(checked)) != Some(network)
                    {
                        return Err(Error::Stale);
                    }
                    live::grant(ports, reg, b, epoch, checked, observed, row.as_slice())?;
                }
                Some(prior) if next.changed_from(prior)? => {
                    live::refresh(ports, reg, b, epoch, at, observed)?
                }
                Some(_) => live::availability(ports, b, epoch, at, observed)?,
            }
            self.grant = Some(next);
            if observed.registered {
                let recheck = || {
                    let at = super::now().ok()?;
                    (next.current(active, session, at)
                        && self.lane.as_ref()?.network(at) == Some(network))
                    .then_some(at)
                };
                if let Some(air) = &air {
                    let sound = air.borrow().sound;
                    self.voice.install_air(ports, view, sound, recheck);
                } else if let Some(owner) = owner {
                    self.voice
                        .install(ports, owner, scope.worker_epoch, view, recheck);
                }
            }
            // A terminated exchange otherwise blocks the next Prepare,
            // including withdrawal. A failed publication or a stale turn
            // must leave it untouched for its owner.
            let checked = super::now()?;
            if checked < at
                || !next.current(active, session, checked)
                || self.lane.as_ref().and_then(|l| l.network(checked)) != Some(network)
            {
                return Ok(());
            }
            let (reg, owner) = active.signal.parts_mut();
            next.collect_refresh(
                Scope::from(&*owner),
                |binding| reg.poll_refresh(binding),
                |path| owner.retire(path),
            )
        })?;
        Ok(())
    }

    #[cfg(test)]
    fn finish(&mut self, ports: &mut Ports) -> Result<()> {
        self.finish_turn(ports, None)
    }

    pub(super) fn finish_selected(
        &mut self,
        ports: &mut Ports,
        turn: &super::Turn<'_>,
        running: Option<&super::Running>,
    ) -> Result<()> {
        if running.is_none() && self.lane.is_some() {
            return Err(Error::Stale);
        }
        let owner = running.map(|running| media::Selected { running, turn });
        self.finish_turn(ports, owner)
    }

    fn finish_turn(&mut self, ports: &mut Ports, owner: Option<media::Selected<'_>>) -> Result<()> {
        if self.failed {
            self.outputs.clear();
            return Ok(());
        }
        for output in self.outputs.drain(..) {
            ports.observe(&output)?;
        }
        self.sync_registration(ports, owner)
    }

    /// The last words of its calls, through sockets which are still open. The
    /// registration owner has to pass them on at once: with the service gone
    /// there is no later turn.
    pub(super) fn farewell(
        &self,
        words: &[String],
        modem: &mut dyn a22x_ims_access::Modem,
    ) -> Result<()> {
        self.wire.farewell(words, super::now()?);
        match &self.access {
            Some(access) => access.poll(None, modem),
            None => Ok(()),
        }
    }

    /// This line lost its order or its certainty. Only the end of its client
    /// and `abandon` make it usable again.
    pub(super) fn failed(&self) -> bool {
        self.failed
    }

    /// After the end of a client in doubt: forget what it had open, then
    /// release as usual.
    pub(super) fn abandon(
        &mut self,
        b: Binding,
        worker: u64,
        io: &mut crate::transport::Transport,
        ports: &mut Ports,
    ) -> Result<()> {
        self.claims.abandon(io)?;
        self.wire.abandon()?;
        if let Some(key) = ports.uncertain(b) {
            ports.reconcile(key, rt::Outcome::Rejected)?;
        }
        self.control = control::Pending::default();
        self.outputs.clear();
        self.messages.clear();
        self.failed = false;
        self.release(b, worker, ports)
    }

    pub(super) fn release(&mut self, b: Binding, worker: u64, ports: &mut Ports) -> Result<()> {
        if self.failed
            || !self.claims.idle()
            || !self.control.idle()
            || !self.outputs.is_empty()
            || ports.uncertain(b).is_some()
            || self
                .grant
                .is_some_and(|g| (g.scope.binding, g.scope.worker_epoch) != (b, worker))
            || self
                .current
                .is_some_and(|p| (p.owner, p.worker) != (b, worker))
            || self
                .lane
                .as_ref()
                .is_some_and(|lane| (lane.owner, lane.worker) != (b, worker))
        {
            return Err(Error::Aborted);
        }
        self.wire.release()?;
        self.source = None;
        self.control = control::Pending::default();
        self.copy = CopyOut::default();
        self.ingress = Ingress::default();
        self.fds.clear();
        self.buffered = false;
        if let Some(grant) = self.grant {
            live::close(ports, b, grant.scope.registration_epoch)?;
            self.grant = None;
            self.voice = media::Installation::default();
        }
        live::next_client(ports, b)?;
        self.current = None;
        self.lane = None;
        Ok(())
    }
}

impl Transport for Routes {
    fn needs_observation(&self, work: &super::Work) -> bool {
        // One read may change worker readiness or the registration epoch.
        // Re-evaluate the exact MM process and lane before taking that
        // reservation. Queue::deadline_ns schedules an immediate turn.
        self.current.is_some_and(|p| {
            !p.closing()
                && work.ims_process_for(p.owner.slot).is_ok_and(|state| {
                    state.is_some_and(|fresh| {
                        fresh.accepts(p.owner, p.worker)
                            && (!p.ready || p.registration != fresh.registration)
                    })
                })
        })
    }

    fn input(&mut self) -> Result<Option<Feed<'_>>> {
        if self.failed {
            return Ok(None);
        }
        if self.control.ready() {
            return Ok(self.control.input_for(self.current, self.lane.as_ref()));
        }
        let at = super::now()?;
        if self.ingress.pending() {
            let current = self.wire.with(|a| Ok(a.live(at)))?.flatten();
            return match self.ingress.input(current, at) {
                Err(Error::Timeout | Error::Stale) => Ok(None),
                result => result,
            };
        }
        // Only between two packets: the wire takes no request beside one.
        if self.wire.with(|a| Ok(!a.pending()))? == Some(true) {
            if let (Some(p), Some(command)) = (self.current, self.messages.pop_front()) {
                return Ok(Some(Feed::Sms {
                    binding: p.owner,
                    command,
                }));
            }
        }
        self.wire
            .input(at, &mut self.copy, &mut self.source, self.lane.as_mut())
    }
    fn handoff(&mut self, dispatch: Dispatch) -> Handoff {
        let Some(lane) = self.lane.as_ref().filter(|_| !self.failed) else {
            return Handoff::Rejected;
        };
        let Some(p) = self.current.filter(|p| p.accepts(lane.owner, lane.worker)) else {
            return Handoff::Rejected;
        };
        let Ok(at) = super::now() else {
            return Handoff::Rejected;
        };
        match self.control.handoff(dispatch, p, lane) {
            Ok(Some(d)) => self.wire.handoff(d, p, lane, at),
            Ok(None) => Handoff::Submitted,
            Err(_why) => {
                #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
                eprintln!(
                    "a22x-modemd: IMS SIM{} action not handed over {_why:?}",
                    lane.owner.slot.number()
                );
                Handoff::Rejected
            }
        }
    }
    fn record(&mut self, record: Record) {
        if self.claims.observe(&record).is_err()
            || self.control.observe(&record).is_err()
            || super::now()
                .and_then(|at| self.wire.observe(&record, at))
                .is_err()
        {
            self.failed = true;
        }
        match record {
            Record::Unknown(_) => self.failed = true,
            Record::Notice(e) => match e.notice.kind {
                rt::NoticeKind::Action(output @ rt::Output::SdpVersion { .. }) => {
                    if self.outputs.len() >= 32 {
                        self.failed = true;
                    } else {
                        self.outputs.push(output);
                    }
                }
                rt::NoticeKind::Action(rt::Output::Sms(event)) => self.news.push(event),
                rt::NoticeKind::Action(rt::Output::InlineReceipt {
                    outcome: rt::Outcome::Unknown,
                    ..
                }) => self.failed = true,
                // Why the dispatcher refused a step. A dialog is a small
                // number, everything else is one of our own names.
                #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
                rt::NoticeKind::Action(rt::Output::Declined(why)) => eprintln!(
                    "a22x-modemd: IMS SIM{} {:?} refused {:?}",
                    e.notice.binding.slot.number(),
                    why.source,
                    why.error
                ),
                #[cfg(test)]
                rt::NoticeKind::Action(rt::Output::Declined(why)) => {
                    self.declined
                        .push(format!("{:?} {:?}", why.source, why.error));
                }
                rt::NoticeKind::Failed { .. } => self.suspend(),
                _ => {}
            },
            Record::Rejected(_stamp, _why) => {
                #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
                if _stamp.route == crate::engine::ims_adapter::Route::Execute {
                    eprintln!(
                        "a22x-modemd: IMS SIM{} action refused in the queue {_why:?}",
                        _stamp.binding.slot.number()
                    );
                }
            }
            Record::Complete(_) => {}
        }
    }
}

#[cfg(test)]
#[path = "ims_routes_tests.rs"]
mod tests;
