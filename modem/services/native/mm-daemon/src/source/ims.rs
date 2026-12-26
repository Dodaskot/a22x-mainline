//! A bounded second look at the same two cards. The only radio inputs are
//! read-only MM nodes. Interface and worker observations belong to the owner.
use super::{
    clock,
    packet::{Evidence, History},
    presence, primary_card, state_field, Lines, Node, Primary, Slot, Snapshot, Source, Status,
    Witness,
};
use a22x_ims_line_native::Radio;
use a22x_ims_runtime::iface::Generation;

pub(crate) struct ImsSample {
    pub radio: Radio,
    pub generation: Option<Generation>,
    pub ready: bool,
    pub act: Option<u8>,
    pub ps: Option<u8>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Report {
    registered: u8,
    domain: u8,
    state: u8,
    act: u8,
    packet: Evidence,
}

impl Report {
    // All three records have already passed healthy_run. Keep the raw
    // access code even when a CS report obscured the public MM projection.
    fn parse(raw: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(raw).ok()?;
        let byte = |name| {
            let value = state_field(text, name)?;
            match value.strip_prefix("0x") {
                Some(hex) => u8::from_str_radix(hex, 16).ok(),
                None => value.parse::<u8>().ok(),
            }
        };
        let registered = byte("registered")?;
        if registered & !12 != 0 {
            return None;
        }
        Some(Self {
            registered,
            domain: byte("domain")?,
            state: byte("state")?,
            act: byte("act")?,
            packet: Evidence::read(text),
        })
    }
}

/// Witnesses already accepted in Source::sample. Nothing from the new
/// window is published to the profile or used to advance a generation.
struct Confirmed {
    first: u32,
    run: u64,
    primary: Primary,
    secondary: Snapshot,
    packet_history: History,
}

impl Confirmed {
    fn observe(
        self,
        lines: Lines,
        slot: Slot,
        mut read: impl FnMut(Node) -> Option<Vec<u8>>,
        mut boot: impl FnMut() -> Option<u64>,
    ) -> Option<ImsSample> {
        let start = boot()?;
        if start < self.run || self.secondary.key().run_ns != self.run {
            return None;
        }
        let mut tracker = presence::Tracker::new(self.first, self.run).ok()?;
        let before = read(Node::State)?;
        let card = read(Node::Card)?;
        let sim2 = read(Node::Secondary)?;
        let middle = read(Node::State)?;
        let card_after = read(Node::Card)?;
        let sim2_after = read(Node::Secondary)?;
        let after = read(Node::State)?;
        if boot()? < start || card != card_after || sim2 != sim2_after {
            return None;
        }
        let states = [before.as_slice(), middle.as_slice(), after.as_slice()];
        let evidence = tracker
            .observe(presence::Readings {
                states,
                primary: [Some(&card), Some(&card_after)],
                secondary: [Some(&sim2), Some(&sim2_after)],
            })
            .ok()?;
        if !evidence.matches(&lines) || primary_card(&card).ok()? != self.primary {
            return None;
        }
        let sample = Snapshot::parse(&sim2).ok()?;
        let key = sample.key();
        if key != self.secondary.key() || !sample.follows(self.secondary) {
            return None;
        }
        let ready = lines[slot as usize]?.card == Status::Ready;
        match slot {
            Slot::One => {
                let report = Report::parse(states[1])?;
                if Report::parse(states[0])? != report || Report::parse(states[2])? != report {
                    return None;
                }
                // Check against a copy. Worker reads must never move the
                // publication high-water mark or infer an LTE grant from CS.
                let mut history = self.packet_history;
                if !report.packet.timely() || !history.observe(report.packet, Some(self.primary)) {
                    return None;
                }
                let (act, ps) = match report.packet {
                    Evidence::Legacy => (
                        Some(report.act),
                        (report.domain == 3).then_some(report.state),
                    ),
                    Evidence::Unavailable => (None, None),
                    Evidence::Known(p) => (Some(p.act), Some(p.code)),
                };
                // PrimaryRaw is used as an LTE admission mask. The new
                // witness can veto a legacy grant but cannot add one.
                let registered = if (report.act != 33 && act == Some(33)) || act.is_none() {
                    report.registered & !8
                } else {
                    report.registered
                };
                Some(ImsSample {
                    radio: Radio::PrimaryRaw {
                        card: self.primary.card,
                        registered,
                        act: act.unwrap_or(0),
                    },
                    generation: None,
                    ready,
                    act: act.filter(|_| ready),
                    ps: ps.filter(|_| ready),
                })
            }
            Slot::Two => {
                let ps = sample.ps().filter(|p| p.event > key.card_event);
                Some(ImsSample {
                    radio: Radio::Secondary { card: key, sample },
                    generation: Some(Generation {
                        run_ns: key.run_ns,
                        epoch: key.epoch,
                        card_event: key.card_event,
                    }),
                    ready,
                    act: ps.map(|p| p.act),
                    ps: ps.map(|p| p.code),
                })
            }
        }
    }
}

impl Source {
    pub(crate) fn ims_sample(&self, lines: Lines, slot: Slot) -> Option<ImsSample> {
        if let Some(line) = lines[Slot::Two as usize] {
            let Witness::Secondary(generation) = line.owner else {
                return None;
            };
            if !self.profile.current(generation) {
                return None;
            }
        }
        Confirmed {
            first: self.first,
            run: self.run?,
            primary: self.last_primary?,
            secondary: self.profile_sample?.sample(),
            packet_history: self.packet_history,
        }
        .observe(
            lines,
            slot,
            |node| self.read(node).ok(),
            || Some(clock().ok()?.boot_ns),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::{primary, secondary, ImsSample as PublicSample, Input, Profile, Services};
    use a22x_ims_line_native::{Binding, Line};
    use Slot::{One, Two};

    const RUN: u64 = 41_333_789_012;
    const CARD: &str = "SIM1 READY events=2 latest=INIT_COMPLETE query=READY\nSIM2 NO_REPORT events=0 latest=NO_REPORT query=NOT_SENT\n";
    const STATE: &str = "stop=0 finished=0 error=0 blocked=0 t_first=41333\nd17q_v=1 d17d_v=1 d17e_run=41333789012 d17d_run=41333789012 registered=8 domain=3 state=6 act=33 scg=0\n";
    const SIM2: &str = "version=2 run_ns=41333789012 channel=195 boundary=7 card_event=9 cs_event=10 ps_event=11 epoch=5 events=11 status=READY cs=2 ps=6 cs_act=33 ps_act=33\n";

    struct Window {
        lines: Lines,
        primary: Primary,
        secondary: Snapshot,
        packet_history: History,
        reads: [Option<Vec<u8>>; 7],
        time: [Option<u64>; 2],
    }

    impl Window {
        fn new(card: &str, sim2: &str) -> Self {
            let first = primary_card(card.as_bytes()).unwrap();
            let second = Snapshot::parse(sim2.as_bytes()).unwrap();
            let view = Profile::default()
                .observe_snapshot(Input {
                    monotonic_ns: RUN + 1,
                    record: second,
                    expected_run_ns: RUN,
                    confirmed: Some(second.key()),
                    services: Services {
                        owns_line: true,
                        radio_on: true,
                        ..Default::default()
                    },
                })
                .unwrap();
            Self {
                lines: [
                    primary(STATE.as_bytes(), first).unwrap(),
                    secondary(second, view),
                ],
                primary: first,
                secondary: second,
                packet_history: History::default(),
                reads: [STATE, card, sim2, STATE, card, sim2, STATE]
                    .map(|s| Some(s.as_bytes().to_vec())),
                time: [Some(RUN + 2), Some(RUN + 3)],
            }
        }
        fn ready() -> Self {
            Self::new(CARD, SIM2)
        }
        fn sample(&self, slot: Slot) -> Option<PublicSample> {
            use Node::{Card, Secondary, State};
            let mut rows = [State, Card, Secondary, State, Card, Secondary, State]
                .into_iter()
                .zip(&self.reads);
            let mut ticks = self.time.into_iter();
            let sample = Confirmed {
                first: 41333,
                run: RUN,
                primary: self.primary,
                secondary: self.secondary,
                packet_history: self.packet_history,
            }
            .observe(
                self.lines,
                slot,
                |node| {
                    let (expected, raw) = rows.next().expect("no extra reads");
                    assert!(node == expected);
                    raw.clone()
                },
                || ticks.next().expect("no extra clock samples"),
            );
            if sample.is_some() {
                assert!(rows.next().is_none() && ticks.next().is_none());
            }
            sample
        }
        fn replace(&mut self, positions: &[usize], old: &str, new: &str) {
            for &i in positions {
                let row = std::str::from_utf8(self.reads[i].as_ref().unwrap()).unwrap();
                assert!(row.contains(old));
                self.reads[i] = Some(row.replace(old, new).into_bytes());
            }
        }
    }

    fn lte(slot: Slot, radio: Radio) -> bool {
        let binding = Binding {
            slot,
            generation: 7,
        };
        Line::new(binding, "00101", None)
            .unwrap()
            .network(binding, radio, None)
            .unwrap()
            .lte
    }

    fn primary_window(ps_act: u8, cs_act: u8, code: u8) -> Window {
        let mask = if matches!(code, 2 | 6) { 12 } else { 4 };
        let row = format!("registered={mask} domain=2 state=2 act={cs_act} scg=0\nps1_v=1 ps1_valid=1 ps1_run=41333789012 ps1_owner=1 ps1_epoch=1 ps1_boundary=3 ps1_card=5 ps1_card_ns=41333789013 ps1_event=6 ps1_ns=41333789014 ps1_latest=7 ps1_code={code} ps1_act={ps_act}\n");
        let mut w = Window::ready();
        w.replace(
            &[0, 3, 6],
            "registered=8 domain=3 state=6 act=33 scg=0\n",
            &row,
        );
        w.lines[0] = primary(w.reads[3].as_ref().unwrap(), w.primary).unwrap();
        w
    }

    #[test]
    fn ps1_ims_cs33_must_not_grant_lte_after_standalone_nr() {
        let w = primary_window(36, 33, 2);
        let sample = w.sample(One).unwrap();
        assert!(!lte(One, sample.radio));
        assert_eq!((sample.act, sample.ps), (Some(36), Some(2)));
        assert!(lte(Two, w.sample(Two).unwrap().radio));
    }

    #[test]
    fn ps1_ims_only_an_existing_lte_permission_may_survive_cs() {
        for code in [2, 6, 0, 1] {
            for ps in [33, 36, 1] {
                for cs in [33, 36, 1] {
                    let w = primary_window(ps, cs, code);
                    let sample = w.sample(One).unwrap();
                    assert!(sample.ready && sample.generation.is_none());
                    assert_eq!((sample.act, sample.ps), (Some(ps), Some(code)));
                    assert_eq!(
                        lte(One, sample.radio),
                        ps == 33 && cs == 33 && matches!(code, 2 | 6)
                    );
                    let peer = w.sample(Two).unwrap();
                    assert_eq!((peer.act, peer.ps), (Some(33), Some(6)));
                    assert!(lte(Two, peer.radio));
                }
            }
        }
    }

    #[test]
    fn ps1_ims_stale_or_changed_packet_proof_cannot_be_replaced_by_cs() {
        for position in [0, 3, 6] {
            for (from, to) in [
                ("ps1_owner=1", "ps1_owner=2"),
                ("ps1_card=5", "ps1_card=4"),
                ("ps1_act=33", "ps1_act=36"),
                ("ps1_latest=7", "ps1_latest=8"),
                ("ps1_code=2", "ps1_code=6"),
            ] {
                let mut w = primary_window(33, 33, 2);
                w.replace(&[position], from, to);
                assert!(w.sample(One).is_none());
                assert!(lte(Two, w.sample(Two).unwrap().radio));
            }
        }
        for (from, to) in [
            ("ps1_run=41333789012", "ps1_run=41333789011"),
            ("ps1_valid=1", "ps1_valid=0"),
            ("ps1_ns=41333789014", "ps1_ns=41333789012"),
            ("ps1_card=5", "ps1_card=6"),
            ("ps1_act=33", "ps1_act=36 ps1_bad=1"),
        ] {
            let mut w = primary_window(33, 33, 2);
            w.replace(&[0, 3, 6], from, to);
            let sample = w.sample(One).unwrap();
            assert!(sample.ready);
            assert_eq!((sample.act, sample.ps), (None, None));
            assert!(!lte(One, sample.radio));
            assert!(lte(Two, w.sample(Two).unwrap().radio));
        }
    }

    #[test]
    fn ps1_ims_cannot_revive_a_legacy_permission_after_a_newer_publication() {
        let w = primary_window(33, 33, 2);
        let packet = Evidence::from_bytes(w.reads[3].as_ref().unwrap());
        let mut history = History::default();
        assert!(history.observe(packet, Some(w.primary)));
        for (from, to) in [
            ("ps1_owner=1", "ps1_owner=2"),
            ("ps1_latest=7", "ps1_latest=8 ps1_unknown=1"),
            ("ps1_card=5", "ps1_card=4"),
            ("ps1_act=33", "ps1_act=36"),
        ] {
            let mut changed = primary_window(33, 33, 2);
            changed.packet_history = history;
            changed.replace(&[0, 3, 6], from, to);
            assert!(changed.sample(One).is_none_or(|s| !lte(One, s.radio)));
            assert!(lte(Two, changed.sample(Two).unwrap().radio));
        }
        let mut legacy = Window::ready();
        legacy.packet_history = history;
        assert!(legacy.sample(One).is_none());
        assert!(lte(Two, legacy.sample(Two).unwrap().radio));
    }

    #[test]
    fn primary_preserves_raw_access_when_the_public_projection_loses_it() {
        let mut w = Window::ready();
        let sample = w.sample(One).unwrap();
        assert_eq!(
            (sample.ready, sample.generation, sample.act, sample.ps),
            (true, None, Some(33), Some(6))
        );
        assert!(lte(One, sample.radio));
        w.replace(&[0, 3, 6], "domain=3 state=6", "domain=2 state=0");
        w.lines[0] = primary(w.reads[3].as_ref().unwrap(), w.primary).unwrap();
        assert_eq!(w.lines[0].unwrap().access, 0);
        let sample = w.sample(One).unwrap();
        assert_eq!((sample.act, sample.ps), (Some(33), None));
        assert!(matches!(
            sample.radio,
            Radio::PrimaryRaw {
                registered: 8,
                act: 33,
                ..
            }
        ));
        assert!(lte(One, sample.radio));
        w.replace(&[0, 3, 6], "registered=8", "registered=4");
        let sample = w.sample(One).unwrap();
        assert_eq!((sample.act, sample.ps), (Some(33), None));
        assert!(!lte(One, sample.radio));
    }

    #[test]
    fn independent_ps_only_after_card_and_real_generation() {
        for (raw, expected, lte_expected) in [
            (SIM2.to_owned(), (Some(33), Some(6)), true),
            (
                SIM2.replace("ps_act=33", "ps_act=2"),
                (Some(2), Some(6)),
                false,
            ),
            (SIM2.replace("ps=6", "ps=0"), (Some(33), Some(0)), false),
            (
                SIM2.replace("ps_event=11", "ps_event=8"),
                (None, None),
                false,
            ),
            (
                SIM2.replace("ps_event=11", "ps_event=0")
                    .replace("ps_act=33", "ps_act=-1")
                    .replace("ps=6", "ps=-1"),
                (None, None),
                false,
            ),
        ] {
            let w = Window::new(CARD, &raw);
            assert!(w.lines[1].unwrap().access & (1 << 14) != 0);
            let sample = w.sample(Two).unwrap();
            assert!(sample.ready);
            assert_eq!(
                sample.generation,
                Some(Generation {
                    run_ns: RUN,
                    epoch: 5,
                    card_event: 9
                })
            );
            assert_eq!((sample.act, sample.ps), expected);
            assert_eq!(lte(Two, sample.radio), lte_expected);
        }
    }

    #[test]
    fn both_rechecks_must_agree_with_the_confirmed_cards_and_run() {
        for (indices, from, to) in [
            (&[0, 3, 6][..], "41333789012", "41333789013"),
            (&[1, 4], "events=2", "events=3"),
            (&[2, 5], "card_event=9", "card_event=8"),
            (&[2, 5], "epoch=5", "epoch=6"),
            (&[2, 5], "ps_act=33", "ps_act=1"),
            (&[2, 5], "events=11", "events=10"),
            (&[4], "query=READY", "query=NOT_SENT"),
            (&[5], "ps_event=11", "ps_event=8"),
            (&[3], "stop=0", "stop=1"),
        ] {
            let mut w = Window::ready();
            w.replace(indices, from, to);
            for slot in Slot::ALL {
                assert!(w.sample(slot).is_none(), "{indices:?} {from}");
            }
        }
    }

    #[test]
    fn newer_ps_for_same_card_is_used_when_independently_reconfirmed() {
        let mut w = Window::ready();
        w.replace(&[2, 5], "ps_event=11", "ps_event=12");
        w.replace(&[2, 5], "events=11", "events=12");
        w.replace(&[2, 5], "ps_act=33", "ps_act=1");
        let sample = w.sample(Two).unwrap();
        assert_eq!((sample.act, sample.ps), (Some(1), Some(6)));
        assert!(!lte(Two, sample.radio));
    }

    #[test]
    fn incomplete_reads_faults_and_clock_regressions_never_reuse_the_last_sample() {
        for i in 0..7 {
            let mut w = Window::ready();
            w.reads[i] = None;
            for slot in Slot::ALL {
                assert!(w.sample(slot).is_none());
            }
        }
        for time in [
            [None, Some(RUN)],
            [Some(RUN), None],
            [Some(RUN - 1), Some(RUN + 1)],
            [Some(RUN + 2), Some(RUN + 1)],
        ] {
            let mut w = Window::ready();
            w.time = time;
            assert!(w.sample(One).is_none() && w.sample(Two).is_none());
        }
    }

    #[test]
    fn primary_does_not_blend_inconsistent_reports_or_make_an_access_guess() {
        for (from, to) in [
            ("act=33", "act=1"),
            ("state=6", "state=2"),
            ("domain=3", "domain=2"),
            ("registered=8", "registered=0"),
        ] {
            for idx in [0, 3, 6] {
                let mut w = Window::ready();
                w.replace(&[idx], from, to);
                assert!(w.sample(One).is_none());
            }
        }
        for (from, to) in [
            ("act=33", "act=256"),
            ("act=33", "other=33"),
            ("registered=8", "registered=2"),
            ("act=33", "act=33 act=33"),
        ] {
            let mut w = Window::ready();
            w.replace(&[0, 3, 6], from, to);
            assert!(w.sample(One).is_none());
        }
        let mut w = Window::ready();
        w.replace(&[0, 3, 6], "act=33", "act=0x21");
        assert_eq!(w.sample(One).unwrap().act, Some(33));
    }

    #[test]
    fn no_publication_on_torn_ownership_even_for_unselected_slot() {
        for idx in [0, 1] {
            let mut w = Window::ready();
            w.lines[idx] = None;
            for slot in Slot::ALL {
                assert!(w.sample(slot).is_none());
            }
            let mut w = Window::ready();
            w.lines[idx].as_mut().unwrap().unlock = 2;
            for slot in Slot::ALL {
                assert!(w.sample(slot).is_none());
            }
        }
        let mut w = Window::ready();
        w.lines.swap(0, 1);
        assert!(w.sample(One).is_none() && w.sample(Two).is_none());
    }
}
