//! Single-owner Cell Broadcast receiver for MM. Only apply can launch the
//! verified notification helper, once per durable service reservation.
#![deny(unsafe_op_in_unsafe_fn)]
mod notify;
mod source;

pub use a22x_cb_core::cb_context;
use a22x_cb_service::{Alert, Event, Service};
pub use a22x_cb_service::{Binding, Error, Outcome, Slot};
use notify::{Helper, Running};
use source::Sources;
use std::collections::VecDeque;
use std::fs::File;

type Result<T> = std::result::Result<T, Error>;

// Reserve enough room for every alert in the next complete input ring.
const MAX_RESERVED: usize = 256;
const MAX_BATCH: usize = a22x_mm_core::events::MAX_ROWS;
const MAX_CHILDREN: usize = 4;
const REAP_NS: u64 = 50_000_000;
const AUTHORIZE_NS: u64 = 15_000_000_000;

/// MM independently verifies the installation, open descriptors and selected
/// runtime. All descriptors must be close-on-exec and above standard streams.
pub struct Config {
    pub journal: File,
    pub sources: File,
    pub notify: File,
    pub null: File,
}

/// The serial is local to this CB journal. No alert payload crosses this API.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Key {
    pub owner: Binding,
    pub serial: u64,
}

impl From<&Alert> for Key {
    fn from(a: &Alert) -> Self {
        Self {
            owner: a.owner,
            serial: a.serial,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Completion {
    pub key: Key,
    pub outcome: Outcome,
}

#[must_use]
pub struct Update {
    pub owner: Binding,
    /// Revalidate the physical binding before applying each key, in order.
    /// No key is offered a second time.
    pub ready: Vec<Key>,
    pub completed: Vec<Completion>,
    pub read_fault: bool,
    pub missing: u64,
}

/// A borrowed, durably admitted CBM. Publication does not authorize the
/// desktop helper, which still needs a separate one-shot key.
pub struct Message<'a> {
    pub serial: u16,
    pub channel: u16,
    pub text: &'a str,
}

impl<'a> From<&'a Alert> for Message<'a> {
    fn from(alert: &'a Alert) -> Self {
        Self {
            serial: alert.message_serial,
            channel: alert.channel,
            text: &alert.body,
        }
    }
}

struct Pending {
    alert: Alert,
    until: Option<u64>,
}

pub struct Watcher {
    owner: Option<Binding>,
    now: u64,
    sources: Sources,
    helper: Helper,
    pending: VecDeque<Pending>,
    // Number of newly committed messages at the tail of pending. Only
    // valid until the next observation, helper handoff or withdrawal.
    received: usize,
    running: Vec<Running>,
    // Drop child processes before releasing the journal lock.
    service: Service,
}

impl Watcher {
    pub fn open(config: Config) -> Result<Self> {
        // SAFETY: geteuid has no arguments or preconditions.
        let uid = unsafe { libc::geteuid() };
        notify::check_fd(&config.journal, libc::O_RDONLY)?;
        notify::check_fd(&config.sources, libc::O_RDONLY)?;
        let sources = Sources::open(config.sources, &config.journal, uid)?;
        let helper = Helper::open(config.notify, config.null, uid)?;
        Ok(Self {
            owner: None,
            now: 0,
            sources,
            helper,
            pending: VecDeque::new(),
            received: 0,
            running: Vec::new(),
            service: Service::open(config.journal)?,
        })
    }

    /// The caller validates SIM1, the physical run and card event at bind
    /// and again before each apply. Times are CLOCK_BOOTTIME nanoseconds.
    pub fn bind(
        &mut self,
        owner: Binding,
        run_ns: u64,
        card_event: u64,
        now_ns: u64,
    ) -> Result<()> {
        if now_ns < self.now {
            return Err(Error::Stale);
        }
        self.service.bind(owner, run_ns, card_event, now_ns)?;
        self.owner = Some(owner);
        self.now = now_ns;
        Ok(())
    }

    fn current(&self, owner: Binding) -> Result<()> {
        if owner.slot != Slot::One {
            return Err(Error::Unsupported);
        }
        if self.owner != Some(owner) {
            return Err(Error::Stale);
        }
        Ok(())
    }

    fn advance(&mut self, now_ns: u64) -> Result<()> {
        if now_ns < self.now {
            return Err(Error::Stale);
        }
        if let Some(owner) = self.owner {
            self.service.process(owner, now_ns, Event::Tick)?;
        }
        self.now = now_ns;
        Ok(())
    }

    fn finish(&mut self, key: Key, outcome: Outcome) -> Result<Completion> {
        self.service.complete(key.owner, key.serial, outcome)?;
        Ok(Completion { key, outcome })
    }

    /// Observe at most one dedicated snapshot or borrow one complete SEC
    /// snapshot. No child is spawned here, even if a slot is already free.
    pub fn step(&mut self, owner: Binding, now_ns: u64, sec: Option<&[u8]>) -> Result<Update> {
        self.current(owner)?;
        let mut out = Update {
            owner,
            ready: Vec::new(),
            completed: self.poll(now_ns)?,
            read_fault: false,
            missing: 0,
        };
        if self.pending.len() + self.running.len() <= MAX_RESERVED - MAX_BATCH {
            let input = match self.sources.observe(&mut self.service, owner, now_ns, sec) {
                Err(Error::TooMany) => {
                    // Batch capacity was checked before observing. Failure
                    // to reserve is terminal for this journal. Keep its lock
                    // and let MM reap children without writing it again.
                    self.withdraw(owner);
                    return Err(Error::TooMany);
                }
                result => result?,
            };
            out.read_fault = input.read_fault;
            out.missing = input.missing;
            self.received = input.alerts.len();
            self.pending.extend(
                input
                    .alerts
                    .into_iter()
                    .map(|alert| Pending { alert, until: None }),
            );
        } else {
            // Keep the cursor unchanged and surface backpressure. A future
            // snapshot detects any genuine ring gap using the same cursor.
            out.read_fault = true;
        }
        // Never offer a fresh key behind an expired front item. Apply is
        // FIFO and a large declined batch can need several bounded polls.
        if self.expired(now_ns) {
            return Ok(out);
        }
        for item in self
            .pending
            .iter_mut()
            .take(MAX_CHILDREN - self.running.len())
        {
            if item.until.is_none() {
                item.until = Some(now_ns.saturating_add(AUTHORIZE_NS));
                out.ready.push(Key::from(&item.alert));
            }
        }
        Ok(out)
    }

    pub fn has_received(&self) -> bool {
        self.received != 0
    }

    /// Immediately after step, MM rechecks the owner and physical line.
    /// Publish this observation once in wire completion order, including
    /// messages waiting behind occupied helper slots. Never retain a second
    /// copy or expose an authorization key to the publication callback.
    pub fn publish_received(
        &mut self,
        owner: Binding,
        mut publish: impl FnMut(Message<'_>) -> Result<()>,
    ) -> Result<()> {
        self.current(owner)?;
        let count = std::mem::take(&mut self.received);
        let start = self.pending.len().checked_sub(count).ok_or(Error::Stale)?;
        for item in self.pending.range(start..) {
            if item.alert.owner != owner || !self.service.reserved(owner, item.alert.serial) {
                return Err(Error::Stale);
            }
            publish(Message::from(&item.alert))?;
        }
        Ok(())
    }

    /// Metadata only. A complete item behind a pending authorization
    /// keeps its original path until it can be committed as received.
    pub fn receiving(&self, owner: Binding) -> Result<impl Iterator<Item = (u16, u16)> + '_> {
        self.current(owner)?;
        self.service.receiving(owner)
    }

    pub fn queued(&self, owner: Binding, serial: u16, channel: u16) -> bool {
        self.owner == Some(owner)
            && self
                .pending
                .iter()
                .any(|item| (item.alert.message_serial, item.alert.channel) == (serial, channel))
    }

    /// Borrow the exact reserved message just before apply. A caller cannot
    /// retrieve stale, already consumed or out-of-order effects.
    pub fn message(&self, key: Key, now_ns: u64) -> Result<Message<'_>> {
        self.current(key.owner)?;
        let item = self
            .pending
            .front()
            .filter(|item| {
                Key::from(&item.alert) == key && item.until.is_some_and(|until| now_ns < until)
            })
            .ok_or(Error::Stale)?;
        if now_ns < self.now || !self.service.reserved(key.owner, key.serial) {
            return Err(Error::Stale);
        }
        Ok(Message::from(&item.alert))
    }

    /// MM has independently rechecked the current owner, run and card for
    /// this exact key. Consume the key before attempting to execute anything.
    /// None means the child will complete asynchronously through poll or step.
    pub fn apply(&mut self, key: Key, now_ns: u64) -> Result<Option<Completion>> {
        self.current(key.owner)?;
        let until = self
            .pending
            .front()
            .filter(|item| Key::from(&item.alert) == key)
            .and_then(|item| item.until)
            .ok_or(Error::Stale)?;
        self.advance(now_ns)?;
        self.received = 0;
        let item = self.pending.pop_front().ok_or(Error::Stale)?;
        let result = if now_ns >= until || !self.service.reserved(key.owner, key.serial) {
            Outcome::Rejected
        } else {
            match self.helper.spawn(&item.alert, now_ns) {
                Ok(child) => {
                    self.running.push(child);
                    return Ok(None);
                }
                Err(outcome) => outcome,
            }
        };
        self.finish(key, result).map(Some)
    }

    /// A physical-line check failed after observation. Retire this owner's
    /// unsent keys, including those still waiting for a helper slot. Poll
    /// records their terminal outcomes in bounded groups. A generation
    /// withdrawal instead abandons the whole journal batch in interrupt.
    pub fn decline_pending(&mut self, owner: Binding) -> Result<()> {
        self.current(owner)?;
        self.received = 0;
        for item in &mut self.pending {
            item.until = Some(self.now);
        }
        Ok(())
    }

    fn expired(&self, now_ns: u64) -> bool {
        self.pending
            .front()
            .and_then(|p| p.until)
            .is_some_and(|end| now_ns >= end)
    }

    /// Nonblocking reap, including after interrupt. A withdrawn generation
    /// has already been abandoned durably. It cannot settle another ticket.
    pub fn poll(&mut self, now_ns: u64) -> Result<Vec<Completion>> {
        self.advance(now_ns)?;
        self.received = 0;
        let mut done = Vec::new();
        let mut i = 0;
        while i < self.running.len() {
            if let Some(outcome) = self.running[i].poll(now_ns) {
                let key = self.running.swap_remove(i).key;
                if Some(key.owner) == self.owner {
                    done.push(self.finish(key, outcome)?);
                }
            } else {
                i += 1;
            }
        }
        for _ in 0..MAX_CHILDREN {
            if !self.expired(now_ns) {
                break;
            }
            let expired = self.pending.pop_front().ok_or(Error::Stale)?;
            done.push(self.finish(Key::from(&expired.alert), Outcome::Rejected)?);
        }
        Ok(done)
    }

    /// Discard every unsent payload, stop the generation's children and
    /// retire all outstanding reservations. Keep polling while busy.
    pub fn interrupt(&mut self, owner: Binding) -> Result<()> {
        self.current(owner)?;
        self.withdraw(owner);
        self.service.interrupt(owner)?;
        Ok(())
    }

    fn withdraw(&mut self, owner: Binding) {
        self.owner = None;
        self.received = 0;
        self.pending.clear();
        for child in &mut self.running {
            child.interrupt(owner);
        }
    }

    pub fn busy(&self) -> bool {
        !self.pending.is_empty() || !self.running.is_empty()
    }

    /// MM also drives step on its normal source cadence. When a slot opens,
    /// an immediate deadline means step can offer more queued keys.
    pub fn deadline_ns(&self) -> Option<u64> {
        let issued = self
            .pending
            .iter()
            .take_while(|p| p.until.is_some())
            .count();
        let can_offer = issued < self.pending.len() && issued + self.running.len() < MAX_CHILDREN;
        let reap = (!self.running.is_empty()).then(|| self.now.saturating_add(REAP_NS));
        self.owner
            .and_then(|_| self.service.deadline_ns())
            .into_iter()
            .chain(self.pending.front().and_then(|p| p.until))
            .chain(can_offer.then_some(self.now))
            .chain(reap)
            .chain(self.running.iter().filter_map(Running::deadline))
            .min()
    }
}

#[cfg(test)]
#[path = "../tests/offline/mod.rs"]
mod tests;
