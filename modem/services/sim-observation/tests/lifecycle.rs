// SPDX-License-Identifier: MIT
use a22x_sim_observation::*;

const RUN: u64 = 1_000_000_000;
const ROW:&str="version=2 run_ns=1000000000 channel=195 boundary=2 card_event=3 cs_event=4 ps_event=5 epoch=1 events=5 status=READY cs=2 ps=2 cs_act=33 ps_act=33\n";
const LOCK:&str="version=2 run_ns=1000000000 channel=195 boundary=1 card_event=1 cs_event=0 ps_event=0 epoch=1 events=1 status=PIN_REQUIRED cs=-1 ps=-1 cs_act=-1 ps_act=-1\n";
const CARD:&[u8]=b"SIM1 NO_REPORT events=0 latest=NO_REPORT query=NOT_SENT\nSIM2 READY events=3 latest=READY query=NOT_SENT\n";
const BINDING: Binding = Binding {
    slot: Slot::Two,
    generation: 7,
};
const GOOD: Health = Health {
    first_ms: 1000,
    blocked: Some(0),
    error: 0,
    stop: 0,
    finished: 0,
};
fn row(raw: &str) -> Observation {
    Observation::parse(raw.as_bytes()).unwrap()
}
fn clocks() -> Clocks {
    Clocks {
        boottime_ns: 3_000_000_000,
        monotonic_ns: 2_000_000_000,
    }
}
fn pair(sample: Snapshot) -> Pair<'static> {
    Pair {
        before: sample,
        after: sample,
        expected_run_ns: RUN,
        clocks: clocks(),
        services: Services {
            owns_line: true,
            radio_on: true,
            circuit_free: true,
            sms_free: true,
            ussd_free: true,
            data_selected: true,
            data_allowed: true,
            ..Default::default()
        },
        signal: None,
        lane: None,
    }
}
fn double(a: Observation, b: Observation) -> Double {
    Double {
        first: a,
        after_first: GOOD,
        last: b,
        after_last: GOOD,
    }
}
fn local(v: Observation) -> Read<'static> {
    Read::Local {
        pair: double(v, v),
        card: CARD,
    }
}
fn signal(level: u32) -> String {
    format!(
        "{} observed_boot_ns=2500000000 metric=lte_rsrp quality={level}\n",
        ROW.trim_end().replacen("version=2", "version=1", 1)
    )
}

#[test]
fn old_formats_cannot_supply_a_selection_or_authority() {
    let mut observer = ReadOnlySlot2::card();
    let result = observer.observe(
        1,
        GOOD,
        Read::Single {
            row: CARD,
            after: GOOD,
        },
    );
    let Intent::Publish(v) = result.intent else {
        panic!()
    };
    assert_eq!(
        (v.registration, v.modem_state, v.active, v.capabilities),
        (4, 0, false, 0)
    );
    assert!(observer.current().is_none() && observer.selected().is_none());
    assert!(observer.interrupt().withdraw);
    assert!(!observer.interrupt().withdraw);
    let primary_only = std::str::from_utf8(CARD)
        .unwrap()
        .replace("SIM2 READY", "SIM2 CARD_ERROR");
    assert!(slot2_card(primary_only.as_bytes()).is_err());
    let wrong = CARD.iter().copied().chain([0]).collect::<Vec<_>>();
    assert!(slot2_card(&wrong).is_err());
}
#[test]
fn v1_rejects_rewrites_without_advancing_its_high_water() {
    let a = "version=1 epoch=1 events=5 status=READY cs=2 ps=6 cs_act=2 ps_act=33\n";
    let mut state = ReadOnlySlot2::v1();
    let mut read = |data: &str| {
        state.observe(
            2,
            GOOD,
            Read::Single {
                row: data.as_bytes(),
                after: GOOD,
            },
        )
    };
    let first = read(a);
    let Intent::Publish(d) = first.intent else {
        panic!()
    };
    assert_eq!(
        (
            d.modem_state,
            d.registration,
            d.access_technologies,
            d.active
        ),
        (8, 4, 8 | 16384, true)
    );
    assert!(read(&a.replace("ps=6", "ps=2")).withdraw);
    assert_eq!(
        read(&a.replace("events=5", "events=4")).intent,
        Intent::None
    );
    assert!(matches!(read(a).intent, Intent::Publish(_)));
}
#[test]
fn v2_cut_survives_wrong_health_and_admits_only_subsequent_reports() {
    let mut state = ReadOnlySlot2::v2();
    let a = row(ROW);
    let b = row(&ROW
        .replace("card_event=3", "card_event=6")
        .replace("events=5", "events=6"));
    let c = row(&ROW
        .replace("card_event=3", "card_event=6")
        .replace("events=5", "events=7")
        .replace("ps_event=5", "ps_event=7"));
    assert_eq!(
        state.observe(1, GOOD, Read::V2(double(a, a))).intent,
        Intent::None
    );
    assert!(matches!(
        state.observe(1, GOOD, Read::V2(double(a, b))).intent,
        Intent::Publish(_)
    ));
    assert_eq!(state.display().unwrap().modem_state, 0);
    assert!(matches!(
        state.observe(1, GOOD, Read::V2(double(b, c))).intent,
        Intent::Revise(_)
    ));
    assert_eq!(state.display().unwrap().registration, 1);
    let bad = Double {
        after_last: Health {
            blocked: None,
            ..GOOD
        },
        ..double(c, c)
    };
    assert!(state.observe(1, GOOD, Read::V2(bad)).withdraw);
    assert_eq!(
        state.observe(1, GOOD, Read::V2(double(a, b))).intent,
        Intent::None
    );
    assert_eq!(
        state.observe(1, GOOD, Read::V2(double(c, c))).intent,
        Intent::None
    );
}
#[test]
fn local_selection_is_scoped_to_one_exact_anchor() {
    let a = row(ROW);
    assert_eq!(selection("1000000000,1,3").unwrap(), a.key());
    for bad in [
        "",
        "0,1,3",
        "1,02,3",
        "1,2,+3",
        "1,2,3,4",
        "1,2,3\n",
        "1,2,18446744073709551615",
    ] {
        assert!(selection(bad).is_err());
    }
    let mut state = ReadOnlySlot2::local(Some(a.key()));
    let _ = state.observe(1, GOOD, local(a));
    assert!(state.selected() == Some(a));
    assert_eq!(state.display().unwrap().capabilities, 4);
    assert_eq!(state.shown().unwrap().ps, None);
    let b = row(&ROW
        .replace("ps_event=5", "ps_event=6")
        .replace("events=5", "events=6"));
    let _ = state.observe(1, GOOD, local(b));
    assert_eq!(state.display().unwrap().modem_state, 8);
    let c = row(&ROW
        .replace("ps_event=5", "ps_event=6")
        .replace("events=5", "events=7")
        .replace("card_event=3", "card_event=7"));
    let stale = state.observe(1, GOOD, local(c));
    assert!(stale.withdraw && matches!(stale.intent, Intent::Publish(_)));
    assert_eq!(state.display().unwrap().modem_state, 0);
    assert!(state.interrupted() && state.selected().is_none());
    assert!(state.observe(2, GOOD, local(c)).withdraw);
    assert!(state.current().is_none());
}
#[test]
fn deferred_crosscheck_is_read_only_once_per_attempt() {
    let mut state = ReadOnlySlot2::local(None);
    let a = row(ROW);
    let _ = state.observe(1, GOOD, local(a));
    assert_eq!(
        state.observe(1, GOOD, Read::Deferred).intent,
        Intent::Resample {
            startup: 1000,
            delay_ns: 24_000_000
        }
    );
    assert!(state.current().is_none());
    assert!(state.observe(1, GOOD, Read::Deferred).withdraw);
    let _ = state.observe(1, GOOD, local(a));
    let _ = state.observe(1, GOOD, Read::Deferred);
    assert!(state.observe(2, GOOD, local(a)).withdraw);
}
#[test]
fn locked_to_ready_requires_one_new_epoch_and_the_exact_boundary() {
    let old = row(LOCK);
    let legitimate = row(&ROW
        .replace("epoch=1", "epoch=2")
        .replace("boundary=2", "boundary=3"));
    let late = row(&ROW.replace("epoch=1", "epoch=2"));
    assert!(confirmed_transition(old, legitimate));
    assert!(!confirmed_transition(old, late));
    assert!(!confirmed_transition(old, old));
    assert!(!confirmed_transition(legitimate, old));
}
#[test]
fn replacement_and_withdrawal_never_reopen_a_binding() {
    let mut state = State::default();
    let a = row(ROW).sample();
    let r = state.observe(pair(a)).unwrap().unwrap();
    assert!(state.current(BINDING).is_none());
    assert_eq!(
        state.bind(
            Binding {
                slot: Slot::One,
                ..BINDING
            },
            r.owner
        ),
        Err(Error::Stale)
    );
    state.bind(BINDING, r.owner).unwrap();
    assert!(state.current(BINDING) == Some(r));
    assert_eq!(state.interrupt(), Some(BINDING));
    assert!(state.current(BINDING).is_none());
    let next = state.observe(pair(a)).unwrap().unwrap();
    assert!(next.owner.serial > r.owner.serial);
    assert_eq!(state.bind(BINDING, next.owner), Err(Error::Stale));
    let binding = Binding {
        generation: 8,
        ..BINDING
    };
    assert_eq!(state.bind(binding, r.owner), Err(Error::Stale));
    state.bind(binding, next.owner).unwrap();
    let replacement = row(&ROW
        .replace("card_event=3", "card_event=6")
        .replace("events=5", "events=6"))
    .sample();
    let latest = state.observe(pair(replacement)).unwrap().unwrap();
    assert_eq!(latest.ps_code, None);
    assert_eq!(latest.cs_code, None);
    assert!(state.current(binding).is_none());
    assert_eq!(state.observe(pair(a)).err(), Some(Error::Stale));
}
#[test]
fn conflicting_domains_and_locks_remain_distinct() {
    let mut state = State::default();
    let locked = state.observe(pair(row(LOCK).sample())).unwrap().unwrap();
    assert_eq!(
        (locked.status, locked.unlock, locked.modem_state),
        (LineState::Pin, 2, Some(2))
    );
    assert_eq!(locked.ready, Readiness::default());
    let row = row(&ROW.replace("epoch=1", "epoch=2").replace("ps=2", "ps=6"));
    let r = state.observe(pair(row.sample())).unwrap().unwrap();
    assert_eq!(
        (r.registration, r.status, r.cs_code, r.ps_code),
        (4, LineState::Searching, Some(2), Some(6))
    );
    assert!(!r.ready.data);
    assert_eq!(r.quality, (0, false));
}
#[test]
fn fresh_zero_expires_without_another_source_read() {
    let mut state = State::default();
    let text = signal(0);
    let p = Pair {
        signal: Some(text.as_bytes()),
        lane: Some(Lane {
            raw: b"x sig2=1/6/75/81/1",
            read_monotonic_ms: 2000,
        }),
        ..pair(row(ROW).sample())
    };
    let r = state.observe(p).unwrap().unwrap();
    assert_eq!(r.quality, (0, true));
    state.bind(BINDING, r.owner).unwrap();
    assert_eq!(state.deadline_ns(), Some(17_500_000_000));
    assert!(state.expire(17_499_999_999).is_none());
    assert_eq!(state.expire(17_500_000_000).unwrap().quality, (0, false));
    assert_eq!(state.current(BINDING).unwrap().quality, (0, false));
    assert!(state.expire(17_500_000_001).is_none());
}
#[test]
fn independent_lane_age_includes_scheduling_and_submillisecond_delay() {
    let mut state = State::default();
    let a = row(ROW).sample();
    let source = || Lane {
        raw: b"sample sig2=2/6/80/100/14998",
        read_monotonic_ms: 1999,
    };
    let mut p = pair(a);
    p.lane = Some(source());
    p.clocks.monotonic_ns += 500_000;
    let r = state.observe(p).unwrap().unwrap();
    assert_eq!(r.quality, (50, true));
    assert_eq!(state.deadline_ns(), Some(3_000_500_000));
    let mut p = pair(a);
    p.lane = Some(source());
    p.clocks.monotonic_ns += 1_000_000;
    let r = state.observe(p).unwrap().unwrap();
    assert_eq!(r.quality, (0, false));
    assert_eq!(state.deadline_ns(), None);
}
#[test]
fn mismatched_bracket_lost_signal_and_suspend_revoke_stale_quality() {
    let mut state = State::default();
    let a = row(ROW).sample();
    let signal = signal(50);
    let r = state
        .observe(Pair {
            signal: Some(signal.as_bytes()),
            ..pair(a)
        })
        .unwrap()
        .unwrap();
    assert_eq!(r.quality, (50, true));
    state.bind(BINDING, r.owner).unwrap();
    assert_eq!(state.observe(pair(a)).unwrap().unwrap().quality, (0, false));
    let mut resumed = pair(a);
    resumed.clocks.boottime_ns += 100_000_000;
    let r2 = state.observe(resumed).unwrap().unwrap();
    assert!(r2.owner.serial > r.owner.serial);
    assert!(state.current(BINDING).is_none());
    let changed = row(&ROW
        .replace("card_event=3", "card_event=6")
        .replace("events=5", "events=6"))
    .sample();
    assert_eq!(
        state
            .observe(Pair {
                after: changed,
                ..pair(a)
            })
            .err(),
        Some(Error::Stale)
    );
}
fn ctx(delta: u64) -> Context {
    let mut t = clocks();
    t.boottime_ns += delta;
    t.monotonic_ns += delta;
    Context {
        binding: BINDING,
        clocks: t,
        radio_on: true,
    }
}
fn reply(s: Snapshot, op: u8) -> DomainReply {
    let time = clocks().boottime_ns + if op == 3 { 1 } else { 3 };
    DomainReply::validated(s, op, time, time + 1, 2, 33)
}
#[test]
fn domains_are_display_only_and_never_combine_generations() {
    let a = row(ROW).sample();
    let mut d = Slot2Domains::default();
    let shown = Sample::after(a, a.events());
    assert!(d.begin(a, ctx(0)));
    assert!(d.receive(a, ctx(2), reply(a, 3)));
    assert!(!d.visible(a, ctx(2)));
    assert!(d.receive(a, ctx(4), reply(a, 2)));
    assert!(d.confirm(a, ctx(5)));
    assert_eq!(d.decorate(a, ctx(5), shown).unwrap().registration, 1);
    assert_eq!(shown.cs, None);
    let foreign = Context {
        binding: Binding {
            generation: 8,
            ..BINDING
        },
        ..ctx(6)
    };
    assert!(!d.confirm(a, foreign));
    assert_eq!(d.decorate(a, ctx(7), shown).unwrap().registration, 4);
    assert!(!d.begin(
        a,
        Context {
            binding: Binding {
                slot: Slot::One,
                ..BINDING
            },
            ..ctx(0)
        }
    ));
}
#[test]
fn domain_window_rejects_duplicates_fences_bad_order_and_clock_drift() {
    let s = row(ROW).sample();
    let mut d = Slot2Domains::default();
    for invalid in [
        reply(s, 2),
        DomainReply {
            fenced: 1,
            ..reply(s, 3)
        },
        DomainReply {
            channel: 193,
            ..reply(s, 3)
        },
        DomainReply {
            observed: 0,
            ..reply(s, 3)
        },
    ] {
        assert!(d.begin(s, ctx(0)));
        assert!(!d.receive(s, ctx(4), invalid));
        assert!(!d.current(s, ctx(4)));
    }
    assert!(d.begin(s, ctx(0)));
    assert!(d.receive(s, ctx(4), reply(s, 3)));
    assert!(!d.receive(s, ctx(4), reply(s, 3)));
    assert!(d.begin(s, ctx(0)));
    let mut resume = ctx(5);
    resume.clocks.boottime_ns += 100_000_000;
    assert!(!d.receive(s, resume, reply(s, 3)));
}

#[test]
fn freshness_decoration_does_not_override_local_capabilities_or_service_state() {
    let a = row(ROW).sample();
    let mut observer = ReadOnlySlot2::local(Some(a.key()));
    let _ = observer.observe(1, GOOD, local(row(ROW)));
    let mut view = observer.display().unwrap();
    let mut d = Slot2Domains::default();
    assert!(d.begin(a, ctx(0)));
    assert!(d.receive(a, ctx(2), reply(a, 3)));
    assert!(d.receive(a, ctx(4), reply(a, 2)));
    assert!(d.confirm(a, ctx(5)));
    d.decorate_view(&mut view, a, ctx(6), observer.shown().unwrap());
    assert_eq!(
        (view.unlock_required, view.capabilities, view.registration),
        (1, 4, 1)
    );
    assert_eq!(observer.display().unwrap().registration, 4);
    let mut session = State::default();
    let radio = session.observe(pair(a)).unwrap().unwrap();
    assert_eq!(session.services(BINDING), None);
    session.bind(BINDING, radio.owner).unwrap();
    assert_eq!(session.services(BINDING), Some(radio.ready));
    assert_eq!(
        session.services(Binding {
            slot: Slot::One,
            ..BINDING
        }),
        None
    );
    let disabled = Pair {
        services: Services::default(),
        ..pair(a)
    };
    assert!(session.observe(disabled).unwrap().is_none());
    assert_eq!(session.services(BINDING), None);
}

#[test]
fn full_generation_and_both_clock_directions_are_checked() {
    let a = row(ROW).sample();
    for axis in 0..3 {
        let mut session = State::default();
        let radio = session.observe(pair(a)).unwrap().unwrap();
        session.bind(BINDING, radio.owner).unwrap();
        let mut p = pair(a);
        match axis {
            0 => p.expected_run_ns += 1,
            1 => p.clocks.boottime_ns -= 1,
            _ => p.clocks.monotonic_ns -= 1,
        }
        assert_eq!(session.observe(p).err(), Some(Error::Stale));
        assert!(session.current(BINDING).is_none());
        assert_eq!(session.deadline_ns(), None);
    }
}
