// SPDX-License-Identifier: GPL-2.0-or-later
//! One MM owner, one shared data interface, two independent SIM generations.
//! MM authorizes and journals each setup before calling apply. Only a fresh
//! independent data-service snapshot may publish the bearer after completion.
#![deny(unsafe_op_in_unsafe_fn)]

mod files;
mod plan;

use a22x_bearer_core::{select_family, SETUP_NS};
pub use a22x_bearer_core::{Binding, Error, Family, Outcome, Session, Slot};
pub use a22x_network_core::Operation;
pub use files::Config;
use plan::{Command, Step};

const POLL_NS: u64 = 20_000_000;

/// The complete physical session is retained even for a single-family view.
/// No address, client input or command text becomes a helper argument.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Setup {
    pub op: Operation,
    pub session: Session,
    pub family: Family,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub struct Completion {
    pub op: Operation,
    pub io_serial: u64,
    pub outcome: Outcome,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Sample {
    index: u32,
    session: Session,
    fast_shape: bool,
    none: bool,
}

impl Sample {
    fn accepts(self, requested: Session) -> bool {
        // data-files may have suppressed a stale v6 address only after
        // observing the same validated fast-IPv4 epoch twice. Keep the raw
        // alias projection here so even that hidden address cannot drift.
        self.session == requested
            || (self.fast_shape
                && requested.ipv4.is_some()
                && requested.ipv6.is_none()
                && Session {
                    ipv6: None,
                    ..self.session
                } == requested)
    }

    fn same_link(self, other: Self) -> bool {
        self.index == other.index
            && self.session == other.session
            && self.fast_shape == other.fast_shape
    }
}

enum Exit {
    Running,
    Code(i32),
    Lost,
}

/// Private, so production cannot substitute a caller-controlled command.
trait Port {
    fn sample(&self) -> Result<Sample, Error>;
    fn start(&mut self, command: Command) -> Result<(), Error>;
    /// A result produced during start, without reading or reaping a child.
    fn ready_inline(&self) -> bool;
    /// Take only a successful probe exit. The ordinary status must still see it.
    fn ready_probe(&mut self) -> bool;
    fn status(&mut self) -> Result<Exit, Error>;
    fn stop(&mut self);
}

#[derive(Default)]
struct Line {
    generation: u64,
    live: bool,
}

struct Job {
    op: Operation,
    io_serial: u64,
    initial: Sample,
    step: Step,
    until: u64,
    next: u64,
    cancelled: bool,
    retiring: bool,
}

impl Job {
    fn probing(&self) -> bool {
        matches!(self.step, Step::Probe(_)) && !self.cancelled && !self.retiring
    }

    fn receipt(&self, outcome: Outcome) -> Completion {
        Completion {
            op: self.op,
            io_serial: self.io_serial,
            outcome,
        }
    }
}

#[derive(Default)]
struct State {
    lines: [Line; 2],
    now: u64,
    serial: u64,
    io_serial: u64,
    job: Option<Job>,
    unresolved: Option<Completion>,
    failed: Option<(&'static [&'static str], i32)>,
}

impl State {
    fn require(&self, binding: Binding) -> Result<(), Error> {
        let line = &self.lines[binding.slot as usize];
        if !line.live || line.generation != binding.generation {
            return Err(Error::Stale);
        }
        Ok(())
    }

    fn bind(&mut self, port: &mut impl Port, binding: Binding) -> Result<(), Error> {
        let index = binding.slot as usize;
        let old = &self.lines[index];
        if binding.generation == 0
            || binding.generation < old.generation
            || (binding.generation == old.generation && !old.live)
        {
            return Err(Error::Stale);
        }
        if old.live && binding.generation != old.generation {
            self.interrupt(
                port,
                Binding {
                    slot: binding.slot,
                    generation: old.generation,
                },
            )?;
        }
        self.lines[index] = Line {
            generation: binding.generation,
            live: true,
        };
        Ok(())
    }

    fn interrupt(&mut self, port: &mut impl Port, binding: Binding) -> Result<(), Error> {
        self.require(binding)?;
        self.lines[binding.slot as usize].live = false;
        if self
            .job
            .as_ref()
            .is_some_and(|job| job.op.binding == binding)
        {
            self.cancel(port);
        }
        Ok(())
    }

    fn cancel(&mut self, port: &mut impl Port) {
        if let Some(job) = self.job.as_mut().filter(|j| !j.cancelled) {
            job.cancelled = true;
            job.next = self.now;
            self.unresolved = Some(job.receipt(Outcome::Unknown));
            port.stop();
        }
    }

    fn apply(
        &mut self,
        port: &mut impl Port,
        binding: Binding,
        io_serial: u64,
        now_ns: u64,
        effect: Setup,
    ) -> Result<Option<Completion>, Error> {
        self.require(binding)?;
        let op = effect.op;
        // The high bit is reserved for internal Store, Switch and NM work.
        // Only a client-originated bearer Setup can reach this port.
        if op.binding != binding
            || op.serial & (1 << 63) != 0
            || op.serial <= self.serial
            || io_serial <= self.io_serial
            || now_ns < self.now
        {
            return Err(Error::Stale);
        }
        if self.job.is_some() || self.unresolved.is_some() {
            return Err(Error::InProgress);
        }
        let until = now_ns.checked_add(SETUP_NS).ok_or(Error::Timeout)?;
        select_family(effect.session, Some(effect.family), None)?;
        let initial = port.sample()?;
        if !initial.accepts(effect.session) {
            return Err(Error::WrongState);
        }
        self.serial = op.serial;
        self.io_serial = io_serial;
        self.now = now_ns;
        let job = Job {
            op,
            io_serial,
            initial,
            step: Step::Probe(0),
            until,
            next: now_ns + POLL_NS,
            cancelled: false,
            retiring: false,
        };
        // Failure to launch the first read-only check has no network effect.
        if port.start(job.step.command()).is_err() {
            return Ok(Some(job.receipt(Outcome::Rejected)));
        }
        self.job = Some(job);
        Ok(None)
    }

    fn retire(&mut self, op: Operation, io_serial: u64) -> Result<(), Error> {
        self.require(op.binding)?;
        let job = self
            .job
            .as_mut()
            .filter(|job| job.op == op && job.io_serial == io_serial && !job.cancelled)
            .ok_or(Error::Stale)?;
        // Do not kill the child or synthesize a receipt. A lost child,
        // timeout or changed interface still produces Outcome::Unknown.
        job.retiring = true;
        Ok(())
    }

    fn finish(&mut self, outcome: Outcome) -> Option<Completion> {
        let receipt = self.job.take()?.receipt(outcome);
        if outcome == Outcome::Unknown {
            self.unresolved = Some(receipt);
        }
        Some(receipt)
    }

    fn poll(&mut self, port: &mut impl Port, now_ns: u64) -> Result<Option<Completion>, Error> {
        self.poll_inner(port, now_ns, |_| true)
    }

    fn poll_bound(
        &mut self,
        port: &mut impl Port,
        now_ns: u64,
        op: Operation,
        io_serial: u64,
        current: impl FnOnce(u64) -> bool,
    ) -> Result<Option<Completion>, Error> {
        if !self
            .job
            .as_ref()
            .is_some_and(|j| j.op == op && j.io_serial == io_serial)
        {
            return Err(Error::Stale);
        }
        self.poll_inner(port, now_ns, current)
    }

    fn poll_inner(
        &mut self,
        port: &mut impl Port,
        now_ns: u64,
        current: impl FnOnce(u64) -> bool,
    ) -> Result<Option<Completion>, Error> {
        if now_ns < self.now {
            return Err(Error::Stale);
        }
        let later = now_ns > self.now;
        self.now = now_ns;
        let Some(job) = self.job.as_ref() else {
            return Ok(None);
        };
        // An existing MM turn has already verified the operation. Only
        // advance a completed read-only probe. The regular status, link
        // check and one-command limit below also apply to this path.
        if now_ns < job.next && !(later && job.probing() && port.ready_probe()) {
            return Ok(None);
        }
        if now_ns >= job.until || self.require(job.op.binding).is_err() {
            self.cancel(port);
        }
        let exit = match port.status() {
            Ok(exit) => exit,
            Err(_) => {
                self.cancel(port);
                Exit::Running
            }
        };
        let job = self.job.as_mut().expect("only finish removes the job");
        job.next = now_ns.saturating_add(POLL_NS);
        if !job.cancelled {
            job.next = job.next.min(job.until);
        }
        let code = match exit {
            Exit::Running => return Ok(None),
            Exit::Code(code) if !job.cancelled => code,
            _ => return Ok(self.finish(Outcome::Unknown)),
        };
        let next = job.step.advance(code);
        // Only the initial probes are known to have had no side effects.
        // On their final matching receipt, let MM veto the first change.
        // Still check the interface below, even on a veto. Losing its
        // identity or a child must retain the ordinary Unknown barrier.
        if job.probing()
            && matches!(next, Ok(Some(Step::Address | Step::Install(_))))
            && !current(job.until)
        {
            job.retiring = true;
        }
        // Recheck the held interface before every subsequent dispatch, including
        // after a helper returned zero. MM also rechecks lane, card and policy.
        let current = match port.sample() {
            Ok(sample) if job.initial.same_link(sample) => sample,
            _ => return Ok(self.finish(Outcome::Unknown)),
        };
        match next {
            Err(()) => {
                self.failed = Some((job.step.command().args, code));
                Ok(self.finish(Outcome::Rejected))
            }
            Ok(None) if current.none => Ok(self.finish(Outcome::Confirmed)),
            Ok(None) => Ok(self.finish(Outcome::Rejected)),
            Ok(Some(_)) if job.retiring => Ok(self.finish(Outcome::Rejected)),
            Ok(Some(step)) => {
                job.step = step;
                if port.start(step.command()).is_err() {
                    return Ok(self.finish(Outcome::Rejected));
                }
                // The mode write is synchronous. Ask MM for the next turn
                // now, retaining its owner checks and our *later* readback.
                if matches!(step, Step::Address) && port.ready_inline() {
                    job.next = now_ns;
                }
                Ok(None)
            }
        }
    }

    fn reconcile(&mut self, op: Operation, io_serial: u64, outcome: Outcome) -> Result<(), Error> {
        if self.job.is_some() {
            return Err(Error::InProgress);
        }
        if outcome == Outcome::Unknown
            || self.unresolved
                != Some(Completion {
                    op,
                    io_serial,
                    outcome: Outcome::Unknown,
                })
        {
            return Err(Error::Stale);
        }
        self.unresolved = None;
        Ok(())
    }
}

pub struct Link {
    port: files::Files,
    state: State,
}

impl Link {
    /// Consume endpoint and executable descriptors already pinned by MM.
    pub fn open(config: Config) -> Result<Self, Error> {
        Ok(Self {
            port: files::Files::open(config)?,
            state: State::default(),
        })
    }

    pub fn bind(&mut self, binding: Binding) -> Result<(), Error> {
        self.state.bind(&mut self.port, binding)
    }

    /// Requires a reserved operation and fresh snapshot from MM. Both serials
    /// are nonzero and strictly increasing across the two slots.
    pub fn apply(
        &mut self,
        binding: Binding,
        io_serial: u64,
        now_ns: u64,
        effect: Setup,
    ) -> Result<Option<Completion>, Error> {
        self.state
            .apply(&mut self.port, binding, io_serial, now_ns, effect)
    }

    /// Use CLOCK_BOOTTIME in nanoseconds. Reap one helper and launch at most
    /// one next step. Continue polling cancelled jobs for the original receipt.
    pub fn poll(&mut self, now_ns: u64) -> Result<Option<Completion>, Error> {
        self.state.poll(&mut self.port, now_ns)
    }

    /// As poll, restricted to the exact MM reservation. The callback
    /// sees the original BOOTTIME expiry only at the first change, after
    /// a completed read-only probe. It cannot revoke a dispatched change.
    pub fn poll_bound(
        &mut self,
        now_ns: u64,
        op: Operation,
        io_serial: u64,
        current: impl FnOnce(u64) -> bool,
    ) -> Result<Option<Completion>, Error> {
        self.state
            .poll_bound(&mut self.port, now_ns, op, io_serial, current)
    }

    /// Reap only the current child. Never start the next command under
    /// an edited settings grant. poll() still owns the original receipt.
    pub fn retire(&mut self, op: Operation, io_serial: u64) -> Result<(), Error> {
        self.state.retire(op, io_serial)
    }

    /// The fixed command that ended the last setup, and its exit code.
    pub fn failed(&mut self) -> Option<(&'static [&'static str], i32)> {
        self.state.failed.take()
    }

    /// On a turn that was due anyway, MM can check a finished read-only
    /// probe after revalidating its owner. No earlier timer is requested.
    pub fn may_poll(&self, now_ns: u64) -> bool {
        self.state
            .job
            .as_ref()
            .is_some_and(|job| now_ns >= job.next || (now_ns > self.state.now && job.probing()))
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        self.state.job.as_ref().map(|job| job.next)
    }

    /// The fixed command that has not ended yet, for the journal only.
    pub fn running(&self) -> Option<&'static [&'static str]> {
        self.state.job.as_ref().map(|job| job.step.command().args)
    }

    pub fn interrupt(&mut self, binding: Binding) -> Result<(), Error> {
        self.state.interrupt(&mut self.port, binding)
    }

    pub fn uncertain(&self) -> Option<Operation> {
        self.state.unresolved.map(|receipt| receipt.op)
    }

    pub fn pending(&self) -> Option<Operation> {
        self.state.job.as_ref().map(|job| job.op)
    }

    /// Only after MM has independently resolved the original journal entry.
    /// No setup is retried and no connection is published by this method.
    pub fn reconcile(
        &mut self,
        op: Operation,
        io_serial: u64,
        outcome: Outcome,
    ) -> Result<(), Error> {
        self.state.reconcile(op, io_serial, outcome)
    }
}

#[cfg(test)]
#[path = "../tests/internal/state.rs"]
mod tests;
