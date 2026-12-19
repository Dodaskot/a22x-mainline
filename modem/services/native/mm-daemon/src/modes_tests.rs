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
    modes: [u8; 2],
    generation: [u64; 2],
    rows: [String; 2],
    ids: [u64; 2],
    sequence: u64,
    now: u64,
    sent: Vec<(Slot, Action)>,
    ignore: Option<usize>,
    renew: bool,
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
            modes,
            generation: [4, 9],
            rows: [0, 1].map(|i| row(i, 0, 0, -1, 0, 0, 0)),
            ids: [0; 2],
            sequence: 0,
            now: 1_000,
            sent: vec![],
            ignore: None,
            renew: false,
        }
    }

    fn capture(&mut self, policy: Policy) -> Capture {
        self.now += 10;
        let t = self.target as usize;
        let text = format!(
            "mode1 6 101 100 {} 30 {} {} {} peer-down\nlane={t} phase=5 want=0 step=0 fail=0 switches=1\n{DUAL}{}{}",
            t + 1,
            policy.grant(),
            self.generation[0],
            self.generation[1],
            self.rows[0],
            self.rows[1]
        );
        let snapshot = packet::decode(text.as_bytes(), self.now, self.now).expect("valid sample");
        Capture {
            rows: [0, 1].map(|i| Record::parse(self.rows[i].as_bytes()).unwrap()),
            snapshot,
            primary_event: 3,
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
        assert_ne!(self.modes, [75, 75], "5G on both SIMs");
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
    let plan = Plan::spawn(deadline).unwrap();
    let mut last = modem.capture(policy);
    let mut writes = 0;
    loop {
        match plan.next() {
            None => std::thread::yield_now(),
            Some(Request::Read(_)) => {
                let changed = modem.generation != last.snapshot.scope.cards.map(|b| b.generation);
                if changed {
                    assert!(policy == Policy::Apply && writes == 6);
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
                if !last.accepts(&intent, writes, policy) {
                    return None;
                }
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
    for (modes, values) in [
        ([11, 75], [(14, 0), (30, 0)]),
        ([11, 11], [(14, 0), (14, 0)]),
    ] {
        let mut modem = Modem::new(Slot::Two, modes);
        assert_eq!(drive(&mut modem, Policy::Apply), Some((values, 2)));
        assert_eq!(modem.modes, modes);
    }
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
