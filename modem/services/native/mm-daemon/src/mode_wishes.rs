// SPDX-License-Identifier: GPL-2.0-or-later
//! A network mode which the user chose while a line was in use. The modem
//! would register anew and could end the call, so the choice waits for the
//! end of the call and is then checked again from the beginning. It
//! lives in memory only and belongs to one card: what has not reached the
//! modem is never saved as if it had.
use a22x_telephony::subscription::{Binding, Slot};

const SECOND: u64 = 1_000_000_000;
/// The end of a call is several reports of the modem.
const SETTLE_NS: u64 = 2 * SECOND;
/// Between two looks at lines which are not ready.
const AGAIN_NS: u64 = SECOND;
/// Without a call the line gets this long to become free.
const LIMIT_NS: u64 = 180 * SECOND;

pub(super) const CALL: &str = "call";
pub(super) const LINES: &str = "lines";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Wish {
    owner: Binding,
    allowed: u32,
    waits: &'static str,
    /// Since when no call has been up.
    free: Option<u64>,
    next: u64,
    /// In the queue of the modem now.
    running: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Step {
    Ask(Slot, u32),
    /// Given up: the line never became free.
    Expired(Binding),
}

#[derive(Default)]
pub(super) struct Wishes {
    wishes: [Option<Wish>; 2],
    results: [Option<(Binding, &'static str, u64)>; 2],
}

impl Wishes {
    /// The newest choice for this card, whatever waited before.
    pub(super) fn keep(&mut self, owner: Binding, allowed: u32, call: bool, now: u64) {
        let i = owner.slot as usize;
        let free = self.wishes[i]
            .filter(|w| w.owner == owner && w.allowed == allowed)
            .and_then(|w| w.free);
        self.wishes[i] = Some(Wish {
            owner,
            allowed,
            waits: if call { CALL } else { LINES },
            free: if call { None } else { free.or(Some(now)) },
            next: now.saturating_add(AGAIN_NS),
            running: false,
        });
        self.results[i] = None;
    }

    pub(super) fn cancel(&mut self, slot: Slot) {
        self.wishes[slot as usize] = None;
        self.results[slot as usize] = None;
    }

    pub(super) fn pending(&self, owner: Binding) -> Option<(u32, &'static str)> {
        self.wishes[owner.slot as usize]
            .filter(|w| w.owner == owner)
            .map(|w| (w.allowed, w.waits))
    }

    pub(super) fn result(&self, owner: Binding) -> Option<(&'static str, u64)> {
        self.results[owner.slot as usize]
            .filter(|(of, ..)| *of == owner)
            .map(|(_, result, at)| (result, at))
    }

    /// The modem has answered, or the service has refused.
    pub(super) fn done(&mut self, owner: Binding, result: &'static str, at: u64) {
        let i = owner.slot as usize;
        self.wishes[i].take_if(|w| w.owner != owner || w.running);
        self.results[i] = Some((owner, result, at));
    }

    /// At most one step. `ready` says that nothing else waits for the modem.
    pub(super) fn step(
        &mut self,
        owners: [Binding; 2],
        call: bool,
        ready: bool,
        now: u64,
    ) -> Option<Step> {
        for slot in Slot::ALL {
            let kept = &mut self.wishes[slot as usize];
            // Another card never gets the choice made for this one.
            kept.take_if(|w| w.owner != owners[slot as usize]);
            let Some(wish) = kept.as_mut().filter(|w| !w.running) else {
                continue;
            };
            if call {
                (wish.free, wish.waits) = (None, CALL);
                continue;
            }
            let free = *wish.free.get_or_insert(now);
            if wish.waits == CALL {
                wish.waits = LINES;
                wish.next = now.saturating_add(SETTLE_NS);
            }
            if now.saturating_sub(free) >= LIMIT_NS {
                let owner = wish.owner;
                *kept = None;
                return Some(Step::Expired(owner));
            }
            if ready && now >= wish.next {
                wish.running = true;
                return Some(Step::Ask(slot, wish.allowed));
            }
        }
        None
    }

    /// When a turn is needed although nothing is reported. A call reports
    /// its own end.
    pub(super) fn deadline(&self) -> Option<u64> {
        self.wishes
            .iter()
            .flatten()
            .filter(|w| !w.running && w.free.is_some())
            .map(|w| w.next)
            .min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: u64 = SECOND;

    fn cards(first: u64) -> [Binding; 2] {
        Slot::ALL.map(|slot| Binding {
            slot,
            generation: first,
        })
    }

    #[test]
    fn a_choice_waits_for_the_end_of_the_call_and_is_asked_once() {
        for slot in Slot::ALL {
            let cards = cards(1);
            let owner = cards[slot as usize];
            let mut w = Wishes::default();
            w.keep(owner, 14, true, S);
            assert_eq!(w.pending(owner), Some((14, CALL)));
            // However long the call takes: no deadline, nothing sent.
            for at in [2, 600, 7200] {
                assert_eq!(w.step(cards, true, true, at * S), None);
                assert_eq!(w.deadline(), None);
            }
            assert_eq!(w.step(cards, false, true, 7201 * S), None);
            assert_eq!(w.pending(owner), Some((14, LINES)));
            assert_eq!(w.deadline(), Some(7203 * S));
            // A second call before that starts the wait again.
            assert_eq!(w.step(cards, true, true, 7202 * S), None);
            assert_eq!(w.step(cards, false, true, 7300 * S), None);
            assert_eq!(w.step(cards, false, false, 7302 * S), None);
            let ask = Some(Step::Ask(slot, 14));
            assert_eq!(w.step(cards, false, true, 7302 * S), ask);
            assert_eq!(w.step(cards, false, true, 7303 * S), None);
            assert_eq!(w.pending(owner), Some((14, LINES)));
            w.done(owner, "applied", 7304 * S);
            assert_eq!(w.pending(owner), None);
            assert_eq!(w.result(owner), Some(("applied", 7304 * S)));
            assert_eq!(w.step(cards, false, true, 7400 * S), None);
        }
    }

    #[test]
    fn lines_which_stay_busy_without_a_call_end_the_wait() {
        let cards = cards(1);
        let mut w = Wishes::default();
        let mut at = S;
        w.keep(cards[0], 14, false, at);
        let mut asked = 0;
        loop {
            at += S;
            match w.step(cards, false, true, at) {
                Some(Step::Ask(Slot::One, 14)) => {
                    asked += 1;
                    // Registering again after a change of VoLTE.
                    w.keep(cards[0], 14, false, at);
                }
                Some(Step::Expired(owner)) => {
                    assert_eq!(owner, cards[0]);
                    break;
                }
                other => assert_eq!(other, None),
            }
        }
        assert_eq!(at, 181 * S);
        assert!(asked > 60, "{asked}");
        assert_eq!(w.pending(cards[0]), None);
    }

    #[test]
    fn a_newer_choice_a_cancel_and_another_card_replace_the_old_one() {
        let old = cards(1);
        let mut w = Wishes::default();
        w.keep(old[0], 14, true, S);
        w.keep(old[0], 6, true, 2 * S);
        w.keep(old[1], 14, true, 2 * S);
        assert_eq!(w.pending(old[0]), Some((6, CALL)));
        w.cancel(Slot::Two);
        assert_eq!(w.pending(old[1]), None);
        let new = cards(2);
        assert_eq!(w.pending(new[0]), None);
        for at in 3..60 {
            assert_eq!(w.step(new, false, true, at * S), None);
        }
        assert_eq!(w.step(old, false, true, 90 * S), None);
        w.done(old[0], "applied", 91 * S);
        assert_eq!(w.result(new[0]), None);
    }
}
