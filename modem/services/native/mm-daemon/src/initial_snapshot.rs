// SPDX-License-Identifier: GPL-2.0-or-later
//! Initial R1 preflight only. The caller has already checked the MM owner,
//! request shape and reader UID. No time spent in a bus call, a timer or
//! a publication without a new card sample can complete this window.
use super::{Bound, Children};
use std::time::{Duration, Instant};

const STABLE: Duration = Duration::from_millis(150);
const WAIT: &str = "WrongState";
const REFUSE: &str = "Failed";
const VOICE_STARTING: u32 = 6;
const IDLE: u32 = 0x47;

type Pair = [u64; 2];

#[derive(Default)]
pub(super) enum Gate {
    #[default]
    Empty,
    Sampling {
        pair: Pair,
        since: Instant,
        latest: Instant,
        children: Children,
    },
    Issued(Pair, Children),
    Refused,
}

impl Gate {
    pub(super) fn observe(&mut self, current: Pair, now: Instant) {
        match self {
            Self::Refused => return,
            Self::Issued(pair, _) => {
                if *pair != current {
                    *self = Self::Refused;
                }
                return;
            }
            Self::Sampling { pair, latest, .. } => {
                if now < *latest {
                    *self = Self::Refused;
                    return;
                }
                if current == *pair {
                    *latest = now;
                    return;
                }
            }
            Self::Empty => (),
        }
        *self = if current.contains(&0) {
            Self::Empty
        } else {
            Self::Sampling {
                pair: current,
                since: now,
                latest: now,
                children: Children::new(),
            }
        };
    }

    /// This pair can no longer be bound: every later answer is a refusal.
    pub(super) fn refused(&self) -> bool {
        matches!(self, Self::Refused)
    }

    fn refuse(&mut self) -> Result<Children, &'static str> {
        *self = Self::Refused;
        Err(REFUSE)
    }

    pub(super) fn check(
        &mut self,
        lines: &Bound,
        objects: Children,
        unresolved: bool,
    ) -> Result<Children, &'static str> {
        // Check activity before readiness, even with only one visible SIM.
        // A terminal refusal must never turn into a request to wait.
        if unresolved || objects.len() > 4096 {
            return self.refuse();
        }
        let mut current = [0; 2];
        let mut flags = None;
        for (_, slot, epoch, bits) in lines.values() {
            let i = match *slot {
                1 => 0,
                2 => 1,
                _ => return self.refuse(),
            };
            if *epoch == 0
                || current[i] != 0
                || !matches!(*bits, IDLE | VOICE_STARTING)
                || flags.is_some_and(|prior| prior != *bits)
            {
                return self.refuse();
            }
            current[i] = *epoch;
            flags = Some(*bits);
        }
        for (slot, epoch, pending) in objects.values() {
            if *pending
                || *epoch == 0
                || !matches!(*slot, 1 | 2)
                || current[(*slot - 1) as usize] != *epoch
            {
                return self.refuse();
            }
        }
        if current.contains(&0) || flags != Some(IDLE) {
            if matches!(self, Self::Issued(..) | Self::Refused) {
                return self.refuse();
            }
            *self = Self::Empty;
            return Err(WAIT);
        }
        match self {
            Self::Empty => Err(WAIT),
            Self::Refused => Err(REFUSE),
            Self::Issued(pair, children) => {
                if *pair != current || *children != objects {
                    return self.refuse();
                }
                Ok(objects)
            }
            Self::Sampling {
                pair,
                since,
                latest,
                children,
            } => {
                // A poll can withdraw or replace an authority epoch between
                // the source sample and this reply. Wait for fresh evidence.
                if *pair != current {
                    *self = Self::Empty;
                    return Err(WAIT);
                }
                // Move the existing wire map into the witness. The keys
                // identify Call vs SMS and their numeric object IDs. No
                // message content, number, or per-turn copy is retained.
                if *children != objects {
                    *children = objects;
                    *since = *latest;
                    return Err(WAIT);
                }
                if latest.duration_since(*since) < STABLE {
                    return Err(WAIT);
                }
                *self = Self::Issued(current, std::mem::take(children));
                Ok(objects)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::{modem, sim, ROOT};
    use a22x_telephony::subscription::Slot;

    fn image(pair: Pair, flags: [u32; 2]) -> Bound {
        Slot::ALL
            .into_iter()
            .filter_map(|slot| {
                let i = slot as usize;
                (pair[i] != 0).then(|| {
                    (
                        modem(slot),
                        (sim(slot), u32::from(slot.number()), pair[i], flags[i]),
                    )
                })
            })
            .collect()
    }

    fn child(kind: &str, id: u64, slot: u32, epoch: u64, pending: bool) -> Children {
        Children::from([(format!("{ROOT}/{kind}/{id}").into(), (slot, epoch, pending))])
    }

    fn sample(gate: &mut Gate, pair: Pair, now: Instant) -> Result<Children, &'static str> {
        gate.observe(pair, now);
        gate.check(&image(pair, [IDLE; 2]), Children::new(), false)
    }

    #[test]
    fn elapsed_time_and_repeated_reads_do_not_confirm_a_single_sample() {
        let mut gate = Gate::default();
        let first = Instant::now();
        let pair = [7, 9];
        let read = |g: &mut Gate| g.check(&image(pair, [IDLE; 2]), Children::new(), false);
        assert_eq!(read(&mut gate), Err(WAIT));
        gate.observe(pair, first);
        for _ in 0..3 {
            assert_eq!(read(&mut gate), Err(WAIT));
        }
        gate.observe(pair, first + STABLE - Duration::from_nanos(1));
        assert_eq!(read(&mut gate), Err(WAIT));
        gate.observe(pair, first + STABLE);
        assert_eq!(read(&mut gate), Ok(Children::new()));
        assert_eq!(read(&mut gate), Ok(Children::new()));
    }

    #[test]
    fn each_withdrawal_or_replacement_restarts_preflight_before_issue() {
        let first = Instant::now();
        let tick = |n: u32| first + STABLE / 8 * n;
        let mut gate = Gate::default();
        for n in 0..=23 {
            let pair = match n {
                0..=4 => [1, 1],
                5 => [1, 0],
                6..=8 => [1, 2],
                9 => [0, 0],
                10..=14 => [2, 3],
                _ => [3, 3],
            };
            let expected = if n < 23 {
                Err(WAIT)
            } else {
                Ok(Children::new())
            };
            assert_eq!(sample(&mut gate, pair, tick(n)), expected);
        }
        // Loss between two calls must not silently rebind the first grant.
        gate.observe([0, 3], tick(24));
        assert_eq!(sample(&mut gate, [4, 3], tick(32)), Err(REFUSE));
    }

    #[test]
    fn radio_withdrawal_resets_both_epochs_even_for_the_same_cards() {
        let mut view = super::super::authority::View::default();
        let mut gate = Gate::default();
        let first = Instant::now();
        let mut cut = |on, permille: u32| {
            view.update([11, 12], on, || 0).unwrap();
            sample(
                &mut gate,
                view.generations(),
                first + STABLE * permille / 2000,
            )
        };
        assert_eq!(cut(Some(true), 0), Err(WAIT));
        assert_eq!(cut(None, 1999), Err(WAIT));
        assert_eq!(cut(Some(true), 2000), Err(WAIT));
        assert_eq!(cut(Some(true), 3999), Err(WAIT));
        assert!(cut(Some(true), 4000).is_ok());
        assert_eq!(cut(Some(false), 4001), Err(REFUSE));
        assert_eq!(cut(Some(true), 6100), Err(REFUSE));
    }

    #[test]
    fn child_type_id_and_slot_are_part_of_the_exact_preparation() {
        let pair = [3; 2];
        let first = Instant::now();
        let lines = image(pair, [IDLE; 2]);
        let sms = || child("SMS", 10, 1, 3, false);
        for changed in [
            child("Call", 10, 1, 3, false),
            child("SMS", 11, 1, 3, false),
            child("SMS", 10, 2, 3, false),
            Children::new(),
        ] {
            let mut gate = Gate::default();
            gate.observe(pair, first);
            assert_eq!(gate.check(&lines, sms(), false), Err(WAIT));
            gate.observe(pair, first + STABLE);
            assert_eq!(gate.check(&lines, changed.clone(), false), Err(WAIT));
            gate.observe(pair, first + STABLE * 2);
            assert_eq!(gate.check(&lines, changed.clone(), false), Ok(changed));
            assert_eq!(gate.check(&lines, sms(), false), Err(REFUSE));
        }
    }

    #[test]
    fn only_a_shared_voice_start_is_a_transient_capability() {
        let mut gate = Gate::default();
        let first = Instant::now();
        let pair = [1; 2];
        gate.observe(pair, first);
        assert_eq!(
            gate.check(&image(pair, [6; 2]), Children::new(), false),
            Err(WAIT)
        );
        assert_eq!(sample(&mut gate, pair, first + STABLE), Err(WAIT));
        assert!(sample(&mut gate, pair, first + STABLE * 2).is_ok());
        assert_eq!(
            gate.check(&image(pair, [6; 2]), Children::new(), false),
            Err(REFUSE)
        );
        for bits in [0, 6, 7, IDLE | 8, IDLE | 16, IDLE | 32, IDLE | 128] {
            for flags in [[bits, IDLE], [IDLE, bits]] {
                let mut gate = Gate::default();
                assert_eq!(
                    gate.check(&image(pair, flags), Children::new(), false),
                    Err(REFUSE)
                );
                assert_eq!(sample(&mut gate, pair, first), Err(REFUSE));
            }
        }
    }

    #[test]
    fn activity_is_terminal_even_with_an_incomplete_pair() {
        let mut gate = Gate::default();
        let lines = image([1, 0], [IDLE; 2]);
        assert_eq!(gate.check(&lines, Children::new(), true), Err(REFUSE));
        for objects in [
            child("SMS", 1, 1, 1, true),
            child("Call", 1, 1, 1, true),
            child("SMS", 1, 2, 1, false),
            child("SMS", 1, 1, 2, false),
        ] {
            let mut gate = Gate::default();
            assert_eq!(gate.check(&lines, objects, false), Err(REFUSE));
        }
        for flag in [IDLE | 8, IDLE | 16, IDLE | 32, IDLE | 128] {
            let mut gate = Gate::default();
            assert_eq!(
                gate.check(&image([1, 0], [flag, 0]), Children::new(), false),
                Err(REFUSE)
            );
        }
    }

    #[test]
    fn a_new_grant_during_poll_needs_actual_samples_and_never_replaces_an_issued_pair() {
        let mut gate = Gate::default();
        let first = Instant::now();
        let next = image([1, 2], [IDLE; 2]);
        gate.observe([1, 1], first);
        gate.observe([1, 1], first + STABLE);
        assert_eq!(gate.check(&next, Children::new(), false), Err(WAIT));
        assert_eq!(sample(&mut gate, [1, 2], first + STABLE * 2), Err(WAIT));
        assert!(sample(&mut gate, [1, 2], first + STABLE * 3).is_ok());
        assert_eq!(
            gate.check(&image([1, 3], [IDLE; 2]), Children::new(), false),
            Err(REFUSE)
        );
        assert_eq!(gate.check(&next, Children::new(), false), Err(REFUSE));
    }

    /// A start in steps of 10 ms: the service samples every 150 ms, the
    /// adapter reads from 1.0 s on and is bound after 350 ms of the pair it
    /// was prepared for. SIM1 gets a new generation at `change`. When may
    /// the service write? `ends` is what the service does with the window.
    fn may_write(change: Option<u64>, ends: impl Fn(&Gate, u64) -> bool) -> u64 {
        let zero = Instant::now();
        let at = |ms| zero + Duration::from_millis(ms);
        let (mut gate, mut prepared, mut bound) = (Gate::default(), None, 0);
        for ms in (0..60_000).step_by(10) {
            let pair = [1 + u64::from(change.is_some_and(|c| ms >= c)), 1];
            if ms % 150 == 0 {
                gate.observe(pair, at(ms));
            }
            if ends(&gate, ms) {
                return ms;
            }
            if ms >= 1_000 && ms % 100 == 0 {
                let read = gate.check(&image(pair, [IDLE; 2]), Children::new(), false);
                let first = *prepared.get_or_insert(pair);
                bound = if read.is_ok() && first == pair {
                    bound + 100
                } else {
                    0
                };
                if bound > 350 {
                    return ms;
                }
            }
        }
        panic!("never")
    }

    #[test]
    fn a_new_generation_during_the_binding_does_not_hold_the_start() {
        // Before: only the adapter or the limit of 30 s ended the window.
        let old = |_: &Gate, ms| ms >= 30_000;
        assert_eq!(may_write(None, old), 1_300);
        assert_eq!(may_write(Some(1_290), old), 30_000);
        let new = |gate: &Gate, ms| gate.refused() || ms >= 4_000;
        assert_eq!(may_write(None, new), 1_300);
        let after = may_write(Some(1_290), new);
        eprintln!("new SIM1 generation while the adapter binds: before 30000 ms, after {after} ms");
        assert!(after <= 1_350, "{after}");
        // A change before the first complete view was never a problem.
        assert_eq!(may_write(Some(500), new), 1_300);
    }
}
