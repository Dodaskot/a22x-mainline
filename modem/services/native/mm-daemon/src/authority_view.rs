//! Published Authority1 generations for this bus ownership period.
//!
//! Keep physical bindings unchanged across a radio outage. An Authority1
//! generation is normally the SIM serial. After a withdrawal without a SIM
//! change the old grant must never become valid again, even if a consumer
//! did not sample the gap.

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) struct View {
    current: [u64; 2],
    last: [u64; 2],
    issued: [u64; 2],
    issued_for: [u64; 2],
    floor: [u64; 2],
    notified: [(u64, u32); 2],
    online: bool,
    blocked: bool,
    interrupted: bool,
}

impl View {
    /// A confirmed airplane observation is independent of the last data
    /// sample. Revoke immediately. An inconclusive observation cannot lift
    /// the restriction, and even a short outage must retire the old epoch.
    #[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
    pub(crate) fn observe_blocked(&mut self, blocked: Option<bool>) {
        if let Some(blocked) = blocked {
            self.blocked = blocked;
            self.interrupted |= blocked;
        }
    }

    pub(crate) fn generations(&self) -> [u64; 2] {
        if self.interrupted {
            return [0; 2];
        }
        self.published()
    }

    fn published(&self) -> [u64; 2] {
        std::array::from_fn(|i| {
            if self.online && self.current[i] != 0 {
                self.issued[i]
            } else {
                0
            }
        })
    }

    pub(crate) fn accepts(&self, slot: usize, generation: u64) -> bool {
        generation != 0 && self.current.get(slot) == Some(&generation)
    }

    pub(crate) fn epoch(&self, slot: usize, owner: u64) -> Option<u64> {
        (self.online && !self.interrupted && self.accepts(slot, owner)).then(|| self.issued[slot])
    }

    pub(crate) fn child(&self, slot: usize, owner: u64, id: u64) -> Option<u64> {
        self.epoch(slot, owner).filter(|_| id > self.floor[slot])
    }

    /// Parent changes are already announced by update(). A capability
    /// change on the same live modem needs its own single notification.
    pub(crate) fn observe_flags(&mut self, flags: [u32; 2]) -> bool {
        let current = self.generations();
        let mut changed = false;
        for (i, epoch) in current.into_iter().enumerate() {
            let (prior, bits) = self.notified[i];
            changed |= epoch != 0 && epoch == prior && flags[i] != bits;
            self.notified[i] = (epoch, flags[i]);
        }
        changed
    }

    #[cfg(test)]
    pub(crate) fn refresh(&mut self, observed: [u64; 2]) -> Result<bool, &'static str> {
        self.update(observed, Some(true), || unreachable!())
    }

    /// Validate both slots before committing either one. The independent
    /// mobile-data toggle cannot grant or revoke access to the radio.
    pub(crate) fn update(
        &mut self,
        observed: [u64; 2],
        radio_on: Option<bool>,
        highest_child: impl FnOnce() -> u64,
    ) -> Result<bool, &'static str> {
        let mut next = *self;
        next.online = radio_on == Some(true) && !self.blocked;
        next.interrupted = false;
        let mut resumed = [false; 2];
        for (slot, generation) in observed.into_iter().enumerate() {
            next.current[slot] = generation;
            if generation != 0 && generation != self.current[slot] {
                if generation <= self.last[slot] {
                    return Err("retired Authority1 generation");
                }
                next.last[slot] = generation;
            }
            if !next.online || generation == 0 || self.epoch(slot, generation).is_some() {
                continue;
            }
            next.issued[slot] = self.issued[slot]
                .checked_add(1)
                .ok_or("Authority1 generation exhausted")?
                .max(generation);
            resumed[slot] = self.issued_for[slot] == generation;
            next.issued_for[slot] = generation;
        }
        // Backend::insert allocates monotonically within this bus instance.
        // Keep old local drafts and call history available via ordinary MM
        // without rebinding a single old child to the replacement grant.
        if resumed.contains(&true) {
            let high = highest_child();
            for (slot, same_card) in resumed.into_iter().enumerate() {
                if same_card {
                    next.floor[slot] = next.floor[slot].max(high);
                }
            }
        }
        // Compare with the last announced pair, even if an observation
        // already made the old grant unusable before this publication.
        let changed = next.published() != self.published();
        *self = next;
        Ok(changed)
    }
}

/// A pending operation or a stale session alone does not grant USSD
/// Respond/Cancel. The published MM state must also show a live dialogue.
pub(crate) fn dialogue_flags(flags: u32, state: u32) -> u32 {
    if matches!(state, 2 | 3) && flags & 4 != 0 {
        flags
    } else {
        flags & !8
    }
}

/// The sole dispatcher supplies its own connection and the established
/// peer policy. A read needs the service UID. A write additionally needs
/// the current adapter owner, including the paired admission checks.
pub(crate) fn authorize(
    sender: Option<&str>,
    uid: u32,
    mutating: bool,
    lookup_uid: impl FnOnce(&str) -> Option<u32>,
    verify_adapter: impl FnOnce(&str) -> bool,
) -> bool {
    let Some(sender) = sender.filter(|s| s.starts_with(':') && s.len() > 1) else {
        return false;
    };
    lookup_uid(sender) == Some(uid) && (!mutating || verify_adapter(sender))
}

/// A queued transmission may still appear as Draft. Conversely a retained
/// Sending state remains busy even after the queue no longer names it.
pub(crate) fn sms_flags(base: u32, sending: bool) -> u32 {
    base | (u32::from(sending) << 4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flight_observation_revokes_before_data_poll_and_unknown_cannot_release_it() {
        let mut v = View::default();
        let owners = [1, 4];
        v.refresh(owners).unwrap();
        v.observe_blocked(Some(true));
        assert_eq!(v.generations(), [0; 2]);
        assert_eq!(v.epoch(0, 1), None);
        assert_eq!(v.child(1, 4, 8), None);
        assert!(v.accepts(1, 4)); // live SIM registration stays available
        assert_eq!(v.update(owners, Some(true), || 8), Ok(true));
        for unavailable in [None, Some(true), None] {
            v.observe_blocked(unavailable);
            assert_eq!(v.update(owners, Some(true), || 8), Ok(false));
            assert_eq!(v.generations(), [0; 2]);
        }
        v.observe_blocked(Some(false));
        for radio in [Some(false), None] {
            assert_eq!(v.update(owners, radio, || 8), Ok(false));
            assert_eq!(v.generations(), [0; 2]);
        }
        assert_eq!(v.update(owners, Some(true), || 8), Ok(true));
        assert_eq!(v.generations(), [2, 5]);
        assert_eq!(v.child(1, 4, 8), None);
        assert_eq!(v.child(1, 4, 9), Some(5));
    }

    #[test]
    fn a_complete_radio_gap_inside_a_single_turn_still_retires_stale_grants() {
        let mut v = View::default();
        let owners = [2, 1];
        v.refresh(owners).unwrap();
        for _ in 0..2 {
            v.observe_blocked(Some(true));
            v.observe_blocked(Some(false));
            assert_eq!(v.generations(), [0, 0]);
            assert_eq!(v.child(0, 2, 21), None);
        }
        assert_eq!(v.update(owners, Some(true), || 21), Ok(true));
        assert_eq!(v.generations(), [3, 2]);
        assert_eq!(v.child(0, 2, 21), None);
        assert_eq!(v.child(0, 2, 22), Some(3));
        v.observe_blocked(Some(false));
        assert_eq!(v.refresh(owners), Ok(false));
    }

    #[test]
    fn sending_survives_queue_removal_without_a_spurious_rights_notification() {
        let mut v = View::default();
        v.refresh([1; 2]).unwrap();
        assert!(!v.observe_flags([0x47; 2]));
        assert!(v.observe_flags([0x47, sms_flags(0x57, false)]));
        assert!(!v.observe_flags([0x47, sms_flags(0x47, true)]));
        assert!(v.observe_flags([0x47, sms_flags(0x47, false)]));
        assert!(!v.observe_flags([0x47; 2]));
    }

    #[test]
    fn radio_suspension_changes_both_grants_once_and_keeps_both_physical_owners() {
        let pair = [7, 11];
        let mut v = View::default();
        let unused = || panic!("ordinary polls must not scan retained children");
        for value in [None, Some(false), None] {
            assert_eq!(v.update(pair, value, unused), Ok(false));
            assert_eq!(v.generations(), [0; 2]);
            for (slot, owner) in pair.into_iter().enumerate() {
                assert!(v.accepts(slot, owner));
                assert_eq!(v.epoch(slot, owner), None);
                assert_eq!(v.child(slot, owner, 90), None);
            }
        }
        assert_eq!(v.update(pair, Some(true), unused), Ok(true));
        assert_eq!(v.generations(), pair);
        assert_eq!(v.child(1, 11, 90), Some(11));
        assert_eq!(v.update(pair, Some(true), unused), Ok(false));
        for (off, expected) in [(Some(false), [8, 12]), (None, [9, 13])] {
            assert_eq!(v.update(pair, off, unused), Ok(true));
            assert_eq!(v.update(pair, off, unused), Ok(false));
            assert_eq!(v.generations(), [0, 0]);
            assert_eq!(v.update(pair, Some(true), || 91), Ok(true));
            assert_eq!(v.generations(), expected);
            assert_eq!(v.update(pair, Some(true), unused), Ok(false));
            for (slot, owner) in pair.into_iter().enumerate() {
                assert!(v.accepts(slot, owner));
                assert_eq!(v.epoch(slot, owner), Some(expected[slot]));
                assert_eq!(v.epoch(slot, expected[slot]), None);
                assert_eq!(v.child(slot, owner, 90), None);
                assert_eq!(v.child(slot, owner, 91), None);
                assert_eq!(v.child(slot, owner, 92), Some(expected[slot]));
            }
        }
        // A later physical replacement must not collide with a public
        // generation allocated during a preceding radio recovery.
        assert_eq!(v.update([8, 11], Some(true), unused), Ok(true));
        assert_eq!(v.generations(), [10, 13]);
        assert_eq!(v.child(0, 7, 92), None);
        assert_eq!(v.child(1, 11, 92), Some(13));
    }

    #[test]
    fn replacement_during_suspension_is_distinct_from_a_surviving_card() {
        for slot in 0..2 {
            let mut view = View::default();
            view.refresh([4, 4]).unwrap();
            let mut replacement = [4, 4];
            replacement[slot] = 9;
            assert_eq!(view.update([4, 4], None, || 0), Ok(true));
            assert_eq!(view.update(replacement, None, || 0), Ok(false));
            assert_eq!(view.update(replacement, Some(true), || 9), Ok(true));
            assert_eq!(view.child(slot, 4, 10), None);
            assert_eq!(view.child(slot, 9, 9), Some(9));
            assert_eq!(view.child(1 - slot, 4, 9), None);
            assert_eq!(view.child(1 - slot, 4, 10), Some(5));
        }
    }

    #[test]
    fn exhausted_public_serial_cannot_partially_reopen_a_pair() {
        for slot in 0..2 {
            let mut pair = [1; 2];
            pair[slot] = u64::MAX - 1;
            let mut v = View::default();
            v.refresh(pair).unwrap();
            v.update(pair, Some(false), || 0).unwrap();
            assert_eq!(v.update(pair, Some(true), || 0), Ok(true));
            assert_eq!(v.generations()[slot], u64::MAX);
            v.update(pair, Some(false), || 0).unwrap();
            let prior = v;
            assert_eq!(
                v.update(pair, Some(true), || panic!("must not publish")),
                Err("Authority1 generation exhausted")
            );
            assert_eq!(v, prior);
            assert_eq!(v.generations(), [0; 2]);
        }
    }

    #[test]
    fn published_rights_need_an_owner_and_match_the_visible_dialogue() {
        for flags in 0..=127 {
            for state in 0..=4 {
                let expected = if flags & 4 != 0 && matches!(state, 2 | 3) {
                    flags
                } else {
                    flags & !8
                };
                assert_eq!(dialogue_flags(flags, state), expected);
            }
        }
        let mut view = View::default();
        view.refresh([1, 2]).unwrap();
        assert!(!view.observe_flags([0x47, 0x47]));
        for pair in [[0x4f, 0x47], [0x47, 0x57], [0x47, 0x67], [0x47, 0x47]] {
            assert!(view.observe_flags(pair));
            assert!(!view.observe_flags(pair));
        }
        assert_eq!(view.refresh([1, 0]), Ok(true));
        assert!(!view.observe_flags([0x47, 0]));
        assert!(!view.observe_flags([0x47, 0x47]));
        assert_eq!(view.refresh([1, 3]), Ok(true));
        assert!(!view.observe_flags([0x47, 0x4f]));
    }

    #[test]
    fn both_slots_publish_only_visible_changes_once() {
        let mut v = View::default();
        for (pair, changed) in [
            ([0, 0], false),
            ([1, 1], true),
            ([1, 1], false),
            ([1, 0], true),
            ([1, 0], false),
            ([1, 4], true),
            ([2, 4], true),
            ([3, 5], true),
            ([0, 0], true),
            ([0, 0], false),
        ] {
            assert_eq!(v.refresh(pair), Ok(changed));
            assert_eq!(v.generations(), pair);
            for (slot, generation) in pair.into_iter().enumerate() {
                assert_eq!(v.accepts(slot, generation), generation != 0);
                assert!(!v.accepts(slot, 0));
            }
        }
    }

    #[test]
    fn stale_owner_cannot_reappear_or_partially_change_the_other_slot() {
        for slot in 0..2 {
            let other = 1 - slot;
            let mut v = View::default();
            v.refresh([7, 7]).unwrap();
            let mut hidden = [7, 7];
            hidden[slot] = 0;
            assert_eq!(v.refresh(hidden), Ok(true));
            assert!(!v.accepts(slot, 7));
            assert!(v.accepts(other, 7));
            let committed = v;
            for old in [1, 6, 7] {
                let mut sample = [8, 8];
                sample[slot] = old;
                assert!(v.refresh(sample).is_err());
                assert_eq!(v, committed);
            }
            assert_eq!(v.refresh([8, 8]), Ok(true));
            assert!(!v.accepts(slot, 7));
            assert!(v.accepts(slot, 8));
            assert!(v.refresh([7, 7]).is_err());
            assert_eq!(v.generations(), [8, 8]);
        }
    }

    #[test]
    fn maximum_generation_never_wraps_or_revives() {
        let mut v = View::default();
        assert_eq!(v.refresh([u64::MAX, 1]), Ok(true));
        assert_eq!(v.refresh([0, 1]), Ok(true));
        for n in [1, u64::MAX] {
            assert!(v.refresh([n, 1]).is_err());
            assert_eq!(v.generations(), [0, 1]);
        }
    }

    #[test]
    fn unknown_peer_or_wrong_uid_stops_before_adapter_check() {
        for mutating in [false, true] {
            for name in [None, Some(""), Some(":"), Some("org.ofono")] {
                assert!(!authorize(name, 12, mutating, |_| panic!(), |_| panic!()));
            }
            for uid in [None, Some(99)] {
                assert!(!authorize(
                    Some(":1.7"),
                    12,
                    mutating,
                    |_| uid,
                    |_| panic!()
                ));
            }
        }
    }

    #[test]
    fn observation_is_read_only_and_each_invoke_rechecks_the_current_peer() {
        let uid = |sender: &str| {
            assert_eq!(sender, ":1.7");
            Some(12)
        };
        assert!(authorize(Some(":1.7"), 12, false, uid, |_| panic!()));
        for owner in [Some(":1.7"), None, Some(":1.9"), Some(":1.7")] {
            let ok = authorize(Some(":1.7"), 12, true, uid, |name| Some(name) == owner);
            assert_eq!(ok, owner == Some(":1.7"));
        }
    }

    #[test]
    fn sending_is_additive_and_never_grants_a_routing_capability() {
        for flags in 0..=127 {
            assert_eq!(sms_flags(flags, false), flags);
            assert_eq!(sms_flags(flags, true), flags | 16);
        }
    }
}
