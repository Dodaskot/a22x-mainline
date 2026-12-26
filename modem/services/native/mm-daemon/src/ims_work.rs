//! Borrow the existing MM controller only for the duration of a poll.
//! No private channel, SIM metadata or service object escapes this view.
use super::{Backend, Binding, Error, Result, Work};
use a22x_ims_runtime::{Phase, Slot};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Process {
    pub(crate) owner: Binding,
    pub(crate) worker: u64,
    pub(crate) phase: Phase,
    pub(crate) ready: bool,
    pub(crate) registered: bool,
    pub(crate) registration: Option<u64>,
}

impl Process {
    pub(crate) fn accepts(self, owner: Binding, serial: u64) -> bool {
        self.owner == owner && self.worker == serial && self.phase == Phase::Running && self.ready
    }

    pub(crate) fn closing(self) -> bool {
        !matches!(self.phase, Phase::Starting | Phase::Running)
    }
}

impl Work {
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn ims2_interface_busy(&self) -> bool {
        // The last binding survives exit for attribution. Require both the
        // fully drained port and the wait status of that exact child.
        !self.ims.profile_ports()[Slot::Two as usize].stopped()
            || !self.ims_process_for(Slot::Two).is_ok_and(|p| p.is_none())
    }

    /// Terminal audio teardown may only follow a failed, fully reaped
    /// dispatcher that still owns the same generation's worker record.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn failed_ims_reaped(&self, owner: Binding) -> bool {
        self.ims.failed()
            && self.ims.reaped()
            && self
                .ims
                .uncertain_all(owner.slot)
                .any(|d| d.key.binding == owner)
            && self
                .ims
                .worker_epoch(owner)
                .is_some_and(|epoch| epoch != 0 && self.ims.wait_status(owner, epoch).is_some())
    }

    /// Exit status of an ended worker and whether MM had asked for it.
    #[cfg(all(feature = "service", not(test)))]
    pub(crate) fn ims_exit(&self, owner: Binding, worker: u64) -> Option<(i32, bool)> {
        self.ims.wait_status(owner, worker)
    }

    /// Until when the service waits before it starts another worker.
    pub(crate) fn ims_pause(&self, slot: Slot) -> Option<u64> {
        self.ims.pause(slot)
    }

    /// An exited process can still own an outstanding receipt. Never use
    /// absence of a PID or an empty descriptor list to authorize a restart.
    #[cfg(test)]
    pub(crate) fn ims_process(&self) -> Result<Option<Process>> {
        let one = self.ims_process_for(Slot::One)?;
        let two = self.ims_process_for(Slot::Two)?;
        if one.is_some() && two.is_some() {
            return Err(Error::InProgress);
        }
        Ok(one.or(two))
    }

    pub(crate) fn ims_process_for(&self, target: Slot) -> Result<Option<Process>> {
        if self.ims.failed() {
            return Err(Error::Aborted);
        }
        let mut current = None;
        for slot in Slot::ALL {
            let Some(owner) = self.ims.binding(slot) else {
                continue;
            };
            let phase = self.ims.phase(owner).ok_or(Error::Stale)?;
            let worker = self
                .ims
                .worker_epoch(owner)
                .filter(|n| *n != 0)
                .ok_or(Error::Stale)?;
            // With an open doubt it still occupies its line.
            if phase == Phase::Exited
                && self.ims.profile_ports()[slot as usize].stopped()
                && self.ims.uncertain(slot).is_none()
            {
                self.ims.wait_status(owner, worker).ok_or(Error::Protocol)?;
                continue;
            }
            if slot != target {
                continue;
            }
            let ready = self.ims.readiness(owner);
            current = Some(Process {
                owner,
                worker,
                phase,
                ready: ready.worker,
                registered: ready.registered,
                registration: self.ims.registration_epoch(owner),
            });
        }
        Ok(current)
    }

    /// One public IMS dialog owns the voice route, including the interval
    /// between the last leg disappearing and MultiDone. A CS call or a
    /// draft blocks a new worker too, but never owns this route.
    pub(crate) fn ims_owns_voice(&self) -> bool {
        self.voice.owns_ims()
    }

    pub(crate) fn ims_voice_pending(&self, b: &Backend) -> bool {
        self.ims_owns_voice()
            || self.ims.voice_busy()
            || !self.ims_voice.idle()
            || !self.no_foreground_call(b)
    }
}

#[cfg(test)]
#[path = "ims_work_tests.rs"]
mod worker_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::num::NonZeroU32;

    #[test]
    fn absence_is_independent_of_public_circuit_registration() {
        let w = Work::new(None);
        let b = Backend::new(NonZeroU32::new(1).unwrap());
        assert!(w.ims_process().unwrap().is_none());
        assert!(!w.ims_voice_pending(&b));
    }

    #[test]
    fn private_observations_require_the_running_worker_and_exact_binding() {
        let b = Binding {
            slot: Slot::Two,
            generation: 3,
        };
        let p = Process {
            owner: b,
            worker: 22,
            phase: Phase::Running,
            ready: true,
            registered: false,
            registration: None,
        };
        assert!(p.accepts(b, 22));
        assert!(!p.accepts(b, 21));
        assert!(!p.accepts(
            Binding {
                slot: Slot::One,
                ..b
            },
            22
        ));
        assert!(!p.accepts(Binding { generation: 4, ..b }, 22));
        assert!(!Process { ready: false, ..p }.accepts(b, 22));
        for phase in [
            Phase::Starting,
            Phase::Stopping,
            Phase::Terminating,
            Phase::Killing,
            Phase::Exited,
        ] {
            let other = Process { phase, ..p };
            assert!(!other.accepts(b, 22));
            assert_eq!(other.closing(), phase != Phase::Starting);
        }
    }
}
