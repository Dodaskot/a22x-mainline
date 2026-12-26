// SPDX-License-Identifier: GPL-2.0-or-later
//! The plan, its step check and the renewal rule against a synthetic modem.
//! No device node, connection or journal is opened here.
use super::*;

const DUAL: &str = concat!(
    "version=1 run_ns=100 channel=193 boundary=2 card_event=3 cs_event=0 ps_event=0 epoch=1 events=3 status=READY cs=-1 ps=-1 cs_act=-1 ps_act=-1 gaps=0 card_ns=200 cs_ns=0 ps_ns=0\n",
    "version=1 run_ns=100 channel=195 boundary=4 card_event=5 cs_event=0 ps_event=0 epoch=2 events=5 status=READY cs=-1 ps=-1 cs_act=-1 ps_act=-1 gaps=0 card_ns=200 cs_ns=0 ps_ns=0\n"
);

struct Modem {
    target: Slot,
    switches: u64,
    modes: [u8; 2],
    generation: [u64; 2],
    rows: [String; 2],
    ids: [u64; 2],
    sequence: u64,
    now: u64,
    sent: Vec<(Slot, Action)>,
    ignore: Option<usize>,
    renew: bool,
    saved: [u32; 2],
    workers: Workers,
}

fn row(i: usize, kind: u8, requested: u8, value: i32, id: u64, seq: u64, at: u64) -> String {
    let (phase, active, received) = if id == 0 {
        (0, 0, 0)
    } else {
        (2, at + 1, at + 2)
    };
    format!(
        "version=1 slot={} channel={} run_ns=100 card_epoch={} card_event={} id={id} seq={seq} phase={phase} type={kind} requested={requested} value={value} sent_ns={at} active_ns={active} received_ns={received} faults=0\n",
        i + 1, 193 + 2 * i, i + 1, 3 + 2 * i
    )
}

impl Modem {
    fn new(target: Slot, modes: [u8; 2]) -> Self {
        Self {
            target,
            switches: 1,
            modes,
            generation: [4, 9],
            rows: [0, 1].map(|i| row(i, 0, 0, -1, 0, 0, 0)),
            ids: [0; 2],
            sequence: 0,
            now: 1_000,
            sent: vec![],
            ignore: None,
            renew: false,
            saved: [30; 2],
            workers: [None; 2],
        }
    }

    fn capture(&mut self, policy: Policy) -> Capture {
        self.now += 10;
        let t = self.target as usize;
        let text = format!(
            "mode1 6 101 100 {} 30 {} {} {} peer-down\nlane={t} phase=5 want=0 step=0 fail=0 switches={}\n{DUAL}{}{}",
            t + 1,
            policy.grant(),
            self.generation[0],
            self.generation[1],
            self.switches,
            self.rows[0],
            self.rows[1]
        );
        let mut snapshot =
            packet::decode(text.as_bytes(), self.now, self.now).expect("valid sample");
        snapshot.scope.preference = pair_preference(self.target, self.saved, policy).unwrap();
        Capture {
            rows: [0, 1].map(|i| Record::parse(self.rows[i].as_bytes()).unwrap()),
            snapshot,
            primary_event: 3,
            workers: self.workers,
            session: Default::default(),
        }
    }

    fn command(&mut self, intent: &Submit) {
        let i = intent.line as usize;
        let (kind, requested) = match intent.action {
            Action::Get => (2, 0),
            Action::LowerToLte => (3, 11),
            Action::AllowNr => (3, 75),
        };
        self.sent.push((intent.line, intent.action));
        if requested != 0 && self.ignore != Some(self.sent.len()) {
            self.modes[i] = requested;
        }
        if requested != 0 {
            assert_ne!(self.modes, [75, 75], "5G on both SIMs");
        }
        self.ids[i] += 1;
        self.sequence += 1;
        self.now += 100;
        let value = if requested == 0 {
            i32::from(self.modes[i])
        } else {
            32768
        };
        self.rows[i] = row(
            i,
            kind,
            requested,
            value,
            self.ids[i],
            self.sequence,
            self.now,
        );
        self.now += 10;
        if self.renew && intent.action == Action::AllowNr {
            self.generation[i] += 1;
        }
    }
}

/// The owner's loop without its connection: the same checks in the same order.
fn drive(modem: &mut Modem, mut policy: Policy) -> Option<(Values, u8)> {
    let deadline = modem.now + APPLY_NS;
    let plan = policy.plan(deadline).unwrap();
    let mut last = modem.capture(policy);
    let mut writes = 0;
    let mut direct = false;
    loop {
        match plan.next() {
            None => std::thread::yield_now(),
            Some(Request::Read(_)) => {
                let changed = modem.generation != last.snapshot.scope.cards.map(|b| b.generation);
                if changed {
                    assert!(policy == Policy::Apply && writes == if direct { 3 } else { 6 });
                    policy = Policy::Settle;
                }
                let cut = modem.capture(policy);
                if changed {
                    assert!(last.renews(&cut));
                } else {
                    assert!(last.same_owner(&cut));
                }
                assert!(plan.sample(cut.snapshot.clone()));
                last = cut;
            }
            Some(Request::Send(intent, _)) => {
                if !last.accepts(&intent, writes, policy, direct) {
                    return None;
                }
                direct |= writes == 2 && intent.action == Action::AllowNr;
                modem.command(&intent);
                writes += 1;
                assert!(plan.submitted());
            }
            Some(Request::End(report)) => {
                let now = modem.capture(policy);
                let state = Inspect {
                    plan,
                    deadline,
                    writes,
                    direct,
                    last,
                    policy,
                    reading: None,
                };
                return state.finish(report?, now).map(|p| (p.values, writes));
            }
        }
    }
}

#[test]
fn data_returning_to_an_lte_choice_releases_only_the_previous_5g_slot() {
    for selected in Slot::ALL {
        let i = selected as usize;
        let old = Slot::ALL[1 - i];
        for saved_peer in [14, 30] {
            let mut initial = [75; 2];
            initial[i] = 11;
            let mut modem = Modem::new(selected, initial);
            modem.saved = [saved_peer; 2];
            modem.saved[i] = 14;
            modem.workers = REGISTERED;
            let cut = modem.capture(Policy::Release);
            let mut ctl = Controller::default();
            ctl.restore(modem.saved);
            let (policy, _) = ctl.candidate(&cut.snapshot, modem.now).unwrap();
            assert!(pair_preference(selected, modem.saved, policy).is_some());
            assert_eq!(drive(&mut modem, policy), Some(([(14, 0); 2], 5)));
            assert_eq!(
                modem.sent,
                [
                    (old, Action::Get),
                    (selected, Action::Get),
                    (old, Action::LowerToLte),
                    (old, Action::Get),
                    (selected, Action::Get),
                ]
            );
            assert_eq!(modem.modes, [11; 2]);
            assert_eq!(ctl.saved, modem.saved);
        }
    }
}

#[test]
fn a_capped_data_switch_cannot_override_the_active_sim_or_repeat_a_set() {
    for selected in Slot::ALL {
        let i = selected as usize;
        let old = Slot::ALL[1 - i];
        let create = || {
            let mut initial = [75; 2];
            initial[i] = 11;
            let mut m = Modem::new(selected, initial);
            m.saved[i] = 14;
            m
        };
        let mut m = create();
        let mut ctl = Controller::default();
        let mut cut = m.capture(Policy::Release);
        assert!(ctl.candidate(&cut.snapshot, m.now).is_none());
        ctl.restore(m.saved);
        assert!(ctl.automatic(Some(selected)) == Policy::Release);
        assert!(ctl.automatic(Some(old)) == Policy::Apply);
        cut.snapshot.scope.lane.switches = 0;
        assert!(ctl.candidate(&cut.snapshot, m.now).is_none());
        cut.snapshot.scope.lane.switches = 1;
        ctl.applied = Some((100, 1));
        assert!(matches!(
            ctl.candidate(&cut.snapshot, m.now),
            Some((Policy::CappedRead, _))
        ));
        assert!(drive(&mut m, Policy::CappedRead).is_none());
        assert_eq!(m.sent, [(old, Action::Get), (selected, Action::Get)]);
        ctl.spent = Some((100, 1));
        assert!(ctl.candidate(&cut.snapshot, m.now).is_none());
        for policy in [Policy::Release, Policy::CappedRead] {
            let mut m = create();
            m.modes = [11; 2];
            assert_eq!(drive(&mut m, policy), Some(([(14, 0); 2], 2)));
            let mut m = create();
            m.modes = [11; 2];
            m.modes[i] = 75;
            assert!(drive(&mut m, policy).is_none());
            assert_eq!(m.sent, [(old, Action::Get), (selected, Action::Get)]);
        }
        let mut m = create();
        m.ignore = Some(3);
        assert!(drive(&mut m, Policy::Release).is_none());
        assert_eq!(
            m.sent,
            [
                (old, Action::Get),
                (selected, Action::Get),
                (old, Action::LowerToLte),
                (old, Action::Get)
            ]
        );
    }
}

#[test]
fn temporary_gap_after_initial_get_keeps_the_same_pair_request() {
    for selected in Slot::ALL {
        let t = selected as usize;
        let mut initial = [75; 2];
        initial[t] = 11;
        for at in 0..=2 {
            let mut modem = Modem::new(selected, initial);
            let deadline = modem.now + APPLY_NS;
            let mut transfer = Inspect {
                plan: Plan::spawn(deadline).unwrap(),
                deadline,
                writes: 0,
                direct: false,
                last: modem.capture(Policy::Apply),
                policy: Policy::Apply,
                reading: None,
            };
            let mut gap = false;
            loop {
                match transfer.request() {
                    None => std::thread::yield_now(),
                    Some(Request::Read(until)) => {
                        if transfer.writes == at && !gap {
                            // Data and IMS are still settling on the new lane.
                            // Miss two observations without refreshing a deadline.
                            for _ in 0..2 {
                                assert!(transfer.keep_read(modem.now, until));
                                modem.now += 75_000_000;
                                assert!(
                                    matches!(transfer.request(), Some(Request::Read(d)) if d == until)
                                );
                                assert_eq!(modem.sent.len(), usize::from(at));
                            }
                            gap = true;
                        }
                        let latest = modem.capture(Policy::Apply);
                        assert!(transfer.last.same_owner(&latest));
                        assert!(transfer.plan.sample(latest.snapshot.clone()));
                        transfer.last = latest;
                    }
                    Some(Request::Send(intent, _)) => {
                        assert!(transfer.last.accepts(
                            &intent,
                            transfer.writes,
                            Policy::Apply,
                            false
                        ));
                        modem.command(&intent);
                        transfer.writes += 1;
                        assert!(transfer.plan.submitted());
                    }
                    Some(Request::End(report)) => {
                        let cut = modem.capture(Policy::Apply);
                        assert!(transfer.finish(report.unwrap(), cut).is_some());
                        break;
                    }
                }
            }
            assert!(gap);
            let expected: Vec<_> = (1..=8).map(|n| step(selected, n).unwrap()).collect();
            assert!(modem.sent == expected);
            assert_eq!((modem.modes[t], modem.modes[1 - t]), (75, 11));
        }
    }
}

#[test]
fn a_missing_sample_never_extends_or_restarts_a_pair_check() {
    let mut modem = Modem::new(Slot::Two, [75, 11]);
    let deadline = modem.now + APPLY_NS;
    for policy in [Policy::Apply, Policy::Read, Policy::Settle] {
        let mut transfer = Inspect {
            plan: Plan::spawn(deadline).unwrap(),
            deadline,
            writes: 1,
            direct: false,
            last: modem.capture(Policy::Apply),
            policy,
            reading: None,
        };
        assert!(!transfer.keep_read(deadline, deadline + 1));
        assert!(!transfer.keep_read(deadline - 1, deadline - 1));
        assert!(transfer.reading.is_none());
        assert_eq!(
            transfer.keep_read(modem.now, deadline),
            policy != Policy::Settle
        );
        assert_eq!(transfer.reading.is_some(), policy != Policy::Settle);
    }
}

#[test]
fn five_g_moves_to_the_data_sim_in_one_fixed_order() {
    for target in Slot::ALL {
        let t = target as usize;
        let mut modes = [75; 2];
        modes[t] = 11;
        let mut modem = Modem::new(target, modes);
        let (values, writes) = drive(&mut modem, Policy::Apply).expect("a proven pair");
        assert_eq!(writes, 8);
        assert_eq!((values[t], values[1 - t]), ((30, 0), (14, 0)));
        assert_eq!((modem.modes[t], modem.modes[1 - t]), (75, 11));
        let expected: Vec<_> = (1..=8).map(|n| step(target, n).unwrap()).collect();
        assert!(modem.sent == expected);
    }
}

#[test]
fn a_correct_or_unknown_pair_is_only_read() {
    let mut modem = Modem::new(Slot::Two, [11, 75]);
    assert_eq!(
        drive(&mut modem, Policy::Apply),
        Some(([(14, 0), (30, 0)], 2))
    );
    assert_eq!(modem.modes, [11, 75]);
    let mut modem = Modem::new(Slot::Two, [11, 11]);
    assert_eq!(drive(&mut modem, Policy::Read), Some(([(14, 0); 2], 2)));
    assert_eq!(modem.modes, [11, 11]);
    // The second look at a pair has no right to change it.
    let mut modem = Modem::new(Slot::Two, [75, 11]);
    assert_eq!(
        drive(&mut modem, Policy::Read),
        Some(([(30, 0), (14, 0)], 2))
    );
    assert_eq!(modem.modes, [75, 11]);
}

#[test]
fn a_new_registration_after_the_last_write_is_read_under_the_next_owner() {
    let mut modem = Modem::new(Slot::Two, [75, 11]);
    modem.renew = true;
    assert_eq!(
        drive(&mut modem, Policy::Apply),
        Some(([(14, 0), (30, 0)], 8))
    );
    assert_eq!(modem.generation, [4, 10]);
}

#[test]
fn a_write_without_effect_is_never_repeated_or_reported() {
    for ignored in [3, 6] {
        let mut modem = Modem::new(Slot::Two, [75, 11]);
        modem.ignore = Some(ignored);
        assert_eq!(drive(&mut modem, Policy::Apply), None);
        for action in [Action::LowerToLte, Action::AllowNr] {
            assert!(modem.sent.iter().filter(|(_, a)| *a == action).count() <= 1);
        }
    }
}

#[test]
fn other_changes_never_renew_the_owner() {
    let mut modem = Modem::new(Slot::Two, [75, 11]);
    let before = modem.capture(Policy::Apply);
    for generation in [[4, 9], [5, 9], [5, 10], [4, 11]] {
        modem.generation = generation;
        assert!(!before.renews(&modem.capture(Policy::Settle)));
    }
    modem.generation = [4, 10];
    assert!(before.renews(&modem.capture(Policy::Settle)));
    assert!(!before.renews(&modem.capture(Policy::Apply)));
    let mut other = modem.capture(Policy::Settle);
    other.primary_event += 1;
    assert!(!before.renews(&other));
}

#[test]
fn only_the_data_sim_may_use_5g_and_each_sim_keeps_its_own_choice() {
    use Slot::{One, Two};
    assert_eq!(target(One, Some(One), 30), 30);
    assert_eq!(target(Two, Some(One), 30), 14);
    assert_eq!(target(Two, None, 30), 14);
    for narrow in [2, 6, 14] {
        assert_eq!(target(One, Some(Two), narrow), narrow);
        assert_eq!(target(Two, Some(Two), narrow), narrow);
    }
    let mut c = Controller::default();
    // A new phone: everything allowed, 5G with the data.
    assert_eq!(c.shown(Some(Two)), [(14, 0), (30, 0)]);
    assert_eq!(c.shown(Some(One)), [(30, 0), (14, 0)]);
    c.restore([2, 30]);
    assert_eq!(c.shown(Some(Two)), [(2, 0), (30, 0)]);
    // A choice for SIM2 keeps what SIM1 shows.
    c.choose(Two, 6, 6);
    assert_eq!(c.values(), [(0, 0), (6, 0)]);
    assert_eq!(c.shown(Some(One)), [(2, 0), (6, 0)]);
    // 5G chosen for the SIM without data: LTE is set, 5G is kept for later.
    c.choose(One, 30, 14);
    assert_eq!(c.shown(Some(Two)), [(14, 0), (6, 0)]);
    assert!(SUPPORTED.iter().all(
        |&(m, p)| p == 0 && a22x_n084_io::Networks::from_mask(m).is_some_and(|n| n.mask() == m)
    ));
}

const REGISTERED: Workers = [Some((13, 17)), Some((23, 29))];

#[test]
fn a_bare_set_never_spends_either_claim_even_after_expiry() {
    for slot in Slot::ALL {
        let i = slot as usize;
        let mut modem = Modem::new(slot, [11, 75]);
        for requested in [11, 75] {
            for expired in [false, true] {
                modem.now = 2_000 + u64::from(expired) * FRESH_NS;
                modem.rows[i] = if expired {
                    row(i, 3, requested, -1, 1, 1, 1000).replace("phase=2", "phase=3")
                } else {
                    row(i, 3, requested, 32768, 1, 1, 1000)
                };
                let cut = modem.capture(Policy::Apply);
                let mut controller = Controller::default();
                assert!(controller.candidate(&cut.snapshot, modem.now).is_none());
                controller.applied = Some((100, 1));
                assert!(controller.candidate(&cut.snapshot, modem.now).is_none());
                assert!(controller.spent.is_none());
            }
        }
        // A newly observed, properly elapsed GET is an admissible boundary.
        modem.rows[i] = row(i, 2, 0, -1, 2, 2, 1000).replace("phase=2", "phase=3");
        let cut = modem.capture(Policy::Apply);
        let mut controller = Controller::default();
        assert!(matches!(
            controller.candidate(&cut.snapshot, modem.now),
            Some((Policy::Apply, _))
        ));
        assert!(controller.candidate(&cut.snapshot, u64::MAX).is_none());
        controller.applied = Some((100, 1));
        assert!(matches!(
            controller.candidate(&cut.snapshot, modem.now),
            Some((Policy::Read, _))
        ));
        controller.spent = Some((100, 1));
        controller.choose(slot, 30, 30);
        controller.follow_data();
        assert!(controller.candidate(&cut.snapshot, modem.now).is_none());
        let mut next = cut.snapshot.clone();
        next.scope.lane.switches += 1;
        assert!(matches!(
            controller.candidate(&next, modem.now),
            Some((Policy::Apply, _))
        ));
        controller.applied = Some((100, 2));
        controller.spent = None;
        assert!(controller.candidate(&cut.snapshot, modem.now).is_none());
    }
}

#[test]
fn the_pair_moves_with_two_registrations_only_for_exact_allowed_settings() {
    for target in Slot::ALL {
        let t = target as usize;
        for data in [2, 6, 14, 30] {
            for peer in [2, 6, 14, 30] {
                let mut saved = [peer; 2];
                saved[t] = data;
                let allowed = data == 30 && matches!(peer, 14 | 30);
                assert_eq!(preference(target, saved).is_some(), allowed);
                if !allowed {
                    continue;
                }
                let mut old = [75; 2];
                old[t] = 11;
                let mut modem = Modem::new(target, old);
                modem.saved = saved;
                modem.workers = REGISTERED;
                let (values, writes) = drive(&mut modem, Policy::Apply).unwrap();
                assert_eq!(writes, 8);
                assert_eq!((values[t], values[1 - t]), ((30, 0), (14, 0)));
                let expected: Vec<_> = (1..=8).map(|n| step(target, n).unwrap()).collect();
                assert!(modem.sent == expected);
                let mut same = Modem::new(target, modem.modes);
                same.saved = saved;
                same.workers = REGISTERED;
                assert_eq!(drive(&mut same, Policy::Apply), Some((values, 2)));
                assert!(same.sent.iter().all(|(_, action)| *action == Action::Get));
            }
        }
    }
}

#[test]
fn a_foreign_registration_or_changed_policy_withdraws_both_slots() {
    for target in Slot::ALL {
        let mut modem = Modem::new(target, [11, 75]);
        modem.workers = REGISTERED;
        let cut = modem.capture(Policy::Apply);
        for i in 0..2 {
            for new in [None, Some((31, 37)), Some((REGISTERED[i].unwrap().0, 41))] {
                let mut other = modem.capture(Policy::Apply);
                other.workers[i] = new;
                assert!(!cut.same_owner(&other));
                assert!(!cut.exact(&other));
            }
        }
        let peer = 1 - target as usize;
        modem.saved[peer] = 14;
        assert!(!cut.same_owner(&modem.capture(Policy::Apply)));
        modem.saved[peer] = 30;
        modem.generation[target as usize] += 1;
        let mut renewed = modem.capture(Policy::Settle);
        renewed.workers[peer] = None;
        assert!(!cut.renews(&renewed));
        let mut exhausted = cut;
        exhausted.snapshot.scope.cards[target as usize].generation = u64::MAX;
        assert!(!exhausted.renews(&renewed));
    }
}

#[test]
fn the_projection_follows_dds_and_repeated_consent_keeps_the_receipt() {
    use Slot::{One, Two};
    let mut c = Controller::default();
    c.choose(One, 30, 14);
    c.choose(Two, 30, 30);
    c.restore([30; 2]);
    c.follow_data();
    assert_eq!(c.values(), [(0, 0); 2]);
    assert_eq!(c.shown(Some(Two)), [(14, 0), (30, 0)]);
    assert_eq!(c.shown(Some(One)), [(30, 0), (14, 0)]);
    let mut modem = Modem::new(Two, [11, 75]);
    c.applied = Some((100, 1));
    c.proved = Some(Proof {
        sample: modem.capture(Policy::Apply),
        policy: Policy::Apply,
        values: [(14, 0), (30, 0)],
    });
    c.next = 88;
    c.restore([30; 2]);
    c.follow_data();
    assert!(c.proved.is_some());
    assert_eq!(c.next, 88);
    assert_eq!(c.shown(Some(One)), [(30, 0), (14, 0)]);
    c.restore([14, 30]);
    c.follow_data();
    assert!(c.proved.is_none());
    assert_eq!(c.applied, Some((100, 1)));
    assert_eq!(c.shown(Some(Two)), [(14, 0), (30, 0)]);
    assert_eq!(c.shown(Some(One)), [(14, 0); 2]);
    c.choose(One, 6, 6);
    assert_eq!(c.shown(Some(One)), [(6, 0), (14, 0)]);
    assert_eq!(c.shown(Some(Two)), [(6, 0), (30, 0)]);
}

#[test]
fn an_unexpected_dual_nr_readback_neither_writes_nor_proves_a_pair() {
    let mut modem = Modem::new(Slot::Two, [75, 75]);
    assert!(drive(&mut modem, Policy::Apply).is_none());
    assert_eq!(modem.sent.len(), 2);
    assert!(modem.sent.iter().all(|(_, action)| *action == Action::Get));
}

#[cfg(feature = "service")]
#[test]
fn the_live_mode_gate_rechecks_the_scheduler_and_foreground_calls() {
    use a22x_telephony::subscription::{Binding, Line, LineState, Selection};
    for slot in Slot::ALL {
        let mut core = Backend::new(std::num::NonZeroU32::new(1).unwrap());
        for s in Slot::ALL {
            core.update_line(Line {
                owner: Binding {
                    slot: s,
                    generation: 1,
                },
                state: LineState::Home,
            })
            .unwrap();
        }
        let work = Work::new(None);
        assert!(foreground_free(&work, &core, true));
        assert!(!foreground_free(&work, &core, false));
        core.create_call(Selection::Explicit(slot), "555".into())
            .unwrap();
        assert!(!foreground_free(&work, &core, true));
    }
}

#[test]
fn activate_from_lte_requires_five_handoffs_with_fresh_reads_even_on_a_new_registration() {
    for selected in Slot::ALL {
        let i = selected as usize;
        let peer = Slot::ALL[1 - i];
        for renewed in [false, true] {
            let mut modem = Modem::new(selected, [11, 11]);
            modem.renew = renewed;
            let (values, writes) = drive(&mut modem, Policy::Apply).expect("paired NR receipt");
            assert_eq!(writes, 5);
            assert_eq!((values[i], values[1 - i]), ((30, 0), (14, 0)));
            assert_eq!((modem.modes[i], modem.modes[1 - i]), (75, 11));
            assert_eq!(
                modem.sent,
                [
                    (peer, Action::Get),
                    (selected, Action::Get),
                    (selected, Action::AllowNr),
                    (peer, Action::Get),
                    (selected, Action::Get)
                ]
            );
        }
    }
}

#[test]
fn short_activation_is_bound_to_the_actual_pair_slot_and_age() {
    for selected in Slot::ALL {
        let i = selected as usize;
        let peer = Slot::ALL[1 - i];
        let mut m = Modem::new(selected, [11, 11]);
        for (n, line) in [peer, selected].into_iter().enumerate() {
            let initial = m.capture(Policy::Apply);
            let request = Submit {
                line,
                action: Action::Get,
                serial: initial.snapshot.scope.serial,
                previous_ids: initial.rows.map(|r| r.id),
                ordinal: n as u8 + 1,
            };
            m.command(&request);
        }
        let mut current = m.capture(Policy::Apply);
        let mut nr = Submit {
            line: selected,
            action: Action::AllowNr,
            serial: current.snapshot.scope.serial,
            previous_ids: current.rows.map(|r| r.id),
            ordinal: 3,
        };
        assert!(current.accepts(&nr, 2, Policy::Apply, false));
        assert!(!current.accepts(&nr, 2, Policy::Settle, false));
        assert!(!current.accepts(&nr, 2, Policy::Read, false));
        nr.line = peer;
        assert!(!current.accepts(&nr, 2, Policy::Apply, false));
        nr.line = selected;
        for slot in 0..2 {
            let before = current.rows[slot];
            current.rows[slot].value = Some(75);
            assert!(!current.accepts(&nr, 2, Policy::Apply, false));
            current.rows[slot] = before;
            current.rows[slot].phase = Phase::Expired;
            assert!(!current.accepts(&nr, 2, Policy::Apply, false));
            current.rows[slot] = before;
        }
        current.snapshot.scope.now_ns += FRESH_NS;
        assert!(!current.accepts(&nr, 2, Policy::Apply, false));
    }
}

#[cfg(feature = "service")]
#[path = "mode_connect_tests.rs"]
mod connect;

fn boot_modem(selected: Slot, pair: [u8; 2], standby: u32) -> Modem {
    let mut m = Modem::new(selected, pair);
    m.switches = if selected == Slot::One { 0 } else { 1 };
    m.saved = [standby; 2];
    m.saved[selected as usize] = 14;
    m
}

#[test]
fn boot_cap_reads_both_and_lowers_only_the_single_nr_line() {
    for selected in Slot::ALL {
        let other = Slot::ALL[1 - selected as usize];
        for standby in [14, 30] {
            for pair in [[11, 11], [75, 11], [11, 75], [75, 75], [1, 11], [11, 1]] {
                let mut m = boot_modem(selected, pair, standby);
                let mut owner = Controller::startup(m.saved);
                owner.observe_selection(Some(selected));
                let cut = m.capture(Policy::BootCap);
                assert!(matches!(
                    owner.candidate(&cut.snapshot, m.now),
                    Some((Policy::BootCap, _))
                ));
                let result = drive(&mut m, Policy::BootCap);
                let two = [(other, Action::Get), (selected, Action::Get)];
                match pair {
                    [11, 11] => {
                        assert_eq!(result, Some(([(14, 0); 2], 2)));
                        assert_eq!(m.sent, two);
                    }
                    [75, 11] | [11, 75] => {
                        let nr = if pair[0] == 75 { Slot::One } else { Slot::Two };
                        assert_eq!(result, Some(([(14, 0); 2], 5)));
                        assert_eq!(
                            m.sent,
                            [two[0], two[1], (nr, Action::LowerToLte), two[0], two[1]]
                        );
                    }
                    _ => {
                        assert!(result.is_none());
                        assert!(m.sent.len() <= 2);
                        assert!(m.sent.iter().all(|(_, a)| *a == Action::Get));
                        assert_eq!(m.modes, pair);
                        continue;
                    }
                }
                assert_eq!(m.modes, [11, 11]);
                let final_pair = m.capture(Policy::BootCap);
                assert!(final_pair.both_lte());
                // Both records can now anchor the next explicit user choice.
                m.saved[selected as usize] = 30;
                // After expiry the persisted boundary consists of two GETs,
                // never a bare SET, so a separate user change can still start.
                m.now += FRESH_NS + 1;
                for line in &mut m.rows {
                    *line = line
                        .replace("phase=2", "phase=3")
                        .replace("value=11", "value=-1");
                }
                let prior = m.sent.len();
                let mut expected = [(14, 0); 2];
                expected[selected as usize] = (30, 0);
                assert_eq!(drive(&mut m, Policy::Apply), Some((expected, 5)));
                assert_eq!(
                    m.sent[prior..],
                    [two[0], two[1], (selected, Action::AllowNr), two[0], two[1]]
                );
            }
        }
    }
}

/// 23.12.: a change of the data files ended the order for SIM2 after its sixth
/// command. The data went back to SIM1, no order began for it, and 5G stayed
/// with SIM2. A reading by itself is all which was missing.
#[test]
fn an_order_ended_after_a_command_blocks_the_next_one_until_a_reading() {
    for old in Slot::ALL {
        let (i, new) = (old as usize, Slot::ALL[1 - old as usize]);
        let mut modes = [11; 2];
        modes[i] = 75;
        let mut m = Modem::new(new, modes);
        m.switches = 2;
        m.ids = [6; 2];
        m.sequence = 12;
        m.rows[1 - i] = row(1 - i, 2, 0, 11, 6, 11, 1000);
        m.rows[i] = row(i, 3, 75, 32768, 6, 12, 1000);
        let ctl = Controller::default();
        let cut = m.capture(Policy::Apply);
        assert!(ctl.candidate(&cut.snapshot, m.now).is_none());
        m.command(&Submit {
            line: old,
            action: Action::Get,
            previous_ids: [6; 2],
            serial: 1,
            ordinal: 7,
        });
        let cut = m.capture(Policy::Apply);
        assert!(ctl.candidate(&cut.snapshot, m.now).is_some());
        let mut wanted = [(30, 0); 2];
        wanted[i] = (14, 0);
        assert_eq!(drive(&mut m, Policy::Apply), Some((wanted, 8)));
    }
}

#[test]
fn boot_cap_never_uses_history_ambiguous_sets_or_a_second_selection() {
    for selected in Slot::ALL {
        let peer = Slot::ALL[1 - selected as usize];
        for i in 0..=1 {
            for (kind, req, value) in [(2, 0, 11), (3, 11, 32768), (3, 75, 32768)] {
                for expired in [false, true] {
                    let mut m = boot_modem(selected, [11, 75], 30);
                    m.now = 2000 + u64::from(expired) * FRESH_NS;
                    let raw = row(i, kind, req, if expired { -1 } else { value }, 1, 1, 1000);
                    m.rows[i] = if expired {
                        raw.replace("phase=2", "phase=3")
                    } else {
                        raw
                    };
                    m.ids[i] = 1;
                    let cut = m.capture(Policy::BootCap);
                    let owner = Controller::startup(m.saved);
                    assert!(!cut.snapshot.clean_boot(m.now + APPLY_NS));
                    let candidate = owner.candidate(&cut.snapshot, m.now);
                    assert!(!matches!(candidate, Some((Policy::BootCap, _))));
                    if kind == 3 {
                        assert!(candidate.is_none());
                        assert!(!cut.snapshot.can_start(m.now + APPLY_NS));
                    }
                    assert!(drive(&mut m, Policy::BootCap).is_none());
                    assert!(m.sent.is_empty());
                }
            }
        }
        let m = boot_modem(selected, [11, 11], 14);
        let mut ctl = Controller::startup(m.saved);
        ctl.observe_selection(None);
        ctl.observe_selection(Some(peer));
        ctl.observe_selection(Some(selected));
        assert!(ctl.automatic(Some(selected)) == Policy::Release);
        assert!(a22x_network_core::Lane::parse(
            "lane=1 phase=5 want=0 step=0 fail=0 switches=18446744073709551614"
        )
        .is_none());
        for switches in [0, 1, 2, 9_999_999_999] {
            if switches == selected as u64 {
                continue;
            }
            let mut m = boot_modem(selected, [11, 75], 30);
            m.switches = switches;
            let sample = m.capture(Policy::BootCap);
            let owner = Controller::startup(m.saved);
            assert!(!matches!(
                owner.candidate(&sample.snapshot, m.now),
                Some((Policy::BootCap, _))
            ));
            assert!(drive(&mut m, Policy::BootCap).is_none());
            assert!(m.sent.is_empty());
        }
        for pair in [[75, 11], [11, 75]] {
            let mut m = boot_modem(selected, pair, 30);
            m.ignore = Some(3);
            assert!(drive(&mut m, Policy::BootCap).is_none());
            assert_eq!(m.sent.iter().filter(|(_, a)| *a != Action::Get).count(), 1);
            assert_eq!(m.modes, pair);
        }
        for saved in [[2, 14], [14, 2], [6, 14], [14, 6], [30, 30]] {
            let owner = Controller::startup(saved);
            assert!(owner.automatic(Some(selected)) != Policy::BootCap);
        }
    }
}

#[test]
fn boot_cap_third_step_is_bound_to_the_actual_lane_age_and_pair() {
    for selected in Slot::ALL {
        let peer = Slot::ALL[1 - selected as usize];
        for nr in Slot::ALL {
            let mut pair = [11; 2];
            pair[nr as usize] = 75;
            let mut m = boot_modem(selected, pair, 30);
            for (index, line) in [peer, selected].into_iter().enumerate() {
                let initial = m.capture(Policy::BootCap);
                let req = Submit {
                    line,
                    action: Action::Get,
                    serial: initial.snapshot.scope.serial,
                    previous_ids: initial.rows.map(|r| r.id),
                    ordinal: index as u8 + 1,
                };
                assert!(initial.accepts(&req, index as u8, Policy::BootCap, false));
                m.command(&req);
            }
            for bad in 0..=10 {
                let mut sample = m.capture(Policy::BootCap);
                let mut lower = Submit {
                    line: nr,
                    action: Action::LowerToLte,
                    serial: sample.snapshot.scope.serial,
                    previous_ids: sample.rows.map(|r| r.id),
                    ordinal: 3,
                };
                match bad {
                    0 => (),
                    1 => lower.line = Slot::ALL[1 - nr as usize],
                    2 => lower.action = Action::AllowNr,
                    3 => lower.previous_ids[0] += 1,
                    4 => lower.serial += 1,
                    5 => sample.rows[nr as usize].value = Some(11),
                    6 => sample.rows[1 - nr as usize].value = Some(75),
                    7 => sample.snapshot.scope.now_ns += FRESH_NS,
                    8 => sample.snapshot.scope.lane.switches += 1,
                    9 => sample.snapshot.scope.authorization = Authorization::Inspect,
                    _ => sample.snapshot.scope.preference = Preference::Unknown,
                }
                assert_eq!(sample.accepts(&lower, 2, Policy::BootCap, false), bad == 0);
                assert!(!sample.accepts(&lower, 2, Policy::BootCap, true));
            }
        }
    }
}
