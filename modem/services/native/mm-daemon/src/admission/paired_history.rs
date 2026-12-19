//! One adapter lifetime. A retirement observation cannot update live
//! permissions, and a second owner-loss notification cannot re-arm a proof.

pub(super) type Generations = [u64; 2];

pub(super) struct Observed {
    initial: Generations,
    generation: Generations,
    count: u8,
}

impl Observed {
    pub(super) fn admitted(initial: Generations) -> Self {
        Self {
            initial,
            generation: initial,
            count: 2,
        }
    }

    pub(super) fn observe(&mut self, current: Generations) {
        if current != self.generation {
            self.generation = current;
            self.count = 0;
        }
        if !current.contains(&0) {
            self.count = (self.count + 1).min(2);
        }
    }

    pub(super) fn confirms(&self, current: Generations) -> bool {
        self.count == 2 && !current.contains(&0) && self.generation == current
    }

    /// Only the two complete snapshots requested by the still-live
    /// adapter can certify a changed pair. The retiring reader cannot.
    pub(super) fn freeze<T>(&self, origin: Option<T>) -> Frozen<T> {
        let valid = self.confirms(self.generation)
            && !self.initial.contains(&0)
            && self.generation != self.initial
            && self.generation[0] >= self.initial[0]
            && self.generation[1] >= self.initial[1];
        Frozen {
            initial: self.initial,
            last: self.generation,
            origin: origin.filter(|_| valid),
        }
    }
}

/// Created exactly once when Live ends, even if a daemon observation
/// precedes NameOwnerChanged. There is deliberately no restore operation.
pub(super) struct Frozen<T> {
    initial: Generations,
    last: Generations,
    origin: Option<T>,
}

impl<T> Frozen<T> {
    pub(super) fn matches(&self, initial: Generations, last: Generations) -> bool {
        self.origin.is_some() && self.initial == initial && self.last == last
    }

    /// Authenticate the stopping process before taking the one-shot proof.
    /// Any subsequent verification or transmission error leaves it spent.
    pub(super) fn take(&mut self, initial: Generations, last: Generations) -> Option<T> {
        self.matches(initial, last)
            .then(|| self.origin.take())
            .flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_current_complete_changed_pair_can_be_consumed_once() {
        for old in [[1, 1], [4, 8], [1, u64::MAX], [0, 1]] {
            for new in [
                [0, 2],
                [1, 2],
                [4, 8],
                [5, 8],
                [4, 9],
                [9, 9],
                [2, u64::MAX],
            ] {
                for count in 0..=3 {
                    let mut live = Observed::admitted(old);
                    for _ in 0..count {
                        live.observe(new);
                    }
                    let mut frozen = live.freeze(Some(37));
                    let allowed = !old.contains(&0)
                        && old != new
                        && new[0] >= old[0]
                        && new[1] >= old[1]
                        && count >= 2;
                    assert_eq!(frozen.take(new, old), None);
                    assert_eq!(frozen.take(old, old), None);
                    assert_eq!(frozen.take(old, new), allowed.then_some(37));
                    assert_eq!(frozen.take(old, new), None);
                }
            }
        }
    }

    #[test]
    fn torn_late_or_missing_evidence_never_supplies_a_transition() {
        let old = [2, 1];
        let new = [2, 2];
        let mut live = Observed::admitted(old);
        live.observe(new);
        let mut before_second = live.freeze(Some(8));
        live.observe(new);
        assert_eq!(before_second.take(old, new), None);
        assert_eq!(live.freeze(None::<u32>).take(old, new), None);
        let mut frozen = live.freeze(Some(8));
        for incomplete in [[0, 2], [2, 0], [3, 2]] {
            live.observe(incomplete);
            assert_eq!(live.freeze(Some(9)).take(old, new), None);
            assert_eq!(live.freeze(Some(9)).take(old, incomplete), None);
            assert_eq!(frozen.take(old, incomplete), None);
        }
        assert_eq!(frozen.take([3, 1], new), None);
        assert_eq!(frozen.take(old, new), Some(8));
        assert_eq!(frozen.take(old, new), None);
    }
}
