//! Single-owner notification policy. Listener orders the owner's callbacks
//! around the policy and consumes each installed handle at most once.

mod listener;
pub use listener::{Check, Condition, Listener, OpenError, Port};

const TOKEN: &[u8] = b"v1\n";

pub const TICK_NS: u64 = 150_000_000;
pub const POLL_NS: u64 = 2_000_000_000;

/// Time-limited operations on either SIM. The owner aggregates presence,
/// including pending operations whose identifier happens to be zero.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pending {
    pub ussd: bool,
    pub ussi_probe: bool,
    pub ussi: bool,
    pub cell_broadcast: bool,
    pub cs_action: bool,
}

impl Pending {
    pub fn active(self) -> bool {
        self.ussd || self.ussi_probe || self.ussi || self.cell_broadcast || self.cs_action
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Probing,
    Watching,
    Polling,
    Stopped,
}

/// Evidence from the existing periodic poll. Missing is recoverable only
/// before attachment. Current requires the same open file and path identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Probe<'a> {
    Missing,
    Opened { token: &'a [u8], installed: bool },
    Current,
    Fault,
}

pub struct RadioEvents {
    mode: Mode,
    armed: bool,
}

impl Default for RadioEvents {
    fn default() -> Self {
        Self::new(true)
    }
}

impl RadioEvents {
    pub fn new(use_v1: bool) -> Self {
        Self {
            mode: if use_v1 { Mode::Probing } else { Mode::Polling },
            armed: true,
        }
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Keep a single 150 ms timer while true. No separate polling alarm.
    pub fn timer_armed(&self) -> bool {
        self.armed
    }

    pub fn arm(&mut self) {
        self.armed = self.mode != Mode::Stopped;
    }

    pub fn stop(&mut self) {
        self.mode = Mode::Stopped;
        self.armed = false;
    }

    fn fallback(&mut self) {
        self.mode = Mode::Polling;
        self.armed = true;
    }

    pub fn check(&mut self, probe: Probe<'_>) -> Option<Scan<'_>> {
        match (self.mode, probe) {
            (Mode::Probing, Probe::Missing) | (Mode::Polling | Mode::Stopped, _) => return None,
            (
                Mode::Probing,
                Probe::Opened {
                    token: TOKEN,
                    installed: true,
                },
            ) => {
                self.mode = Mode::Watching;
            }
            (Mode::Watching, Probe::Current) => {}
            _ => {
                self.fallback();
                return None;
            }
        }
        Some(Scan::new(self, false))
    }

    /// Acknowledge before scanning. An input indication together with any
    /// error, hangup or invalid-descriptor bit must set fault, even on a valid token.
    pub fn ready(&mut self, readable: bool, fault: bool, token: &[u8]) -> Option<Scan<'_>> {
        if self.mode != Mode::Watching {
            return None;
        }
        if fault || !readable || token != TOKEN {
            self.fallback();
            return None;
        }
        Some(Scan::new(self, false))
    }

    pub fn tick(&mut self, pending: Pending) -> Option<Scan<'_>> {
        if !self.armed {
            return None;
        }
        if self.mode == Mode::Watching && !pending.active() {
            self.armed = false;
            return None;
        }
        Some(Scan::new(self, true))
    }
}

/// A scan covers the full set of histories, including any queued over
/// suspend. Report an incomplete scan as a fault. Dropping the guard also
/// detaches a live watch so a failing callback never spins on readiness.
#[must_use]
pub struct Scan<'a> {
    source: &'a mut RadioEvents,
    tick: bool,
    finished: bool,
}

impl<'a> Scan<'a> {
    fn new(source: &'a mut RadioEvents, tick: bool) -> Self {
        Self {
            source,
            tick,
            finished: false,
        }
    }

    pub fn finish(mut self, pending: Pending, fault: bool) {
        if fault {
            return;
        }
        if pending.active() {
            self.source.arm();
        } else if self.tick && self.source.mode == Mode::Watching {
            self.source.armed = false;
        }
        self.finished = true;
    }
}

impl Drop for Scan<'_> {
    fn drop(&mut self) {
        if !self.finished && self.source.mode == Mode::Watching {
            self.source.fallback();
        }
    }
}
