//! A read-only view of the existing IMS controller. An exited worker may
//! retain its last epoch for attribution. It is not a new registration.
use super::{Binding, Controller, Readiness, Slot};
use a22x_ims_runtime::Phase;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Port {
    bound: Option<Binding>,
    worker: Option<(Binding, u64)>,
    last_mm: u64,
    phase: Option<Phase>,
    epoch: Option<u64>,
    published: Option<u64>,
    start: Option<Binding>,
    revoked: bool,
    drained: bool,
    registered: bool,
    owns_voice: bool,
    pending: bool,
    doubtful: bool,
    ready: Readiness,
}

impl Controller {
    pub(crate) fn profile_ports(&self) -> [Port; 2] {
        Slot::ALL.map(|slot| {
            let i = slot as usize;
            let w = self.workers[i].as_ref();
            let b = self.binding(slot);
            Port {
                bound: b,
                worker: w.map(|w| (w.owner, w.epoch)),
                last_mm: w.map_or(0, |w| w.last_mm),
                phase: b.and_then(|b| self.runtime.phase(b)),
                epoch: b.and_then(|b| self.runtime.epoch(b)),
                // The runtime may be ahead of the public notice. A pending
                // epoch is neither an idle publication nor a withdrawal.
                published: w.and_then(|w| w.published),
                start: self.start[i],
                revoked: w.is_some_and(|w| w.revoked),
                drained: b.is_some_and(|b| self.runtime.drained(b)),
                registered: b.is_some_and(|b| self.runtime.registered(b)),
                owns_voice: b.is_some_and(|b| self.runtime.owns_voice(b)),
                pending: w.is_some_and(|w| {
                    w.local.is_some()
                        || !w.offered.is_empty()
                        || w.prepare.is_some()
                        || !w.cp.is_empty()
                }),
                doubtful: self.uncertain(slot).is_some(),
                ready: b.map(|b| self.readiness(b)).unwrap_or_default(),
            }
        })
    }

    /// Every port is quiet on its own line: stopped, or a registered worker
    /// with nothing outstanding. A running worker counts here, unlike for a
    /// retirement. lines: owner and visibility of each slot.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn settled(&self, lines: [(Binding, bool); 2]) -> bool {
        !self.failed && settled(self.profile_ports(), lines)
    }

    /// The same for one line, whatever the other one waits for.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn settled_on(&self, (owner, visible): (Binding, bool)) -> bool {
        !self.failed && self.profile_ports()[owner.slot as usize].quiet(owner, visible)
    }
}

#[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
fn settled(ports: [Port; 2], lines: [(Binding, bool); 2]) -> bool {
    ports
        .into_iter()
        .zip(lines)
        .all(|(port, (owner, visible))| port.quiet(owner, visible))
}

impl Port {
    pub(crate) fn empty(self) -> bool {
        self == Self::default()
    }

    /// The binding can outlive the process, but not an unfinished command.
    pub(crate) fn stopped(self) -> bool {
        self.empty()
            || (self.drained
                && self.phase == Some(Phase::Exited)
                && self.start.is_none()
                && !self.pending
                && !self.doubtful
                && !self.owns_voice
                && !self.registered
                && self.ready == Readiness::default()
                && matches!((self.bound,self.worker),(Some(a),Some((b,1..))) if a==b))
    }

    /// HOME requires the voice resource to be free. A private registration
    /// that cannot carry media (e.g. LTE lost) is still a registration.
    pub(crate) fn quiet(self, current: Binding, visible: bool) -> bool {
        if self.stopped() {
            return self.bound.is_none_or(|old| {
                old.slot == current.slot
                    && old.generation != 0
                    && old.generation <= current.generation
            });
        }
        let Some((worker, epoch)) = self.worker else {
            return false;
        };
        current.generation != 0
            && visible
            && self.bound == Some(current)
            && worker == current
            && epoch != 0
            && self.last_mm >= epoch
            && self.phase == Some(Phase::Running)
            && !self.drained
            && self.start.is_none()
            && !self.pending
            && !self.doubtful
            && !self.revoked
            && !self.owns_voice
            && self.ready.worker
            && self.epoch == self.published
            && self.epoch != Some(0)
            && self.ready.registered == self.registered
            && (!self.registered || self.epoch.is_some())
            && (!self.ready.voice || self.registered)
            && (!(self.ready.ussi || self.ready.multi) || self.ready.voice)
            && (!self.ready.ussi || current.slot == Slot::One)
    }

    /// A valid absence must not be inferred from voice availability alone.
    pub(crate) fn unregistered(self) -> bool {
        self.stopped() || (!self.registered && self.epoch.is_none() && self.published.is_none())
    }
}

#[cfg(test)]
#[path = "profile_port_tests.rs"]
mod tests;
