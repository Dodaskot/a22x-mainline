//! Synthetic ordered MM transitions for the Python comparison.
#[allow(dead_code)]
#[path = "../tests/common/mod.rs"]
mod common;
use a22x_profile_primary::{
    owner::*,
    secondary::{Initial, Observation},
    *,
};
use a22x_profile_service as second;
use common::*;

fn idle() {
    for mask in 0..=u16::MAX {
        let clear = |n| mask & (1u16 << n) == 0u16;
        let shared = Idle {
            owns_bus_name: clear(0),
            no_call: clear(1),
            ims_voice_free: clear(2),
            ims_not_stopping: clear(3),
            voice_idle: clear(5),
            outbox_empty: clear(6),
            mms_idle: clear(7),
            no_ussd: clear(9),
            no_ussi: clear(10),
            ussd_state: if clear(15) { 1 } else { 2 },
            ..Default::default()
        };
        let extra = Activity {
            no_pending_ims_end: clear(4),
            cs_open: clear(8),
            no_ussi_probe: clear(11),
            no_cs_query: clear(12),
            no_cs_action: clear(13),
            no_cb_pending: clear(14),
        };
        println!("idle\t{mask}\t{}", u8::from(extra.idle(shared)));
    }
}

fn identity(mode: &str) {
    let mut profile = Service::default();
    let mut manager = PrimaryState::default();
    let second = second::Service::new(true);
    let mut s = Primary {
        owner: OWNER,
        run_ns: SEC,
        card_event: 3,
        status: Status::Ready,
        unlocked: mode != "lock",
        exposed: true,
        packet_registered: mode != "no_packet",
        ussd_waiting: mode == "ussd",
        radio_on: true,
        lookup: Lookup::Idle,
        session: false,
        idle: active().idle,
        legacy: None,
    };
    let mut log = Vec::new();
    let mut apply = |s: Primary, t| {
        let out = manager
            .sim_identity(&mut profile, &second, now(t), s)
            .unwrap();
        for change in out.changes() {
            match change {
                Change::ClearInitial => log.push("initial.clear"),
                Change::ResetServices => log.push("service.reset"),
                Change::ForgetNetwork => log.push("forget"),
                Change::ClearAlerts => log.push("alerts.clear"),
                Change::RequestReselection => log.push("reselect"),
                Change::Home(second::HomeChange::Clear) => log.push("home.clear"),
                Change::Home(second::HomeChange::Publish(x)) => {
                    assert!(Some(x) == active().home);
                    log.push("home.publish")
                }
                Change::Home(second::HomeChange::None) => unreachable!(),
                Change::Query(Query::Start) => log.push("query"),
                Change::Query(Query::Drain) => log.push("drain"),
                Change::Query(Query::Continue) => log.push("continue"),
            }
        }
    };
    apply(s, 2 * SEC);
    if !matches!(mode, "lock" | "ussd" | "no_packet") {
        s.ussd_waiting = mode == "ussd_drain";
        s.lookup = Lookup::Reading;
        apply(s, 3 * SEC);
        if mode != "waiting" {
            s.lookup = Lookup::Resolved(active().home);
            apply(s, 3 * SEC);
            if matches!(mode, "remove" | "error" | "insert" | "insert_off") {
                s.owner.generation += 1;
                s.card_event += 1;
                s.status = if mode == "error" {
                    Status::Error
                } else {
                    Status::Absent
                };
                s.lookup = Lookup::Idle;
                apply(s, 4 * SEC);
                if mode.starts_with("insert") {
                    s.owner.generation += 1;
                    s.card_event += 1;
                    s.status = Status::Pin;
                    s.unlocked = false;
                    s.radio_on = mode == "insert";
                    apply(s, 5 * SEC);
                }
            }
        }
    }
    println!("identity\t{mode}\t{}|none", log.join(","));
}

fn main() {
    idle();
    for mode in [
        "ready",
        "lock",
        "ussd",
        "ussd_drain",
        "waiting",
        "remove",
        "error",
        "insert",
        "insert_off",
        "no_packet",
    ] {
        identity(mode)
    }
    let states=[
        Observation::parse(b"version=2 run_ns=1000000000 channel=195 boundary=1 card_event=1 cs_event=0 ps_event=0 epoch=1 events=1 status=READY cs=-1 ps=-1 cs_act=-1 ps_act=-1\n").unwrap(),
        Observation::parse(b"version=2 run_ns=1000000000 channel=195 boundary=1 card_event=1 cs_event=2 ps_event=0 epoch=1 events=2 status=READY cs=1 ps=-1 cs_act=255 ps_act=-1\n").unwrap()
    ];
    for mask in 0..1024u16 {
        let clear = |n| mask & (1u16 << n) == 0u16;
        let ok = Initial {
            op: if clear(0) { 1 } else { 2 },
            enabled: Some(if clear(1) { 0 } else { 2 }),
            unfenced: clear(2),
            domains_current: clear(3),
            cs: Some((1, if clear(4) { 255 } else { 0 })),
            ps: Some((1, if clear(5) { 255 } else { 0 })),
            open: clear(7),
            query_idle: clear(8),
            mode: Some(if clear(9) { 0 } else { 2 }),
        }
        .dormant(states[usize::from(!clear(6))], now(SEC))
        .is_some();
        println!("initial\t{mask}\t{}|none", u8::from(ok))
    }
    for mode in [
        "ready",
        "again",
        "again_twice",
        "closed",
        "lost",
        "contact",
        "bus",
        "fault",
        "callback",
    ] {
        repeated_poll(states[0], mode);
    }
    for t in [3 * SEC - 1, 3 * SEC, 17 * SEC - 1, 17 * SEC] {
        for offset in [0, 99_999_999, 100_000_000] {
            for mask in 0..32u8 {
                advance(states[0], t, offset, mask)
            }
        }
    }
}
fn advance(current: Observation, t: u64, delta: u64, mask: u8) {
    let mut s = second::Snapshot {
        current,
        evidence: second::Evidence {
            current_line: true,
            no_flight: true,
            same_bus_owned: true,
            awake: true,
            objects: true,
            idle: mask & 1 == 0,
            port_ready: mask & 2 == 0,
            observed_generation: Some(1),
            line_generation: Some(1),
            crosscheck: Some(current),
            ..Default::default()
        },
    };
    let mut owner = SecondaryState::default();
    let mut profile = second::Service::new(true);
    let b = Binding {
        slot: Slot::Two,
        generation: 1,
    };
    let _ = profile.bind(b).unwrap();
    let _ = owner
        .advance(&mut profile, b, now(SEC), s, |_, _| panic!())
        .unwrap();
    s.evidence.no_flight = mask & 8 == 0;
    s.evidence.awake = mask & 16 == 0;
    let c = Clocks {
        monotonic_ns: t,
        boottime_ns: t + delta,
    };
    let out = owner
        .advance(&mut profile, b, c, s, |_, mut line| {
            if mask & 4 != 0 {
                line.dormant = Initial {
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
                .dormant(current, now(SEC));
            }
            line.last = Some(current);
            Some((line, s))
        })
        .unwrap();
    let mut events = Vec::new();
    if out.plan.detach {
        events.push("detach")
    } else if out.plan.interrupt_registration {
        events.push("interrupt")
    }
    if out.plan.create.is_some() {
        events.push("create")
    }
    match out.plan.poll {
        secondary::Poll::Wait => {}
        secondary::Poll::Passive => events.push("passive"),
        secondary::Poll::Settings => events.push("settings"),
    }
    if out.after.clear_dormant {
        events.push("clear")
    }
    if out.after.track.is_some() {
        events.push("track")
    }
    assert!(out.profile.ticket.is_none());
    println!("advance\t{t}.{delta}.{mask}\t{}|none", events.join(","))
}

fn repeated_poll(current: Observation, mode: &str) {
    let mut s = second::Snapshot {
        current,
        evidence: second::Evidence {
            current_line: true,
            no_flight: true,
            same_bus_owned: true,
            awake: true,
            objects: true,
            idle: true,
            port_ready: true,
            observed_generation: Some(1),
            line_generation: Some(1),
            crosscheck: Some(current),
            ..Default::default()
        },
    };
    let mut owner = SecondaryState::default();
    let mut profile = second::Service::new(true);
    let b = Binding {
        slot: Slot::Two,
        generation: 1,
    };
    let _ = profile.bind(b).unwrap();
    let _ = owner
        .advance(&mut profile, b, now(SEC), s, |_, _| panic!())
        .unwrap();
    let mut log = Vec::new();
    let first = owner
        .advance(&mut profile, b, now(3 * SEC), s, |poll, mut l| {
            assert_eq!(poll, secondary::Poll::Passive);
            l.last = Some(current);
            l.contact = mode == "contact";
            Some((l, s))
        })
        .unwrap();
    if first.plan.create.is_some() {
        log.push("create")
    }
    if first.plan.poll == secondary::Poll::Passive {
        log.push("passive")
    }
    if first.after.track.is_some() {
        log.push("track")
    }
    let mut time = 17 * SEC;
    let mut detached = false;
    if matches!(mode, "again" | "again_twice") {
        let u = owner.deferred(&mut profile, b, now(time)).unwrap();
        assert!(!u.plan.detach && u.profile.ticket.is_none());
        let next = owner.deadline_ns().unwrap();
        assert_eq!(next - time, 24_000_000);
        time = next;
        log.push("delay.24");
        if mode == "again_twice" {
            detached = owner
                .deferred(&mut profile, b, now(time))
                .unwrap()
                .plan
                .detach;
            assert!(detached)
        }
    }
    if mode == "fault" {
        let _ = owner.detach(&mut profile, b).unwrap();
        detached = true
    }
    if !detached {
        s.evidence.idle = mode != "contact";
        s.evidence.same_bus_owned = mode != "bus";
        let u = owner
            .advance(&mut profile, b, now(time), s, |poll, mut l| {
                assert_eq!(poll, secondary::Poll::Settings);
                log.push("settings");
                if mode == "callback" {
                    return None;
                }
                if mode == "lost" {
                    l.last = None
                }
                s.evidence.objects = mode != "closed";
                Some((l, s))
            })
            .unwrap();
        if u.after.track.is_some() {
            log.push("track")
        }
        detached = u.plan.detach || u.after.detach;
    }
    if detached {
        assert!(profile.binding().is_none() && owner.line().is_none());
        log.push("detach");
        log.push("withdraw")
    }
    println!(
        "repeat\t{mode}\t{}|{}|none",
        log.join(","),
        u8::from(owner.line().is_some())
    );
}
