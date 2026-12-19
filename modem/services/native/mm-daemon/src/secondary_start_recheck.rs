use super::*;
use a22x_profile_primary::secondary::Poll;
use a22x_profile_service::{Effect, Gate, Registration, Work as ProfileWork};

const NOW: u64 = 23_000_000_000;
const DUE: u64 = NOW + 150_000_000;

fn at(t: u64) -> Clocks {
    Clocks {
        boottime_ns: t,
        monotonic_ns: t,
    }
}

fn reports(mut old: Snapshot) -> (Snapshot, Snapshot) {
    let current = Observation::parse(b"version=2 run_ns=8000000 channel=195 boundary=1 card_event=2 cs_event=0 ps_event=3 epoch=1 events=3 status=READY cs=-1 ps=2 cs_act=-1 ps_act=33\n").unwrap();
    old.evidence.crosscheck = Some(current);
    let mut new = Snapshot { current, ..old };
    new.evidence.registration_count = Some(1);
    (old, new)
}

// One card throughout. Only CS, then PS advance between publications.
fn roaming_steps() -> (Primary, Service, Contact, [Snapshot; 3]) {
    let (_, _, mut contact, base) = contact_tests::ready();
    let snapshots = [(9, 0, 0), (15, 15, 0), (17, 15, 17)].map(|(events, cs, ps)| {
        let code = |n| if n == 0 { -1 } else { 6 };
        let act = |n| if n == 0 { -1 } else { 3 };
        let current = Observation::parse(format!(
            "version=2 run_ns=8000000 channel=195 boundary=9 card_event=9 cs_event={cs} ps_event={ps} epoch=5 events={events} status=READY cs={} ps={} cs_act={} ps_act={}\n",
            code(cs), code(ps), act(cs), act(ps)
        ).as_bytes()).unwrap();
        let mut sample = Snapshot { current, ..base };
        sample.evidence.crosscheck = Some(current);
        sample.evidence.registration_count = Some(if cs == 0 { 0 } else { 6 });
        sample
    });
    contact.current = snapshots[0].current;
    let mut primary = Primary::default();
    let (_, mut service) = Startup::configured().unwrap();
    let _ = service.bind(contact.owner).unwrap();
    for t in [20_000_000_000, 22_000_000_000] {
        let out = primary
            .advance_secondary(&mut service, contact.owner, at(t), Some(snapshots[0]))
            .unwrap();
        assert!(out.profile.ticket.is_none());
    }
    (primary, service, contact, snapshots)
}

#[test]
fn ps_arriving_during_the_cs_recheck_can_retire_the_same_card_before_home() {
    for overtaken in [false, true] {
        let (mut primary, mut service, contact, [mut ready, cs, pair]) = roaming_steps();
        let owner = contact.owner;
        let line = primary.secondary_line(&service).unwrap();
        assert!(pair.current.sample().follows(cs.current.sample()));
        assert!(line.selection == pair.current.key());
        ready.evidence.crosscheck = Some(if overtaken { cs.current } else { pair.current });
        let check = Recheck::schedule(at(NOW), ready, line).unwrap();
        service.interrupt_registration(owner).unwrap();
        let observed = check.confirm(at(DUE), pair);
        let out = primary
            .advance_secondary(&mut service, owner, at(DUE), observed)
            .unwrap();
        assert!(out.profile.ticket.is_none() && service.pending().is_none());
        assert!(!service.reading_home() && !service.uncertain());
        if overtaken {
            assert!(out.plan.detach && service.binding().is_none());
            assert!(matches!(service.bind(owner), Err(Error::Stale)));
            continue;
        }
        assert_eq!(out.plan.poll, Poll::Passive);
        assert_eq!(service.registration(), Registration::Packet);
        let next = primary
            .advance_secondary(
                &mut service,
                owner,
                at(DUE + super::super::SAMPLE),
                Some(pair),
            )
            .unwrap();
        assert!(next
            .profile
            .ticket
            .is_some_and(|t| t.effect() == Effect::Inspect));
    }
}

#[test]
fn a_closed_settings_contact_tracks_a_confirmed_ps_overtake_without_reopening() {
    for (completion, overtaken) in [
        (Settings::Failed, false),
        (Settings::Failed, true),
        (Settings::Complete, true),
    ] {
        let (mut primary, mut service, contact, [_, mut cs, mut pair]) = roaming_steps();
        for phase in [Settings::Started, completion] {
            contact.report(&mut primary, &service, phase).unwrap();
        }
        let owner = contact.owner;
        let out = primary
            .advance_secondary(&mut service, owner, at(NOW), Some(cs))
            .unwrap();
        assert!(out.profile.ticket.is_none() && service.pending().is_none());
        let line = primary.secondary_line(&service).unwrap();
        assert!(line.contact && line.last == Some(cs.current));
        assert_eq!(line.closed, completion == Settings::Failed);
        let mut next_turn = DUE;
        if overtaken {
            cs.evidence.crosscheck = Some(pair.current);
            let check = Recheck::schedule(at(DUE), cs, line).unwrap();
            service.interrupt_registration(owner).unwrap();
            next_turn = check.deadline_ns();
            let fresh = check.confirm(at(next_turn), pair).unwrap();
            assert!(!fresh.evidence.idle && !fresh.evidence.query_idle);
            let observed = primary
                .advance_secondary(&mut service, owner, at(next_turn), Some(fresh))
                .unwrap();
            assert!(!observed.plan.detach && !observed.after.detach);
            assert!(!observed.after.assess_dormant && observed.profile.ticket.is_none());
            assert!(service.binding() == Some(owner) && service.pending().is_none());
            assert_eq!(service.registration(), Registration::Packet);
            let selected = primary.secondary_line(&service).unwrap();
            assert!(selected.last == Some(pair.current) && selected.contact);
            assert_eq!(selected.closed, line.closed);
            assert!(selected.dormant.is_none());
            if selected.closed {
                assert_eq!(observed.plan.poll, Poll::Passive);
            }
            assert!(primary
                .secondary_settings(&service, owner, pair.current, Settings::Started)
                .is_err());
            next_turn += super::super::SAMPLE;
        }
        pair.evidence.primary_query_done = false;
        let held = primary
            .advance_secondary(&mut service, owner, at(next_turn), Some(pair))
            .unwrap();
        assert!(held.profile.ticket.is_none() && service.binding() == Some(owner));
        assert_eq!(service.gate(), Gate::PrimaryQuery);
        pair.evidence.primary_query_done = true;
        let next = primary
            .advance_secondary(
                &mut service,
                owner,
                at(next_turn + super::super::SAMPLE),
                Some(pair),
            )
            .unwrap();
        assert!(next
            .profile
            .ticket
            .is_some_and(|t| t.effect() == Effect::Inspect));
        // Inspect already owns the HOME reader, even before a claim.
        assert!(service.reading_home() && !service.uncertain());
        assert!(next.profile.ticket == service.pending());
    }
}

#[test]
fn same_card_overtake_preserves_only_passive_observation() {
    let (mut primary, mut service, contact, s) = contact_tests::ready();
    let line = primary.secondary_line(&service).unwrap();
    let (old, new) = reports(s);
    assert_eq!(service.work(), ProfileWork::Idle);
    let change = Recheck::schedule(at(NOW), old, line).unwrap();
    assert_eq!(change.deadline_ns(), DUE);
    service.interrupt_registration(contact.owner).unwrap();
    assert_eq!(service.registration(), Registration::Wait);

    let confirmed = change.confirm(at(DUE), new).unwrap();
    assert!(!confirmed.evidence.idle && !confirmed.evidence.query_idle);
    let result = primary
        .advance_secondary(&mut service, contact.owner, at(DUE), Some(confirmed))
        .unwrap();
    assert_eq!(result.plan.poll, Poll::Passive);
    assert!(!result.plan.detach && !result.after.detach);
    assert!(result.after.track.unwrap().current == new.current);
    assert!(service.binding() == Some(contact.owner));
    assert_eq!(service.registration(), Registration::Packet);
    assert!(service.pending().is_none() && result.profile.ticket.is_none());
    assert!(service.home().is_none() && !service.reading_home());
    let line = primary.secondary_line(&service).unwrap();
    assert!(line.last == Some(new.current));
    assert!(!line.contact && line.dormant.is_none());
}

#[test]
fn wrong_or_missing_reread_detaches_without_rebinding() {
    for closed in [false, true] {
        require_exact_reread(closed);
    }
}

fn require_exact_reread(closed: bool) {
    let (mut primary, mut service, contact, s) = contact_tests::ready();
    if closed {
        for phase in [Settings::Started, Settings::Failed] {
            contact.report(&mut primary, &service, phase).unwrap();
        }
    }
    let line = primary.secondary_line(&service).unwrap();
    let (old, new) = reports(s);
    let other = Observation::parse(b"version=2 run_ns=8000000 channel=195 boundary=3 card_event=3 cs_event=0 ps_event=4 epoch=2 events=4 status=READY cs=-1 ps=6 cs_act=-1 ps_act=3\n").unwrap();
    let mut replaced = old;
    replaced.evidence.crosscheck = Some(other);
    assert!(Recheck::schedule(at(NOW), replaced, line).is_none());
    if closed {
        let mut deferred = old;
        deferred.evidence.crosscheck = None;
        assert!(Recheck::schedule(at(NOW), deferred, line).is_none());
    }
    assert!(Recheck::schedule(at(NOW), s, line).is_none());
    let idle = Initial {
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
    .dormant(s.current, at(NOW))
    .unwrap();
    for stale in [
        Line {
            closed: true,
            contact: false,
            ..line
        },
        Line {
            dormant: Some(idle),
            ..line
        },
        Line {
            selection: other.key(),
            ..line
        },
        Line {
            spent: true,
            ..line
        },
        Line {
            last: Some(new.current),
            ..line
        },
    ] {
        assert!(Recheck::schedule(at(NOW), old, stale).is_none());
    }
    let fresh = || Recheck::schedule(at(NOW), old, line).unwrap();
    assert!(fresh().confirm(at(DUE - 1), new).is_none());
    assert!(fresh()
        .confirm(
            Clocks {
                boottime_ns: DUE + 1_000_000_000,
                ..at(DUE)
            },
            new
        )
        .is_none());
    for corrupt in [
        |s: &mut Snapshot| s.evidence.observed_generation = Some(9),
        |s: &mut Snapshot| s.evidence.line_generation = None,
        |s: &mut Snapshot| s.evidence.same_bus_owned = false,
        |s: &mut Snapshot| s.evidence.current_line = false,
        |s: &mut Snapshot| s.evidence.crosscheck = None,
        |s: &mut Snapshot| s.evidence.registration_count = None,
        |s: &mut Snapshot| s.evidence.lost = Some(1),
        |s: &mut Snapshot| s.evidence.port_ready = false,
        |s: &mut Snapshot| s.evidence.no_flight = false,
        |s: &mut Snapshot| s.evidence.query_idle = false,
        |s: &mut Snapshot| s.evidence.awake = false,
        |s: &mut Snapshot| s.evidence.idle = false,
        |s: &mut Snapshot| s.evidence.mms_idle = false,
        |s: &mut Snapshot| s.evidence.objects = false,
    ] {
        let mut bad = new;
        corrupt(&mut bad);
        assert!(fresh().confirm(at(DUE), bad).is_none());
        let mut bad = old;
        corrupt(&mut bad);
        assert!(DomainChange::begin(at(NOW), bad, line, super::super::SAMPLE).is_none());
    }
    let missing = fresh().confirm(at(DUE), s);
    assert!(missing.is_none());
    let end = primary
        .advance_secondary(&mut service, contact.owner, at(DUE), missing)
        .unwrap();
    assert!(end.plan.detach && end.profile.ticket.is_none());
    assert!(service.binding().is_none() && service.pending().is_none());
    assert!(matches!(service.bind(contact.owner), Err(Error::Stale)));
}

#[test]
fn deferred_read_has_one_short_wake_and_never_issues_a_request() {
    let (mut primary, mut service, contact, s) = contact_tests::ready();
    let line = primary.secondary_line(&service).unwrap();
    let mut deferred = s;
    deferred.evidence.crosscheck = None;
    let first = || Recheck::schedule(at(NOW), deferred, line).unwrap();
    let due = NOW + 24_000_000;
    assert_eq!(first().deadline_ns(), due);
    assert!(first().confirm(at(due - 1), s).is_none());
    assert!(first().confirm(at(due), deferred).is_none());
    assert!(first().confirm(at(due), reports(s).1).is_none());
    assert!(DomainChange::deferred(at(NOW), s, line).is_none());
    let fresh = first().confirm(at(due), s).unwrap();
    let out = primary
        .advance_secondary(&mut service, contact.owner, at(due), Some(fresh))
        .unwrap();
    assert_eq!(out.plan.poll, Poll::Passive);
    assert!(out.profile.ticket.is_none() && service.pending().is_none());
    assert!(service.binding() == Some(contact.owner));
}

#[test]
fn configured_owner_starts_empty_and_an_unsettled_cancellation_is_fatal() {
    let (startup, service) = Startup::configured().unwrap();
    assert!(!startup.busy() && startup.deadline().is_none());
    assert!(startup.facility.is_none() && startup.spent.is_none());
    assert!(service.binding().is_none() && service.pending().is_none());
    assert_eq!(service.work(), ProfileWork::Idle);
    let result = emit::<()>(Err(Error::Stale), |cmd| {
        assert!(cmd.is_none());
        Err(Error::Protocol)
    });
    assert!(matches!(result, Err(Error::Aborted)));
}

#[test]
fn newer_driver_report_retires_display_before_mm_catches_up_but_keeps_facility() {
    let (_, _, c, _) = contact_tests::ready();
    let witness = |t| Witness::new(c.owner, c.epoch, c.current, at(t), true);
    let mut t = NOW;
    let mut start = Start::new(witness(t), 11).unwrap();
    for (reg, act, en) in [(2, 33, -1), (1, 255, -1), (-1, -1, 0)] {
        let q = start.take(witness(t)).unwrap().query;
        start.sent(witness(t), q, true).unwrap();
        t += 60_000_001;
        let reply = format!(
            "version=1 channel=195 run_ns=8000000 epoch=1 card_event=2 issued={} op={} phase=2 observed={} enabled={en} reg={reg} act={act} fenced=0\n",
            q.issued_ns, q.op().unwrap(), q.issued_ns+1
        );
        let _ = start.receive(witness(t), q, reply.as_bytes()).unwrap();
    }
    let mut startup = Startup {
        facility: start.into_facility(),
        ..Default::default()
    };
    let display = |s: &Startup| {
        s.facility
            .as_ref()
            .unwrap()
            .display(c.owner, c.epoch, c.current, at(t))
    };
    assert_eq!(display(&startup).unwrap().access_technologies, 1 << 14);
    startup.domain_changed(c.current);
    assert!(display(&startup).is_none());
    assert_eq!(startup.facility(c.owner, c.epoch, c.current), Some(0));
    assert_eq!(startup.spent, Some((8_000_000, 1)));
    assert!(!startup.busy());
}
