// SPDX-License-Identifier: MIT
//! Reuse only the saved D18 column and the independent synthetic case table.
//! The sink label below means a grant reached the simulated owner.
#[allow(dead_code)]
#[path = "second_owner/cases.rs"]
mod cases;
use a22x_profile_primary::{
    secondary::{
        normal::{Check, Grant, Normal},
        Dormant, Initial, Line, Observation, Snapshot,
    },
    Binding, Clocks, Slot,
};
use a22x_profile_service::Evidence;
use cases::{Case, Gate, AGE, NOW, RUN, SECOND};

fn clocks(at: u64) -> Clocks {
    Clocks {
        boottime_ns: at,
        monotonic_ns: at,
    }
}
fn sample(run: u64, epoch: u64, cs: bool) -> Observation {
    let (cs_event, code, act) = if cs { (epoch + 1, 2, 3) } else { (0, -1, -1) };
    let events = epoch.max(cs_event);
    Observation::parse(format!("version=2 run_ns={run} channel=195 boundary={epoch} card_event={epoch} cs_event={cs_event} ps_event=0 epoch={epoch} events={events} status=READY cs={code} ps=-1 cs_act={act} ps_act=-1\n").as_bytes()).unwrap()
}
fn initial() -> Initial {
    Initial {
        op: 1,
        enabled: Some(0),
        unfenced: true,
        domains_current: true,
        cs: Some((1, 255)),
        ps: Some((1, 255)),
        mode: Some(0),
        open: true,
        query_idle: true,
    }
}
fn item(o: Observation, at: u64) -> Dormant {
    initial().dormant(o, clocks(at)).unwrap()
}
fn ready(run: u64, g: Gate) -> (Line, Check) {
    use Gate::*;
    let initial = sample(run, 1, false);
    let current = sample(run, if g == LocalUnlock { 2 } else { 1 }, g == CsArrived);
    let last = match g {
        Moved => sample(run - 1, 1, false),
        CsArrived => initial,
        _ => current,
    };
    let mut line = Line {
        selection: initial.key(),
        last: Some(current),
        contact: g != NoContact,
        spent: g == LocalUnlock,
        closed: g == Closed,
        dormant: (g != NoItem).then(|| item(last, g.at())),
    };
    let evidence = Evidence {
        current_line: g != OtherOwner,
        no_flight: true,
        same_bus_owned: true,
        awake: g != Asleep,
        query_idle: g != ActiveQuery,
        objects: true,
        idle: g != Busy,
        mms_idle: true,
        wake_offset_ns: Some(0),
        port_ready: g != NoPort,
        observed_generation: Some(if g == OldGeneration { 2 } else { 1 }),
        line_generation: (g != MissingLineGeneration).then_some(1),
        registration_count: (g != MissingCount).then_some(u32::from(g == Registered)),
        crosscheck: match g {
            MissingCrosscheck => None,
            MovedCrosscheck => Some(sample(run, 1, true)),
            _ => Some(current),
        },
        ..Default::default()
    };
    if g == StaleLast {
        line.last = Some(sample(run, 1, true))
    }
    let mut now = clocks(NOW);
    if let Drift(d) = g {
        now.boottime_ns += d
    }
    let check = Check {
        snapshot: Snapshot { current, evidence },
        now,
        binding: Binding {
            slot: Slot::Two,
            generation: 3,
        },
        owner_epoch: 9,
        ready_key: Some(if g == WrongWitness {
            sample(run, 2, false).key()
        } else {
            current.key()
        }),
        unattempted: g != Attempted,
        interrupted: matches!(g, LocalUnlock | Interrupted),
        flight_run_clear: g != FlightRun,
    };
    (line, check)
}
fn consume(grant: Grant, fresh: Check, success: bool) -> bool {
    assert_eq!(grant.binding, fresh.binding);
    assert_eq!(grant.owner_epoch, fresh.owner_epoch);
    assert_eq!(grant.key, fresh.snapshot.current.key());
    assert_eq!(
        grant.generation,
        fresh.snapshot.evidence.line_generation.unwrap()
    );
    assert_eq!(grant.observed_at_ns, fresh.now.boottime_ns);
    success
}

#[test]
fn saved_d18_enable() {
    let expected = include_str!("second_owner/expected.tsv");
    let mut rows = expected.lines().filter(|row| row.starts_with("Enable."));
    let mut counts = (0, 0, 0, 0);
    for case in cases::cases() {
        let Case::Enable(g) = case else { continue };
        let (mut line, check) = ready(RUN, g);
        let mut policy = Normal::default();
        let mut actions = vec![];
        if let Some(claim) = policy.enable(&mut line, check) {
            counts.1 += 1;
            assert_eq!(claim.run_ns(), RUN);
            actions.push("claim");
            let mut fresh = check;
            match g {
                Gate::ChangedDuringEmit => fresh.snapshot.evidence.port_ready = false,
                Gate::LostDuringEmit => fresh.snapshot.evidence.observed_generation = Some(2),
                _ => (),
            }
            let queued = if let Some(grant) = claim.confirm(g != Gate::ClaimFailed, line, fresh) {
                counts.2 += 1;
                actions.push("sink");
                consume(grant, fresh, g != Gate::EmitFailed)
            } else {
                false
            };
            counts.3 += usize::from(queued);
            actions.push(if queued {
                "normal-queued"
            } else {
                "normal-held"
            });
        }
        let actual = format!(
            "{};dormant={}",
            actions.join("/"),
            u8::from(line.dormant.is_some())
        );
        assert!(policy.enable(&mut line, check).is_none());
        let mut fields = rows.next().unwrap().split('\t');
        assert_eq!(fields.next(), Some(case.name().as_str()));
        let reference = fields.next().unwrap();
        assert_eq!(actual, reference, "{g:?}");
        println!("\nPAIR\t{}\t{reference}\t{actual}", case.name());
        counts.0 += 1;
    }
    assert!(rows.next().is_none());
    assert_eq!(counts, (32, 8, 5, 4));
}

#[test]
fn missing_or_weaker_evidence_denies_at_both_gates() {
    let faults: &[_] = &[
        (|l: &mut Line, _: &mut Check| l.closed = true) as fn(&mut Line, &mut Check),
        |l, _| l.contact = false,
        |l, _| l.last = None,
        |l, _| l.selection.card_event += 1,
        |l, _| l.selection.epoch += 1,
        |l, _| l.selection.run_ns += 1,
        |_, c| c.owner_epoch = 0,
        |_, c| c.binding.slot = Slot::One,
        |_, c| c.binding.generation = 0,
        |_, c| c.flight_run_clear = false,
        |_, c| c.unattempted = false,
        |_, c| c.interrupted = true,
        |_, c| c.ready_key = None,
        |_, c| c.snapshot.evidence.current_line = false,
        |_, c| c.snapshot.evidence.same_bus_owned = false,
        |_, c| c.snapshot.evidence.objects = false,
        |_, c| c.snapshot.evidence.idle = false,
        |_, c| c.snapshot.evidence.mms_idle = false,
        |_, c| c.snapshot.evidence.query_idle = false,
        |_, c| c.snapshot.evidence.port_ready = false,
        |_, c| c.snapshot.evidence.awake = false,
        |_, c| c.snapshot.evidence.no_flight = false,
        |_, c| c.snapshot.evidence.observed_generation = None,
        |_, c| c.snapshot.evidence.line_generation = None,
        |_, c| {
            c.snapshot.evidence.observed_generation = Some(0);
            c.snapshot.evidence.line_generation = Some(0)
        },
        |_, c| c.snapshot.evidence.observed_generation = Some(2),
        |_, c| c.snapshot.evidence.registration_count = None,
        |_, c| c.snapshot.evidence.registration_count = Some(1),
        |_, c| c.snapshot.evidence.crosscheck = None,
        |_, c| c.snapshot.evidence.crosscheck = Some(sample(RUN, 1, true)),
        |_, c| c.snapshot.evidence.wake_offset_ns = None,
        |_, c| c.now.boottime_ns += 100_000_000,
        |_, c| c.now.monotonic_ns += 100_000_000,
        |_, c| c.now = clocks(NOW - SECOND + AGE),
        |_, c| c.now = clocks(NOW - SECOND - 1),
        |l, c| {
            let moved = sample(RUN, 2, false);
            l.selection = moved.key();
            l.last = Some(moved);
            c.snapshot.current = moved;
            c.ready_key = Some(moved.key());
            c.snapshot.evidence.crosscheck = Some(moved);
        },
    ];
    for (n, fault) in faults.iter().enumerate() {
        let (mut original, check) = ready(RUN, Gate::Ready);
        let (mut line, mut altered) = (original, check);
        fault(&mut line, &mut altered);
        let mut p = Normal::default();
        assert!(p.enable(&mut line, altered).is_none(), "first {n}");
        assert!(line.dormant.is_none());
        assert!(p.enable(&mut original, check).is_none(), "copy {n}");
        let mut p = Normal::default();
        let (mut line, mut new) = ready(RUN, Gate::Ready);
        let claim = p.enable(&mut line, check).unwrap();
        fault(&mut line, &mut new);
        assert!(claim.confirm(true, line, new).is_none(), "second {n}");
        assert!(p.enable(&mut ready(RUN, Gate::Ready).0, check).is_none());
    }
}

#[test]
fn a_new_consistent_identity_cannot_inherit_the_first_check() {
    let changes: &[_] = &[
        (|_: &mut Line, c: &mut Check| c.owner_epoch += 1) as fn(&mut Line, &mut Check),
        |_, c| c.binding.generation += 1,
        |_, c| {
            c.snapshot.evidence.line_generation = Some(2);
            c.snapshot.evidence.observed_generation = Some(2)
        },
        |_, c| {
            c.snapshot.evidence.wake_offset_ns = Some(100_000_000);
            c.now.boottime_ns += 100_000_000
        },
        |_, c| c.now.boottime_ns -= 1,
        |_, c| c.now.monotonic_ns -= 1,
        |l, _| l.spent = true,
        |l, _| l.dormant = Some(item(l.last.unwrap(), NOW)),
    ];
    for f in changes {
        let (mut line, mut check) = ready(RUN, Gate::Ready);
        let mut p = Normal::default();
        let claim = p.enable(&mut line, check).unwrap();
        f(&mut line, &mut check);
        assert!(claim.confirm(true, line, check).is_none());
    }
}

#[test]
fn dormant_must_have_two_negative_domain_results() {
    let (mut line, check) = ready(RUN, Gate::NoItem);
    assert!(Normal::default().enable(&mut line, check).is_none());
    let current = check.snapshot.current;
    for evidence in [
        Initial::default(),
        Initial { op: 2, ..initial() },
        Initial {
            cs: None,
            ..initial()
        },
        Initial {
            ps: None,
            ..initial()
        },
        Initial {
            ps: Some((2, 33)),
            ..initial()
        },
        Initial {
            cs: Some((1, 3)),
            ..initial()
        },
        Initial {
            unfenced: false,
            ..initial()
        },
        Initial {
            mode: None,
            ..initial()
        },
        Initial {
            domains_current: false,
            ..initial()
        },
        Initial {
            enabled: None,
            ..initial()
        },
    ] {
        assert!(evidence.dormant(current, check.now).is_none());
    }
    assert!(initial().dormant(sample(RUN, 1, true), check.now).is_none());
    let ps=Observation::parse(b"version=2 run_ns=1000000000 channel=195 boundary=1 card_event=1 cs_event=0 ps_event=2 epoch=1 events=2 status=READY cs=-1 ps=2 cs_act=-1 ps_act=33\n").unwrap();
    assert!(initial().dormant(ps, check.now).is_none());
}

#[test]
fn once_per_run_even_after_ambiguity_or_line_replacement() {
    for acquired in [false, true] {
        let (mut line, check) = ready(RUN, Gate::Ready);
        let mut p = Normal::default();
        let first = p.enable(&mut line, check).unwrap();
        assert_eq!(first.confirm(acquired, line, check).is_some(), acquired);
        for g in [Gate::Ready, Gate::LocalUnlock] {
            let (mut other, mut next) = ready(RUN, g);
            other.dormant = Some(item(other.last.unwrap(), NOW));
            next.owner_epoch += 1;
            assert!(p.enable(&mut other, next).is_none());
            assert!(other.dormant.is_none());
        }
        let (mut next, new) = ready(RUN + 1, Gate::Ready);
        let _lost = p.enable(&mut next, new).unwrap();
        assert!(p.enable(&mut ready(RUN, Gate::Ready).0, check).is_none());
        assert!(p.enable(&mut ready(RUN + 1, Gate::Ready).0, new).is_none());
    }
}

#[test]
fn interrupted_line_only_keeps_its_exact_local_transition() {
    for n in 0..5 {
        let (mut line, mut check) = ready(RUN, Gate::LocalUnlock);
        match n {
            0 => line.spent = false,
            1 => line.selection.run_ns += 1,
            2 => line.selection.epoch += 1,
            3 => line.selection.card_event += 1,
            _ => check.ready_key = Some(line.selection),
        }
        assert!(Normal::default().enable(&mut line, check).is_none());
    }
}
