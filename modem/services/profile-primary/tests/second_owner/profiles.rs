use crate::cases::*;
use a22x_profile_primary::{
    owner::SecondaryState,
    secondary::{AutomaticSecond, Initial, Line, Observation, Poll, Snapshot},
    Binding, Clocks, Slot,
};
use a22x_profile_service::{Evidence, Service};

const B: Binding = Binding {
    slot: Slot::Two,
    generation: 1,
};

fn now(t: u64) -> Clocks {
    Clocks {
        monotonic_ns: t,
        boottime_ns: t,
    }
}

// CS may be present but PS never is. No real identifiers or input files.
fn sample(run: u64, epoch: u64, cs: bool) -> Snapshot {
    let (cs_event, domain, act) = if cs { (epoch + 1, 2, 3) } else { (0, -1, -1) };
    let events = epoch.max(cs_event);
    let raw = format!("version=2 run_ns={run} channel=195 boundary={epoch} card_event={epoch} cs_event={cs_event} ps_event=0 epoch={epoch} events={events} status=READY cs={domain} ps=-1 cs_act={act} ps_act=-1\n");
    let current = Observation::parse(raw.as_bytes()).unwrap();
    Snapshot {
        current,
        evidence: Evidence {
            crosscheck: Some(current),
            current_line: true,
            no_flight: true,
            same_bus_owned: true,
            awake: true,
            objects: true,
            port_ready: true,
            idle: true,
            query_idle: true,
            observed_generation: Some(1),
            line_generation: Some(1),
            registration_count: Some(0),
            lost: Some(0),
            ..Default::default()
        },
    }
}

fn dormant(last: Observation, at: u64) -> a22x_profile_primary::secondary::Dormant {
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
    .dormant(last, now(at))
    .expect("synthetic negative indications")
}

fn started() -> (SecondaryState, Service) {
    let mut state = SecondaryState::default();
    let mut service = Service::new(true);
    let _ = service.bind(B).unwrap();
    let initial = sample(RUN, 1, false);
    for t in [START, START + QUIET - 1, START + QUIET] {
        let out = state
            .advance(&mut service, B, now(t), initial, |_, mut line| {
                assert_eq!(t, START + QUIET);
                line.last = Some(initial.current);
                Some((line, initial))
            })
            .unwrap();
        assert_eq!(out.after.track.is_some(), t == START + QUIET);
        assert_eq!(
            state.deadline_ns(),
            (t < START + QUIET).then_some(START + QUIET)
        );
    }
    assert!(state.line().is_some() && service.pending().is_none());
    (state, service)
}

pub fn poll(read: Producer, change: Change) -> Row {
    use Change::*;
    let (mut owner, mut service) = started();
    let mut at = now(NOW);
    let mut actions = Vec::new();
    let mut waited = 0;
    let mut callback_count = 0;
    let mut s = sample(
        if change == StaleRun { RUN - 1 } else { RUN },
        if change == NewCard { 2 } else { 1 },
        change == CsOnly,
    );
    if let Wake(delta) = change {
        at.boottime_ns += delta;
    }
    let e = &mut s.evidence;
    e.same_bus_owned = !matches!(change, NoBus | LostName | OtherBus);
    e.awake = change != Asleep;
    e.no_flight = change != Flight;
    e.current_line = change != WrongLine;
    e.idle = !matches!(change, Busy(_));
    e.port_ready = !matches!(change, BusyPort(_));
    if change == MissingGeneration {
        e.observed_generation = Option::None;
    }
    if read.delayed() {
        let pending = owner.deferred(&mut service, B, at).unwrap();
        assert!(!pending.plan.detach && pending.after.track.is_none());
        let due = owner.deadline_ns().unwrap();
        waited = due - NOW;
        assert_eq!(waited, DELAY);
        actions.push(format!("delay={waited}"));
        let early = owner
            .advance(&mut service, B, now(due - 1), s, |_, _| {
                panic!("a deferred poll must not run a callback before the deadline")
            })
            .unwrap();
        assert!(early.after.track.is_none() && !early.plan.detach);
        assert_eq!(owner.deadline_ns(), Some(due));
        at = now(due);
        if read == Producer::LoseDuringWait {
            s.evidence.same_bus_owned = false;
        }
    }
    let before = owner.line();
    let out = if read == Producer::BlockedTwice {
        owner.deferred(&mut service, B, at).unwrap()
    } else {
        // The typed input has no exception variant. An unavailable observation
        // is the only corresponding negative evidence for the policy.
        if matches!(
            read,
            Producer::Missing
                | Producer::ReadFault(_)
                | Producer::OtherErrno
                | Producer::BlockedThenMissing
                | Producer::BlockedThenError
        ) {
            s.evidence.crosscheck = Option::None;
        }
        owner
            .advance(&mut service, B, at, s, |kind, mut l| {
                callback_count += 1;
                if let Wake(drift) = change {
                    // Plan is returned after the callback, see the ordered
                    // interrupt_registration flag below.
                    assert_eq!(drift, at.boottime_ns - at.monotonic_ns);
                }
                actions.push(
                    match kind {
                        Poll::Passive => "passive",
                        Poll::Settings => "settings",
                        Poll::Wait => panic!("unscheduled callback"),
                    }
                    .into(),
                );
                if matches!(change, CallbackFault(_) | WithdrawalFault) {
                    return Option::None;
                }
                let mut observed = s;
                if change == CallbackLostName {
                    observed.evidence.same_bus_owned = false;
                }
                if change == ChangedBinding {
                    observed.evidence.observed_generation = Some(2);
                }
                l.last = match change {
                    MissingLast => Option::None,
                    OldLast => Some(sample(RUN - 1, 1, false).current),
                    _ => Some(s.current),
                };
                observed.evidence.objects = change != NoObjects;
                if let Busy(age) | BusyPort(age) = change {
                    l.dormant = Some(dormant(s.current, NOW - age));
                }
                Some((l, observed))
            })
            .unwrap()
    };
    if out.plan.interrupt_registration && !out.plan.detach {
        actions.insert(usize::from(waited != 0), "interrupt".into());
    }
    let retired = out.plan.detach || out.after.detach;
    if retired {
        actions.push("reset".into());
        if before.is_some() {
            actions.push("withdraw".into());
        }
    }
    if out.after.assess_dormant {
        actions.push("assess".into());
    }
    if out.after.track.is_some() {
        actions.push("track".into());
    }
    let current = owner.line();
    let due = owner.deadline_ns();
    assert!(callback_count <= 1);
    assert_eq!(retired, service.binding().is_none());
    assert_eq!(current.is_none(), retired);
    assert!(service.pending().is_none());
    if let Busy(age) | BusyPort(age) = change {
        assert_eq!(due, (age < AGE).then_some(NOW + AGE - age));
    }
    if retired {
        assert!(owner
            .advance(&mut service, B, now(NOW + SECOND), s, |_, _| {
                panic!("retired generation callback")
            })
            .is_err());
    }
    Row {
        observable: line(
            &actions,
            current.is_some(),
            current.is_some_and(|l| l.closed),
            current.is_some_and(|l| l.dormant.is_some()),
        ),
        detail: format!(
            "callbacks={callback_count};bound={};due={};clear={};plan_detach={};after_detach={}",
            !retired,
            due.unwrap_or_default(),
            out.after.clear_dormant,
            out.plan.detach,
            out.after.detach
        ),
    }
}

// This is the dispatch boundary of the existing reducer. It is not a
// substitute claim/emit implementation. Absence of such an action is visible.
pub fn enable(g: Gate) -> Row {
    use Gate::*;
    let initial = sample(RUN, 1, false);
    let mut state = AutomaticSecond::default();
    let _ = state.advance(now(START), initial, None);
    let plan = state.advance(now(START + QUIET), initial, None);
    let mut l = Line {
        selection: plan.create.unwrap(),
        last: Some(initial.current),
        contact: true,
        closed: false,
        spent: false,
        dormant: None,
    };
    assert!(state.finish(now(START + QUIET), initial, l).track.is_some());
    let mut s = sample(RUN, if g == LocalUnlock { 2 } else { 1 }, g == CsArrived);
    if g == LocalUnlock {
        l.spent = true;
        l.contact = false;
    }
    let plan = state.advance(now(NOW), s, Some(l));
    assert_ne!(plan.poll, Poll::Wait);
    l.contact = g != NoContact;
    l.closed = g == Closed;
    l.last = Some(s.current);
    if g != NoItem {
        let last = match g {
            Moved => sample(RUN - 1, 1, false).current,
            CsArrived => initial.current,
            _ => s.current,
        };
        l.dormant = Some(dormant(last, g.at()));
    }
    let mut finish = now(NOW);
    if let Drift(d) = g {
        finish.boottime_ns += d;
    }
    s.evidence.current_line = g != OtherOwner;
    s.evidence.query_idle = g != ActiveQuery;
    s.evidence.port_ready = g != NoPort;
    s.evidence.idle = g != Busy;
    s.evidence.awake = g != Asleep;
    if g == OldGeneration {
        s.evidence.observed_generation = Some(2);
    }
    if g == Registered {
        s.evidence.registration_count = Some(1);
    }
    if g == MissingCount {
        s.evidence.registration_count = None;
    }
    if g == MissingLineGeneration {
        s.evidence.line_generation = None;
    }
    if g == MissingCrosscheck {
        s.evidence.crosscheck = None;
    }
    if g == MovedCrosscheck {
        s.evidence.crosscheck = Some(sample(RUN, 1, true).current);
    }
    if g == StaleLast {
        l.last = Some(sample(RUN, 1, true).current);
    }
    let out = state.finish(finish, s, l);
    let mut actions = Vec::<String>::new();
    if out.detach {
        actions.push("detach".into());
    }
    if out.assess_dormant {
        actions.push("assess".into());
    }
    assert!(!out.assess_dormant || out.clear_dormant);
    if matches!(g, Ready | AlmostOld | Drift(99_999_999) | LocalUnlock) {
        assert!(out.assess_dormant && out.track.is_some());
    }
    if matches!(
        g,
        ActiveQuery
            | NoContact
            | OldGeneration
            | Registered
            | Drift(100_000_000)
            | StaleLast
            | MissingCrosscheck
            | MovedCrosscheck
            | MissingCount
            | MissingLineGeneration
    ) {
        assert!(out.clear_dormant && !out.assess_dormant && !out.detach);
        assert!(out.track.is_some());
    }
    let remains = l.dormant.is_some() && !out.clear_dormant && !out.detach;
    Row {
        observable: format!("{};dormant={}", actions.join("/"), u8::from(remains)),
        detail: format!(
            "track={};closed={};due={};local={};claim_and_emit=absent",
            out.track.is_some(),
            l.closed,
            state.deadline_ns().unwrap_or_default(),
            plan.preserve_unlock
        ),
    }
}
