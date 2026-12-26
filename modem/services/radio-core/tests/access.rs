use a22x_radio_core::{
    access::{primary, primary_with_ps, secondary, Changes, LTE, NR},
    modes::{Modes, Reading, Unavailable},
    Binding, Error, Slot,
};
use a22x_telephony::registration::Snapshot;
use std::process::Command;

const FIRST: Binding = Binding {
    slot: Slot::One,
    generation: 7,
};
const SECOND: Binding = Binding {
    slot: Slot::Two,
    generation: 7,
};
const NEXT: Binding = Binding {
    slot: Slot::One,
    generation: 8,
};

fn snapshot(cs: u8, ps: u8, cs_act: u8, ps_act: u8) -> Snapshot {
    let line = format!("version=2 run_ns=100 channel=195 boundary=2 card_event=2 cs_event=3 ps_event=4 epoch=2 events=4 status=READY cs={cs} ps={ps} cs_act={cs_act} ps_act={ps_act}\n");
    Snapshot::parse(line.as_bytes()).unwrap()
}

#[test]
fn mm_display_matches_reference_given_equally_confirmed_modes() {
    let oracle = Command::new("python3")
        .args(["-IB", "tests/access_oracle.py"])
        .output()
        .unwrap();
    assert!(
        oracle.status.success(),
        "{}",
        String::from_utf8_lossy(&oracle.stderr)
    );
    let mut modes = Modes::new(FIRST).unwrap();
    let observer = Modes::new(SECOND).unwrap();
    let mut initial = None;
    let mut previous = None;
    let mut second = None;
    let mut counts = [0; 4];
    let mut aggregate_nsa = 0;
    for (index, row) in std::str::from_utf8(&oracle.stdout)
        .unwrap()
        .lines()
        .enumerate()
    {
        let (kind, rest) = row.split_once(' ').unwrap();
        let data = rest
            .split_whitespace()
            .map(|n| n.parse::<i32>().unwrap())
            .collect::<Vec<_>>();
        let mut fields = data.as_slice();
        let aggregate;
        let (access, state, selected, prior) = match kind {
            "D" => {
                counts[0] += 1;
                assert_eq!(
                    modes.supported(),
                    data[1..].iter().map(|&m| (m as u32, 0)).collect::<Vec<_>>()
                );
                assert_eq!(data[0], 30); // Python's initial assumption is deliberate divergence.
                assert_eq!(modes.current(), (0, 0));
                assert_eq!(modes.unavailable(), Some(Unavailable::NoReadback));
                // For equal-input comparisons only, supply a synthetic independent
                // report of all modes. n084 provides no such default observation.
                modes
                    .observe(FIRST, 1, Reading::Confirmed((30, 0)))
                    .unwrap();
                initial = Some(
                    primary(FIRST, false, 0, 0)
                        .unwrap()
                        .properties(&modes)
                        .unwrap(),
                );
                previous = initial;
                let sample = snapshot(1, 1, 1, 1);
                second = Some(
                    secondary(SECOND, sample.key(), sample, true)
                        .unwrap()
                        .properties(&observer)
                        .unwrap(),
                );
                continue;
            }
            "P" => {
                counts[1] += 1;
                let registered = fields[0] != 0;
                let a = primary(FIRST, registered, fields[1] as u8, fields[2] as u8).unwrap();
                // The old display adds NR to an aggregate mask even on a
                // circuit-only report. Verify every legacy field, then
                // require unmodified LTE with no new signal in these rows.
                if registered && fields[1..3] == [33, 1] {
                    let nsa = (LTE | NR) as i32;
                    assert_eq!(fields[4..], [nsa, nsa, 30, i32::from(fields[3] == 0), 0]);
                    aggregate_nsa += 1;
                    aggregate = [LTE as i32, LTE as i32, 30, 0, 0];
                    fields = &aggregate;
                } else {
                    fields = &fields[4..];
                }
                (a, if registered { 8 } else { 7 }, &modes, &mut previous)
            }
            "M" => {
                counts[2] += 1;
                modes
                    .observe(
                        FIRST,
                        index as u64 + 1,
                        Reading::Confirmed((fields[0] as u32, 0)),
                    )
                    .unwrap();
                let a = primary_with_ps(FIRST, true, true, 33, fields[1] as u8).unwrap();
                fields = &fields[2..];
                (a, 8, &modes, &mut previous)
            }
            "S" => {
                counts[3] += 1;
                let sample = snapshot(
                    fields[0] as u8,
                    fields[1] as u8,
                    fields[2] as u8,
                    fields[3] as u8,
                );
                let registered = matches!(fields[0], 2 | 6) || matches!(fields[1], 2 | 6);
                let a = secondary(SECOND, sample.key(), sample, true).unwrap();
                fields = &fields[4..];
                (a, if registered { 8 } else { 0 }, &observer, &mut second)
            }
            _ => panic!("unexpected row {row}"),
        };
        let props = access.properties(selected).unwrap();
        let changes = props.changes(prior.replace(props).unwrap()).unwrap();
        assert_eq!(
            fields,
            [
                props.access_technologies as i32,
                access.simple_status(state).map_or(-1, |v| v as i32),
                props.current_modes.0 as i32,
                i32::from(changes.access_technologies.is_some()),
                i32::from(changes.current_modes.is_some())
            ],
            "{row}"
        );
    }
    assert!(initial.is_some());
    assert_eq!(counts, [1, 4096, 24, 576]);
    assert_eq!(aggregate_nsa, 6);
    println!("MM display AST differential PASS 4697 rows {counts:?}, unknown initial mode and {aggregate_nsa} aggregate NSA differences checked separately");
}

#[test]
fn nsa_attaches_and_detaches_without_reregistration_or_a_mode_change() {
    let modes = Modes::new(FIRST).unwrap();
    let observer = Modes::new(SECOND).unwrap();
    let sample = snapshot(2, 2, 33, 33);
    let stable = secondary(SECOND, sample.key(), sample, true).unwrap();
    assert_eq!((stable.technologies(), stable.scg()), (LTE, None));
    let second = stable.properties(&observer).unwrap();
    let mut previous = primary(FIRST, true, 33, 0)
        .unwrap()
        .properties(&modes)
        .unwrap();
    for (scg, expected) in [
        (0, None),
        (1, Some(LTE | NR)),
        (1, None),
        (0, Some(LTE)),
        (0, None),
    ] {
        let rat = primary_with_ps(FIRST, true, true, 33, scg).unwrap();
        let current = rat.properties(&modes).unwrap();
        assert_eq!(rat.scg(), Some(scg == 1));
        assert_eq!(
            current.changes(previous).unwrap(),
            Changes {
                access_technologies: expected,
                current_modes: None
            }
        );
        assert_eq!(current.current_modes, (0, 0));
        assert_eq!(
            stable
                .properties(&observer)
                .unwrap()
                .changes(second)
                .unwrap(),
            Changes::default()
        );
        previous = current;
    }
}

#[test]
fn preference_and_support_never_confirm_selection_or_nsa() {
    let mut modes = Modes::new(FIRST).unwrap();
    let access = primary(FIRST, true, 33, 0).unwrap();
    let before = access.properties(&modes).unwrap();
    assert_eq!(modes.supported(), [(2, 0), (6, 0), (14, 0), (30, 0)]);
    for pair in modes.supported() {
        modes.set_preference(FIRST, Some(pair)).unwrap();
        assert_eq!(modes.preference(), Some(pair));
        assert_eq!(modes.allowed_mask(FIRST), 0);
        assert_eq!(access.properties(&modes).unwrap(), before);
        assert_eq!(modes.unavailable(), Some(Unavailable::NoReadback));
    }
    assert_eq!(
        modes.set_preference(FIRST, Some((8, 0))),
        Err(Error::Unsupported)
    );
    assert_eq!(
        modes.set_preference(FIRST, Some((30, 16))),
        Err(Error::Unsupported)
    );
    assert_eq!(modes.preference(), Some((30, 0)));
    modes
        .observe(FIRST, 1, Reading::Confirmed((14, 0)))
        .unwrap();
    let selected = access.properties(&modes).unwrap();
    assert_eq!(
        selected.changes(before).unwrap(),
        Changes {
            access_technologies: None,
            current_modes: Some((14, 0))
        }
    );
    assert_eq!(modes.current(), (14, 0));
    assert_eq!(modes.preference(), Some((30, 0)));
    assert_eq!(modes.allowed_mask(FIRST) & 8, 8);
    assert_eq!(modes.allowed_mask(SECOND), 0);
    assert_eq!(modes.allowed_mask(NEXT), 0);
    assert_eq!(modes.unavailable(), None);
    assert_eq!(
        modes.observe(FIRST, 2, Reading::Confirmed((14, 0))),
        Ok(None)
    );
}

#[test]
fn bad_or_expired_evidence_withdraws_the_mode_without_erasing_the_preference() {
    for (reading, reason) in [
        (Reading::Confirmed((30, 1)), Unavailable::InvalidReport),
        (Reading::Confirmed((0, 0)), Unavailable::InvalidReport),
        (Reading::Confirmed((16, 0)), Unavailable::InvalidReport),
        (
            Reading::Confirmed((u32::MAX, 0)),
            Unavailable::InvalidReport,
        ),
        (
            Reading::Unavailable(Unavailable::Expired),
            Unavailable::Expired,
        ),
        (
            Reading::Unavailable(Unavailable::Indeterminate),
            Unavailable::Indeterminate,
        ),
    ] {
        let mut modes = Modes::new(FIRST).unwrap();
        modes.set_preference(FIRST, Some((6, 0))).unwrap();
        modes
            .observe(FIRST, 1, Reading::Confirmed((30, 0)))
            .unwrap();
        assert_eq!(modes.observe(FIRST, 2, reading), Ok(Some((0, 0))));
        assert_eq!(modes.current(), (0, 0));
        assert_eq!(modes.unavailable(), Some(reason));
        assert_eq!(modes.allowed_mask(FIRST), 0);
        assert_eq!(modes.preference(), Some((6, 0)));
        assert_eq!(
            modes.observe(FIRST, 1, Reading::Confirmed((30, 0))),
            Err(Error::Stale)
        );
        assert_eq!(
            modes.observe(FIRST, 2, Reading::Confirmed((30, 0))),
            Err(Error::Stale)
        );
        assert_eq!(
            modes.observe(NEXT, 3, Reading::Confirmed((30, 0))),
            Err(Error::Stale)
        );
        assert_eq!(
            modes.observe(SECOND, 3, Reading::Confirmed((30, 0))),
            Err(Error::Stale)
        );
        assert_eq!(modes.allowed_mask(FIRST), 0);
    }
}

#[test]
fn secondary_no_selection_or_inherited_scg_with_independent_domain_changes() {
    let mut modes = Modes::new(SECOND).unwrap();
    assert!(modes.supported().is_empty());
    assert_eq!(modes.unavailable(), Some(Unavailable::ObserverOnly));
    assert_eq!(
        modes.observe(SECOND, 1, Reading::Confirmed((30, 0))),
        Err(Error::Unsupported)
    );
    assert_eq!(
        modes.set_preference(SECOND, Some((30, 0))),
        Err(Error::Unsupported)
    );
    let primary_before = primary_with_ps(FIRST, true, true, 33, 1).unwrap();
    for (cs, ps, a, b, expected) in [
        (2, 2, 3, 33, 16 | LTE),
        (1, 6, 33, 33, LTE),
        (2, 1, 3, 33, 16),
        (1, 1, 33, 33, 0),
    ] {
        let sample = snapshot(cs, ps, a, b);
        let rat = secondary(SECOND, sample.key(), sample, true).unwrap();
        assert_eq!(rat.scg(), None);
        assert_eq!(rat.technologies(), expected);
        assert_eq!(rat.technologies() & NR, 0);
        assert_eq!(rat.properties(&modes).unwrap().current_modes, (0, 0));
        assert_eq!(primary_before.technologies(), LTE | NR);
        assert_eq!(
            secondary(SECOND, sample.key(), sample, false)
                .unwrap()
                .technologies(),
            0
        );
    }
}

#[test]
fn stale_or_misaddressed_values_cannot_cross_object_boundaries() {
    let sample = snapshot(2, 2, 33, 33);
    let mut wrong_card = sample.key();
    wrong_card.card_event += 1;
    assert_eq!(
        secondary(SECOND, wrong_card, sample, true),
        Err(Error::Stale)
    );
    assert_eq!(
        secondary(FIRST, sample.key(), sample, true),
        Err(Error::InvalidArgs)
    );
    assert_eq!(primary(SECOND, true, 33, 1), Err(Error::InvalidArgs));
    assert_eq!(primary(FIRST, true, 33, 2), Err(Error::Protocol));
    assert!(Modes::new(Binding {
        slot: Slot::One,
        generation: 0
    })
    .is_err());
    let first = primary(FIRST, true, 33, 1).unwrap();
    let current = first.properties(&Modes::new(FIRST).unwrap()).unwrap();
    assert_eq!(
        first.properties(&Modes::new(SECOND).unwrap()),
        Err(Error::Stale)
    );
    assert_eq!(
        first.properties(&Modes::new(NEXT).unwrap()),
        Err(Error::Stale)
    );
    let replacement = primary(NEXT, true, 33, 0)
        .unwrap()
        .properties(&Modes::new(NEXT).unwrap())
        .unwrap();
    assert_eq!(replacement.changes(current), Err(Error::Stale));
}

#[test]
fn scg_never_implies_a_registration_or_standalone_nr() {
    for act in 0..=u8::MAX {
        let missing = primary(FIRST, false, act, 1).unwrap();
        assert_eq!((missing.technologies(), missing.scg()), (0, None));
        let active = primary(FIRST, true, act, 1).unwrap();
        assert_eq!((active.technologies() & NR, active.scg()), (0, None));
        assert_eq!(primary_with_ps(FIRST, true, false, act, 1).unwrap(), active);
        assert_eq!(
            primary_with_ps(FIRST, false, true, act, 1).unwrap(),
            missing
        );
        let active = primary_with_ps(FIRST, true, true, act, 1).unwrap();
        let single = primary_with_ps(FIRST, true, true, act, 0).unwrap();
        assert_eq!(active.technologies() & NR != 0, matches!(act, 33 | 36));
        assert_eq!(single.technologies() == NR, act == 36);
        if act == 36 {
            assert_eq!(active.technologies(), NR);
            assert_eq!(active.scg(), None);
            assert_eq!(active, single);
        }
        assert_eq!(active.simple_status(7), None);
        assert_eq!(active.simple_status(11), Some(active.technologies()));
    }
}

#[test]
fn packet_loss_removes_nsa_even_when_the_aggregate_and_scg_do_not_change() {
    let modes = Modes::new(FIRST).unwrap();
    let before = primary_with_ps(FIRST, true, true, 33, 1).unwrap();
    let after = primary_with_ps(FIRST, true, false, 33, 1).unwrap();
    assert_eq!(after, primary(FIRST, true, 33, 1).unwrap());
    assert_eq!(
        (before.technologies(), before.scg()),
        (LTE | NR, Some(true))
    );
    assert_eq!((after.simple_status(11), after.scg()), (Some(LTE), None));
    assert_eq!(
        after
            .properties(&modes)
            .unwrap()
            .changes(before.properties(&modes).unwrap())
            .unwrap(),
        Changes {
            access_technologies: Some(LTE),
            current_modes: None
        }
    );
}
