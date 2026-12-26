//! A start of mobile data after an error in it. Before, every such error
//! ended the whole service, and both SIMs lost their network, their VoLTE
//! client and a running call for it. The new start is what the new process
//! did for the data: a new owner of the files, the link and the plans, which
//! repeats no earlier effect. The home networks of the cards stay known, so
//! no line notices. The modem's own session is found again as it is.
use super::*;
use std::path::Path;

/// The inputs of the data side, opened again.
pub(crate) struct Parts {
    pub(crate) files: files::Files,
    pub(crate) link: Option<links::Link>,
    /// Only when a step of an attach profile took part in the error.
    pub(crate) profiles: Option<crate::profiles::Profiles>,
}

/// How often the data has started again, and until when it rests.
#[derive(Default)]
pub(super) struct Rest {
    until: Option<u64>,
    /// The parts of the failed start are still in place.
    failed: bool,
    /// The error came out of a profile step.
    profiles: bool,
    last: Option<u64>,
    count: usize,
}

const SECOND: u64 = 1_000_000_000;
/// The first new start comes at once, then after a longer and longer rest.
const PAUSES: [u64; 6] = [0, 2, 5, 15, 30, 60];
/// So long without an error makes the next one a first one.
const HEALTHY: u64 = 120 * SECOND;

impl Rest {
    pub(super) fn until(&self) -> Option<u64> {
        self.until
    }

    pub(super) fn blame_profiles(&mut self, failed: bool) {
        self.profiles |= failed;
    }

    fn failed(&mut self, now: u64) {
        let healthy = self
            .last
            .is_none_or(|at| now.saturating_sub(at) >= HEALTHY.max(2 * self.pause()));
        self.count = if healthy {
            0
        } else {
            (self.count + 1).min(PAUSES.len() - 1)
        };
        self.last = Some(now);
        self.failed = true;
        self.until = Some(now + self.pause().max(SECOND));
    }

    fn pause(&self) -> u64 {
        PAUSES[self.count] * SECOND
    }
}

impl Controller {
    pub(crate) fn resting(&self) -> bool {
        self.rest.until.is_some()
    }

    /// The first part of a turn. True: the data rests, nothing is due.
    pub(super) fn resting_turn(&mut self, work: &mut Work, lines: Lines) -> Result<bool> {
        if let Some(at) = self.rest.until {
            let now = clock()?.boot_ns;
            if now < at {
                if now >= self.next {
                    let _ = self.snapshot(work, lines);
                }
                return Ok(true);
            }
            if self.rest.failed {
                return Err(Error::Aborted);
            }
            self.rest.until = None;
            self.resample = true;
        }
        // An unknown effect of the data can have ended another call than
        // the one that had caused it. Nobody may write until this is over.
        if work.io().is_ok_and(|io| io.data_in_doubt()) {
            return Err(Error::Aborted);
        }
        Ok(false)
    }

    /// End the data side and start it again for `owners`, at once or after a
    /// rest. `cards`: one of them has just come or gone.
    ///
    /// An error here means that the writer to the modem is stopped by some
    /// other operation, which no new start of the data can end.
    pub(crate) fn renew(
        &mut self,
        work: &mut Work,
        owners: [Option<Binding>; 2],
        cards: bool,
        now: u64,
        open: impl FnOnce(bool) -> Option<Parts>,
        set_aside: impl FnMut(&Path) -> bool,
    ) -> Result<()> {
        self.rest.failed(now);
        self.rest.profiles |= cards || self.profiles.in_doubt();
        // Also while it rests: a line that has gone is no line of the data.
        self.bindings = owners;
        let io = work.io()?;
        if io.ready().is_err() && !io.data_in_doubt() {
            return Err(Error::InProgress);
        }
        let Some(parts) = open(self.rest.profiles) else {
            return Ok(());
        };
        if parts.profiles.is_none() && self.rest.profiles {
            return Ok(());
        }
        // The old link ends its helper, before the interface gets a new owner.
        self.link = link::LinkSlot(Ok(parts.link));
        let recovery = self.recovery.attempt.map(|(_, attempt)| attempt.tag);
        work.io()?
            .release_data(self.rest.profiles, recovery, set_aside)?;
        let only = self.files.only();
        self.files = parts.files;
        self.files.set_only(only).map_err(stale)?;
        self.service = Self::fresh_service();
        self.recovery = Default::default();
        self.staged = None;
        self.unissued = None;
        self.settling = None;
        self.live = None;
        self.directed = None;
        self.request_confirm = None;
        self.moving_since.set(None);
        let renewed = parts.profiles.is_some();
        if let Some(mut profiles) = parts.profiles {
            profiles.hold_radio = self.profiles.hold_radio;
            profiles.given = self.profiles.given.take();
            self.profiles = profiles;
        }
        self.bindings = [None; 2];
        for owner in owners.into_iter().flatten() {
            if renewed {
                self.profiles.bind(work, owner)?;
                if let Some(home) = self.homes.card(owner) {
                    match owner.slot {
                        Slot::One => self.profiles.sim1_card_home(owner, home),
                        Slot::Two => self.profiles.constrain_secondary_home(owner, home),
                    }
                }
            }
            self.bind_data(work, owner)?;
        }
        self.rest.failed = false;
        self.rest.profiles = false;
        self.rest.until = (self.rest.count > 0).then(|| now + self.rest.pause());
        self.resample = !self.resting();
        self.next = 0;
        Ok(())
    }
}

#[test]
fn repeated_errors_of_the_data_get_longer_pauses_and_a_healthy_time_ends_them() {
    let mut rest = Rest::default();
    let mut now = 5 * SECOND;
    for pause in [0, 2, 5, 15, 30, 60, 60] {
        rest.failed(now);
        assert_eq!(rest.pause(), pause * SECOND);
        now += rest.pause().max(SECOND);
    }
    rest.failed(now + HEALTHY);
    assert_eq!(rest.pause(), 0);
}
