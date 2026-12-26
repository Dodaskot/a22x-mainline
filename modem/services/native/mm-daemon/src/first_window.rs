// SPDX-License-Identifier: GPL-2.0-or-later
//! The time in which the first internet session can still get its profile.
//!
//! The module keeps that session closed for a moment. While it does, the
//! modem has little to report, and a service which only turns on a change
//! could sleep through the window. So it keeps its full pace, but only as
//! long as the profile can still arrive in time.

/// The module opens the session at the latest 8.5 s after the start of the
/// modem, or 3 s after the registration if that is later.
const START_NS: u64 = 9_000_000_000;
const REGISTERED_NS: u64 = 3_500_000_000;
/// A choice which is only passing by must not end the window.
const STEADY_NS: u64 = 300_000_000;

#[derive(Default)]
pub(crate) struct FirstWindow {
    registered_ns: Option<u64>,
    until_ns: u64,
    unwanted_ns: Option<u64>,
    released: bool,
}

impl FirstWindow {
    /// Once per turn while the module's window is open. MONOTONIC times.
    pub(crate) fn seen(&mut self, run_ns: u64, registered: bool, now_ns: u64) {
        if registered {
            self.registered_ns.get_or_insert(now_ns);
        } else {
            self.registered_ns = None;
        }
        self.until_ns = run_ns.saturating_add(START_NS).max(
            self.registered_ns
                .map_or(0, |at| at.saturating_add(REGISTERED_NS)),
        );
    }

    /// Nothing more to wait for.
    pub(crate) fn close(&mut self) {
        self.until_ns = 0;
    }

    /// Keep the pace of open work.
    pub(crate) fn open(&self, now_ns: u64) -> bool {
        now_ns < self.until_ns
    }

    /// `true` once, when it is settled that no profile will come.
    pub(crate) fn release(&mut self, unwanted: bool, now_ns: u64) -> bool {
        if !unwanted {
            self.unwanted_ns = None;
            return false;
        }
        let since = *self.unwanted_ns.get_or_insert(now_ns);
        let now = !self.released && now_ns.saturating_sub(since) >= STEADY_NS;
        self.released |= now;
        now
    }

    pub(crate) fn released(&self) -> bool {
        self.released
    }
}

#[cfg(test)]
#[path = "first_window_tests.rs"]
mod tests;
