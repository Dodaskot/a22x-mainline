//! Public registration and operator display only. Neither a report nor a
//! matching HOME authorizes a data operation or establishes registration.
use a22x_telephony::subscription::{Binding, LineState, Slot};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Region {
    Home,
    Visited,
}

impl Region {
    /// The report source has its own physical slot. A shared MM owner or
    /// matching registration numbers cannot make it evidence for its peer.
    pub fn confirmed(
        source: Slot,
        owner: Binding,
        epoch: u64,
        state: LineState,
        registration: u32,
    ) -> Option<Self> {
        if source != owner.slot
            || !(1..u64::MAX).contains(&owner.generation)
            || !(1..u64::MAX).contains(&epoch)
        {
            return None;
        }
        match (state, registration) {
            (LineState::Home, 1) => Some(Self::Home),
            (LineState::Roaming, 5) => Some(Self::Visited),
            _ => None,
        }
    }

    /// Compare complete, already decoded codes. In particular a roaming
    /// registration without its own distinct serving code has no label.
    pub fn accepts(self, same_network: bool) -> bool {
        same_network == (self == Self::Home)
    }
}

/// Clocks from the same observation. BOOTTIME includes suspend. The n086
/// report ring uses the low 32 bits of absolute MONOTONIC milliseconds.
#[derive(Clone, Copy)]
pub struct Checkpoint {
    pub boot_ns: u64,
    pub monotonic_ns: u64,
}

const MS: u64 = 1_000_000;
const LIMIT: u64 = 5_000 * MS;

impl Checkpoint {
    pub fn current_at(self, now: Self) -> bool {
        let Some(boot) = now.boot_ns.checked_sub(self.boot_ns) else {
            return false;
        };
        let Some(mono) = now.monotonic_ns.checked_sub(self.monotonic_ns) else {
            return false;
        };
        self.boot_ns != 0
            && self.monotonic_ns != 0
            && now.boot_ns != u64::MAX
            && now.monotonic_ns != u64::MAX
            && boot < LIMIT
            && mono < LIMIT
            && boot.abs_diff(mono) <= MS
    }

    /// Strictly after this independent registration check. A retained,
    /// future or overwritten report cannot establish a fresh observation.
    pub fn new_report(self, now: Self, previous: u32, next: u32, reported_ms: u32) -> bool {
        if !self.current_at(now)
            || next == u32::MAX
            || !(1..=8).contains(&next.saturating_sub(previous))
        {
            return false;
        }
        let end = now.monotonic_ns / MS;
        u64::from((end as u32).wrapping_sub(reported_ms)) < end - self.monotonic_ns / MS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operator_requires_its_own_line_epoch_and_network() {
        for slot in Slot::ALL {
            let owner = Binding {
                slot,
                generation: 7,
            };
            for (state, registration, visited) in
                [(LineState::Home, 1, false), (LineState::Roaming, 5, true)]
            {
                let region = Region::confirmed(slot, owner, 1, state, registration).unwrap();
                assert!(region.accepts(!visited));
                assert!(!region.accepts(visited));
                for source in Slot::ALL {
                    if slot != source {
                        assert!(Region::confirmed(source, owner, 1, state, registration).is_none());
                    }
                }
                for invalid in [0, u64::MAX] {
                    let stale = Binding {
                        generation: invalid,
                        ..owner
                    };
                    assert!(Region::confirmed(slot, stale, 1, state, registration).is_none());
                    assert!(Region::confirmed(slot, owner, invalid, state, registration).is_none());
                }
                for other in [LineState::Home, LineState::Roaming, LineState::Searching] {
                    if other != state {
                        assert!(Region::confirmed(slot, owner, 1, other, registration).is_none());
                    }
                }
            }
        }
    }

    #[test]
    fn advancing_report_requires_continuity_and_exact_freshness() {
        let tick = |ms| Checkpoint {
            boot_ns: ms * MS,
            monotonic_ns: ms * MS,
        };
        let before = tick(100);
        assert!(before.new_report(tick(5_099), 10, 18, 101));
        for (now, seq, stamp) in [
            (99, 11, 99),
            (101, 9, 101),
            (101, 10, 101),
            (101, 19, 101),
            (101, 11, 100),
            (101, 11, 102),
            (5_100, 11, 5_100),
        ] {
            assert!(!before.new_report(tick(now), 10, seq, stamp));
        }
        let suspended = Checkpoint {
            boot_ns: 150 * MS,
            ..tick(101)
        };
        assert!(!before.new_report(suspended, 10, 11, 101));
        let edge = u64::from(u32::MAX);
        assert!(tick(edge).new_report(tick(edge + 2), 10, 11, 0));
        assert!(!tick(edge).new_report(tick(edge + 2), 10, 11, 2));
    }
}
