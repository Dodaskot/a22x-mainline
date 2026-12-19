mod common;
use a22x_profile_primary::{owner::*, *};
use a22x_profile_service as second;
use common::*;

const OTHER: Binding = Binding {
    slot: Slot::Two,
    generation: 1,
};

fn primary(lookup: Lookup) -> Primary {
    Primary {
        owner: OWNER,
        run_ns: SEC,
        card_event: 3,
        status: Status::Ready,
        unlocked: true,
        exposed: true,
        packet_registered: true,
        ussd_waiting: false,
        radio_on: true,
        lookup,
        session: false,
        idle: active().idle,
        legacy: active().legacy,
    }
}
fn sample() -> second::Snapshot {
    let current=second::Observation::parse(b"version=2 run_ns=1000000000 channel=195 boundary=1 card_event=3 cs_event=4 ps_event=5 epoch=1 events=5 status=READY cs=2 ps=2 cs_act=3 ps_act=3\n").unwrap();
    second::Snapshot {
        current,
        evidence: second::Evidence {
            current_line: true,
            no_flight: true,
            same_bus_owned: true,
            awake: true,
            query_idle: true,
            objects: true,
            idle: true,
            primary_query_done: true,
            wake_offset_ns: Some(0),
            quiet_since_monotonic_ns: Some(SEC),
            port_ready: true,
            observed_generation: Some(1),
            line_generation: Some(1),
            registration_count: Some(1),
            lost: Some(0),
            crosscheck: Some(current),
            mms_idle: true,
            legacy: second::Legacy {
                allowed_modes: 8,
                ims_unregistered: true,
                no_initial_pending: true,
                ..Default::default()
            },
        },
    }
}
fn pair() -> (PrimaryState, Service, second::Service) {
    let mut second = second::Service::new(true);
    let _ = second.bind(OTHER).unwrap();
    (PrimaryState::default(), start(), second)
}

#[test]
fn start_and_drain_have_distinct_ussd_gates() {
    let (mut owner, mut first, second) = pair();
    for (state, busy, expected) in [
        (Lookup::Idle, true, None),
        (Lookup::Idle, false, Some(Query::Start)),
        (Lookup::Inspecting, true, None),
        (Lookup::Inspecting, false, Some(Query::Continue)),
        (Lookup::Reading, true, Some(Query::Drain)),
        (Lookup::Uncertain, false, None),
    ] {
        let f = Primary {
            ussd_waiting: busy,
            ..primary(state)
        };
        assert_eq!(
            owner
                .sim_identity(&mut first, &second, now(2 * SEC), f)
                .unwrap()
                .query,
            expected
        );
        assert_eq!(
            owner.project(&first, sample()).evidence.primary_query_done,
            state == Lookup::Idle && busy
        );
    }
}

#[test]
fn shared_owner_prevents_parallel_home_reads_even_with_callback_drift() {
    let (mut owner, mut first, mut second) = pair();
    let mut line = SecondaryState::default();
    let _ = owner
        .sim_identity(&mut first, &second, now(SEC), primary(Lookup::Reading))
        .unwrap();
    for at in [SEC, 3 * SEC] {
        let guarded = owner.project(&first, sample());
        let update = line
            .advance(&mut second, OTHER, now(at), guarded, |_, mut l| {
                l.last = Some(sample().current);
                Some((l, sample()))
            })
            .unwrap();
        assert!(update.profile.ticket.is_none());
    }
    assert_eq!(second.gate(), second::Gate::PrimaryQuery);
    let _ = owner
        .sim_identity(&mut first, &second, now(4 * SEC), primary(Lookup::Held))
        .unwrap();
    let guarded = owner.project(&first, sample());
    let update = line
        .advance(&mut second, OTHER, now(4 * SEC), guarded, |_, l| {
            Some((l, sample()))
        })
        .unwrap();
    assert!(matches!(
        update.profile.ticket.unwrap().effect(),
        second::Effect::Inspect
    ));
    let f = Primary {
        owner: Binding {
            generation: 2,
            ..OWNER
        },
        card_event: 6,
        ..primary(Lookup::Idle)
    };
    assert!(owner
        .sim_identity(&mut first, &second, now(5 * SEC), f)
        .unwrap()
        .query
        .is_none());
    let result = line
        .advance(&mut second, OTHER, now(6 * SEC), guarded, |_, _| None)
        .unwrap();
    assert!(result.after.detach && result.profile.cancel.is_some() && second.binding().is_none());
    assert_eq!(
        owner
            .sim_identity(&mut first, &second, now(7 * SEC), f)
            .unwrap()
            .query,
        Some(Query::Start)
    );
}

#[test]
fn identity_result_builds_then_hot_removal_retires_selection() {
    let (mut owner, mut first, second) = pair();
    let resolved = primary(Lookup::Resolved(active().home));
    let out = owner
        .sim_identity(&mut first, &second, now(2 * SEC), resolved)
        .unwrap();
    assert!(matches!(out.home,second::HomeChange::Publish(x) if Some(x)==active().home));
    let ticket = out.profile.ticket.unwrap();
    let set = first
        .complete(
            ticket,
            now(2 * SEC),
            Completion::Build {
                inputs: POLICY,
                control: Control::parse(OLD.as_bytes()).ok(),
            },
            resolved.snapshot(),
        )
        .unwrap()
        .ticket
        .unwrap();
    assert_eq!(set.effect(), Effect::Set);
    let _ = first
        .authorize(set, now(2 * SEC), resolved.snapshot(), recheck(POLICY, OLD))
        .unwrap();
    let _ = first
        .complete(
            set,
            now(2 * SEC),
            Completion::Set(Outcome::Confirmed),
            resolved.snapshot(),
        )
        .unwrap();
    assert!(
        !owner
            .project(&first, sample())
            .evidence
            .legacy
            .no_initial_pending
    );
    let gone = Primary {
        status: Status::Absent,
        owner: Binding {
            generation: 2,
            ..OWNER
        },
        card_event: 4,
        ..primary(Lookup::Idle)
    };
    let out = owner
        .sim_identity(&mut first, &second, now(3 * SEC), gone)
        .unwrap();
    assert!(out.clear_initial && out.forget_network && out.reset_services && out.clear_alerts);
    assert!(
        out.retired == Some(OWNER)
            && out.home == second::HomeChange::Clear
            && !first.initial_pending()
    );
    assert!(owner
        .sim_identity(&mut first, &second, now(4 * SEC), resolved)
        .is_err());
    let fresh = Primary {
        owner: Binding {
            generation: 3,
            ..OWNER
        },
        card_event: 5,
        ..primary(Lookup::Idle)
    };
    let out = owner
        .sim_identity(&mut first, &second, now(4 * SEC), fresh)
        .unwrap();
    assert!(out.request_reselection && out.query.is_none());
    assert_eq!(
        owner
            .sim_identity(&mut first, &second, now(5 * SEC), fresh)
            .unwrap()
            .query,
        Some(Query::Start)
    );
}
#[test]
fn stale_frames_and_unknown_modes_never_release_legacy() {
    let (mut owner, mut first, second) = pair();
    let mut f = primary(Lookup::Held);
    f.idle.allowed_modes = 0;
    let _ = owner
        .sim_identity(&mut first, &second, now(3 * SEC), f)
        .unwrap();
    assert_eq!(
        owner
            .project(&first, sample())
            .evidence
            .legacy
            .allowed_modes,
        0
    );
    for changed in [
        Primary { owner: OTHER, ..f },
        Primary { card_event: 4, ..f },
        Primary {
            run_ns: SEC + 1,
            ..f
        },
    ] {
        assert!(owner
            .sim_identity(&mut first, &second, now(3 * SEC), changed)
            .is_err());
    }
    assert!(owner
        .sim_identity(&mut first, &second, now(3 * SEC - 1), f)
        .is_err());
    assert!(build(&mut first, active(), now(4 * SEC), POLICY, NEW).is_none());
}

#[test]
fn loss_of_a_ready_export_clears_the_home_before_the_next_generation() {
    for hide in [false, true] {
        let (mut owner, mut first, second) = pair();
        let resolved = primary(Lookup::Resolved(active().home));
        let visible = owner
            .sim_identity(&mut first, &second, now(2 * SEC), resolved)
            .unwrap();
        let ticket = visible.profile.ticket.unwrap();
        let hidden = Primary {
            exposed: !hide,
            unlocked: hide,
            ..resolved
        };
        let lost = owner
            .sim_identity(&mut first, &second, now(3 * SEC), hidden)
            .unwrap();
        assert!(lost.profile.cancel == Some(ticket));
        assert!(lost.changes().eq([
            Change::ClearInitial,
            Change::ResetServices,
            Change::ForgetNetwork,
            Change::Home(second::HomeChange::Clear),
            Change::ClearAlerts
        ]));
        let denied = owner.project(&first, sample()).evidence;
        assert!(!denied.primary_query_done && !denied.legacy.ims_unregistered);
        assert_eq!(denied.legacy.allowed_modes, 0);
        let again = owner
            .sim_identity(&mut first, &second, now(4 * SEC), hidden)
            .unwrap();
        assert!(
            again.home == second::HomeChange::None
                && !again.reset_services
                && again.query.is_none()
        );
        assert!(again.profile.ticket.is_none() && again.profile.cancel.is_none());
        let retired = owner.interrupt(&mut first, OWNER).unwrap();
        assert!(retired.home == second::HomeChange::None);
        assert!(owner
            .sim_identity(&mut first, &second, now(5 * SEC), resolved)
            .is_err());
        let new = Primary {
            owner: Binding {
                generation: 2,
                ..OWNER
            },
            card_event: 4,
            ..primary(Lookup::Idle)
        };
        let update = owner
            .sim_identity(&mut first, &second, now(6 * SEC), new)
            .unwrap();
        assert!(update.query == Some(Query::Start) && update.home == second::HomeChange::None);
    }
}

#[test]
fn exhausted_primary_event_and_owner_never_start_a_lookup() {
    let (mut owner, mut first, second) = pair();
    let frame = primary(Lookup::Idle);
    for invalid in [
        Primary {
            card_event: u32::MAX,
            ..frame
        },
        Primary {
            owner: Binding {
                generation: u64::MAX,
                ..OWNER
            },
            ..frame
        },
    ] {
        assert!(owner
            .sim_identity(&mut first, &second, now(2 * SEC), invalid)
            .is_err());
    }
    let valid = owner
        .sim_identity(&mut first, &second, now(2 * SEC), frame)
        .unwrap();
    assert_eq!(valid.query, Some(Query::Start));
}

#[test]
fn ready_projection_releases_a_previously_hidden_home_once() {
    let (mut owner, mut first, second) = pair();
    let mut resolved = primary(Lookup::Resolved(active().home));
    resolved.exposed = false;
    let hidden = owner
        .sim_identity(&mut first, &second, now(2 * SEC), resolved)
        .unwrap();
    assert!(hidden.home == second::HomeChange::None && hidden.profile.ticket.is_none());
    resolved.exposed = true;
    let published = owner
        .sim_identity(&mut first, &second, now(3 * SEC), resolved)
        .unwrap();
    assert!(matches!(published.home, second::HomeChange::Publish(x) if Some(x)==active().home));
    assert!(published.profile.ticket.is_some());
    let duplicate = owner
        .sim_identity(&mut first, &second, now(4 * SEC), resolved)
        .unwrap();
    assert!(duplicate.home == second::HomeChange::None && duplicate.profile.ticket.is_none());
}

#[test]
fn generation_changed_by_poll_retires_both_the_line_and_profile() {
    let (_, _, mut second) = pair();
    let mut owner = SecondaryState::default();
    for at in [SEC, 3 * SEC] {
        let _ = owner
            .advance(&mut second, OTHER, now(at), sample(), |_, mut line| {
                line.last = Some(sample().current);
                Some((line, sample()))
            })
            .unwrap();
    }
    assert!(owner.line().is_some() && second.pending().is_some());
    let update = owner
        .advance(&mut second, OTHER, now(4 * SEC), sample(), |_, line| {
            let mut newer = sample();
            newer.evidence.observed_generation = Some(2);
            newer.evidence.line_generation = Some(2);
            Some((line, newer))
        })
        .unwrap();
    assert!(update.after.detach && update.after.track.is_none() && !update.after.assess_dormant);
    assert!(update.profile.cancel.is_some() && update.profile.ticket.is_none());
    assert!(owner.line().is_none() && second.binding().is_none());
}

#[test]
fn explicit_primary_retirement_accepts_identical_witness_only_under_new_owner() {
    let (mut owner, mut first, second) = pair();
    let mut resolved = primary(Lookup::Resolved(active().home));
    let active = owner
        .sim_identity(&mut first, &second, now(2 * SEC), resolved)
        .unwrap();
    let ticket = active.profile.ticket.unwrap();
    let withdrawn = owner.interrupt(&mut first, OWNER).unwrap();
    assert!(
        withdrawn.profile.cancel == Some(ticket) && withdrawn.home == second::HomeChange::Clear
    );
    assert!(!owner.project(&first, sample()).evidence.primary_query_done);
    assert!(owner
        .sim_identity(&mut first, &second, now(3 * SEC), resolved)
        .is_err());
    resolved.owner.generation += 2;
    resolved.lookup = Lookup::Idle;
    let fresh = owner
        .sim_identity(&mut first, &second, now(4 * SEC), resolved)
        .unwrap();
    assert!(fresh.home == second::HomeChange::None && fresh.query == Some(Query::Start));
    assert!(first
        .complete(
            ticket,
            now(4 * SEC),
            Completion::Failed,
            resolved.snapshot()
        )
        .is_err());
}

#[test]
fn deferred_observation_expires_once_and_cancels_pending_profile() {
    let (_, _, mut second) = pair();
    let mut owner = SecondaryState::default();
    for at in [SEC, 3 * SEC] {
        let _ = owner
            .advance(&mut second, OTHER, now(at), sample(), |_, mut line| {
                line.last = Some(sample().current);
                Some((line, sample()))
            })
            .unwrap();
    }
    let pending = second.pending().unwrap();
    let first = owner.deferred(&mut second, OTHER, now(4 * SEC)).unwrap();
    assert!(!first.plan.detach && first.profile.ticket.is_none());
    let due = owner.deadline_ns().unwrap();
    assert_eq!(due, 4 * SEC + 24_000_000);
    let early = owner.deferred(&mut second, OTHER, now(due - 1)).unwrap();
    assert!(!early.plan.detach && owner.deadline_ns() == Some(due));
    let late = owner.deferred(&mut second, OTHER, now(due)).unwrap();
    assert!(late.plan.detach && late.profile.cancel == Some(pending));
    assert!(owner.line().is_none() && second.binding().is_none());
}

#[test]
fn first_poll_cannot_install_a_new_generation_without_a_new_binding() {
    let (_, _, mut second) = pair();
    let mut owner = SecondaryState::default();
    let _ = owner
        .advance(&mut second, OTHER, now(SEC), sample(), |_, _| panic!())
        .unwrap();
    let update = owner
        .advance(&mut second, OTHER, now(3 * SEC), sample(), |_, mut line| {
            let mut newer = sample();
            newer.evidence.observed_generation = Some(2);
            newer.evidence.line_generation = Some(2);
            line.last = Some(newer.current);
            Some((line, newer))
        })
        .unwrap();
    assert!(update.after.detach && update.after.track.is_none());
    assert!(owner.line().is_none() && second.binding().is_none() && !second.reading_home());
}
