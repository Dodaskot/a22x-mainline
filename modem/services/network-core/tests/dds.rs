use a22x_network_core::{dds::*, Binding, Outcome, Slot};

const CARDS: [Binding; 2] = [
    Binding {
        slot: Slot::One,
        generation: 7,
    },
    Binding {
        slot: Slot::Two,
        generation: 9,
    },
];
const BOTH: Pair = [Some(LTE); 2];
const STEPS: [Step; 3] = [
    Step::LowerPrevious,
    Step::RaiseTarget,
    Step::RestorePrevious,
];
const MODES: [Option<Mode>; 6] = [
    None,
    Some(LTE),
    Some(NR),
    Some((6, 0)),
    Some((30, 16)),
    Some((0, 0)),
];

fn start(target: Slot) -> Cut {
    Cut {
        request: Request {
            boot: 1,
            owner: 2,
            serial: 3,
            cards: CARDS,
            target,
            preference: [None; 2],
            allow_nr: [true; 2],
            deadline_ns: 150,
        },
        previous_down: Some(CARDS[1 - target as usize]),
        foreign_pending: false,
        sequence: 10,
        now_ns: 100,
    }
}

fn one_nr(index: usize) -> Pair {
    let mut modes = BOTH;
    modes[index] = Some(NR);
    modes
}

fn next(cut: &mut Cut) -> Cut {
    cut.sequence += 1;
    cut.now_ns += 1;
    *cut
}

fn change(d: Decision) -> Change {
    let Decision::Change(change) = d else {
        panic!("no change")
    };
    change
}

fn at(mut cut: Cut, step: Step) -> (Transfer, Cut, Change) {
    let old = 1 - cut.request.target as usize;
    let (mut m, d) = Transfer::begin(cut, one_nr(old));
    let lower = change(d);
    assert_eq!(lower.step, Step::LowerPrevious);
    assert_eq!(lower.binding, CARDS[old]);
    assert_eq!((lower.from, lower.to), (NR, LTE));
    if step == Step::LowerPrevious {
        return (m, cut, lower);
    }
    assert_eq!(
        m.observe(next(&mut cut), Event::Completed(lower, Outcome::Confirmed)),
        Decision::Readback(lower)
    );
    let raise = change(m.observe(next(&mut cut), Event::Readback(lower, BOTH)));
    assert_eq!(raise.step, Step::RaiseTarget);
    assert_eq!(raise.binding, CARDS[1 - old]);
    assert_eq!((raise.from, raise.to), (LTE, NR));
    if step == Step::RaiseTarget {
        return (m, cut, raise);
    }
    assert_eq!(
        m.observe(next(&mut cut), Event::Completed(raise, Outcome::Rejected)),
        Decision::Stop(Stop::TargetRejected)
    );
    let restore = change(m.observe(next(&mut cut), Event::Restore(BOTH)));
    assert_eq!(restore.step, Step::RestorePrevious);
    assert_eq!(restore.binding, CARDS[old]);
    assert_eq!((restore.from, restore.to), (LTE, NR));
    (m, cut, restore)
}

#[test]
fn only_the_exact_reverse_pair_can_start() {
    for slot in Slot::ALL {
        let target = slot as usize;
        for old in MODES {
            for new in MODES {
                let mut pair = [old; 2];
                pair[target] = new;
                let (m, d) = Transfer::begin(start(slot), pair);
                assert_eq!(m.original(), pair);
                let reason = match (old, new) {
                    (None, _) | (_, None) => Stop::Unconfirmed,
                    (Some(LTE), Some(NR)) => Stop::AlreadyCorrect,
                    (Some(LTE), Some(LTE)) => Stop::BothLte,
                    (Some(NR), Some(LTE)) => {
                        assert_eq!(change(d).step, Step::LowerPrevious);
                        continue;
                    }
                    _ => Stop::OtherModes,
                };
                assert_eq!(d, Decision::Stop(reason));
            }
        }
    }
}

#[test]
fn both_preferences_and_explicit_target_permission_are_required() {
    for slot in Slot::ALL {
        let target = slot as usize;
        for old in MODES {
            for new in MODES {
                for allow in [false, true] {
                    let mut cut = start(slot);
                    cut.request.allow_nr[target] = allow;
                    cut.request.preference[1 - target] = old;
                    cut.request.preference[target] = new;
                    let (_, d) = Transfer::begin(cut, one_nr(1 - target));
                    if allow && [None, Some(LTE)].contains(&old) && [None, Some(NR)].contains(&new)
                    {
                        assert_eq!(change(d).step, Step::LowerPrevious);
                    } else {
                        assert_eq!(d, Decision::Stop(Stop::Policy));
                    }
                }
            }
        }
    }
}

#[test]
fn every_step_needs_its_own_ack_then_fresh_exact_pair() {
    for slot in Slot::ALL {
        let target = slot as usize;
        for step in STEPS {
            for a in MODES {
                for b in MODES {
                    let (mut m, mut cut, c) = at(start(slot), step);
                    assert_eq!(
                        m.observe(next(&mut cut), Event::Completed(c, Outcome::Confirmed)),
                        Decision::Readback(c)
                    );
                    let pair = [a, b];
                    let d = m.observe(next(&mut cut), Event::Readback(c, pair));
                    match step {
                        Step::LowerPrevious if pair == BOTH => {
                            assert_eq!(change(d).step, Step::RaiseTarget)
                        }
                        Step::RaiseTarget if pair == one_nr(target) => {
                            assert_eq!(d, Decision::Stop(Stop::Complete))
                        }
                        Step::RestorePrevious if pair == one_nr(1 - target) => {
                            assert_eq!(d, Decision::Stop(Stop::Restored))
                        }
                        _ => assert_eq!(d, Decision::Stop(Stop::Uncertain)),
                    }
                    assert_eq!(m.original(), one_nr(1 - target));
                }
            }
        }
    }
}

#[test]
fn a_new_owner_card_policy_or_missing_event_invalidates_the_attempt() {
    let changes: &[fn(&mut Cut)] = &[
        |c| c.request.boot += 1,
        |c| c.request.owner += 1,
        |c| c.request.serial += 1,
        |c| c.request.target = Slot::One,
        |c| c.request.cards[0].generation += 1,
        |c| c.request.cards[1].generation += 1,
        |c| c.request.preference[1] = Some(NR),
        |c| c.request.allow_nr[1] = false,
        |c| c.foreign_pending = true,
        |c| c.previous_down = None,
        |c| c.sequence += 1,
        |c| c.sequence -= 1,
        |c| c.now_ns = 0,
        |c| c.now_ns = c.request.deadline_ns,
    ];
    for step in STEPS {
        for mutate in changes {
            let (mut m, mut cut, c) = at(start(Slot::Two), step);
            let mut bad = next(&mut cut);
            mutate(&mut bad);
            assert_eq!(
                m.observe(bad, Event::Completed(c, Outcome::Confirmed)),
                Decision::Stop(Stop::Uncertain)
            );
            assert_eq!(
                m.observe(cut, Event::Completed(c, Outcome::Confirmed)),
                Decision::Stop(Stop::Uncertain)
            );
        }
    }
}

#[test]
fn initial_claim_needs_the_actual_released_peer_and_both_cards() {
    let changes: &[fn(&mut Cut)] = &[
        |c| c.request.boot = 0,
        |c| c.request.owner = 0,
        |c| c.request.serial = 0,
        |c| c.request.cards.swap(0, 1),
        |c| c.request.cards[1].generation = 0,
        |c| c.previous_down = Some(CARDS[1]),
        |c| c.previous_down = None,
        |c| c.foreign_pending = true,
        |c| c.sequence = 0,
        |c| c.now_ns = c.request.deadline_ns,
    ];
    for mutate in changes {
        let mut cut = start(Slot::Two);
        mutate(&mut cut);
        assert_eq!(
            Transfer::begin(cut, one_nr(0)).1,
            Decision::Stop(Stop::Conflict)
        );
    }
}

#[test]
fn unknown_misordered_and_foreign_receipts_never_retry_or_restore() {
    for step in STEPS {
        let (mut m, mut cut, c) = at(start(Slot::One), step);
        let stopped = Decision::Stop(Stop::Uncertain);
        assert_eq!(
            m.observe(next(&mut cut), Event::Completed(c, Outcome::Unknown)),
            stopped
        );
        assert_eq!(m.observe(next(&mut cut), Event::Restore(BOTH)), stopped);
        assert_eq!(
            m.observe(next(&mut cut), Event::Completed(c, Outcome::Confirmed)),
            stopped
        );
        let (mut m, mut cut, c) = at(start(Slot::One), step);
        assert_eq!(m.observe(next(&mut cut), Event::Readback(c, BOTH)), stopped);
        let (mut m, mut cut, _) = at(start(Slot::One), step);
        let mut other = start(Slot::One);
        other.request.serial += 1;
        let foreign = at(other, step).2;
        assert_eq!(
            m.observe(
                next(&mut cut),
                Event::Completed(foreign, Outcome::Confirmed)
            ),
            stopped
        );
    }
}

#[test]
fn no_implicit_compensation_even_after_a_known_rejection() {
    for step in [Step::LowerPrevious, Step::RestorePrevious] {
        let (mut m, mut cut, c) = at(start(Slot::Two), step);
        assert_eq!(
            m.observe(next(&mut cut), Event::Completed(c, Outcome::Rejected)),
            Decision::Stop(Stop::Rejected)
        );
        assert_eq!(
            m.observe(next(&mut cut), Event::Restore(BOTH)),
            Decision::Stop(Stop::Rejected)
        );
    }
    for i in 0..4 {
        let mut cut = start(Slot::Two);
        match i {
            0 => cut.request.preference[0] = Some(LTE),
            1 => cut.request.preference[1] = Some(NR),
            2 => cut.request.allow_nr[0] = false,
            _ => (),
        }
        let (mut m, mut cut, c) = at(cut, Step::RaiseTarget);
        assert_eq!(
            m.observe(next(&mut cut), Event::Completed(c, Outcome::Rejected)),
            Decision::Stop(Stop::TargetRejected)
        );
        let (proof, reason) = if i == 3 {
            (one_nr(1), Stop::Uncertain)
        } else {
            (BOTH, Stop::Policy)
        };
        assert_eq!(
            m.observe(next(&mut cut), Event::Restore(proof)),
            Decision::Stop(reason)
        );
    }
}
