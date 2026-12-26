//! Single-owner Linux MM bridge for two isolated IMS worker processes.
//! Only private pipes, a caller-selected ELF, a marker directory and local
//! clocks. Policy and durable operation records live in the enclosing MM.
#![deny(unsafe_op_in_unsafe_fn)]
pub use a22x_ims_service as service;
pub use a22x_n084_io::{clock, Clock};
pub use client::Phase;
pub use service::{
    client, Binding, Command, Delivery, Doubt, Error, EventKind, Input, Key, Notice, NoticeKind,
    Observation, Operation, Outcome, Output, Ports, Receipt, Slot, Space, Stage,
};
pub mod iface;
mod image;
mod policy;
mod termination;
mod wait;
pub use image::Config;
pub use policy::{selected_lane, Cooldown, Decision, Demand, Wait};
use std::os::fd::RawFd;
use std::time::Duration;
pub use termination::Termination;
pub use wait::MAX_EXTERNAL;

/// Poll at most MAX_EXTERNAL borrowed descriptors without reading any of them.
/// EINTR clears all revents. The owner must recheck its absolute deadline.
pub fn wait_io(fds: &mut [libc::pollfd], limit: Duration) -> Result<(), Error> {
    wait::once([-1; 4], None, fds, Some(limit))
}

/// Poll until an absolute CLOCK_BOOTTIME deadline. A zero or expired
/// deadline still probes every descriptor once, without blocking.
pub fn wait_io_until(fds: &mut [libc::pollfd], boot_ns: u64) -> Result<(), Error> {
    wait::once([-1; 4], Some(boot_ns), fds, None)
}

/// Contains no personal data. The caller already owns the corresponding
/// command or observation, and can authorize exactly that value in its
/// admission closure. One sequence is shared across both MM lanes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Attempt {
    pub binding: Binding,
    pub serial: u64,
    pub kind: Kind,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Attach,
    Dial,
    Answer,
    Busy,
    Hangup,
    EnableMulti,
    Multi,
    DropAll,
    Ussi,
    Network,
    Error,
    Removed,
}

#[derive(Default)]
pub struct Runtime {
    service: service::Service,
    serial: u64,
    generation_floor: [u64; 2],
    cooldown: [Cooldown; 2],
    wake: [Option<u64>; 2],
    /// A worker which is stopped because of a doubt.
    doubted: [bool; 2],
    closing: bool,
}

impl Runtime {
    pub fn new() -> Self {
        Self::default()
    }
    /// Recover the highest durable admission serial before accepting work.
    /// No worker, request or result is restored by this operation.
    pub fn with_serial(last_serial: u64) -> Self {
        Self {
            serial: last_serial,
            ..Self::default()
        }
    }
    pub fn last_serial(&self) -> u64 {
        self.serial
    }
    fn admit(
        &mut self,
        attempt: Attempt,
        admit: impl FnOnce(Attempt) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if self.closing {
            return Err(Error::WrongState);
        }
        if attempt.serial <= self.serial || attempt.binding.generation == 0 {
            return Err(Error::Stale);
        }
        if self.uncertain(attempt.binding.slot).is_some() {
            return Err(Error::InProgress);
        }
        if attempt.binding.generation < self.generation_floor[attempt.binding.slot as usize] {
            return Err(Error::Stale);
        }
        if attempt.kind != Kind::Attach {
            if self.binding(attempt.binding.slot) != Some(attempt.binding) {
                return Err(Error::Stale);
            }
            if !self.ready(attempt.binding) {
                return Err(Error::WrongState);
            }
        }
        // Even a refused or interrupted admission cannot be used twice.
        self.serial = attempt.serial;
        admit(attempt)
    }
    pub fn cooldown(&self, slot: Slot) -> Cooldown {
        self.cooldown[slot as usize]
    }
    /// Project the original poll policy using a fresh MM sample. A returned
    /// Stop/Revoke identifies the prior lane, never a new generation.
    pub fn decision(&self, owner: Binding, demand: Demand) -> Result<Decision, Error> {
        if owner.generation == 0 || owner.generation < self.generation_floor[owner.slot as usize] {
            return Err(Error::Stale);
        }
        if let Some(old) = self.binding(owner.slot) {
            if old.generation > owner.generation {
                return Err(Error::Stale);
            }
            if !self.drained(old) {
                if old != owner {
                    return Ok(Decision::Revoke(old));
                }
                if !matches!(self.phase(old), Some(Phase::Running | Phase::Starting)) {
                    return Ok(Decision::Wait(Wait::Draining));
                }
                return Ok(demand.live(old, self.closing));
            }
            if self.uncertain(owner.slot).is_some() {
                return Ok(Decision::Wait(Wait::Uncertain));
            }
            // The same card may register again after its process has ended
            // and every receipt is settled. The attach serial tells the two
            // processes apart, and a failed one still has its cooldown.
        }
        if self.closing {
            return Ok(Decision::Disabled);
        }
        Ok(self
            .cooldown(owner.slot)
            .candidate(owner.slot, clock()?.boot_ns, demand))
    }
    /// Stop or revoke immediately if required. Starting remains an explicit
    /// separately admitted call; a deadline never spawns a process.
    pub fn update(&mut self, owner: Binding, demand: Demand) -> Result<Decision, Error> {
        let decision = self.decision(owner, demand)?;
        // A newly observed owner can skip generations. Do not revive an
        // intermediate generation while the previous process is draining.
        self.generation_floor[owner.slot as usize] = owner.generation;
        match decision {
            Decision::Revoke(old) => self.interrupt(old)?,
            Decision::Stop(old) => self.stop(old)?,
            _ => {}
        }
        Ok(decision)
    }
    pub fn attach(
        &mut self,
        binding: Binding,
        serial: u64,
        config: Config,
        admit: impl FnOnce(Attempt) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if let Some(old) = self.binding(binding.slot) {
            if binding.generation < old.generation {
                return Err(Error::Stale);
            }
            if !self.drained(old) {
                return Err(Error::InProgress);
            }
        }
        let i = binding.slot as usize;
        let now = clock()?.boot_ns;
        if self.cooldown[i].until_ns().is_some_and(|t| t > now) {
            return Err(Error::InProgress);
        }
        self.admit(
            Attempt {
                binding,
                serial,
                kind: Kind::Attach,
            },
            admit,
        )?;
        self.generation_floor[i] = binding.generation;
        self.doubted[i] = false;
        let verified = config.verify()?;
        let now = clock()?.boot_ns;
        match self.service.attach(binding, verified, now) {
            Ok(()) => {
                self.cooldown[i].started(now);
                self.wake[i] = None;
                Ok(())
            }
            Err(error) => {
                self.cooldown[i].failure(now);
                self.wake[i] = self.cooldown[i].until_ns();
                Err(error)
            }
        }
    }
    pub fn submit(
        &mut self,
        binding: Binding,
        serial: u64,
        value: Command<'_>,
        admit: impl FnOnce(Attempt) -> Result<(), Error>,
    ) -> Result<Receipt, Error> {
        let kind = match &value {
            Command::Dial(_) => Kind::Dial,
            Command::Answer => Kind::Answer,
            Command::Busy => Kind::Busy,
            Command::Hangup => Kind::Hangup,
            Command::EnableMulti => Kind::EnableMulti,
            Command::Multi { .. } | Command::DialLeg(_) | Command::Join(_) => Kind::Multi,
            Command::DropAll => Kind::DropAll,
            Command::Ussi(_) => Kind::Ussi,
        };
        self.admit(
            Attempt {
                binding,
                serial,
                kind,
            },
            admit,
        )?;
        self.service
            .submit(binding, serial, clock()?.boot_ns, value)
    }
    pub fn observe(
        &mut self,
        binding: Binding,
        serial: u64,
        value: Observation<'_>,
        admit: impl FnOnce(Attempt) -> Result<(), Error>,
    ) -> Result<Receipt, Error> {
        let kind = match &value {
            Observation::Network(_) => Kind::Network,
            Observation::Error { .. } | Observation::Failure { .. } => Kind::Error,
            Observation::Removed { .. } => Kind::Removed,
            _ => return Err(Error::InvalidArgs),
        };
        self.admit(
            Attempt {
                binding,
                serial,
                kind,
            },
            admit,
        )?;
        self.service
            .observe(binding, serial, clock()?.boot_ns, value)
    }
    /// Submit one owner-validated completion or one permitted inbound packet.
    /// Revalidate a notice against the original owner before any outer effect.
    pub fn input(
        &mut self,
        binding: Binding,
        value: Input<'_>,
        ports: &mut impl Ports,
    ) -> Result<Vec<Notice>, Error> {
        let now = clock()?;
        self.service.input(
            binding,
            now.boot_ns,
            now.realtime_ns / 1_000_000,
            value,
            ports,
        )
    }
    pub fn poll_fds(&self) -> [RawFd; 4] {
        self.service.poll_fds()
    }
    pub fn deadline_ns(&self) -> Option<u64> {
        self.service
            .deadline_ns()
            .into_iter()
            .chain(self.wake.iter().copied().flatten())
            .min()
    }
    /// One bounded, nonblocking turn with original binding, operation keys
    /// and MM serials. Neither caller FDs nor caller queues are consumed.
    pub fn step(&mut self, ports: &mut impl Ports) -> Result<Vec<Notice>, Error> {
        Ok(self.turn(clock()?, ports))
    }
    fn turn(&mut self, now: Clock, ports: &mut impl Ports) -> Vec<Notice> {
        for due in &mut self.wake {
            if due.is_some_and(|t| t <= now.boot_ns) {
                *due = None;
            }
        }
        let out = self
            .service
            .step(now.boot_ns, now.realtime_ns / 1_000_000, ports);
        for n in &out {
            if let NoticeKind::Withdraw(EventKind::Exited { planned, .. }) = &n.kind {
                let i = n.binding.slot as usize;
                let planned = *planned && !std::mem::take(&mut self.doubted[i]);
                self.cooldown[i].exited(now.boot_ns, planned);
                if self.service.owed(n.binding.slot) == Some(false) {
                    self.cooldown[i].soon(now.boot_ns);
                }
                if !self.closing && self.uncertain(n.binding.slot).is_none() {
                    self.wake[i] = self.cooldown[i].until_ns();
                }
            }
        }
        out
    }
    /// Optional standalone wait, with an absolute CLOCK_BOOTTIME deadline.
    /// Normal MM integration calls step after its own shared wait.
    pub fn poll_once(
        &mut self,
        external: &mut [libc::pollfd],
        limit: Option<Duration>,
        ports: &mut impl Ports,
    ) -> Result<Vec<Notice>, Error> {
        wait::once(self.poll_fds(), self.deadline_ns(), external, limit)?;
        self.step(ports)
    }
    pub fn stop(&mut self, binding: Binding) -> Result<(), Error> {
        self.service.stop(binding, clock()?.boot_ns)
    }
    /// See [service::dispatch::Dispatcher::farewell].
    pub fn farewell(&mut self, binding: Binding) -> Vec<String> {
        self.service.farewell(binding)
    }
    pub fn interrupt(&mut self, binding: Binding) -> Result<(), Error> {
        self.service.interrupt(binding)
    }
    /// See [service::Service::owed].
    pub fn owed(&self, slot: Slot) -> Option<bool> {
        self.service.owed(slot)
    }
    /// See [service::Service::apart].
    pub fn apart(&mut self, binding: Binding) -> Result<(), Error> {
        self.service.apart(binding)
    }
    /// End one worker because a step of its line is in doubt. The stop is
    /// planned, but it counts as a failure for the pause before the next
    /// one: a modem which stays silent must not get a client per second.
    pub fn abandon(&mut self, binding: Binding) -> Result<(), Error> {
        if self.drained(binding) {
            return Ok(());
        }
        self.doubted[binding.slot as usize] = true;
        self.stop(binding)?;
        if !self.drained(binding) {
            self.interrupt(binding)?;
        }
        Ok(())
    }
    /// End both workers without blocking MM. Continue step until both lanes
    /// are drained, and persist all outstanding doubts before destruction.
    pub fn shutdown(&mut self) -> Result<(), Error> {
        self.closing = true;
        self.wake = [None; 2];
        let now = clock()?.boot_ns;
        let mut result = Ok(());
        for slot in Slot::ALL {
            if let Some(owner) = self.binding(slot).filter(|&b| !self.drained(b)) {
                result = result.and(self.service.stop(owner, now));
            }
        }
        result
    }
    pub fn binding(&self, slot: Slot) -> Option<Binding> {
        self.service.binding(slot)
    }
    pub fn drained(&self, b: Binding) -> bool {
        self.service.drained(b)
    }
    pub fn all_drained(&self) -> bool {
        Slot::ALL
            .into_iter()
            .all(|slot| self.binding(slot).is_none_or(|b| self.drained(b)))
    }
    pub fn ready(&self, b: Binding) -> bool {
        self.service.ready(b)
    }
    pub fn registered(&self, b: Binding) -> bool {
        self.service.registered(b)
    }
    pub fn usable(&self, b: Binding) -> bool {
        self.service.usable(b)
    }
    pub fn reader_available(&self, b: Binding) -> bool {
        self.service.reader_available(b)
    }
    pub fn sms_line(
        &mut self,
        b: Binding,
        declared: bool,
        line: service::dispatch::sms::submit::Line,
    ) -> Result<(), Error> {
        self.service.sms_line(b, declared, line)
    }
    pub fn sms_ready(&self, b: Binding) -> bool {
        self.service.sms_ready(b)
    }
    pub fn owns_voice(&self, b: Binding) -> bool {
        self.service.owns_voice(b)
    }
    pub fn multi_ready(&self, b: Binding) -> bool {
        self.service.multi_ready(b)
    }
    pub fn epoch(&self, b: Binding) -> Option<u64> {
        self.service.epoch(b)
    }
    pub fn phase(&self, b: Binding) -> Option<Phase> {
        self.service.phase(b)
    }
    pub fn uncertain(&self, s: Slot) -> Option<Doubt> {
        self.service.uncertain(s)
    }
    pub fn uncertain_all(&self, s: Slot) -> impl Iterator<Item = Doubt> + '_ {
        self.service.uncertain_all(s)
    }
    pub fn reconcile(
        &mut self,
        binding: Binding,
        space: Space,
        serial: u64,
        outcome: Outcome,
    ) -> Result<(), Error> {
        self.service.reconcile(binding, space, serial, outcome)
    }
}

#[cfg(test)]
#[path = "../tests/support/oracle.rs"]
mod oracle;
