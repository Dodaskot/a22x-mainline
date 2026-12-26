//! Pure eligibility and receipt tracking for IMS interfaces. The outer
//! owner supplies coherent observations and owns all transport and helpers.
use crate::{Binding, Error, Outcome, Slot};

pub mod pdn;
pub mod primary;

const S: u64 = 1_000_000_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Link {
    Missing,
    Alias,
    Ready,
}
impl Link {
    /// Consume already-read text without retaining addresses or identifiers.
    pub fn from_snapshot(alias: Option<&str>, if_inet6: Option<&str>) -> Self {
        if alias.is_none_or(|s| s.split_whitespace().take(4).count() != 3) {
            return Self::Missing;
        }
        if if_inet6.is_some_and(|s| {
            s.lines().any(|line| {
                let mut fields = line.split_whitespace();
                fields.nth(3) == Some("00") && fields.nth(1) == Some("a22x2")
            })
        }) {
            Self::Ready
        } else {
            Self::Alias
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Generation {
    pub run_ns: u64,
    pub epoch: u64,
    pub card_event: u64,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Sample {
    pub generation: Generation,
    pub sim_ready: bool,
    pub ps_act: u8,
    pub ps: u8,
    pub helper_running: bool,
    pub link: Link,
}
impl Sample {
    fn eligible(self) -> bool {
        self.sim_ready && self.ps_act == 33 && matches!(self.ps, 2 | 6) && !self.helper_running
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    Define,
    Activate,
    Configure,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Plan {
    Idle,
    Ready,
    Until(u64),
    Blocked,
    Request(Action),
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[must_use]
pub struct Intent {
    pub binding: Binding,
    pub generation: Generation,
    pub serial: u64,
    pub action: Action,
}
#[derive(Clone, Copy)]
struct Previous {
    generation: Generation,
    at: u64,
    delay: u64,
    /// Requests since the network last gave this connection.
    tries: u8,
}

/// Quick requests for a connection which the network does not give, about an
/// hour in all. A visited network without an agreement, or an operator
/// without IMS, will not change its mind sooner than that.
pub const QUICK: u8 = 7;
const SLOW: u64 = 3600 * S;
/// Exactly one outstanding result, including across generation changes.
/// A delayed or lost result is never a signal to resubmit.
pub struct Interface {
    binding: Binding,
    now: u64,
    serial: u64,
    previous: Option<Previous>,
    /// The next request after a session which was accepted.
    resume: Option<u64>,
    configured: Option<u64>,
    activation: Option<Sample>,
    pdn: pdn::State,
    pending: Option<Intent>,
    unknown: bool,
    stopped: bool,
}
impl Interface {
    pub fn new(binding: Binding) -> Result<Self, Error> {
        if binding.slot != Slot::Two || binding.generation == 0 {
            return Err(Error::InvalidArgs);
        }
        Ok(Self {
            binding,
            now: 0,
            serial: 0,
            previous: None,
            resume: None,
            configured: None,
            activation: None,
            pdn: pdn::State::default(),
            pending: None,
            unknown: false,
            stopped: false,
        })
    }
    fn check(&self, binding: Binding, now_ns: u64) -> Result<(), Error> {
        if binding != self.binding || now_ns < self.now {
            return Err(Error::Stale);
        }
        if self.stopped {
            return Err(Error::WrongState);
        }
        Ok(())
    }
    /// Observe at most one coherent sample per turn. Any intervening loss
    /// invalidates an unissued activation. No command is encoded here.
    pub fn plan(
        &mut self,
        binding: Binding,
        now_ns: u64,
        sample: Option<Sample>,
    ) -> Result<Plan, Error> {
        self.check(binding, now_ns)?;
        self.now = now_ns;
        self.pdn.observe(now_ns, sample);
        let active = sample.filter(|s| s.eligible() && s.link == Link::Missing);
        if self.activation != active {
            self.activation = None;
        }
        if self.pending.is_some() {
            return Ok(Plan::Blocked);
        }
        let Some(s) = sample.filter(|s| s.eligible()) else {
            return Ok(Plan::Idle);
        };
        let until = match s.link {
            Link::Ready => {
                if let Some(p) = &mut self.previous {
                    p.tries = 0;
                }
                return Ok(Plan::Ready);
            }
            Link::Alias => self.configured.map(|t| t.saturating_add(20 * S)),
            Link::Missing if self.activation == Some(s) => {
                return Ok(Plan::Request(Action::Activate))
            }
            Link::Missing => self
                .previous
                .filter(|p| p.generation == s.generation)
                .map(|p| p.at.saturating_add(p.delay))
                .or(self.resume),
        };
        if let Some(t) = until.filter(|&t| t > now_ns) {
            return Ok(Plan::Until(t));
        }
        Ok(Plan::Request(if s.link == Link::Alias {
            Action::Configure
        } else {
            Action::Define
        }))
    }
    /// Accept a freshly admitted request only if the action still matches.
    pub fn issue(
        &mut self,
        binding: Binding,
        serial: u64,
        now_ns: u64,
        sample: Sample,
        action: Action,
    ) -> Result<Intent, Error> {
        if serial <= self.serial {
            return Err(Error::Stale);
        }
        if self.plan(binding, now_ns, Some(sample))? != Plan::Request(action) {
            return Err(Error::WrongState);
        }
        let generation = sample.generation;
        let intent = Intent {
            binding,
            generation,
            serial,
            action,
        };
        self.serial = serial;
        self.pending = Some(intent);
        self.pdn.issue(action, sample);
        match action {
            Action::Define => {
                self.resume = None;
                let earlier = self.previous.filter(|p| p.generation == generation);
                let tries = earlier.map_or(1, |p| p.tries.saturating_add(1));
                let delay = match earlier {
                    None => 60 * S,
                    Some(_) if tries >= QUICK => SLOW,
                    // Also after a dead session, which may be followed at once.
                    Some(p) => (p.delay * 2).clamp(120 * S, 900 * S),
                };
                self.previous = Some(Previous {
                    generation,
                    at: now_ns,
                    delay,
                    tries,
                });
                // Reserve the follow-up while the generation is observed.
                // A fresh sample can revoke it before the verdict arrives.
                self.activation = Some(sample);
            }
            Action::Activate => self.activation = None,
            Action::Configure => self.configured = Some(now_ns),
        }
        Ok(intent)
    }
    pub fn complete(&mut self, intent: Intent, outcome: Outcome) -> Result<(), Error> {
        if self.pending != Some(intent) || self.unknown {
            return Err(Error::Stale);
        }
        self.pdn.finish(intent, outcome)?;
        if outcome != Outcome::Confirmed {
            self.activation = None;
        }
        if outcome == Outcome::Unknown {
            self.unknown = true;
        } else {
            self.pending = None;
        }
        Ok(())
    }
    /// The network has not given this connection in any of the quick
    /// requests. A new registration with the network starts over.
    pub fn refused(&self) -> bool {
        self.previous.is_some_and(|p| p.tries >= QUICK)
    }
    pub fn uncertain(&self) -> Option<Intent> {
        self.pending.filter(|_| self.unknown)
    }
    pub fn reconcile(&mut self, intent: Intent, outcome: Outcome) -> Result<(), Error> {
        if self.uncertain() != Some(intent) {
            return Err(Error::Stale);
        }
        if outcome == Outcome::Unknown {
            return Err(Error::InvalidArgs);
        }
        if self.pdn.unresolved() {
            return Err(Error::InProgress);
        }
        self.pending = None;
        self.unknown = false;
        // A reconciliation never revives or authorizes a follow-up.
        Ok(())
    }
    pub fn interrupt(&mut self, binding: Binding) -> Result<(), Error> {
        if self.binding != binding {
            return Err(Error::Stale);
        }
        self.activation = None;
        self.pdn.interrupt();
        self.stopped = true;
        self.unknown = self.pending.is_some();
        Ok(())
    }
    pub fn rebind(&mut self, binding: Binding) -> Result<(), Error> {
        if !self.stopped || self.pending.is_some() {
            return Err(Error::InProgress);
        }
        if binding.slot != Slot::Two || binding.generation <= self.binding.generation {
            return Err(Error::Stale);
        }
        self.binding = binding;
        self.stopped = false;
        Ok(())
    }
}
