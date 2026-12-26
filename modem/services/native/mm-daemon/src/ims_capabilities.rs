// SPDX-License-Identifier: GPL-2.0-or-later
//! Read-only service indications for an existing, published IMS registration.
//! No indication is synthesized from dial readiness or from a profile.
use super::{Binding, Controller, Readiness, Worker};
use crate::engine::ims_signaling::Scope;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Availability {
    #[default]
    Unknown,
    Unavailable,
    Available,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Services {
    pub(crate) voice: Availability,
    pub(crate) sms: Availability,
    pub(crate) video: Availability,
}

/// One replacement snapshot. Omitted services are unknown. Both timestamps
/// belong to the same boot clock and sender lifetime as the current scope.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Report {
    pub(crate) scope: Scope,
    pub(crate) observed_ns: u64,
    pub(crate) valid_until_ns: u64,
    pub(crate) services: Services,
}

impl Controller {
    /// None means no matching published registration. An empty set of reports
    /// on a current registration means three unknowns. This is not a dial gate.
    pub(crate) fn reported_services(
        &self,
        owner: Binding,
        now_ns: u64,
        reports: &[Report],
    ) -> Option<Services> {
        if self.binding(owner.slot) != Some(owner) {
            return None;
        }
        self.worker(owner).ok()?.reported_services(
            self.readiness(owner),
            self.registration_epoch(owner)?,
            now_ns,
            reports,
        )
    }
}

impl Worker {
    fn reported_services(
        &self,
        ready: Readiness,
        registration_epoch: u64,
        now_ns: u64,
        reports: &[Report],
    ) -> Option<Services> {
        if !ready.worker
            || !ready.registered
            || self.owner.generation == 0
            || self.epoch == 0
            || registration_epoch == 0
            || self.published != Some(registration_epoch)
        {
            return None;
        }
        let scope = Scope {
            binding: self.owner,
            worker_epoch: self.epoch,
            registration_epoch,
        };
        // Choose before checking expiry. A withdrawn or expired newer snapshot
        // must never uncover an older positive in the same observation window.
        let mut current = reports.iter().filter(|report| report.scope == scope);
        let latest = current.clone().max_by_key(|report| report.observed_ns);
        let confirmed = latest.filter(|last| {
            last.observed_ns != 0
                && last.observed_ns <= now_ns
                && now_ns < last.valid_until_ns
                && !current.any(|other| other.observed_ns == last.observed_ns && other != *last)
        });
        Some(confirmed.map_or_else(Services::default, |report| report.services))
    }
}

#[cfg(test)]
#[path = "ims_capability_tests.rs"]
mod tests;
