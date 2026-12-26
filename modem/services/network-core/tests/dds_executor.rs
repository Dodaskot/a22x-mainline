use a22x_network_core::{
    dds::{executor::*, Change, Mode, Stop, LTE, NR},
    Binding, Lane, Slot,
};

const LIMIT: u64 = 20_000_000_000;
const FIVE: u64 = 5_000_000_000;

fn mode(value: u8) -> Mode {
    match value {
        11 => LTE,
        75 => NR,
        3 => (6, 0),
        _ => panic!("unexpected synthetic mode"),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Call {
    Get(Slot),
    Set(Slot, u8, u8),
}

use Call::*;

type Fault<T> = Option<(usize, fn(&mut T))>;

struct Model {
    scope: Scope,
    radio: [u8; 2],
    ids: [u64; 2],
    calls: Vec<Call>,
    snapshots: usize,
    drift: Fault<Scope>,
    corrupt: Fault<Proof>,
    failed_set: Option<(usize, SetFailure)>,
    missing_get: Option<usize>,
    delay: Option<(usize, u64)>,
}

impl Model {
    fn new(target: Slot) -> Self {
        let cards = [
            Binding {
                slot: Slot::One,
                generation: 4,
            },
            Binding {
                slot: Slot::Two,
                generation: 3,
            },
        ];
        let old = 1 - target as usize;
        let mut radio = [11, 11];
        radio[old] = 75;
        Self {
            scope: Scope {
                boot: 8,
                owner: 3,
                serial: 4,
                cards,
                selected: Some(target),
                lane: Lane {
                    slot: target,
                    phase: 5,
                    want: 0,
                    step: 0,
                    fail: 0,
                    switches: 1,
                },
                previous_down: Some(cards[old]),
                foreign_pending: false,
                preference: Preference::Known {
                    common: Some(NR),
                    per_slot: [None; 2],
                },
                authorization: Authorization::Apply,
                now_ns: 100,
            },
            radio,
            ids: [16, 3],
            calls: vec![],
            snapshots: 0,
            drift: None,
            corrupt: None,
            failed_set: None,
            missing_get: None,
            delay: None,
        }
    }

    fn receipt(&mut self, call: Call, binding: Binding, deadline: u64) -> Proof {
        let i = binding.slot as usize;
        assert!(self.scope.now_ns < deadline && deadline <= LIMIT);
        assert!(deadline <= self.scope.now_ns + FIVE + 1);
        assert_eq!(binding, self.scope.cards[i]);
        self.calls.push(call);
        self.ids[i] += 1;
        let sent_ns = self.scope.now_ns + 1;
        self.scope.now_ns += 2;
        if let Some((at, delay)) = self.delay {
            if at == self.calls.len() {
                self.scope.now_ns += delay;
            }
        }
        let mut p = Proof {
            binding,
            run_ns: self.scope.boot,
            id: self.ids[i],
            sent_ns,
            received_ns: self.scope.now_ns,
            mode: mode(self.radio[i]),
        };
        if let Some((at, corrupt)) = self.corrupt {
            if at == self.calls.len() {
                corrupt(&mut p);
            }
        }
        p
    }
}

impl Owner for Model {
    fn snapshot(&mut self, _deadline: u64) -> Option<Scope> {
        self.snapshots += 1;
        if let Some((at, drift)) = self.drift {
            if at == self.snapshots {
                drift(&mut self.scope);
            }
        }
        Some(self.scope)
    }

    fn get(&mut self, binding: Binding, deadline: u64) -> Option<Proof> {
        let proof = self.receipt(Get(binding.slot), binding, deadline);
        (self.missing_get != Some(self.calls.len())).then_some(proof)
    }

    fn set(&mut self, c: Change, deadline: u64) -> Result<Proof, SetFailure> {
        let i = c.binding.slot as usize;
        let before = self.radio[i];
        assert_eq!(c.from, mode(before));
        let to = if c.to == NR { 75 } else { 11 };
        assert_eq!(mode(to), c.to);
        let failure = self
            .failed_set
            .filter(|(at, _)| *at == self.calls.len() + 1)
            .map(|(_, e)| e);
        if failure != Some(SetFailure::Rejected) {
            // Include the hard case where the change took effect but the ACK was lost.
            self.radio[i] = to;
        }
        assert_ne!(self.radio, [75, 75]);
        let proof = self.receipt(Set(c.binding.slot, before, to), c.binding, deadline);
        failure.map_or(Ok(proof), Err)
    }
}

#[test]
fn shared_30_orders_six_fresh_gets_and_two_changes_in_both_directions() {
    for slot in Slot::ALL {
        let mut m = Model::new(slot);
        let old = m.scope.previous_down.unwrap().slot;
        let original = m.radio.map(|v| Some(mode(v)));
        let r = execute(&mut m, slot, LIMIT);
        assert_eq!(r.stop, Stop::Complete);
        assert_eq!(r.recovery, Recovery::None);
        assert_eq!(r.original, original);
        assert_eq!(r.verified, m.radio.map(|v| Some(mode(v))));
        assert_eq!(
            m.calls,
            [
                Get(old),
                Get(slot),
                Set(old, 75, 11),
                Get(old),
                Get(slot),
                Set(slot, 11, 75),
                Get(old),
                Get(slot)
            ]
        );
    }
}

#[test]
fn no_mutation_for_read_only_invalid_or_conflicting_preferences() {
    for access in [
        Authorization::Denied,
        Authorization::Inspect,
        Authorization::Apply,
    ] {
        for (p, valid) in [
            (Preference::Unknown, false),
            (
                Preference::Known {
                    common: Some((0, 0)),
                    per_slot: [None; 2],
                },
                false,
            ),
            (
                Preference::Known {
                    common: Some(NR),
                    per_slot: [None, Some((30, 16))],
                },
                false,
            ),
            (
                Preference::Known {
                    common: None,
                    per_slot: [None; 2],
                },
                true,
            ),
            (
                Preference::Known {
                    common: Some(LTE),
                    per_slot: [None, Some(NR)],
                },
                true,
            ),
            (
                Preference::Known {
                    common: Some(NR),
                    per_slot: [Some(NR), None],
                },
                true,
            ),
            (
                Preference::Known {
                    common: Some(NR),
                    per_slot: [None, Some(LTE)],
                },
                true,
            ),
        ] {
            let mut m = Model::new(Slot::Two);
            m.scope.authorization = access;
            m.scope.preference = p;
            assert_eq!(execute(&mut m, Slot::Two, LIMIT).stop, Stop::Policy);
            let reads = if valid && access != Authorization::Denied {
                2
            } else {
                0
            };
            assert_eq!(m.calls.len(), reads);
            assert!(m.calls.iter().all(|c| matches!(c, Get(_))));
        }
    }
    let mut m = Model::new(Slot::Two);
    m.scope.authorization = Authorization::Inspect;
    let r = execute(&mut m, Slot::Two, LIMIT);
    assert_eq!(r.verified, [Some(NR), Some(LTE)]);
    assert_eq!(m.calls, [Get(Slot::One), Get(Slot::Two)]);
    let mut m = Model::new(Slot::Two);
    m.scope.preference = Preference::Known {
        common: None,
        per_slot: [Some(LTE), Some(NR)],
    };
    assert_eq!(execute(&mut m, Slot::Two, LIMIT).stop, Stop::Complete);
}

#[test]
fn nonautomatic_pairs_and_mismatched_target_have_no_set() {
    for (pair, stop) in [
        ([11, 75], Stop::AlreadyCorrect),
        ([11, 11], Stop::BothLte),
        ([75, 75], Stop::OtherModes),
        ([3, 11], Stop::OtherModes),
    ] {
        let mut m = Model::new(Slot::Two);
        m.radio = pair;
        assert_eq!(execute(&mut m, Slot::Two, LIMIT).stop, stop);
        assert_eq!(m.calls.len(), 2);
    }
    let mut m = Model::new(Slot::One);
    assert_eq!(execute(&mut m, Slot::Two, LIMIT).stop, Stop::Conflict);
    assert!(m.calls.is_empty());
}

#[test]
fn only_a_known_partial_transition_requires_manual_recovery() {
    for slot in Slot::ALL {
        for (at, error, stop, recovery) in [
            (3, SetFailure::Rejected, Stop::Rejected, Recovery::None),
            (
                6,
                SetFailure::Rejected,
                Stop::TargetRejected,
                Recovery::Manual,
            ),
            (3, SetFailure::Unknown, Stop::Uncertain, Recovery::Reconcile),
            (6, SetFailure::Unknown, Stop::Uncertain, Recovery::Reconcile),
        ] {
            let mut m = Model::new(slot);
            m.failed_set = Some((at, error));
            let original = m.radio.map(|v| Some(mode(v)));
            let r = execute(&mut m, slot, LIMIT);
            assert_eq!(m.calls.len(), at);
            assert_eq!((r.stop, r.recovery, r.original), (stop, recovery, original));
            assert_eq!(
                r.verified,
                match recovery {
                    Recovery::None => original,
                    Recovery::Manual => [Some(LTE); 2],
                    Recovery::Reconcile => [None; 2],
                }
            );
        }
    }
}

#[test]
fn invalid_receipts_never_release_a_later_step() {
    let corruptions: &[fn(&mut Proof)] = &[
        |p| p.binding.generation += 1,
        |p| p.run_ns += 1,
        |p| p.id = 0,
        |p| p.id = u64::MAX,
        |p| p.sent_ns = 1,
        |p| p.sent_ns = p.received_ns,
        |p| p.received_ns += 1,
        |p| p.mode = (0, 0),
    ];
    for at in 1..=8 {
        for &corrupt in corruptions {
            let mut m = Model::new(Slot::Two);
            m.corrupt = Some((at, corrupt));
            let r = execute(&mut m, Slot::Two, LIMIT);
            assert_eq!(m.calls.len(), at);
            assert_eq!(r.verified, [None; 2]);
            assert_eq!(
                r.recovery,
                if at <= 2 {
                    Recovery::None
                } else {
                    Recovery::Reconcile
                }
            );
        }
        if at >= 3 {
            let mut m = Model::new(Slot::Two);
            m.corrupt = Some((at, |p| p.id += 1));
            assert_eq!(execute(&mut m, Slot::Two, LIMIT).stop, Stop::Uncertain);
            assert_eq!(m.calls.len(), at);
        }
    }
    for at in 3..=8 {
        let mut m = Model::new(Slot::Two);
        m.corrupt = Some((at, |p| p.mode = if p.mode == NR { LTE } else { NR }));
        let r = execute(&mut m, Slot::Two, LIMIT);
        assert_eq!(r.recovery, Recovery::Reconcile);
        assert_eq!(
            m.calls.len(),
            match at {
                4 => 5,
                7 => 8,
                _ => at,
            }
        );
    }
}

#[test]
fn check_owner_and_both_cards_at_each_boundary() {
    let changes: &[fn(&mut Scope)] = &[
        |s| s.boot += 1,
        |s| s.owner += 1,
        |s| s.serial += 1,
        |s| s.cards[0].generation += 1,
        |s| s.cards[1].generation += 1,
        |s| s.lane.switches += 1,
        |s| s.lane.phase = 4,
        |s| s.lane.fail = 1,
        |s| s.selected = None,
        |s| s.previous_down = None,
        |s| s.foreign_pending = true,
        |s| s.preference = Preference::Unknown,
        |s| s.authorization = Authorization::Denied,
        |s| s.now_ns = 1,
    ];
    for at in 2..=17 {
        for &drift in changes {
            let mut m = Model::new(Slot::Two);
            m.drift = Some((at, drift));
            let r = execute(&mut m, Slot::Two, LIMIT);
            assert_ne!(r.stop, Stop::Complete);
            assert_eq!(m.calls.len(), (at - 1) / 2);
        }
    }
}

#[test]
fn five_seconds_is_inclusive_but_the_owner_deadline_is_exclusive() {
    for (delay, limit, valid) in [
        (FIVE - 3, LIMIT, true),
        (FIVE - 2, LIMIT, false),
        (0, 104, false),
        (0, 105, true),
    ] {
        let mut m = Model::new(Slot::Two);
        m.scope.authorization = Authorization::Inspect;
        m.delay = Some((2, delay));
        let r = execute(&mut m, Slot::Two, limit);
        assert_eq!(r.verified[0].is_some(), valid);
    }
    for at in 1..=8 {
        let mut m = Model::new(Slot::Two);
        m.delay = Some((at, FIVE + 1));
        assert_ne!(execute(&mut m, Slot::Two, LIMIT).stop, Stop::Complete);
        assert_eq!(m.calls.len(), at);
    }
}

#[test]
fn no_reissue_if_an_independent_get_does_not_arrive() {
    for at in [1, 2, 4, 5, 7, 8] {
        let mut m = Model::new(Slot::Two);
        m.missing_get = Some(at);
        let r = execute(&mut m, Slot::Two, LIMIT);
        assert_eq!(m.calls.len(), at);
        assert_eq!(
            r.stop,
            if at <= 2 {
                Stop::Unconfirmed
            } else {
                Stop::Uncertain
            }
        );
        assert_eq!(r.verified, [None; 2]);
    }
}

#[test]
fn no_effect_without_a_current_grant_and_usable_request_serial() {
    for serial in [0, u64::MAX] {
        let mut m = Model::new(Slot::Two);
        m.scope.serial = serial;
        assert_eq!(execute(&mut m, Slot::Two, LIMIT).stop, Stop::Conflict);
        assert!(m.calls.is_empty());
    }
    let mut m = Model::new(Slot::Two);
    m.drift = Some((6, |s| s.authorization = Authorization::Inspect));
    let r = execute(&mut m, Slot::Two, LIMIT);
    assert_eq!((r.stop, r.recovery), (Stop::Conflict, Recovery::None));
    assert_eq!(r.original, [Some(NR), Some(LTE)]);
    assert_eq!(r.verified, [None; 2]);
    assert_eq!(m.calls.len(), 2);
}

#[test]
fn returning_to_lte_requires_a_real_handoff_and_releases_only_the_previous_slot() {
    for selected in Slot::ALL {
        let i = selected as usize;
        let old = Slot::ALL[1 - i];
        let create = || {
            let mut m = Model::new(selected);
            let mut per_slot = [Some(NR); 2];
            per_slot[i] = Some(LTE);
            m.scope.preference = Preference::Known {
                common: None,
                per_slot,
            };
            m
        };
        let expected = [
            Get(old),
            Get(selected),
            Set(old, 75, 11),
            Get(old),
            Get(selected),
        ];
        for previous in [None, Some((6, 0)), Some(LTE), Some(NR)] {
            for next in [None, Some((6, 0)), Some(LTE), Some(NR)] {
                for grant in [
                    Authorization::Denied,
                    Authorization::Inspect,
                    Authorization::Apply,
                ] {
                    let mut m = create();
                    let mut per_slot = [previous; 2];
                    per_slot[i] = next;
                    m.scope.preference = Preference::Known {
                        common: None,
                        per_slot,
                    };
                    m.scope.authorization = grant;
                    let r = release_previous(&mut m, selected, LIMIT);
                    if grant == Authorization::Apply
                        && next == Some(LTE)
                        && matches!(previous, Some(LTE | NR))
                    {
                        assert_eq!(r.stop, Stop::Complete);
                        assert_eq!(r.verified, [Some(LTE); 2]);
                        assert_eq!(m.calls, expected);
                    } else {
                        assert_ne!(r.stop, Stop::Complete);
                        assert!(m.calls.is_empty());
                    }
                }
            }
        }
        for change in [
            (|s: &mut Scope| s.lane.switches = 0) as fn(&mut Scope),
            |s| s.previous_down = None,
            |s| s.selected = None,
            |s| s.foreign_pending = true,
            |s| s.preference = Preference::Unknown,
        ] {
            let mut m = create();
            change(&mut m.scope);
            assert_ne!(
                release_previous(&mut m, selected, LIMIT).stop,
                Stop::Complete
            );
            assert!(m.calls.is_empty());
        }
        for new in [3, 11, 75] {
            for prior in [3, 11, 75] {
                let mut m = create();
                m.radio[i] = new;
                m.radio[1 - i] = prior;
                let r = release_previous(&mut m, selected, LIMIT);
                if (new, prior) == (11, 75) {
                    assert_eq!(r.stop, Stop::Complete);
                    assert_eq!(m.calls, expected);
                } else {
                    assert_eq!(
                        r.stop,
                        if (new, prior) == (11, 11) {
                            Stop::BothLte
                        } else {
                            Stop::OtherModes
                        }
                    );
                    assert_eq!(m.calls, expected[..2]);
                }
            }
        }
        for n in 1..=5 {
            let mut m = create();
            m.corrupt = Some((n, |p| p.binding.generation += 1));
            let r = release_previous(&mut m, selected, LIMIT);
            assert_ne!(r.stop, Stop::Complete);
            assert_eq!(m.calls, expected[..n]);
            assert_eq!(r.verified, [None; 2]);
        }
    }
}

#[test]
fn capping_the_selected_line_is_one_explicit_change_with_four_receipts() {
    for slot in Slot::ALL {
        let i = slot as usize;
        let other = Slot::ALL[1 - i];
        for auth in [
            Authorization::Denied,
            Authorization::Inspect,
            Authorization::Apply,
        ] {
            for requested in [None, Some((6, 0)), Some(LTE), Some(NR)] {
                for peer in [None, Some((6, 0)), Some(LTE), Some(NR)] {
                    let mut m = Model::new(slot);
                    m.radio = [11; 2];
                    m.radio[i] = 75;
                    let mut per_slot = [peer; 2];
                    per_slot[i] = requested;
                    m.scope.preference = Preference::Known {
                        common: None,
                        per_slot,
                    };
                    m.scope.authorization = auth;
                    let r = limit_selected(&mut m, slot, LIMIT);
                    if auth == Authorization::Apply
                        && requested == Some(LTE)
                        && matches!(peer, Some(LTE | NR))
                    {
                        assert_eq!(r.stop, Stop::Complete);
                        assert_eq!(r.verified, [Some(LTE); 2]);
                        assert_eq!(
                            m.calls,
                            [
                                Get(other),
                                Get(slot),
                                Set(slot, 75, 11),
                                Get(other),
                                Get(slot)
                            ]
                        );
                    } else {
                        assert_ne!(r.stop, Stop::Complete);
                        assert!(m.calls.is_empty());
                    }
                }
            }
        }
    }
}

#[test]
fn an_uncertain_limit_does_not_repeat_or_reenable_5g() {
    for slot in Slot::ALL {
        let make = || {
            let mut m = Model::new(slot);
            m.radio = [11; 2];
            m.radio[slot as usize] = 75;
            m.scope.preference = Preference::Known {
                common: None,
                per_slot: [Some(LTE); 2],
            };
            m
        };
        let mut m = make();
        // A regular DDS request is not a request to cap the selected line.
        assert_ne!(execute_selected(&mut m, slot, LIMIT).stop, Stop::Complete);
        assert_eq!(m.calls.len(), 2);
        let mut m = make();
        m.radio[slot as usize] = 11;
        assert_eq!(limit_selected(&mut m, slot, LIMIT).stop, Stop::BothLte);
        assert_eq!(m.calls.len(), 2);
        for error in [SetFailure::Unknown, SetFailure::Rejected] {
            let mut m = make();
            m.failed_set = Some((3, error));
            let r = limit_selected(&mut m, slot, LIMIT);
            assert_ne!(r.stop, Stop::Complete);
            assert_eq!(m.calls.len(), 3);
            assert_eq!(m.calls[2], Set(slot, 75, 11));
            if error == SetFailure::Unknown {
                assert_eq!(r.recovery, Recovery::Reconcile);
                assert_eq!(r.verified, [None; 2]);
            }
        }
    }
}

#[test]
fn explicit_selection_can_enable_only_the_selected_slot_from_both_lte() {
    for slot in Slot::ALL {
        let i = slot as usize;
        let peer = Slot::ALL[1 - i];
        for auth in [
            Authorization::Apply,
            Authorization::Inspect,
            Authorization::Denied,
        ] {
            for desired in [None, Some(LTE), Some(NR)] {
                let mut m = Model::new(slot);
                m.radio = [11, 11];
                m.scope.authorization = auth;
                m.scope.preference = Preference::Known {
                    common: desired,
                    per_slot: [None; 2],
                };
                let report = execute_selected(&mut m, slot, LIMIT);
                if auth == Authorization::Apply && desired == Some(NR) {
                    assert_eq!(report.stop, Stop::Complete);
                    assert_eq!(report.original, [Some(LTE); 2]);
                    assert_eq!(report.verified[i], Some(NR));
                    assert_eq!(report.verified[1 - i], Some(LTE));
                    assert_eq!(
                        m.calls,
                        [
                            Get(peer),
                            Get(slot),
                            Set(slot, 11, 75),
                            Get(peer),
                            Get(slot)
                        ]
                    );
                } else {
                    assert_ne!(report.stop, Stop::Complete);
                    assert!(m.calls.iter().all(|c| matches!(c, Get(_))));
                }
            }
        }
        let mut m = Model::new(slot);
        m.radio = [11, 11];
        m.scope.preference = Preference::Known {
            common: None,
            per_slot: [Some(NR); 2],
        };
        assert_eq!(execute_selected(&mut m, slot, LIMIT).stop, Stop::BothLte);
        assert_eq!(m.calls, [Get(peer), Get(slot)]);
        for error in [SetFailure::Rejected, SetFailure::Unknown] {
            let mut m = Model::new(slot);
            m.radio = [11, 11];
            m.failed_set = Some((3, error));
            let report = execute_selected(&mut m, slot, LIMIT);
            assert_ne!(report.stop, Stop::Complete);
            assert_ne!(report.recovery, Recovery::Manual);
            assert_eq!(m.calls, [Get(peer), Get(slot), Set(slot, 11, 75)]);
        }
    }
}

#[path = "support/observed.rs"]
mod observed;
