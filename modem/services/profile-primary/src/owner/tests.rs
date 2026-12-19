// SPDX-License-Identifier: MIT
//! The caller already owns and validates the source and settings exchange.
use super::*;
use crate::secondary::{status, StatusRecord};
use second::{Evidence, Observation, Snapshot};

const SEC: u64 = 1_000_000_000;
const NOW: u64 = 22 * SEC;
const OWNER: Binding = Binding {
    slot: Slot::Two,
    generation: 1,
};
const NEXT: Binding = Binding {
    slot: Slot::Two,
    generation: 2,
};

fn clock(t: u64) -> Clocks {
    Clocks {
        boottime_ns: t,
        monotonic_ns: t,
    }
}

fn sample(registered: bool) -> Snapshot {
    let raw = if registered {
        &b"version=2 run_ns=1000000000 channel=195 boundary=1 card_event=1 cs_event=0 ps_event=2 epoch=1 events=2 status=READY cs=-1 ps=2 cs_act=-1 ps_act=3\n"[..]
    } else {
        &b"version=2 run_ns=1000000000 channel=195 boundary=1 card_event=1 cs_event=0 ps_event=0 epoch=1 events=1 status=READY cs=-1 ps=-1 cs_act=-1 ps_act=-1\n"[..]
    };
    let current = Observation::parse(raw).unwrap();
    Snapshot {
        current,
        evidence: Evidence {
            current_line: true,
            same_bus_owned: true,
            no_flight: true,
            awake: true,
            objects: true,
            idle: true,
            query_idle: true,
            primary_query_done: true,
            mms_idle: true,
            port_ready: true,
            observed_generation: Some(1000),
            line_generation: Some(1000),
            registration_count: Some(u32::from(registered)),
            lost: Some(0),
            crosscheck: Some(current),
            ..Default::default()
        },
    }
}

fn started() -> (SecondaryState, second::Service, Snapshot) {
    let mut state = SecondaryState::default();
    let mut service = second::Service::new(true);
    let _ = service.bind(OWNER).unwrap();
    let s = sample(false);
    let waiting = state
        .poll(&mut service, OWNER, clock(NOW - 2 * SEC), Some(s))
        .unwrap();
    assert_eq!(waiting.plan.poll, Poll::Wait);
    assert!(state.objects(&service).is_none());
    let ready = state
        .poll(&mut service, OWNER, clock(NOW), Some(s))
        .unwrap();
    assert_eq!(ready.plan.poll, Poll::Settings);
    let line = state.objects(&service).unwrap();
    assert!(!line.closed && !line.contact && !line.spent && line.dormant.is_none());
    assert!(ready.profile.ticket.is_none());
    (state, service, s)
}

#[test]
fn settings_contact_belongs_to_one_ready_observation() {
    for phase in [Settings::Complete, Settings::Failed] {
        let (mut state, mut service, s) = started();
        assert!(state.settings(&service, OWNER, s.current, phase).is_err());
        state
            .settings(&service, OWNER, s.current, Settings::Started)
            .unwrap();
        assert!(state.objects(&service).unwrap().contact);
        assert!(state
            .settings(&service, OWNER, s.current, Settings::Started)
            .is_err());
        assert!(state.settings(&service, NEXT, s.current, phase).is_err());
        assert!(state
            .settings(&service, OWNER, sample(true).current, phase)
            .is_err());
        assert!(state
            .poll(&mut service, NEXT, clock(NOW + 1), Some(sample(true)))
            .is_err());
        let pending = state
            .poll(&mut service, OWNER, clock(NOW + 2), Some(s))
            .unwrap();
        assert!(!pending.after.track.unwrap().evidence.query_idle);
        assert!(!pending.after.assess_dormant && pending.profile.ticket.is_none());
        state.settings(&service, OWNER, s.current, phase).unwrap();
        assert!(state.settings(&service, OWNER, s.current, phase).is_err());
        let done = state
            .poll(&mut service, OWNER, clock(NOW + 3), Some(s))
            .unwrap();
        let contact = state.objects(&service).unwrap();
        assert!(contact.contact && !contact.spent && contact.dormant.is_none());
        assert_eq!(contact.closed, phase == Settings::Failed);
        assert!(done.after.track.unwrap().evidence.query_idle);
        assert!(!done.after.assess_dormant && done.profile.ticket.is_none());
        assert!(state
            .settings(&service, OWNER, s.current, Settings::Started)
            .is_err());
    }
}

#[test]
fn a_postponed_contact_leaves_the_same_line_open_for_the_next_one() {
    let (mut state, mut service, s) = started();
    for turn in 1..4 {
        state
            .settings(&service, OWNER, s.current, Settings::Started)
            .unwrap();
        state
            .settings(&service, OWNER, s.current, Settings::Postponed)
            .unwrap();
        assert!(state
            .settings(&service, OWNER, s.current, Settings::Postponed)
            .is_err());
        let next = state
            .poll(&mut service, OWNER, clock(NOW + turn), Some(s))
            .unwrap();
        assert!(next.after.track.unwrap().evidence.query_idle);
        let line = state.objects(&service).unwrap();
        assert!(!line.contact && !line.closed && !line.spent && line.dormant.is_none());
    }
}

#[test]
fn fresh_event_can_never_reuse_the_outstanding_callback() {
    let (mut state, mut service, s) = started();
    state
        .settings(&service, OWNER, s.current, Settings::Started)
        .unwrap();
    let later = sample(true);
    let next = state
        .poll(&mut service, OWNER, clock(NOW + 1), Some(later))
        .unwrap();
    let line = state.objects(&service).unwrap();
    assert!(line.closed && line.dormant.is_none() && line.last == Some(later.current));
    assert!(!next.after.assess_dormant);
    for event in [s.current, later.current] {
        assert!(state
            .settings(&service, OWNER, event, Settings::Complete)
            .is_err());
    }
}

#[test]
fn invalidate_nm_settings_restarts_quiet_without_reopening_sim_contact() {
    let (mut state, mut service, s) = started();
    state
        .settings(&service, OWNER, s.current, Settings::Started)
        .unwrap();
    // Exactly the operation used by Profiles::policy_changed.
    for now in [NOW, NOW + SEC] {
        let changed = service.policy_changed(clock(now)).unwrap();
        assert!(changed.ticket.is_none() && changed.cancel.is_none());
        assert_eq!(service.deadline_ns(), Some(now + 2 * SEC));
        let line = state.objects(&service).unwrap();
        assert!(line.contact && !line.closed && line.last == Some(s.current));
    }
    state
        .settings(&service, OWNER, s.current, Settings::Complete)
        .unwrap();
}

#[test]
fn poll_loss_withdraws_once_and_replacement_has_its_own_quiet_window() {
    for fault in 0..10 {
        let (mut state, mut service, mut s) = started();
        state
            .settings(&service, OWNER, s.current, Settings::Started)
            .unwrap();
        let e = &mut s.evidence;
        match fault {
            0 => (),
            1 => e.current_line = false,
            2 => e.objects = false,
            3 => e.same_bus_owned = false,
            4 => e.crosscheck = None,
            5 => e.observed_generation = None,
            6 => e.line_generation = None,
            7 => e.line_generation = Some(2),
            8 => e.awake = false,
            _ => e.no_flight = false,
        }
        let out = state
            .poll(
                &mut service,
                OWNER,
                clock(NOW + 1),
                (fault != 0).then_some(s),
            )
            .unwrap();
        assert!(out.plan.detach || out.after.detach);
        assert!(out.after.track.is_none() && out.profile.ticket.is_none());
        assert!(state.objects(&service).is_none() && state.line().is_none());
        assert!(service.binding().is_none());
        assert!(state.detach(&mut service, OWNER).is_err());
        let _ = service.bind(NEXT).unwrap();
        let first = state
            .poll(&mut service, NEXT, clock(NOW + 2), Some(sample(false)))
            .unwrap();
        assert_eq!(first.plan.poll, Poll::Wait);
        assert!(state.objects(&service).is_none());
        let _ = state
            .poll(
                &mut service,
                NEXT,
                clock(NOW + 2 * SEC + 2),
                Some(sample(false)),
            )
            .unwrap();
        assert!(state.objects(&service).unwrap().closed);
        assert!(state
            .settings(&service, OWNER, s.current, Settings::Complete)
            .is_err());
    }
}

#[test]
fn deferred_or_replaced_owner_cannot_expose_an_old_line() {
    let (mut state, mut service, s) = started();
    let _ = state.deferred(&mut service, OWNER, clock(NOW + 1)).unwrap();
    assert!(state.objects(&service).is_none());
    let due = state.deadline_ns().unwrap();
    assert_eq!(due, NOW + 1 + 24_000_000);
    let early = state
        .poll(&mut service, OWNER, clock(due - 1), Some(s))
        .unwrap();
    assert_eq!(early.plan.poll, Poll::Wait);
    let _ = state
        .poll(&mut service, OWNER, clock(due), Some(s))
        .unwrap();
    assert!(state.objects(&service).is_some());
    let _ = service.bind(NEXT).unwrap();
    assert!(state.objects(&service).is_none());
    let out = state
        .poll(&mut service, NEXT, clock(due + 1), Some(s))
        .unwrap();
    assert_eq!(out.plan.poll, Poll::Wait);
    assert_eq!(
        state.deadline_ns(),
        Some(due + 1 + a22x_profile_auto::QUIET_NS)
    );
    assert!(
        state
            .deferred(&mut service, NEXT, clock(due))
            .unwrap()
            .plan
            .detach
    );
}

#[test]
fn automatic_status_bounds_and_counter_absence() {
    let healthy = |bytes: &[u8], first| {
        assert_eq!(first, 1000);
        assert!(bytes.starts_with(b"t_first=1000 ") && bytes.ends_with(b"\n"));
        Ok::<_, ()>(SEC)
    };
    let short = b"t_first=1000 d17d_v=1 d17q_v=1 d17d_run=1000000000 d17e_run=1000000000 blocked=0 stop=0 finished=0 error=0 other=-1 count=4294967296 inactive=0x0\n";
    let record = status(short, SEC, healthy).unwrap();
    assert_eq!(record.number("blocked"), Some(0));
    for key in ["missing", "other", "count", "inactive"] {
        assert_eq!(record.number(key), None);
    }
    assert!(status(short, SEC + 1, healthy).is_err());
    assert!(status(short, SEC, |_, _| Err(())).is_err());
    let mut record = short.to_vec();
    for i in 0.. {
        if record.len() >= 4070 {
            break;
        }
        record.extend_from_slice(format!("stat{i}=0\n").as_bytes());
    }
    record.extend_from_slice(&vec![b'x'; 4096 - record.len() - 3]);
    record.extend_from_slice(b"=1\n");
    assert!(status(&record, SEC, healthy).is_ok());
    record.insert(4095, b'0');
    assert!(status(&record, SEC, |_, _| -> Result<u64, ()> { panic!() }).is_err());
    assert!(StatusRecord::from_health(&record, SEC, healthy).is_ok());
}
