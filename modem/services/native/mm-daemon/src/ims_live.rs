//! The paired MM service owns one selected IMS worker. Data polling updates
//! HOME first. Network observations and USSI use that same MM turn. No
//! preference, CP response or session is inferred from a UI property.
use crate::{
    admission::{service::Preferences, Admission},
    data,
    engine::{
        ims_scheduler::{
            self as scheduler,
            interface::{self, Interface},
            Scheduler,
        },
        ims_ussd,
        ims_work::Process,
        Work,
    },
    source::{Lines, Source},
};
use a22x_ims_line_native::Network;
use a22x_ims_live_ports as live;
use a22x_ims_runtime::{self as rt, Binding, Decision, Demand, Error, Slot};
use a22x_profile_service::Home;
use a22x_telephony::backend::Backend;
use dbus::blocking::Connection;

#[path = "ims_observation.rs"]
mod observation;
use observation::{Check, Sample};
#[path = "ims_routes.rs"]
mod routes;
use routes::{Ports, Routes};

type Result<T> = std::result::Result<T, Error>;
// Poll slow external preferences and radio snapshots independently of the
// D-Bus traffic rate. Timers, cancellations and private FDs stay immediate.
const IDLE_NS: u64 = 1_000_000_000;
const ACTIVE_NS: u64 = 150_000_000;

pub(super) struct Turn<'a> {
    pub(super) policy: &'a Admission,
    pub(super) bus: &'a Connection,
    pub(super) source: &'a Source,
    pub(super) lines: Lines,
    pub(super) bindings: [Option<Binding>; 2],
    pub(super) data: &'a mut data::Controller,
    pub(super) operators: &'a mut super::operator_display::Operators,
    pub(super) b: &'a mut Backend,
    pub(super) work: &'a mut Work,
    pub(super) scheduler: &'a mut Scheduler,
}

impl Turn<'_> {
    fn home(&self, owner: Binding) -> Option<Home> {
        match owner.slot {
            Slot::One => self.data.primary_home(owner),
            Slot::Two => self.data.secondary_home_kept(owner),
        }
    }

    fn circuit(&self) -> [Option<Binding>; 2] {
        Slot::ALL.map(|s| {
            let i = s as usize;
            self.bindings[i].filter(|b| {
                self.b.line(s).owner == *b
                    && self.b.line(s).state.unlocked()
                    && self.lines[i].is_some_and(|r| r.circuit)
            })
        })
    }

    fn selection(&self) -> Option<Selection> {
        if !self.policy.operational() {
            return None;
        }
        let prefs = self.policy.profile.ims_preferences().ok()?;
        let owner = self.bindings[prefs.selected as usize]?;
        if owner.slot != prefs.selected
            || owner.generation == 0
            || self.b.line(owner.slot).owner != owner
            || !self.b.line(owner.slot).state.unlocked()
            || !prefs.switch_on
            || prefs.radio_blocked
        {
            return None;
        }
        let home = self.home(owner)?;
        Some(Selection { owner, home, prefs })
    }

    /// The conditions of `can_start` which do not hold, as a bit mask.
    #[cfg(all(feature = "service", not(test)))]
    fn busy_parts(&mut self) -> u32 {
        let parts = [
            !self.scheduler.idle(self.work),
            self.work.ims_voice_pending(self.b),
            !self.work.profile_idle(self.b),
            !self.work.io().is_ok_and(|io| io.journal_idle().is_ok()),
            !self.policy.operational(),
        ];
        let own = (0..)
            .zip(parts)
            .fold(0, |m, (bit, busy)| m | u32::from(busy) << bit);
        own | self.data.busy_parts() << 8
    }

    fn can_start(&mut self) -> bool {
        self.scheduler.idle(self.work)
            && !self.work.ims_voice_pending(self.b)
            && self.work.profile_idle(self.b)
            && self.data.retiring_idle()
            && !now().is_ok_and(|at| self.data.lane_moving(at))
            && self.work.io().is_ok_and(|io| io.journal_idle().is_ok())
            && self.policy.operational()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Selection {
    owner: Binding,
    home: Home,
    prefs: Preferences,
}

struct Running {
    selection: Selection,
    worker: u64,
    plan: std::sync::Arc<live::DialPlan>,
}

impl Running {
    fn current(&self, process: Process, selected: Option<Selection>) -> bool {
        process.owner == self.selection.owner
            && process.worker == self.worker
            && selected == Some(self.selection)
            && !process.closing()
    }
}

#[derive(Default)]
pub(super) struct Driver {
    iface: Interface,
    iface_lost: bool,
    primary: interface::primary::Monitor,
    running: Option<Running>,
    ports: Option<Ports>,
    routes: Routes,
    /// The last worker has ended, its binding is still being withdrawn. The
    /// Contact of a next registration is the same, so it has to wait.
    leaving: Option<routes::provider::Access>,
    next_sample: u64,
    /// Since when the running client has had no usable sample.
    unseen: Option<u64>,
    last_turn: u64,
    /// The last described state, so that only a change is written down.
    #[cfg(all(feature = "service", not(test)))]
    iface_told: String,
    #[cfg(all(feature = "service", not(test)))]
    start_told: String,
    #[cfg(all(feature = "service", not(test)))]
    told: Option<(bool, bool, bool, bool, bool, u32)>,
}

fn demand(sample: &Sample, interface_busy: bool, voice_busy: bool) -> Demand {
    Demand {
        selected: true,
        switch_on: true,
        radio_blocked: false,
        sim_ready: sample.ready(),
        standalone_call: voice_busy,
        interface_helper: interface_busy,
        interface_retry: false,
        sim2_ready: sample.connected(),
    }
}

/// A refused head uses up its turn and leaves a refusal record. That is the
/// normal end of an action whose epoch, worker or deadline is over, such as
/// the cleanup after a failed registration. It must not end the service.
/// How long a running client goes on without a usable radio sample.
const UNSEEN_NS: u64 = 8_000_000_000;

/// Name the step of a VoLTE turn that ended. Fixed labels only.
fn step<T>(label: &str, result: Result<T>) -> Result<T> {
    #[cfg(all(feature = "service", not(test)))]
    if let Err(e) = &result {
        if !matches!(e, Error::InProgress) {
            eprintln!("a22x-modemd: IMS step {label} {e:?}");
        }
    }
    #[cfg(any(not(feature = "service"), test))]
    let _ = label;
    result
}

fn settled(turn: Result<scheduler::Progress>) -> Result<()> {
    match turn {
        Ok(_) | Err(Error::Stale | Error::WrongState | Error::Timeout) => Ok(()),
        Err(error) => Err(error),
    }
}

fn now() -> Result<u64> {
    Ok(rt::clock()?.boot_ns)
}

/// The next regular sample, unless a steady client leaves it to a turn.
fn pace(next_sample: u64, steady: bool) -> Option<u64> {
    (next_sample != 0 && !steady).then_some(next_sample)
}

impl Driver {
    pub(super) fn sec(&mut self, event: &crate::transport::Event) {
        self.routes.sec(event);
    }

    pub(super) fn fds(&self) -> impl Iterator<Item = std::os::fd::RawFd> + '_ {
        let access = self.routes.access_fds();
        let leaving = self.leaving.iter().flat_map(|a| a.fds());
        self.routes
            .fds()
            .iter()
            .copied()
            .chain(access)
            .chain(leaving)
    }

    pub(super) fn idle(&self) -> bool {
        self.running.is_none() && self.iface.idle() && self.routes.idle() && self.leaving.is_none()
    }

    pub(super) fn deadline(&self) -> Option<u64> {
        self.timers(pace(self.next_sample, false))
    }

    /// The deadline a left-out turn must still keep. Every turn samples a
    /// running client again, so its 150 ms sample is a pace, not a timer.
    /// While the client is steady it waits for the next regular turn; the
    /// worker's descriptors, the radio counters and its own timers still
    /// get a turn at once. A sample that has gone missing keeps the pace.
    pub(super) fn rest_deadline(&self) -> Option<u64> {
        let steady = self.running.is_some()
            && self.unseen.is_none()
            && self.iface.idle()
            && self.leaving.is_none();
        self.timers(pace(self.next_sample, steady))
    }

    fn timers(&self, sample: Option<u64>) -> Option<u64> {
        self.iface
            .deadline_ns()
            .into_iter()
            .chain(sample)
            .chain(self.routes.deadline())
            .chain(self.leaving.as_ref().and_then(|a| a.deadline()))
            .min()
    }

    pub(super) fn interrupt(&mut self, work: &mut Work, b: &Backend, owner: Binding) -> Result<()> {
        work.volte_clear();
        self.next_sample = 0;
        if self.iface.holds(owner) {
            let mut gate = interface::Guard::new(work, b, |_, _, _, _| Err(Error::Stale));
            self.iface.interrupt(&mut gate)?;
        }
        if self
            .running
            .as_ref()
            .is_some_and(|r| r.selection.owner == owner)
        {
            self.routes.interrupt(owner)?;
        }
        if let Some(access) = self.leaving.take_if(|a| a.owner().0 == owner) {
            access.revoke();
        }
        Ok(())
    }

    /// Keep a single owner while the previous process drains, even when
    /// the setting has already changed to the other slot.
    fn stop(t: &mut Turn<'_>, process: Process) -> Result<()> {
        t.work.ims_ussd_reset(process.owner, process.worker)?;
        if process.closing() {
            return Ok(());
        }
        let current = t.b.line(process.owner.slot).owner;
        match t.work.ims_decision(t.b, current, Demand::default())? {
            Decision::Stop(old) | Decision::Revoke(old) if old == process.owner => {
                t.work.ims_update(t.b, current, Demand::default())?;
                Ok(())
            }
            Decision::Wait(rt::Wait::Draining) => Ok(()),
            _ => Err(Error::Stale),
        }
    }

    fn interface(
        &mut self,
        t: &mut Turn<'_>,
        check: Option<&Check<'_>>,
        sample: Option<&Sample>,
    ) -> Result<bool> {
        let active = !self.iface.idle();
        let current = sample.and_then(Sample::interface);
        let mut gate = interface::Guard::new(t.work, t.b, |io, before, finishing, action| {
            check
                .ok_or(Error::Stale)?
                .confirm_interface(io, before, finishing, action)
        });
        if t.policy.operational() && check.is_some() && current.is_some() {
            gate = gate.with_pdn(&t.policy.profile);
        }
        let result = self
            .iface
            .turn(now()?, current, &t.policy.profile, &mut gate);
        if self.iface.fault() {
            if matches!(result, Err(Error::Aborted)) {
                return Err(Error::Aborted);
            }
            // SIM2 stays without IMS in this run. Calls, messages and data
            // over the ordinary services go on.
            if !std::mem::replace(&mut self.iface_lost, true) {
                crate::note("SIM2 IMS interface given up");
                // The step and its end, without any address.
                #[cfg(all(feature = "service", not(test)))]
                eprintln!(
                    "a22x-modemd: SIM2 IMS step {:?} after {:?} exit {:?}",
                    result.as_ref().err(),
                    self.iface.last_action(),
                    self.iface.last_exit()
                );
            }
            return Ok(false);
        }
        // A refused step is tried again. Write each new reason down once.
        #[cfg(all(feature = "service", not(test)))]
        {
            let outcome = format!("{result:?} after {:?}", self.iface.last_action());
            if self.iface_told != outcome {
                eprintln!("a22x-modemd: SIM2 IMS interface {outcome}");
                self.iface_told = outcome;
            }
        }
        match result {
            Ok(interface::Step::Ready) => Ok(!active),
            Ok(_) => Ok(false),
            Err(Error::InProgress | Error::Stale | Error::Rejected) if !active => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// A start which has to wait names its reason once.
    fn refused(&mut self, part: &'static str, why: &dyn std::fmt::Debug) {
        #[cfg(all(feature = "service", not(test)))]
        {
            let text = format!("{part} {why:?}");
            // A cooldown carries its own time, which differs each time.
            if self.start_told != text {
                eprintln!("a22x-modemd: IMS client waits: {text}");
                self.start_told = text;
            }
        }
        #[cfg(any(not(feature = "service"), test))]
        let _ = (part, why);
    }

    fn start(
        &mut self,
        t: &mut Turn<'_>,
        selection: Selection,
        check: &Check<'_>,
        sample: &Sample,
    ) -> Result<()> {
        let owner = selection.owner;
        if !t.can_start() || !self.idle() || sample.owner() != owner {
            return Ok(());
        }
        let request = demand(sample, !self.iface.idle(), t.work.ims_voice_pending(t.b));
        let decision = t.work.ims_decision(t.b, owner, request)?;
        if decision != Decision::Start {
            self.refused("decision", &decision);
            return Ok(());
        }
        let profile = &t.policy.profile;
        // A missing IMS-only dependency must not take down CS, data or SMS.
        let Ok(line) =
            profile.ims_line_checked(owner, selection.home.as_str(), selection.prefs, || {
                t.selection().map(|s| (s.owner, s.home, s.prefs))
            })
        else {
            self.refused("line", &());
            return Ok(());
        };
        let Ok(access) = routes::provider::Access::linux(&line, selection.home.as_str(), now()?)
        else {
            self.refused("access", &());
            return Ok(());
        };
        // Failure here can mean a revoked file seal. Never create an
        // unowned table to replace this owner's admitted snapshot.
        let Some(plan) = t.operators.refresh(t.data).cloned() else {
            self.refused("operators", &());
            return Ok(());
        };
        let (config, _helper) = if owner.slot == Slot::One {
            let Some(pair) = self
                .primary
                .prepare(owner, now()?, sample.primary_link(), profile)?
            else {
                return Ok(());
            };
            pair
        } else {
            let Ok(config) = profile.ims_worker_for(owner.slot, true) else {
                self.refused("program", &());
                return Ok(());
            };
            let Ok(helper) = profile.ims_net_for(owner.slot) else {
                return Ok(());
            };
            (config, helper)
        };
        if self.ports.is_none() {
            let Ok(ports) = self.routes.ports() else {
                self.refused("ports", &());
                return Ok(());
            };
            self.ports = Some(ports);
        }
        let circuit = t.circuit();
        let ports = self.ports.as_mut().ok_or(Error::Protocol)?;
        live::install_plan(ports, std::sync::Arc::clone(&plan));
        ports.advance(now()?)?;
        let witness = sample.witness();
        let worker = t.work.ims_attach_reserved(
            t.b,
            t.scheduler,
            owner,
            request,
            config,
            ports,
            circuit,
            |io, b| witness.confirm(check, io, b),
        )?;
        self.routes.provide(access, worker)?;
        self.routes.attach(line, worker)?;
        self.unseen = None;
        self.running = Some(Running {
            selection,
            worker,
            plan,
        });
        self.next_sample = 0;
        Ok(())
    }

    fn observe(
        &mut self,
        t: &mut Turn<'_>,
        current: Process,
        check: &Check<'_>,
        sample: Sample,
        sampled_ns: u64,
    ) -> Result<()> {
        let Some(r) = &self.running else {
            return Err(Error::Stale);
        };
        let owner = sample.owner();
        if !current.accepts(owner, r.worker) || !self.routes.prepared() {
            return Ok(());
        }
        let witness = sample.witness();
        let result = self.routes.observe(
            sample,
            current.worker,
            r.selection.home.as_str(),
            sampled_ns,
            |network| {
                if !t.scheduler.journal().idle()
                    || t.scheduler.holds(owner)
                    || t.work.io()?.journal_idle().is_err()
                {
                    return Ok(None);
                }
                t.work
                    .ims_observe_reserved(
                        t.b,
                        t.scheduler,
                        owner,
                        rt::Observation::Network(network),
                        |io, b| witness.confirm(check, io, b),
                    )
                    .map(Some)
            },
        );
        match result {
            Err(Error::Stale | Error::Rejected | Error::InvalidArgs) => Self::stop(t, current),
            other => other,
        }
    }

    fn drive(&mut self, t: &mut Turn<'_>) -> Result<()> {
        if let Some(access) = &self.leaving {
            let (owner, _) = access.owner();
            if t.b.line(owner.slot).owner == owner && access.leaving() {
                access.poll(None, &mut routes::provider::Port::new(t, owner))?;
            } else {
                access.revoke();
                self.leaving = None;
            }
        }
        let Some(owner) = self.running.as_ref().map(|r| r.selection.owner) else {
            return Ok(());
        };
        let process = t.work.ims_process()?;
        let line = t.b.line(owner.slot).owner;
        self.routes
            .drive(process, line, &mut routes::provider::Port::new(t, owner))
    }

    // A turn that has entered drain may only wait for the original worker.
    // Even apparently healthy USSI updates would consult an invalid owner.
    fn pump(&mut self, t: &mut Turn<'_>) -> Result<bool> {
        if t.work.ims_drain_failed(t.b, t.scheduler)? {
            return Ok(true);
        }
        let driven = self.drive(t);
        step("drive", driven)?;
        let Some(ports) = &mut self.ports else {
            if !t.scheduler.idle(t.work) {
                return Err(Error::Protocol);
            }
            return Ok(false);
        };
        let at = now()?;
        ports.advance(at)?;
        self.routes.advance(at, t.work.ims_process()?)?;
        let circuit = t.circuit();
        let result = t
            .scheduler
            .turn(t.work, t.b, ports, circuit, at, &mut self.routes);
        if t.work.ims_drain_failed(t.b, t.scheduler)? {
            return Ok(true);
        }
        step("turn", settled(result))?;
        let process = step("process", t.work.ims_process())?;
        step("advance", self.routes.advance(now()?, process))?;
        let sent = self.routes.submit_control(t, ports, self.running.as_ref());
        step("control", sent)?;
        step("read", self.routes.read(t, ports))?;
        let done = self.routes.finish_selected(ports, t, self.running.as_ref());
        step("finish", done)?;
        // Requests of this turn leave now, not with the next event.
        self.drive(t)?;
        if t.work.ims_process()?.is_none() && t.scheduler.idle(t.work) {
            if let (Some(old), Some(ports)) = (&self.running, &mut self.ports) {
                #[cfg(all(feature = "service", not(test)))]
                eprintln!(
                    "a22x-modemd: IMS client ended {:?}",
                    t.work.ims_exit(old.selection.owner, old.worker)
                );
                self.routes
                    .release(old.selection.owner, old.worker, ports)?;
                self.leaving = self.routes.take_access().filter(|a| a.leaving());
                self.running = None;
                self.next_sample = 0;
            }
        }
        Ok(false)
    }

    fn update_ussi(
        &self,
        t: &mut Turn<'_>,
        at: u64,
        selected: Option<Selection>,
        act: Option<u32>,
    ) -> Result<()> {
        let current = t.work.ims_process()?;
        let stamp = now()?;
        let sample = selected.map(|s| {
            let owner = s.owner;
            let states = t.data.ims_connectivity(owner, stamp);
            let process = current.filter(|p| p.owner == owner);
            ims_ussd::Observation {
                owner,
                observed_ns: at,
                valid_until_ns: at.saturating_add(ACTIVE_NS),
                enabled: Some(s.prefs.switch_on && !s.prefs.radio_blocked),
                stopping: process.map(Process::closing),
                pending_end: Some(t.work.ims_voice_pending(t.b)),
                connected: states.map(|(c, _)| c),
                switching: states.map(|(_, off)| off),
                act,
            }
        });
        t.work.ims_ussd_poll(t.b, sample)?;
        Ok(())
    }

    /// Once the daemon is stopping, only finish the original workers.
    /// A preference or a due network sample cannot start a second lane.
    pub(super) fn shutdown(&mut self, mut t: Turn<'_>, begin: bool) -> Result<bool> {
        if begin {
            t.work.volte_clear();
            self.next_sample = 0;
            if !self.iface.idle() {
                return Err(Error::InProgress);
            }
            if let Some(p) = t.work.ims_process()? {
                self.routes.suspend();
                t.work.ims_ussd_reset(p.owner, p.worker)?;
            }
            t.work.ims_shutdown()?;
        }
        if self.pump(&mut t)? {
            return Ok(false);
        }
        Ok(self.idle() && t.scheduler.idle(t.work))
    }

    pub(super) fn poll(&mut self, mut t: Turn<'_>) -> Result<()> {
        // A failed read, a draining worker and a skipped turn all invalidate
        // the previous observation. Existing calls keep their owner.
        t.work.volte_clear();
        let at = now()?;
        if at == 0 || at < self.last_turn {
            return Err(Error::Stale);
        }
        self.last_turn = at;
        if t.work.ims_drain_failed(t.b, t.scheduler)? {
            return Ok(());
        }
        let current = t.work.ims_process()?;
        if current.is_none() && self.idle() && !t.policy.operational() {
            self.next_sample = 0;
            return Ok(());
        }
        let due = self.next_sample <= at || self.iface.deadline_ns().is_some_and(|when| when <= at);
        if !due && current.is_none() && self.idle() && t.scheduler.idle(t.work) {
            return Ok(());
        }
        if !due {
            if let Some(p) = current.filter(|p| p.closing() || !p.ready) {
                if p.closing() {
                    t.work.ims_ussd_reset(p.owner, p.worker)?;
                }
                return self.pump(&mut t).map(|_| ());
            }
        }
        self.next_sample = at.saturating_add(if current.is_some() {
            ACTIVE_NS
        } else {
            IDLE_NS
        });
        let selected = t.selection();
        let check = selected.map(|s| Check {
            policy: t.policy,
            bus: t.bus,
            source: t.source,
            lines: t.lines,
            prefs: s.prefs,
        });
        let sample = check
            .as_ref()
            .zip(selected)
            .and_then(|(c, s)| c.read(s.owner).ok());
        let radio = sample.as_ref().and_then(|s| Some((s.owner(), s.act()?)));
        let ready = sample.as_ref().is_some_and(Sample::ready);
        #[cfg(all(feature = "service", not(test)))]
        {
            let state = (
                selected.is_some(),
                sample.is_some(),
                ready,
                current.is_some(),
                self.iface.idle(),
                t.busy_parts(),
            );
            if self.told != Some(state) {
                self.told = Some(state);
                let bound = t.bindings.map(|b| b.is_some());
                let home =
                    Slot::ALL.map(|s| t.bindings[s as usize].is_some_and(|b| t.home(b).is_some()));
                eprintln!(
                    "a22x-modemd: IMS line selected={} sample={} ready={} client={} idle={} busy={:#x} bound={bound:?} home={home:?}",
                    state.0, state.1, state.2, state.3, state.4, state.5
                );
            }
        }
        match current {
            Some(p) => {
                if !self.iface.idle() {
                    return Err(Error::Aborted);
                }
                let same = self
                    .running
                    .as_ref()
                    .is_some_and(|r| r.current(p, selected));
                // One torn sample, or a moment between two cells, is no end
                // of the registration. Nothing is observed or published in
                // the meantime, and the worker's own lease goes on running.
                self.unseen = match (ready, self.unseen) {
                    (true, _) => None,
                    (false, since) => since.or(Some(at)),
                };
                let lost = self
                    .unseen
                    .is_some_and(|since| at.saturating_sub(since) >= UNSEEN_NS);
                if !same || lost {
                    #[cfg(all(feature = "service", not(test)))]
                    if !p.closing() {
                        eprintln!(
                            "a22x-modemd: IMS client stopped (sample={} ready={ready} selected={} same={})",
                            sample.is_some(),
                            selected.is_some(),
                            self.running.as_ref().is_some_and(|r| selected == Some(r.selection)),
                        );
                    }
                    self.routes.suspend();
                    step("stop", Self::stop(&mut t, p))?;
                } else if let (Some(check), Some(sample)) = (&check, sample.filter(|_| ready)) {
                    let seen = self.observe(&mut t, p, check, sample, at);
                    step("observe", seen)?;
                }
            }
            None => {
                let allowed = !self.iface.idle() || (ready && t.can_start());
                let iface = if allowed {
                    let iface = self.interface(&mut t, check.as_ref(), sample.as_ref());
                    step("interface", iface)?
                } else {
                    false
                };
                if let (Some(selection), Some(check), Some(sample)) = (selected, &check, &sample) {
                    if ready && (selection.owner.slot == Slot::One || iface) {
                        let started = self.start(&mut t, selection, check, sample);
                        step("start", started)?;
                    }
                }
            }
        }
        let pumped = self.pump(&mut t);
        if step("pump", pumped)? {
            return Ok(());
        }
        self.update_ussi(&mut t, at, selected, radio.map(|(_, act)| act))?;
        if let (Some(p), Some(r), Some(ports)) = (
            t.work.ims_process()?,
            self.running.as_ref(),
            self.ports.as_ref(),
        ) {
            if r.current(p, selected) && ready {
                if let Some(dial) = self.routes.dial_until(ports, p, at, now()?) {
                    let (end, installed) = match dial {
                        routes::Dial::Installed(end) => (end, true),
                        routes::Dial::NoLocalMedia(end) => (end, false),
                    };
                    let circuit = t.circuit()[p.owner.slot as usize]
                        .filter(|&owner| owner == p.owner)
                        .and_then(|owner| t.work.volte_draft(t.b, owner))
                        .filter(|_| {
                            self.routes.initial_cs_clear()
                                && !t.scheduler.holds(p.owner)
                                && t.scheduler.reader_available(t.work, p.owner)
                                && t.policy.current(t.bus).is_ok()
                                && t.selection() == selected
                        });
                    t.work.volte_sample(
                        p,
                        radio,
                        at..end,
                        installed,
                        (r.selection.home, &r.plan),
                        circuit,
                    );
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod rest_tests {
    use super::*;

    #[test]
    fn only_a_steady_client_leaves_its_sample_to_the_next_turn() {
        let at = 7_000_000_000;
        assert_eq!(pace(0, false), None);
        assert_eq!(pace(0, true), None);
        assert_eq!(pace(at + ACTIVE_NS, false), Some(at + ACTIVE_NS));
        assert_eq!(pace(at + ACTIVE_NS, true), None);
        // Without a client the regular second stays a timer.
        let idle = Driver {
            next_sample: at + IDLE_NS,
            ..Default::default()
        };
        assert_eq!(idle.rest_deadline(), Some(at + IDLE_NS));
        assert_eq!(idle.rest_deadline(), idle.deadline());
        // A missing sample keeps the 150 ms pace even with a client.
        let unseen = Driver {
            next_sample: at + ACTIVE_NS,
            unseen: Some(at),
            ..Default::default()
        };
        assert_eq!(unseen.rest_deadline(), Some(at + ACTIVE_NS));
        assert_eq!(Driver::default().rest_deadline(), None);
    }
}
