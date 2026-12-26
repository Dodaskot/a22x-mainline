// SPDX-License-Identifier: GPL-2.0-or-later
// The SIM2 session over every change of the tray, with a data line which is
// late and with steps which fail. The cards, the module and the port are
// synthetic, and the pauses are the real ones. The four seconds in which the
// registration has to stand still are not part of it (`STEADY_NS`).

const S: u64 = 1_000_000_000;
/// The conditions of the owner give a change of the card so long.
const LIMIT: u64 = 90 * S;

/// The cards in the two slots; the number is the operator.
type Tray = [Option<u8>; 2];
const TRAYS: [Tray; 7] = [
    [None, None],
    [Some(1), None],
    [None, Some(1)],
    [None, Some(2)],
    [Some(1), Some(1)],
    [Some(1), Some(2)],
    [Some(2), Some(1)],
];

#[derive(Clone, Copy, Debug, PartialEq)]
enum Trouble {
    /// The command was refused before it was written.
    Unsent(Action),
    /// It was written, and the modem never answers.
    Silent(Action),
    /// The helper is lost.
    Helper,
}
const TROUBLES: [Trouble; 5] = [
    Trouble::Unsent(Action::Define),
    Trouble::Unsent(Action::Activate),
    Trouble::Silent(Action::Define),
    Trouble::Silent(Action::Activate),
    Trouble::Helper,
];

struct Phone {
    owner: State<JobStub, usize>,
    launch: Launcher,
    gate: Gate,
    now: u64,
    tray: Tray,
    /// The card of SIM2, as the module counts it.
    epoch: u64,
    line: u64,
    /// Whether a session is open in the module, and how many have ended.
    open: bool,
    ended: u32,
    addressed: bool,
    /// From when the data line lets the commands through.
    free: u64,
    closes: usize,
}

impl Phone {
    fn new() -> Self {
        let (owner, launch, mut gate) = setup(Some(0));
        gate.settles = true;
        Self {
            owner,
            launch,
            gate,
            now: 0,
            tray: [None; 2],
            epoch: 0,
            line: 0,
            open: false,
            ended: 0,
            addressed: false,
            free: 0,
            closes: 0,
        }
    }

    /// Another tray. SIM2 gets a new epoch if its own card is another one, or
    /// if the whole tray was out.
    fn put(&mut self, tray: Tray, late: u64) {
        self.tray = tray;
        self.epoch += 1;
        self.line += 1;
        (self.open, self.addressed, self.ended) = (false, false, 0);
        self.free = self.now + late;
    }

    /// The same card as a new line, as after its profile owner was lost. The
    /// session in the module stays what it is.
    fn renew(&mut self) {
        self.line += 1;
    }

    fn close(&mut self) {
        self.closes += 1;
        self.ended += u32::from(std::mem::take(&mut self.open));
        self.addressed = false;
    }

    fn seen(&self) -> Option<Observation> {
        self.tray[1]?;
        let mut seen = if self.open {
            observe(self.addressed)
        } else {
            closed((self.ended > 0).then_some(self.ended))
        };
        seen.binding.generation = self.line;
        seen.generation.epoch = self.epoch;
        seen.generation.card_event = self.epoch;
        Some(seen)
    }

    fn turn(&mut self, trouble: Option<Trouble>) -> Step {
        self.now += POLL_NS;
        let g = &mut self.gate;
        g.pdn = self.now >= self.free;
        g.unsent = match trouble {
            Some(Trouble::Unsent(action)) => Some(action),
            _ => None,
        };
        let asked = self.owner.pending.as_ref().map(|p| p.intent.action);
        let silent = matches!(trouble, Some(Trouble::Silent(a)) if asked == Some(a));
        g.verdict = (!silent).then_some(Outcome::Confirmed);
// A helper which is lost ends once it has been cancelled.
        self.launch.results = match trouble {
            Some(Trouble::Helper) => {
                VecDeque::from([Err(Error::Aborted), Ok(Some(Exit::Unexpected))])
            }
            _ => VecDeque::from([Ok(Some(Exit::Success))]),
        };
        if asked == Some(Action::Configure) && trouble != Some(Trouble::Helper) {
            self.addressed = true;
        }
        let seen = self.seen();
        let step = self
            .owner
            .turn(self.now, seen.clone(), &self.launch, &mut self.gate);
        // The network gives the interface with the answer.
        if asked == Some(Action::Activate) && step == Ok(Step::Finished(Outcome::Confirmed)) {
            self.open = true;
        }
        if let Some(seen) = seen.filter(|_| self.owner.fault) {
            match self.owner.recover(self.now, &seen) {
                Recovery::Close | Recovery::Anew { close: true } => self.close(),
                _ => (),
            }
        }
        step.unwrap_or(Step::Blocked)
    }

    /// How long until the session is there. The first steps fail.
    fn ready(&mut self, trouble: Option<Trouble>, times: usize, limit: u64) -> Option<u64> {
        let since = self.now;
        let mut failed = 0;
        while self.now - since < limit {
            let was = self.owner.fault;
            if self.turn(trouble.filter(|_| failed < times)) == Step::Ready {
                assert!(!self.owner.fault && self.open && self.addressed);
                return Some(self.now - since);
            }
            failed += usize::from(!was && self.owner.fault);
        }
        None
    }
}

/// Every pair of trays, also the same one again, with a late data line.
#[test]
fn sim2_has_its_session_after_every_change_of_the_tray() {
    for from in TRAYS {
        for to in TRAYS {
            for late in [0, 5 * S, 30 * S] {
                let mut phone = Phone::new();
                phone.put(from, 0);
                assert_eq!(phone.ready(None, 0, 5 * S).is_some(), from[1].is_some());
                phone.put(to, late);
                let took = phone.ready(None, 0, LIMIT);
                assert_eq!(took.is_some(), to[1].is_some(), "{from:?} {to:?} {late}");
                assert!(took.is_none_or(|t| t <= late + 2 * S), "{took:?}");
            }
        }
    }
}

/// One step which fails, whichever it is, costs a pause and not the line.
#[test]
fn a_failed_step_after_a_change_is_done_again_in_time() {
    for from in TRAYS {
        for to in TRAYS.into_iter().filter(|t| t[1].is_some()) {
            for trouble in TROUBLES {
                for late in [0, 20 * S] {
                    let mut phone = Phone::new();
                    phone.put(from, 0);
                    phone.ready(None, 0, 5 * S);
                    phone.put(to, late);
                    let took = phone.ready(Some(trouble), 1, LIMIT);
                    assert!(took.is_some(), "{from:?} {to:?} {trouble:?} {late}");
                    // What was never sent has nothing to be closed.
                    if trouble == Trouble::Unsent(Action::Define) {
                        assert_eq!(phone.closes, 0);
                        assert!(took.unwrap() <= late + 4 * S);
                    }
                }
            }
        }
    }
}

/// The card goes at any moment of the set-up, also of one which fails.
#[test]
fn a_card_which_goes_in_the_middle_leaves_nothing_for_the_next_one() {
    for trouble in [None].into_iter().chain(TROUBLES.map(Some)) {
        for cut in (0..12).chain([30, 210, 230]) {
            for gone in [1, 40, 300] {
                for next in [[None, Some(2)], [Some(2), Some(1)]] {
                    let mut phone = Phone::new();
                    phone.put([None, Some(1)], 0);
                    for _ in 0..cut {
                        phone.turn(trouble);
                    }
                    phone.put([Some(1), None], 0);
                    for _ in 0..gone {
                        phone.turn(trouble);
                    }
                    phone.put(next, 5 * S);
                    let took = phone.ready(None, 0, LIMIT);
                    // A lost step of the old card first runs to its deadline.
                    assert!(
                        took.is_some_and(|t| t <= LIMIT_NS + 12 * S),
                        "{trouble:?} cut {cut} gone {gone}: {took:?}"
                    );
                }
            }
        }
    }
}

/// It goes on failing for an hour: an attempt a minute, and none too many.
/// The first good one ends the row.
#[test]
fn the_attempts_go_on_for_as_long_as_the_card_is_there() {
    for trouble in TROUBLES {
        let mut phone = Phone::new();
        phone.put([None, Some(1)], 0);
        assert_eq!(phone.ready(Some(trouble), usize::MAX, 3600 * S), None);
        let tries = phone.owner.failures.1;
        assert!((40..=64).contains(&tries), "{trouble:?}: {tries}");
        let took = phone.ready(None, 0, LIMIT);
        assert!(took.is_some_and(|t| t <= 62 * S), "{trouble:?} {took:?}");
        phone.turn(None);
        assert_eq!(phone.owner.failures.1, 0);
        // The pauses begin anew, also with the next card.
        phone.put([None, Some(2)], 0);
        let took = phone.ready(Some(Trouble::Unsent(Action::Define)), 3, LIMIT);
        assert!(took.is_some_and(|t| (17 * S..=20 * S).contains(&t)), "{took:?}");
    }
}

/// The same card becomes a new line at any moment of the set-up, also of the
/// one after a session which has ended. The steps of the old line are nobody's
/// then. That was left to the watch over the whole line, which takes 90 s.
#[test]
fn a_line_which_is_published_anew_goes_on_with_its_session() {
    for again in [false, true] {
        for cut in 0..14 {
            for gone in [0, 1, 20] {
                let mut phone = Phone::new();
                phone.put([Some(1), Some(1)], 0);
                if again {
                    phone.ready(None, 0, 5 * S).unwrap();
                    for _ in 0..620 {
                        phone.turn(None);
                    }
                    phone.close();
                    phone.closes = 0;
                }
                for _ in 0..cut {
                    phone.turn(None);
                }
                // The old line is withdrawn first, for some turns.
                let tray = std::mem::take(&mut phone.tray);
                phone.owner.interrupt(&mut phone.gate).unwrap();
                for _ in 0..gone {
                    phone.turn(None);
                }
                phone.tray = tray;
                phone.renew();
                let took = phone.ready(None, 0, LIMIT);
                assert!(took.is_some_and(|t| t <= 6 * S), "{again} {cut} {gone}: {took:?}");
                // A session which was there already is not taken down for it.
                assert!(phone.closes <= 1);
            }
        }
    }
}
