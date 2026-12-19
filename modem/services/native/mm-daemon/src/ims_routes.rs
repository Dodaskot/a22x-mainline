//! IMS signaling state for exactly one worker. The worker's Written receipt
//! confirms a private pipe only. No external operation is handed off on a
//! suspended, unverified or expired path.
use super::{live, rt, scheduler, Binding, Error, Network, Process, Result, Sample, ACTIVE_NS};
use crate::engine::ims_ingress::Ingress;
use crate::engine::ims_signaling::Scope;
use a22x_ims_channel_native::registration::{RefreshCompletion, RefreshEnd};
use a22x_ims_line_native::{Line, Retained};
use std::os::fd::RawFd;
#[path = "ims_cp.rs"]
mod control;
#[path = "ims_handoff.rs"]
mod handoff;
#[path = "ims_cp_issue.rs"]
mod issue;
#[path = "ims_media.rs"]
mod media;
#[path = "ims_provider.rs"]
pub(super) mod provider;
#[path = "ims_wire.rs"]
mod wire;
use scheduler::{Dispatch, Feed, Handoff, Record, Transport};
use wire::{CopyOut, Wire};

pub(super) type Ports = live::LivePorts<'static, live::LinuxEntropy, Wire>;

/// One admitted line owns the only publication cache. Pump iterations
/// cannot renew an observation's lifetime without a fresh MM sample.
struct Lane {
    owner: Binding,
    worker: u64,
    line: Retained,
    sampled_ns: Option<u64>,
    witness: Option<super::observation::Witness>,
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
    control: control::Pending,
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

    pub(super) fn ports(&self) -> Result<Ports> {
        live::linux(self.wire.clone())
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
        access.poll(lte, modem)
    }

    /// After release. The caller polls it until it has withdrawn.
    pub(super) fn take_access(&mut self) -> Option<provider::Access> {
        self.access.take()
    }

    pub(super) fn deadline(&self) -> Option<u64> {
        (!self.outputs.is_empty()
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
                        || !work.ims_process()?.is_some_and(|p| {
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
                        match self.ingress.admit(
                            &mut active.signal,
                            Some(scope),
                            active.session,
                            at,
                            grant,
                        ) {
                            Err(Error::Aborted) => return Err(Error::Aborted),
                            // The descriptors are closed with the grant. The
                            // peer falls back to datagrams or tries again.
                            _ => {}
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
        self.advance(super::now()?, work.ims_process()?)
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
            return Err(Error::Aborted);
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
        }
        lane.sampled_ns = Some(sampled_ns);
        lane.witness = Some(witness);
        Ok(())
    }

    pub(super) fn advance(&mut self, at: u64, process: Option<Process>) -> Result<()> {
        if self.failed {
            return Err(Error::Aborted);
        }
        if at < self.now {
            return Err(Error::Stale);
        }
        self.now = at;
        self.current = process;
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
                if let Some(owner) = owner {
                    self.voice
                        .install(ports, owner, scope.worker_epoch, view, || {
                            let at = super::now().ok()?;
                            (next.current(active, session, at)
                                && self.lane.as_ref()?.network(at) == Some(network))
                            .then_some(at)
                        });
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
            return Err(Error::Aborted);
        }
        for output in self.outputs.drain(..) {
            ports.observe(&output)?;
        }
        self.sync_registration(ports, owner)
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
                && work.ims_process().is_ok_and(|state| {
                    state.is_some_and(|fresh| {
                        fresh.accepts(p.owner, p.worker)
                            && (!p.ready || p.registration != fresh.registration)
                    })
                })
        })
    }

    fn input(&mut self) -> Result<Option<Feed<'_>>> {
        if self.failed {
            return Err(Error::Aborted);
        }
        if self.control.ready() {
            return Ok(self.control.input());
        }
        let at = super::now()?;
        if self.ingress.pending() {
            let current = self.wire.with(|a| Ok(a.live(at)))?.flatten();
            return match self.ingress.input(current, at) {
                Err(Error::Timeout | Error::Stale) => Ok(None),
                result => result,
            };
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
            Err(_) => Handoff::Rejected,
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
                rt::NoticeKind::Action(rt::Output::InlineReceipt {
                    outcome: rt::Outcome::Unknown,
                    ..
                }) => self.failed = true,
                rt::NoticeKind::Failed { .. } => self.suspend(),
                _ => {}
            },
            Record::Complete(_) | Record::Rejected(..) => {}
        }
    }
}

#[cfg(test)]
#[path = "ims_routes_tests.rs"]
mod tests;
