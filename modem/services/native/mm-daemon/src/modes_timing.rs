// SPDX-License-Identifier: GPL-2.0-or-later
//! Aggregate the intervals between ordinary checks. No extra reads,
//! wakeups, addresses or registration material are needed.
use super::{Miss, Slot};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Gate {
    Foreground,
    Service,
    Radio,
    Data,
    Policy,
    Workers,
    Confirm,
    Journal,
}

impl From<Miss> for Gate {
    fn from(reason: Miss) -> Self {
        match reason {
            Miss::Foreground => Self::Foreground,
            Miss::Flags | Miss::Locked => Self::Service,
            Miss::Data(_) | Miss::Session | Miss::Lane => Self::Data,
            Miss::Preference => Self::Policy,
            Miss::WorkerEpoch | Miss::Steady => Self::Workers,
            _ => Self::Radio,
        }
    }
}

#[derive(Default)]
pub(super) struct Wait {
    previous: Option<(Slot, u64, Gate)>,
    totals: [u64; 8],
    max_gap: u64,
}

impl Wait {
    pub(super) fn observe(&mut self, line: Option<Slot>, at: u64, gate: Gate) {
        match (self.previous, line) {
            (Some((before, prior, why)), Some(now)) if before == now && at >= prior => {
                let elapsed = at - prior;
                let value = &mut self.totals[why as usize];
                *value = value.saturating_add(elapsed);
                self.max_gap = self.max_gap.max(elapsed);
            }
            _ => *self = Self::default(),
        }
        self.previous = line.map(|slot| (slot, at, gate));
    }

    pub(super) fn finish(&mut self, slot: Slot, at: u64) {
        self.observe(Some(slot), at, Gate::Confirm);
        let [fg, service, radio, data, policy, workers, confirm, journal] =
            self.totals.map(|v| v / 1_000_000);
        let gap = self.max_gap / 1_000_000;
        eprintln!("a22x-modemd: mode wait SIM{} ms fg={fg} service={service} radio={radio} data={data} policy={policy} workers={workers} confirm={confirm} journal={journal} gap={gap}",slot.number());
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn intervals_belong_only_to_the_prior_reason_on_the_same_connected_line() {
        let mut t = Wait::default();
        let one = Some(Slot::One);
        t.observe(one, 10, Gate::Workers);
        t.observe(one, 16, Gate::Foreground);
        t.observe(one, 20, Gate::Confirm);
        assert_eq!(t.totals[Gate::Workers as usize], 6);
        assert_eq!(t.totals[Gate::Foreground as usize], 4);
        assert_eq!(t.max_gap, 6);
        t.observe(Some(Slot::Two), 25, Gate::Data);
        assert_eq!(t.totals, [0; 8]);
        t.observe(Some(Slot::Two), 28, Gate::Journal);
        t.observe(Some(Slot::Two), 27, Gate::Journal);
        assert_eq!(t.totals, [0; 8]);
        t.observe(None, 31, Gate::Confirm);
        assert!(t.previous.is_none());
        t.finish(Slot::Two, 32);
        assert_eq!(t.max_gap, 0);
    }
}
