use a22x_profile_primary::{secondary::*, Clocks};
use a22x_profile_service::Evidence;

const SEC: u64 = 1_000_000_000;
fn now(t: u64) -> Clocks {
    Clocks {
        monotonic_ns: t,
        boottime_ns: t,
    }
}
fn sample(status: &str, epoch: u64, event: u64) -> Snapshot {
    let raw=format!("version=2 run_ns=1000000000 channel=195 boundary={epoch} card_event={event} cs_event=0 ps_event=0 epoch={epoch} events={event} status={status} cs=-1 ps=-1 cs_act=-1 ps_act=-1\n");
    let current = Observation::parse(raw.as_bytes()).unwrap();
    Snapshot {
        current,
        evidence: Evidence {
            crosscheck: Some(current),
            current_line: true,
            same_bus_owned: true,
            no_flight: true,
            objects: true,
            idle: true,
            port_ready: true,
            awake: true,
            query_idle: true,
            observed_generation: Some(1),
            line_generation: Some(1),
            ..Default::default()
        },
    }
}
fn line(s: Snapshot) -> Line {
    Line {
        selection: s.current.key(),
        last: Some(s.current),
        spent: false,
        closed: false,
        contact: false,
        dormant: None,
    }
}
fn settled(s: Snapshot) -> AutomaticSecond {
    let mut a = AutomaticSecond::default();
    assert_eq!(a.advance(now(SEC), s, None).poll, Poll::Wait);
    assert_eq!(
        a.deadline_ns(),
        Some(SEC + a22x_profile_primary::secondary::QUIET_NS)
    );
    assert_eq!(a.advance(now(3 * SEC), s, None).poll, Poll::Passive);
    assert_eq!(
        a.deadline_ns(),
        Some(SEC + a22x_profile_primary::secondary::BOOT_NS)
    );
    let out = a.finish(now(3 * SEC), s, line(s));
    assert!(out.track.is_some());
    a
}

#[test]
fn duplicate_card_event_cannot_reopen_control_fence() {
    let s = sample("READY", 1, 1);
    let mut a = settled(s);
    let next = sample("READY", 1, 2);
    let plan = a.advance(now(4 * SEC), next, Some(line(s)));
    assert!(plan.detach && plan.create.is_none());
    let plan = a.advance(now(6 * SEC), next, None);
    assert!(plan.create == Some(next.current.key()) && plan.closed);
    let _ = a.finish(now(6 * SEC), next, line(next));
    assert!(a.advance(now(8 * SEC), s, Some(line(next))).detach);
}

#[test]
fn wake_drift_ends_cs_and_restarts_quiet_interval() {
    let s = sample("READY", 1, 1);
    let mut a = settled(s);
    let c = Clocks {
        monotonic_ns: 17 * SEC,
        boottime_ns: 17 * SEC + 100_000_000,
    };
    let plan = a.advance(c, s, Some(line(s)));
    assert!(plan.interrupt_registration && plan.poll == Poll::Passive);
    let profile = a.finish(c, s, line(s)).track.unwrap();
    assert_eq!(profile.evidence.quiet_since_monotonic_ns, Some(17 * SEC));
    assert_eq!(profile.evidence.wake_offset_ns, Some(100_000_000));
    assert!(!profile.quiet(c));
}

#[test]
fn spent_local_callback_survives_only_its_one_ready_edge() {
    let s = sample("PIN_REQUIRED", 1, 1);
    let mut a = settled(s);
    let next = sample("READY", 2, 2);
    let mut l = line(s);
    l.spent = true;
    let plan = a.advance(now(5 * SEC), next, Some(l));
    assert!(plan.preserve_unlock && !plan.detach && plan.create.is_none());
    l.last = Some(next.current);
    assert!(a.finish(now(5 * SEC), next, l).track.is_some());
    let other = sample("READY", 3, 3);
    let plan = a.advance(now(7 * SEC), other, Some(l));
    assert!(plan.detach && !plan.preserve_unlock);
}

#[test]
fn each_poll_requires_matching_line_and_single_completion() {
    let s = sample("READY", 1, 1);
    let mut a = settled(s);
    let mut wrong = line(s);
    wrong.selection.card_event += 1;
    let _ = a.advance(now(18 * SEC), s, Some(line(s)));
    assert!(a.finish(now(18 * SEC), s, wrong).detach);
    let mut a = settled(s);
    assert!(a.finish(now(3 * SEC), s, line(s)).detach);
    let mut a = settled(s);
    let mut bad = s;
    bad.evidence.crosscheck = None;
    assert!(a.advance(now(19 * SEC), bad, Some(line(s))).detach);
}

#[test]
fn producer_retry_is_passive_and_bounded() {
    let s = sample("READY", 1, 1);
    let mut a = settled(s);
    assert_eq!(a.deferred(now(20 * SEC)).poll, Poll::Wait);
    assert_eq!(a.deadline_ns(), Some(20 * SEC + 24_000_000));
    assert_eq!(
        a.advance(now(20 * SEC + 23_999_999), s, Some(line(s))).poll,
        Poll::Wait
    );
    assert!(a.deferred(now(20 * SEC + 24_000_000)).detach);
    assert_eq!(a.deadline_ns(), None);
}

#[test]
fn busy_dormant_line_expires_without_radio_assessment() {
    let s = sample("READY", 1, 1);
    let mut a = settled(s);
    let mut l = line(s);
    l.dormant = Initial {
        op: 1,
        enabled: Some(1),
        unfenced: true,
        domains_current: true,
        cs: Some((1, 255)),
        ps: Some((1, 255)),
        mode: Some(1),
        open: true,
        query_idle: true,
    }
    .dormant(s.current, now(20 * SEC));
    let mut busy = s;
    busy.evidence.idle = false;
    for t in [28 * SEC - 1, 28 * SEC] {
        let _ = a.advance(now(t), busy, Some(l));
        let out = a.finish(now(t), busy, l);
        assert!(out.track.is_none() && !out.assess_dormant);
        assert_eq!(out.clear_dormant, t == 28 * SEC)
    }
}
