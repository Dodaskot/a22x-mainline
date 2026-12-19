//! Classify a single, already captured Source::sample window. This module
//! cannot open nodes, publish a binding, grant a service or send a command.
//! Keep one tracker for the entire MM run, including failed observations.
#[cfg(test)]
use super::primary_card;
use super::{healthy_run, Fault, Lines, Primary, Result, Slot, Snapshot, Status, Witness};
use a22x_profile_native::CardKey;

/// State, SIM1, SIM2, state, SIM1, SIM2, state in source order. Missing
/// slot reads stay missing. A failed state read ends the run.
pub(crate) struct Readings<'a> {
    pub states: [&'a [u8]; 3],
    pub primary: [Option<&'a [u8]>; 2],
    pub secondary: [Option<&'a [u8]>; 2],
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Presence {
    Ready,
    Locked,
    Absent,
    Unknown,
    Error,
}

fn classify(status: Status) -> Presence {
    match status {
        Status::Ready => Presence::Ready,
        Status::Pin | Status::Puk | Status::Blocked | Status::Locked => Presence::Locked,
        Status::Absent => Presence::Absent,
        Status::Error => Presence::Error,
        Status::NoReport | Status::Unknown => Presence::Unknown,
    }
}

/// Display-only evidence from this sample. The dispatcher must never pass
/// this to the line backend, the attachment policy or the wire owner.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Tray {
    run_ns: u64,
    event: u32,
    status: Status,
}

impl Tray {
    pub(crate) fn run(self) -> u64 {
        self.run_ns
    }

    pub(crate) fn event(self) -> u32 {
        self.event
    }

    pub(crate) fn status(self) -> Status {
        self.status
    }

    /// The parser already checked both complete records, their counters,
    /// and all three driver samples. Also compare the original SIM1 rows:
    /// primary_card intentionally does not retain latest and query.
    pub(super) fn from_pair(
        run_ns: u64,
        first: Option<Primary>,
        second: Option<Primary>,
        before: Option<&str>,
        after: Option<&str>,
    ) -> Option<Self> {
        let current = second?;
        if matches!(run_ns, 0 | u64::MAX)
            || matches!(current.event, 0 | u32::MAX)
            || first != second
            || current.line().is_some()
            || before != after
        {
            return None;
        }
        let exact = match current.card {
            Status::Absent => "CARD_NOT_PRESENT",
            Status::Error => "CARD_ERROR",
            _ => return None,
        };
        let mut fields = before?.strip_suffix('\n')?.split(' ');
        if fields.next()? != "SIM1"
            || fields.next()? != exact
            || fields
                .next()?
                .strip_prefix("events=")?
                .parse::<u32>()
                .ok()?
                != current.event
            || fields.next()?.strip_prefix("latest=")? != exact
            || !matches!(fields.next()?.strip_prefix("query=")?, q if q == "NOT_SENT" || q == exact)
            || fields.next().is_some()
        {
            return None;
        }
        Some(Self {
            run_ns,
            event: current.event,
            status: current.card,
        })
    }
}

#[cfg(test)]
pub(crate) fn report(run: u64, rows: [Option<&[u8]>; 2]) -> Option<Tray> {
    let [a, b] = rows.map(|s| primary_card(s?).ok());
    let [first, second] = rows.map(|s| std::str::from_utf8(s?).ok()?.split_inclusive('\n').next());
    Tray::from_pair(run, a, b, first, second)
}

/// Opaque per-run evidence. Equality includes the actual card events and
/// excludes network measurements. Never export these tokens as generations.
#[derive(PartialEq, Eq)]
pub(crate) struct Evidence {
    run_ns: u64,
    first: Option<Primary>,
    second: Option<(CardKey, Status)>,
}

impl Evidence {
    pub(crate) fn state(&self, slot: Slot) -> Presence {
        match slot {
            Slot::One => self.first.map(|p| p.card),
            Slot::Two => self.second.map(|(_, status)| status),
        }
        .map_or(Presence::Unknown, classify)
    }

    /// Correlate a nonempty set of Lines from this sample, including locked
    /// cards. Matching a binding does not authorize an operation.
    pub(crate) fn matches(&self, lines: &Lines) -> bool {
        if lines.iter().all(Option::is_none) {
            return false;
        }
        Slot::ALL.into_iter().all(|slot| {
            let radio = lines[slot as usize];
            match self.state(slot) {
                Presence::Unknown | Presence::Error => false,
                Presence::Absent => radio.is_none(),
                Presence::Ready | Presence::Locked => radio.is_some_and(|r| {
                    let same = match (slot, r.owner) {
                        (Slot::One, Witness::Primary(event)) => self.first.is_some_and(|p| {
                            p.event == event
                                && p.card == r.card
                                && p.line().is_some_and(|(_, unlock)| unlock == r.unlock)
                        }),
                        (Slot::Two, Witness::Secondary(g)) => {
                            g.serial != 0 && self.second == Some((g.card, r.card))
                        }
                        _ => false,
                    };
                    same && match r.card {
                        Status::Ready => r.status.unlocked() && r.unlock == 1,
                        Status::Pin => r.status == super::LineState::Pin && r.unlock == 2,
                        Status::Blocked | Status::Locked => {
                            r.status == super::LineState::Pin && r.unlock == 0
                        }
                        Status::Puk => r.status == super::LineState::Puk && r.unlock == 4,
                        _ => false,
                    }
                }),
            }
        })
    }
}

pub(crate) struct Tracker {
    first_ms: u32,
    run_ns: u64,
    primary: Option<Primary>,
    secondary: Option<Snapshot>,
    ended: bool,
}

impl Tracker {
    pub(crate) fn new(first_ms: u32, run_ns: u64) -> Result<Self> {
        if first_ms == 0 || run_ns == u64::MAX || (run_ns / 1_000_000) as u32 != first_ms {
            return Err(Fault::Epoch);
        }
        Ok(Self {
            first_ms,
            run_ns,
            primary: None,
            secondary: None,
            ended: false,
        })
    }

    fn primary<'a>(&mut self, raw: &'a [u8]) -> Option<(Primary, &'a str)> {
        let current = Primary::observe(&mut self.primary, raw).ok()?;
        if current.event == 0 || current.event == u32::MAX {
            return None;
        }
        // primary_card validates the complete two-line structure. Keep
        // the first row for exact comparison of latest and query as well.
        let row = std::str::from_utf8(raw).ok()?.split_once('\n')?.0;
        let mut fields = row.split(' ');
        let status = fields.nth(1)?;
        let latest = fields.nth(1)?.strip_prefix("latest=")?;
        if current.card == Status::Absent && latest != "CARD_NOT_PRESENT" {
            return None;
        }
        if let Some(q) = fields.next() {
            let query = q.strip_prefix("query=")?;
            if query != "NOT_SENT" && query != status {
                return None;
            }
        }
        Some((current, row))
    }

    fn secondary(&mut self, raw: &[u8]) -> Option<Snapshot> {
        let current = Snapshot::parse(raw).ok()?;
        if current.key().run_ns != self.run_ns
            || self.secondary.is_some_and(|old| !current.follows(old))
        {
            return None;
        }
        self.secondary = Some(current);
        Some(current)
    }

    pub(crate) fn observe(&mut self, input: Readings<'_>) -> Result<Evidence> {
        if self.ended
            || input
                .states
                .into_iter()
                .any(|raw| healthy_run(raw, self.first_ms).ok() != Some(self.run_ns))
        {
            self.ended = true;
            return Err(Fault::Epoch);
        }
        // Consume both positions even when either is missing or torn. A
        // later valid counter still advances the per-slot high-water mark.
        let [a, b] = input.primary.map(|raw| raw.and_then(|r| self.primary(r)));
        let first = a.filter(|v| Some(*v) == b).map(|(card, _)| card);
        let [a, b] = input
            .secondary
            .map(|raw| raw.and_then(|r| self.secondary(r)));
        let second = a.zip(b).and_then(|(old, now)| {
            let key = now.key();
            if key != old.key()
                || old.status() != now.status()
                || key.epoch == 0
                || key.card_event == 0
                || (now.status() == Status::Absent && old != now)
            {
                None
            } else {
                Some((key, now.status()))
            }
        });
        Ok(Evidence {
            run_ns: self.run_ns,
            first,
            second,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::{Generation, LineState, Radio};
    use Presence::*;
    use Slot::{One, Two};

    const RUN: u64 = 41_333_789_012;
    const STATE: &[u8] = b"stop=0 finished=0 error=0 blocked=0 t_first=41333\nd17q_v=1 d17d_v=1 d17e_run=41333789012 d17d_run=41333789012\n";
    const READY1: &[u8] = b"SIM1 READY events=2 latest=INIT_COMPLETE query=READY\nSIM2 NO_REPORT events=0 latest=NO_REPORT query=NOT_SENT\n";
    const EMPTY1: &[u8] = b"SIM1 CARD_NOT_PRESENT events=3 latest=CARD_NOT_PRESENT query=NOT_SENT\nSIM2 NO_REPORT events=0 latest=NO_REPORT query=NOT_SENT\n";
    const READY2: &[u8] = b"version=2 run_ns=41333789012 channel=195 boundary=9 card_event=9 cs_event=10 ps_event=11 epoch=5 events=11 status=READY cs=6 ps=6 cs_act=33 ps_act=33\n";
    const EMPTY2: &[u8] = b"version=2 run_ns=41333789012 channel=195 boundary=12 card_event=12 cs_event=0 ps_event=0 epoch=6 events=12 status=CARD_NOT_PRESENT cs=-1 ps=-1 cs_act=-1 ps_act=-1\n";

    fn tracker() -> Tracker {
        Tracker::new(41333, RUN).unwrap()
    }

    fn readings<'a>(one: &'a [u8], two: &'a [u8]) -> Readings<'a> {
        Readings {
            states: [STATE; 3],
            primary: [Some(one); 2],
            secondary: [Some(two); 2],
        }
    }

    fn line1() -> Radio {
        Radio::new(Witness::Primary(2), LineState::Home, 1, Status::Ready)
    }
    fn line2() -> Radio {
        let tag = Generation {
            card: Snapshot::parse(READY2).unwrap().key(),
            serial: 8,
        };
        Radio::new(
            Witness::Secondary(tag),
            LineState::Roaming,
            1,
            Status::Ready,
        )
    }
    fn edit(input: &[u8], from: &str, to: &str) -> Vec<u8> {
        let src = std::str::from_utf8(input).unwrap();
        assert!(src.contains(from));
        src.replace(from, to).into_bytes()
    }

    #[test]
    fn both_single_card_orientations_and_empty_tray() {
        for (one, two, states, lines) in [
            (
                READY1,
                READY2,
                [Ready, Ready],
                [Some(line1()), Some(line2())],
            ),
            (EMPTY1, READY2, [Absent, Ready], [None, Some(line2())]),
            (READY1, EMPTY2, [Ready, Absent], [Some(line1()), None]),
            (EMPTY1, EMPTY2, [Absent, Absent], [None, None]),
        ] {
            let evidence = tracker().observe(readings(one, two)).unwrap();
            assert_eq!(Slot::ALL.map(|s| evidence.state(s)), states);
            assert_eq!(evidence.matches(&lines), states != [Absent, Absent]);
            let all = [Some(line1()), Some(line2())];
            for i in [0, 1] {
                let mut conflict = lines;
                conflict[i] = if conflict[i].is_none() { all[i] } else { None };
                assert!(!evidence.matches(&conflict));
            }
        }
    }

    #[test]
    fn exhausted_primary_counter_never_announces_a_card_or_returns_to_a_lower_event() {
        for row in [READY1.to_vec(), edit(READY1, "READY", "PIN_REQUIRED")] {
            let exhausted = edit(&row, "events=2", "events=4294967295");
            let card = primary_card(&exhausted).unwrap();
            assert_eq!(super::super::primary(STATE, card), Err(Fault::Incoherent));
            let mut observed = tracker();
            for input in [exhausted.as_slice(), row.as_slice()] {
                let evidence = observed.observe(readings(input, READY2)).unwrap();
                assert_eq!(evidence.state(One), Unknown);
                assert_eq!(evidence.state(Two), Ready);
            }
        }
    }

    #[test]
    fn tray_is_not_recovered_from_one_read_or_an_ambiguous_status() {
        let error = edit(EMPTY1, "CARD_NOT_PRESENT", "CARD_ERROR");
        let absent = report(RUN, [Some(EMPTY1); 2]).unwrap();
        assert_eq!(absent.status(), Status::Absent);
        assert_eq!(
            report(RUN, [Some(&error); 2]).unwrap().status(),
            Status::Error
        );
        for invalid in [
            edit(EMPTY1, "latest=CARD_NOT_PRESENT", "latest=INIT_COMPLETE"),
            edit(EMPTY1, "latest=CARD_NOT_PRESENT", "latest=PB_INIT_COMPLETE"),
            edit(EMPTY1, "query=NOT_SENT", "query=READY"),
            edit(EMPTY1, "query=NOT_SENT", "query=PENDING"),
            edit(EMPTY1, " query=NOT_SENT", ""),
            edit(EMPTY1, "events=3", "events=0"),
            edit(EMPTY1, "events=3", "events=4294967295"),
            edit(EMPTY1, "events=3", "events=03"),
            edit(EMPTY1, "CARD_NOT_PRESENT", "INSIDE_PF_ERROR"),
            edit(EMPTY1, "CARD_NOT_PRESENT", "PIN_REQUIRED"),
            edit(&error, "latest=CARD_ERROR", "latest=INIT_COMPLETE"),
            READY1.to_vec(),
        ] {
            assert!(report(RUN, [Some(&invalid); 2]).is_none());
            assert!(report(RUN, [Some(EMPTY1), Some(&invalid)]).is_none());
        }
        let query = edit(EMPTY1, "query=NOT_SENT", "query=CARD_NOT_PRESENT");
        assert!(report(RUN, [Some(&query); 2]).is_some());
        for row in [None, Some(query.as_slice()), Some(error.as_slice())] {
            assert!(report(RUN, [Some(EMPTY1), row]).is_none());
            assert!(report(RUN, [row, Some(EMPTY1)]).is_none());
        }
        assert!(report(0, [Some(EMPTY1); 2]).is_none());
        assert!(report(u64::MAX, [Some(EMPTY1); 2]).is_none());
    }

    #[test]
    fn primary_absence_requires_the_actual_report() {
        for row in [
            edit(EMPTY1, "latest=CARD_NOT_PRESENT", "latest=INIT_COMPLETE"),
            edit(EMPTY1, "latest=CARD_NOT_PRESENT", "latest=PB_INIT_COMPLETE"),
            edit(EMPTY1, "query=NOT_SENT", "query=READY"),
            edit(EMPTY1, "query=NOT_SENT", "query=PENDING"),
            edit(EMPTY1, "events=3", "events=0"),
            edit(EMPTY1, "events=3", "events=4294967295"),
            edit(EMPTY1, "events=3", "events=03"),
            edit(EMPTY1, "SIM2", "SIM1"),
            edit(EMPTY1, "CARD_NOT_PRESENT", "INSIDE_PF_ERROR"),
            edit(EMPTY1, "CARD_NOT_PRESENT", "NO_REPORT"),
            edit(READY1, "query=READY", "query=CARD_NOT_PRESENT"),
        ] {
            let evidence = tracker().observe(readings(&row, READY2)).unwrap();
            assert_eq!(evidence.state(One), Unknown);
            assert_eq!(evidence.state(Two), Ready);
            assert!(!evidence.matches(&[None, Some(line2())]));
        }
        let confirmed = edit(EMPTY1, "query=NOT_SENT", "query=CARD_NOT_PRESENT");
        let mut window = readings(&confirmed, READY2);
        window.primary[1] = Some(EMPTY1);
        assert_eq!(tracker().observe(window).unwrap().state(One), Unknown);
    }

    #[test]
    fn locks_and_card_errors_cannot_prove_absence() {
        for (first, second, expected) in [
            ("PIN_REQUIRED", "PIN_REQUIRED", Locked),
            ("PUK_REQUIRED", "PUK_REQUIRED", Locked),
            ("CARD_BLOCKED", "CARD_BLOCKED", Locked),
            ("SIM_LOCK_REQUIRED", "LOCKED", Locked),
            ("LOCK_FD", "LOCKED", Locked),
            ("CARD_ERROR", "CARD_ERROR", Error),
        ] {
            let one = edit(EMPTY1, "CARD_NOT_PRESENT", first);
            let two = edit(EMPTY2, "CARD_NOT_PRESENT", second);
            let sample = tracker().observe(readings(&one, &two)).unwrap();
            assert_eq!(Slot::ALL.map(|s| sample.state(s)), [expected; 2]);
            assert!(!sample.matches(&[None, None]));
            let a = tracker().observe(readings(&one, READY2)).unwrap();
            let b = tracker().observe(readings(READY1, &two)).unwrap();
            assert!(!a.matches(&[None, Some(line2())]));
            assert!(!b.matches(&[Some(line1()), None]));
        }
    }

    #[test]
    fn a_locked_card_still_requires_an_exact_binding() {
        let one = edit(EMPTY1, "CARD_NOT_PRESENT", "PIN_REQUIRED");
        let two = edit(EMPTY2, "CARD_NOT_PRESENT", "PUK_REQUIRED");
        let proof = tracker().observe(readings(&one, &two)).unwrap();
        let first = Radio::new(Witness::Primary(3), LineState::Pin, 2, Status::Pin);
        let mut second = Radio::new(
            Witness::Secondary(Generation {
                card: Snapshot::parse(&two).unwrap().key(),
                serial: 9,
            }),
            LineState::Puk,
            4,
            Status::Puk,
        );
        assert!(proof.matches(&[Some(first), Some(second)]));
        second.unlock = 1;
        assert!(!proof.matches(&[Some(first), Some(second)]));
    }

    #[test]
    fn secondary_absence_requires_a_current_v2_card_event() {
        for row in [
            edit(EMPTY2, "run_ns=41333789012", "run_ns=41333789013"),
            edit(EMPTY2, "channel=195", "channel=194"),
            edit(EMPTY2, "version=2", "version=1"),
            edit(EMPTY2, "boundary=12", "boundary=11"),
            edit(EMPTY2, "card_event=12", "card_event=0"),
            edit(EMPTY2, "epoch=6", "epoch=0"),
            edit(EMPTY2, "events=12", "events=11"),
            edit(EMPTY2, "ps_event=0", "ps_event=12"),
            edit(EMPTY2, "CARD_NOT_PRESENT", "UNKNOWN"),
            edit(EMPTY2, "CARD_NOT_PRESENT", "NO_REPORT"),
        ] {
            let evidence = tracker().observe(readings(READY1, &row)).unwrap();
            assert_eq!(evidence.state(Two), Unknown);
            assert_eq!(evidence.state(One), Ready);
            assert!(!evidence.matches(&[Some(line1()), None]));
        }
    }

    #[test]
    fn removal_between_runtime_reads_is_not_a_stable_empty_slot() {
        let mut history = tracker();
        let before = history.observe(readings(READY1, READY2)).unwrap();
        let mut window = readings(READY1, READY2);
        window.secondary[1] = Some(EMPTY2);
        let during = history.observe(window).unwrap();
        assert_eq!(during.state(One), Ready);
        assert_eq!(during.state(Two), Unknown);
        assert!(!during.matches(&[Some(line1()), None]));
        assert!(!during.matches(&[Some(line1()), Some(line2())]));
        assert_eq!(
            history
                .observe(readings(READY1, READY2))
                .unwrap()
                .state(Two),
            Unknown
        );
        let after = history.observe(readings(READY1, EMPTY2)).unwrap();
        assert_eq!(after.state(Two), Absent);
        assert!(after.matches(&[Some(line1()), None]));
        assert!(before != after);
        assert!(history.observe(readings(READY1, EMPTY2)).unwrap() == after);
    }

    #[test]
    fn losing_one_read_never_substitutes_a_previous_proof() {
        for missing in [0, 1] {
            let mut history = tracker();
            let mut window = readings(EMPTY1, EMPTY2);
            window.primary[missing] = None;
            window.secondary[missing] = None;
            let evidence = history.observe(window).unwrap();
            assert_eq!(Slot::ALL.map(|s| evidence.state(s)), [Unknown; 2]);
            let stale = history.observe(readings(READY1, READY2)).unwrap();
            assert_eq!(Slot::ALL.map(|s| stale.state(s)), [Unknown; 2]);
        }
    }

    #[test]
    fn event_regression_or_same_event_change_is_never_authority() {
        let mut history = tracker();
        history.observe(readings(EMPTY1, EMPTY2)).unwrap();
        let regression = history.observe(readings(READY1, READY2)).unwrap();
        assert_eq!(Slot::ALL.map(|s| regression.state(s)), [Unknown; 2]);
        let one = edit(EMPTY1, "CARD_NOT_PRESENT", "READY");
        let two = edit(EMPTY2, "CARD_NOT_PRESENT", "READY");
        let changed = history.observe(readings(&one, &two)).unwrap();
        assert_eq!(Slot::ALL.map(|s| changed.state(s)), [Unknown; 2]);
    }

    #[test]
    fn earlier_absence_never_masks_a_present_card() {
        let mut history = tracker();
        let current = history.observe(readings(READY1, READY2)).unwrap();
        let one = edit(EMPTY1, "events=3", "events=1");
        let two = edit(&edit(EMPTY2, "=12", "=8"), "epoch=6", "epoch=4");
        assert_eq!(
            tracker().observe(readings(&one, &two)).unwrap().state(Two),
            Absent
        );
        let stale = history.observe(readings(&one, &two)).unwrap();
        assert_eq!(Slot::ALL.map(|s| stale.state(s)), [Unknown; 2]);
        assert!(current == history.observe(readings(READY1, READY2)).unwrap());
    }

    #[test]
    fn reinserting_ready_cards_does_not_restore_either_old_witness() {
        let mut history = tracker();
        let before = history.observe(readings(READY1, READY2)).unwrap();
        let empty = history.observe(readings(EMPTY1, EMPTY2)).unwrap();
        assert_eq!(Slot::ALL.map(|s| empty.state(s)), [Absent; 2]);
        let one = edit(READY1, "events=2", "events=4");
        let two = edit(
            &edit(&edit(EMPTY2, "CARD_NOT_PRESENT", "READY"), "=12", "=13"),
            "epoch=6",
            "epoch=7",
        );
        let after = history.observe(readings(&one, &two)).unwrap();
        assert_eq!(Slot::ALL.map(|s| after.state(s)), [Ready; 2]);
        assert!(before != after);
        let mut first = line1();
        first.owner = Witness::Primary(4);
        let mut second = line2();
        second.owner = Witness::Secondary(Generation {
            card: Snapshot::parse(&two).unwrap().key(),
            serial: 9,
        });
        assert!(after.matches(&[Some(first), Some(second)]));
        assert!(!after.matches(&[Some(line1()), Some(second)]));
        assert!(!after.matches(&[Some(first), Some(line2())]));
        let stale = history.observe(readings(EMPTY1, EMPTY2)).unwrap();
        assert_eq!(Slot::ALL.map(|s| stale.state(s)), [Unknown; 2]);
    }

    #[test]
    fn radio_updates_are_not_card_changes() {
        let mut history = tracker();
        let before = history.observe(readings(READY1, READY2)).unwrap();
        let updated = edit(READY2, "=11", "=12");
        let mut window = readings(READY1, READY2);
        window.secondary[1] = Some(&updated);
        let after = history.observe(window).unwrap();
        assert!(after == before);
        assert!(after.matches(&[Some(line1()), Some(line2())]));
    }

    #[test]
    fn a_new_run_or_failed_runtime_boundary_permanently_ends_the_tracker() {
        assert!(Tracker::new(0, 0).is_err());
        assert!(Tracker::new(41333, RUN + 1_000_000).is_err());
        for bad in [
            vec![],
            edit(STATE, "error=0", "error=1"),
            edit(STATE, "41333789012", "41333789013"),
        ] {
            for boundary in 0..3 {
                let mut history = tracker();
                let mut inputs = readings(READY1, EMPTY2);
                inputs.states[boundary] = &bad;
                assert!(matches!(history.observe(inputs), Err(Fault::Epoch)));
                assert!(matches!(
                    history.observe(readings(READY1, READY2)),
                    Err(Fault::Epoch)
                ));
            }
        }
    }

    #[test]
    fn line_identity_must_match_the_observed_card() {
        let proof = tracker().observe(readings(READY1, READY2)).unwrap();
        let mut first = line1();
        first.owner = Witness::Primary(3);
        assert!(!proof.matches(&[Some(first), Some(line2())]));
        assert!(!proof.matches(&[Some(line2()), Some(line1())]));
        let mut second = line2();
        let Witness::Secondary(mut gen) = second.owner else {
            panic!()
        };
        gen.card.card_event += 1;
        second.owner = Witness::Secondary(gen);
        assert!(!proof.matches(&[Some(line1()), Some(second)]));
        gen.card.card_event -= 1;
        gen.serial = 0;
        second.owner = Witness::Secondary(gen);
        assert!(!proof.matches(&[Some(line1()), Some(second)]));
    }
}
