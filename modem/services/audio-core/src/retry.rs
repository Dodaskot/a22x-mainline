//! When the voice may go to a headset without a word of the person, for calls
//! of every bearer. A headset which connects during a call takes it. BlueZ
//! says "connected" seconds before the sound can really move, so one failed
//! attempt means little. The word of the person counts for the whole call.
use super::{Id, HFP_RESCAN_NS};

/// Attempts in a row. Each one fails before the call has left the phone.
pub const HFP_ATTEMPTS: u8 = 5;
/// A headset which has just carried the voice is there. One quick attempt.
const QUICK_NS: u64 = 300_000_000;
/// After so long the headset has proved itself. What follows counts anew.
const PROVED_NS: u64 = 30_000_000_000;

#[derive(Clone, Copy, Default)]
pub(crate) struct Retry {
    call: Option<Id>,
    declined: bool,
    trying: bool,
    active: Option<u64>,
    failures: u8,
}

impl Retry {
    fn of(&mut self, call: Id) -> &mut Self {
        if self.call != Some(call) {
            *self = Self {
                call: Some(call),
                ..Self::default()
            };
        }
        self
    }

    pub fn allows(&self, call: Id) -> bool {
        self.call != Some(call) || !self.declined && self.failures < HFP_ATTEMPTS
    }

    /// While the other side rings, one attempt has to do.
    pub fn tried(&self, call: Id) -> bool {
        self.call == Some(call) && self.failures > 0
    }

    /// The conversation begins. What failed before it does not count.
    pub fn answered(&mut self, call: Id) {
        if self.call == Some(call) {
            self.failures = 0;
        }
    }

    pub fn begin(&mut self, call: Id) {
        let now = self.of(call);
        now.trying = true;
        now.active = None;
    }

    /// The person wants the headset: also after a refusal or many failures.
    pub fn chosen(&mut self, call: Id) {
        *self.of(call) = Self {
            call: Some(call),
            ..Self::default()
        };
    }

    /// The person took the voice away from the headset of this call.
    pub fn declined(&mut self, call: Option<Id>) {
        if self.call.is_some() && self.call == call {
            self.declined = true;
        }
    }

    /// The end of the attempt has nothing to do with the headset.
    pub fn released(&mut self) {
        self.trying = false;
    }

    pub fn active(&mut self, now: u64) {
        self.active.get_or_insert(now);
    }

    /// The voice is on the phone again. Returns when to try next.
    pub fn reverted(&mut self, now: u64) -> Option<u64> {
        if !std::mem::take(&mut self.trying) || self.declined {
            return None;
        }
        let carried = self.active.take();
        if carried.is_some_and(|since| now.saturating_sub(since) >= PROVED_NS) {
            self.failures = 0;
        }
        self.failures = self.failures.saturating_add(1);
        let wait = if carried.is_some() && self.failures == 1 {
            QUICK_NS
        } else {
            HFP_RESCAN_NS << (self.failures - 1).min(HFP_ATTEMPTS)
        };
        Some(now.saturating_add(wait))
    }

    /// The headset has disconnected. The next connection is a new chance.
    pub fn gone(&mut self) {
        self.failures = 0;
    }

    pub fn failures(&self) -> u8 {
        self.failures
    }
}
