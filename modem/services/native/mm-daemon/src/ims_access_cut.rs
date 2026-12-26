// SPDX-License-Identifier: GPL-2.0-or-later
//! One MM turn, after both clients were polled. This projection does not
//! open a device, authorize a worker, change the route or start the radio.
use super::{registered_peer, Binding, Home, Process, Slot};
pub(super) use a22x_ims_line_native::access::Cellular;
use a22x_ims_line_native::access::{lifecycle::WifiProfile, Subscriber};
use a22x_telephony::subscription::Line;
use std::num::NonZeroU64;

/// Independent optional evidence from a future, admitted IWLAN provider.
/// All fields must belong to the same current validated WLAN sample. Its
/// BOOTTIME bounds, including policy expiry, must be passed to Selector.
#[derive(Clone, Copy)]
pub(super) struct Evidence {
    pub(super) line: Line,
    pub(super) home: Home,
    pub(super) worker_idle: bool,
    pub(super) cellular_absent: Option<bool>,
    pub(super) policy: Policy,
}

/// Resolved for the exact SIM and HOME. A declared service on the host
/// network is insufficient evidence for a particular subscription.
#[derive(Clone, Copy)]
pub(super) struct Policy {
    pub(super) owner: Binding,
    pub(super) home: Home,
    pub(super) epoch: NonZeroU64,
    // Refresh the policy epoch if any effective voice or roaming grant changes.
    pub(super) wifi: Option<WifiProfile>,
    pub(super) enabled: bool,
    pub(super) carrier: Option<bool>,
    pub(super) provisioned: Option<bool>,
    pub(super) location_allowed: Option<bool>,
}

pub(super) fn project(
    slot: Slot,
    binding: Option<Binding>,
    process: Option<Process>,
    running: Option<(Binding, u64)>,
    evidence: Option<Evidence>,
) -> Option<Subscriber> {
    let owner = binding.filter(|b| b.slot == slot && b.generation != 0)?;
    let admitted = evidence.filter(|e| {
        let p = e.policy;
        e.line.owner == owner
            && e.line.state.unlocked()
            && p.owner == owner
            && p.home == e.home
            && p.enabled
            && p.wifi.is_some_and(WifiProfile::allows_voice)
            && p.carrier == Some(true)
            && p.provisioned == Some(true)
            && p.location_allowed == Some(true)
    });
    let cellular = match (process, running) {
        (Some(p), Some((current, worker)))
            if current == owner && worker != 0 && registered_peer(p, owner, worker) =>
        {
            Cellular::Registered
        }
        (None, None)
            if admitted.is_some_and(|e| e.worker_idle && e.cellular_absent == Some(true)) =>
        {
            Cellular::Unavailable
        }
        _ => Cellular::Unknown,
    };
    Some(Subscriber {
        owner,
        cellular,
        permit: admitted.map(|e| e.policy.epoch),
    })
}

/// Copy only the state already published by the original process owner.
/// This conversion carries no routing authority. Only the matching IWLAN
/// reservation can bind it to a lease through Worker::observe. Keep the
/// existing cellular client's observations on the cellular path.
impl From<Process> for a22x_ims_line_native::access::lifecycle::Process {
    fn from(p: Process) -> Self {
        Self {
            owner: p.owner,
            worker: p.worker,
            phase: p.phase,
            ready: p.ready,
            registered: p.registered,
            registration: p.registration,
        }
    }
}

#[cfg(test)]
#[path = "ims_access_cut_tests.rs"]
mod tests;
