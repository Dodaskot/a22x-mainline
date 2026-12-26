//! Both inputs to MM's lane check are in-memory observations. No bus,
//! device, address configuration or journal is opened here.
use super::{bearer, service, Binding, Effect, LaneCheck, Operation, Outcome, Slot};
use service::net::{Apn, Preparation, ProfileWork};

#[path = "../../../data-service/tests/common/mod.rs"]
mod cuts;
use super::network_fixture as nm;
use cuts::{ONE, S, TWO};

#[test]
fn only_the_same_validated_wait_can_cross_the_two_lane_samples() {
    let mut nm = Preparation::default();
    let op = nm.begin(TWO, 7, 0, nm::OWNER, nm::OWNER, false).unwrap();
    let fixture = nm::Fixture::new(Slot::Two);
    let check = |nm: &Preparation, now| LaneCheck::new(TWO, Some(op), nm.retained(), now);
    assert_eq!(check(&nm, S), None);
    fixture.checked(&mut nm, op, S).unwrap();
    let first = check(&nm, S).unwrap();
    assert_eq!(check(&nm, 11 * S), Some(first));
    let wait = nm.retained().unwrap();
    assert_eq!(check(&nm, wait.expires_ns - 1), Some(first));
    assert_eq!(check(&nm, wait.expires_ns), None);
    assert_ne!(LaneCheck::new(TWO, None, None, 2 * S), Some(first));
    assert_eq!(LaneCheck::new(ONE, Some(op), Some(wait), S), None);
    assert_eq!(LaneCheck::new(TWO, None, Some(wait), S), None);
    assert_eq!(LaneCheck::new(TWO, Some(op), None, S), None);
    let newer = Binding {
        generation: TWO.generation + 1,
        ..TWO
    };
    assert_eq!(LaneCheck::new(newer, Some(op), Some(wait), S), None);
    let replacement = Operation { serial: 8, ..op };
    assert_eq!(LaneCheck::new(TWO, Some(replacement), Some(wait), S), None);
    let other = service::net::Retained {
        op: replacement,
        ..wait
    };
    assert_ne!(
        LaneCheck::new(TWO, Some(replacement), Some(other), S),
        Some(first)
    );
    nm.repeat(op, 12 * S).unwrap();
    assert_eq!(check(&nm, 12 * S), None);
    fixture.checked(&mut nm, op, 13 * S).unwrap();
    assert_eq!(check(&nm, 13 * S), None);
    nm.start_recheck(op, 14 * S).unwrap();
    assert_eq!(check(&nm, 14 * S), None);
}

fn roaming(at: u64) -> service::Snapshot {
    let mut cut = cuts::cut(at, TWO, ONE);
    cut.files.lane.as_mut().unwrap().switches = 0;
    cut.files.status.registered = Some(12);
    cut.lines[1].as_mut().unwrap().registration = Some(bearer::Registration {
        binding: TWO,
        packet: 6,
        advertised: 5,
    });
    cut
}

#[test]
fn connect_between_refresh_and_confirm_invalidates_the_idle_decision() {
    let mut service = cuts::service().with_staged_links();
    let _ = service.observe(ONE, S, roaming(S)).unwrap();
    let idle = LaneCheck::read(TWO, &service, S).unwrap();
    assert!(idle.current(&service, 11 * S));
    let out = service
        .prepare(
            TWO,
            17,
            11 * S,
            service::Request::SimpleConnect(Default::default()),
            nm::OWNER,
        )
        .unwrap();
    assert!(out.effects.is_empty() && out.replies.is_empty());
    assert!(service.pending().is_some() && service.retained().is_none());
    assert!(!idle.current(&service, 11 * S));
    assert!(LaneCheck::read(TWO, &service, 11 * S).is_none());
}

#[test]
fn lane_check_preserves_packet_dwell_profile_and_uncertain_switch_guards() {
    for (profile, ps, apn, allow) in [
        (ProfileWork::Pending, true, true, false),
        (ProfileWork::Resolved(ONE), true, true, false),
        (ProfileWork::Resolved(TWO), false, true, false),
        (ProfileWork::Resolved(TWO), true, false, false),
        (ProfileWork::Resolved(TWO), true, true, true),
        (ProfileWork::Submitted(TWO), true, true, true),
    ] {
        let cut = |at| {
            let mut view = roaming(at);
            let line = view.lines[1].as_mut().unwrap();
            line.profile = profile;
            if !ps {
                line.registration = None;
            }
            view
        };
        let mut service = cuts::service().with_staged_links();
        let _ = service.observe(ONE, S, cut(S)).unwrap();
        assert_eq!(service.owner(), None);
        for at in [11 * S - 1, 11 * S] {
            let check = LaneCheck::read(TWO, &service, at).unwrap();
            assert!(check.current(&service, at));
            let approved = apn.then(|| Apn::new(6, "data.test", "", "").unwrap());
            let out = service.confirm(TWO, at, cut(at), approved).unwrap();
            for b in [ONE, TWO] {
                assert!(service.projection(b).unwrap().active_path().is_none());
            }
            if !allow || at < 11 * S {
                assert!(out.effects.is_empty());
                continue;
            }
            let [Effect::Switch { op, from }] = out.effects.as_slice() else {
                panic!("expected exactly one lane request");
            };
            assert_eq!(op.binding, TWO);
            assert_eq!(from.slot, Slot::One);
            assert!(!check.current(&service, at));
            let unknown = service
                .complete(*op, at + 1, Outcome::Unknown, cut(at + 1))
                .unwrap();
            assert!(unknown.effects.is_empty() && service.pending().is_none());
            assert_eq!(service.uncertain(), Some(*op));
            let later = 150 * S;
            let late = service.observe(ONE, later, cut(later)).unwrap();
            assert!(late.effects.is_empty());
            assert!(!check.current(&service, later));
            assert!(LaneCheck::read(TWO, &service, later).is_none());
        }
    }
}

#[test]
fn a_repeated_switch_refusal_is_named_again_only_after_a_while() {
    let mut last = None;
    assert!(super::renewed_note(&mut last, "home=false".into(), 0));
    for second in 1..30 {
        assert!(!super::renewed_note(
            &mut last,
            "home=false".into(),
            second * 1_000_000_000
        ));
    }
    assert!(super::renewed_note(
        &mut last,
        "home=false".into(),
        super::NOTE_NS
    ));
    // A new reason is named at once.
    assert!(super::renewed_note(
        &mut last,
        "home=true".into(),
        super::NOTE_NS + 1
    ));
}

/// The two sequences of GNOME Settings choosing SIM2 for data while SIM1
/// has it: profiles changed, then (within a second, or never) an explicit
/// activation of SIM2. The request waits through every step instead of a
/// refusal, and only a request for a SIM nobody chose is refused.
#[test]
fn a_request_for_the_newly_chosen_sim_waits_through_the_whole_move() {
    use super::move_waits;
    use Slot::{One, Two};
    // 1. Profiles changed, the choice not yet read: SIM2 waits.
    assert!(move_waits(Two, Some(One), None, true, Some(One)));
    // 2. The new choice is stored, then the lane switches.
    assert!(move_waits(Two, Some(One), Some(Two), false, Some(One)));
    assert!(move_waits(Two, Some(Two), Some(Two), false, Some(One)));
    // 3. Chosen, but the data is still on SIM1 (the long pause between
    //    two switches): still waiting.
    assert!(move_waits(Two, Some(Two), None, false, Some(One)));
    // 4. The data is on SIM2: the ordinary rules decide, it is served.
    assert!(!move_waits(Two, Some(Two), None, false, Some(Two)));
    assert!(!move_waits(Two, Some(Two), None, false, None));
    // The choice was read and is SIM1 after all: no wait, the refusal
    // (MobileEquipment.SimWrong) stops NetworkManager.
    assert!(!move_waits(Two, Some(One), None, false, Some(One)));
    // A profile without any SIM binding asked on SIM1 while SIM2 has the
    // data and nothing moves: refused, not held, no loop.
    assert!(!move_waits(One, Some(Two), None, false, Some(Two)));
    // While a choice is unsettled the other SIM's request waits too; the
    // read ends that in seconds.
    assert!(move_waits(One, Some(Two), None, true, Some(Two)));
}

#[test]
fn edge_without_a_session_can_move_with_a_held_connect_only_after_verified_selection() {
    // A held MM Connect has no service operation or active bearer. The
    // kernel lane still belongs to the first card, even without carrier.
    let cut = |at| {
        let mut sample = cuts::cut(at, TWO, ONE);
        sample.files.lane.as_mut().unwrap().switches = 0;
        sample.files.status.pdn = Some(0);
        sample.files.session = None;
        sample.lines[1].as_mut().unwrap().rat = service::net::PacketRat::Other(0);
        sample.lines[1].as_mut().unwrap().profile = ProfileWork::Resolved(TWO);
        sample
    };
    for held in [false, true] {
        for approved in [false, true] {
            let mut s = cuts::service().with_staged_links();
            s.set_held([false, held]);
            let _ = s.observe(ONE, S, cut(S)).unwrap();
            assert_eq!(s.carrier(), Some(Slot::One));
            assert_eq!(s.owner(), None);
            assert!(s.pending().is_none());
            assert!(super::move_waits(
                Slot::Two,
                s.selected(),
                s.moving_to(),
                s.choice_unsettled(),
                s.carrier()
            ));
            for at in [11 * S - 1, 11 * S, 211 * S] {
                let _ = s.observe(ONE, at, cut(at)).unwrap();
                let check = LaneCheck::read(TWO, &s, at).unwrap();
                assert!(check.current(&s, at));
                let apn = approved.then(|| Apn::new(6, "data.test", "", "").unwrap());
                let u = s.confirm(TWO, at, cut(at), apn).unwrap();
                if at < 11 * S {
                    assert_eq!(s.secondary_lane_wait(), "packet dwell");
                }
                if !approved || at < 11 * S {
                    assert!(u.effects.is_empty());
                    assert!(s.pending().is_none());
                    continue;
                }
                let [Effect::Switch { op, from }] = u.effects.as_slice() else {
                    panic!("one checked switch expected");
                };
                assert_eq!(op.binding, TWO);
                assert_eq!(
                    (from.slot, from.phase, from.want, from.fail),
                    (Slot::One, 5, 0, 0)
                );
                break;
            }
        }
    }
}

#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
fn switch_diagnostics_are_independent_bounded_and_quiet_when_unchanged() {
    use super::{LaneNotes, LaneStage::*};
    let mut notes = LaneNotes::default();
    for _ in 0..500 {
        notes.note(Sample, "pending data operation");
        notes.note(Confirm, "selection recheck");
        notes.note(Admit, "journal");
        notes.note(Handoff, "unknown");
    }
    assert_eq!(notes.count, 4);
    notes.note(Confirm, "switch offered");
    assert_eq!(notes.count, 5);
    for _ in 0..500 {
        notes.note(Confirm, "selection recheck");
        notes.note(Confirm, "switch offered");
    }
    assert_eq!(notes.count, 160);
}

#[test]
fn an_unconsumed_wwan_check_is_distinct_from_a_held_mm_request() {
    let mut s = service::Service::monitored().with_staged_links();
    for b in [ONE, TWO] {
        let _ = s.bind(b).unwrap();
    }
    s.set_held([false, true]);
    for at in [S, 11 * S, 211 * S] {
        let _ = s.observe(ONE, at, roaming(at)).unwrap();
        let approved = Apn::new(6, "data.test", "", "").unwrap();
        let update = s.confirm(TWO, at, roaming(at), Some(approved)).unwrap();
        assert!(update.effects.is_empty());
        assert_eq!(s.secondary_lane_wait(), "WWAN check");
    }
}

#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
fn busy_dds_lane_gets_a_full_turn_before_the_regular_idle_poll() {
    use crate::{
        calm::{Calm, Step},
        source::Mark,
    };
    use service::net::{
        self,
        nm::{Connection, Value::*},
        Intent, Request, Setting, Settings, State, View,
    };
    use std::time::Duration;

    let old = Setting::Text("1");
    let mut settings = Settings::watched(old);
    settings.changed(S);
    let at = 3 * S;
    let read = settings.poll(ONE, 1, at, true).unwrap().unwrap();
    let row = Connection {
        path: nm::PROFILE,
        sections: &[
            ("connection", &[("type", Text("gsm"))]),
            ("gsm", &[("device-id", Text(service::DEVICE_IDS[1]))]),
            (
                "ipv4",
                &[("method", Text("auto")), ("route-metric", I64(1040))],
            ),
        ],
        version: 3,
        rechecked: Some(3),
    };
    let choice = net::nm_choice(nm::OWNER, &[row], nm::OWNER).unwrap();
    let store = settings
        .complete(read, at, Ok(choice), old)
        .unwrap()
        .unwrap();
    assert_eq!(store.selected, Slot::Two);
    settings.stored(read, Outcome::Confirmed).unwrap();
    let current = View {
        lane: cuts::cut(at, TWO, ONE).files.lane,
        selected: Some(Slot::Two),
        present: true,
        secondary: Some(net::Secondary {
            card: TWO,
            ready: true,
            packet_state: 6,
            rat: service::net::PacketRat::Lte,
            profile: ProfileWork::Submitted(TWO),
        }),
        ..Default::default()
    };
    let sample = |confirm: bool| Request {
        current,
        confirmed: confirm.then_some(current),
        settings: Some(&settings),
        apn: confirm.then(|| Apn::new(6, "data.test", "", "").unwrap()),
        ..Default::default()
    };
    let mut net = State::default();
    let mut calm = Calm::default();
    let mark = || Some(Mark::fixture(0));
    assert_eq!(calm.decide(0, true, || None, mark), Step::Turn);
    assert!(matches!(
        net.prepare(TWO, 2, at, sample(false)),
        Ok(Intent::Idle)
    ));
    let busy = at + S / 2;
    assert_eq!(net.deadline_ns(), Some(busy));
    assert_eq!(calm.decide(busy, true, || None, mark), Step::Turn);
    // MM withholds its second observation during a busy turn. The next
    // stable mark and idle IMS workers would allow ten seconds of rest.
    assert!(matches!(
        net.prepare(TWO, 3, busy, sample(false)),
        Ok(Intent::Idle)
    ));
    let mut next = busy + super::SAMPLE;
    for _ in 0..15 {
        let left = net
            .deadline_ns()
            .unwrap_or(busy + 30 * S)
            .saturating_sub(next);
        match calm.decide(next, true, || Some(Duration::from_nanos(left)), mark) {
            Step::Rest(wait) => next += wait.as_nanos() as u64,
            Step::Turn => break,
        }
    }
    assert!(
        (300_000_000..=450_000_000).contains(&(next - busy)),
        "delay={} ns",
        next - busy
    );
    assert!(matches!(
        net.prepare(TWO, 4, next, sample(false)),
        Ok(Intent::Idle)
    ));
    let Intent::Switch { op, .. } = net.prepare(TWO, 5, next, sample(true)).unwrap() else {
        panic!("no switch after the fresh second observation");
    };
    assert_eq!(op.binding, TWO);
    assert_eq!(net.deadline_ns(), None);
    assert!(matches!(
        net.prepare(TWO, 6, next, sample(true)),
        Err(service::Error::InProgress)
    ));
}

/// The turn order of serve(): data, its timers, then the IMS observation.
/// The lane state, the settings, the pause between turns and the decision
/// about one more turn are the real ones. Returns the delay of the switch
/// after the packet dwell and the number of complete turns.
#[cfg(all(feature = "service", not(feature = "guest")))]
fn lane_turns(follow: bool, followed: bool, gap_lasts: bool, call: bool) -> (Option<u64>, u32) {
    use crate::{
        calm::{Calm, Step},
        source::Mark,
    };
    use service::net::{
        self,
        nm::{Connection, Value::*},
        Intent, Request, Setting, Settings, State, View,
    };
    use std::time::Duration;
    const TURN: u64 = 12_000_000;

    let old = Setting::Text("1");
    let mut settings = Settings::watched(old);
    settings.changed(S);
    let at = 3 * S;
    let read = settings.poll(ONE, 1, at, true).unwrap().unwrap();
    let row = Connection {
        path: nm::PROFILE,
        sections: &[
            ("connection", &[("type", Text("gsm"))]),
            ("gsm", &[("device-id", Text(service::DEVICE_IDS[1]))]),
            (
                "ipv4",
                &[("method", Text("auto")), ("route-metric", I64(1040))],
            ),
        ],
        version: 3,
        rechecked: Some(3),
    };
    let choice = net::nm_choice(nm::OWNER, &[row], nm::OWNER).unwrap();
    settings
        .complete(read, at, Ok(choice), old)
        .unwrap()
        .unwrap();
    settings.stored(read, Outcome::Confirmed).unwrap();
    let current = View {
        lane: cuts::cut(at, TWO, ONE).files.lane,
        selected: Some(Slot::Two),
        present: true,
        secondary: Some(net::Secondary {
            card: TWO,
            ready: true,
            packet_state: 6,
            rat: service::net::PacketRat::Lte,
            profile: ProfileWork::Submitted(TWO),
        }),
        ..Default::default()
    };
    let sample = |confirm: bool| Request {
        current,
        confirmed: confirm.then_some(current),
        settings: Some(&settings),
        apn: confirm.then(|| Apn::new(6, "data.test", "", "").unwrap()),
        ..Default::default()
    };
    let mark = |n| move || Some(Mark::fixture(n));
    let mut net = State::default();
    let mut calm = Calm::default();
    let mut serial = 2;
    net.prepare(TWO, serial, at, sample(false)).unwrap();
    let dwell = net.deadline_ns().unwrap();
    assert_eq!(dwell, at + S / 2);
    // Either the last event is long over, or its follow-up still runs.
    let seen = if followed { dwell } else { at - S };
    assert_eq!(calm.decide(seen, true, || None, mark(0)), Step::Turn);
    let (mut now, mut next) = (dwell, dwell + super::SAMPLE / 2);
    let (mut resample, mut gap, mut turns) = (false, false, 0);
    while now < dwell + S {
        turns += 1;
        if resample || now >= next {
            let timed = resample && net.deadline_ns().is_some_and(|d| d <= now);
            serial += 1;
            net.prepare(TWO, serial, now, sample(false)).unwrap();
            next = now + super::SAMPLE;
            if !gap && !call {
                serial += 1;
                let Intent::Switch { op, .. } =
                    net.prepare(TWO, serial, now, sample(true)).unwrap()
                else {
                    panic!("no switch with both views and an idle modem");
                };
                assert_eq!(op.binding, TWO);
                return (Some(now - dwell), turns);
            }
            if follow && super::follow_lane_timer(timed, true, || !call) {
                next = 0;
            }
        }
        resample = net.deadline_ns().is_some_and(|d| d <= now);
        gap = resample || gap_lasts;
        if resample || next == 0 {
            now += TURN;
            continue;
        }
        now = next;
        while let Step::Rest(wait) = calm.decide(
            now,
            true,
            || {
                let left = net.deadline_ns().unwrap_or(u64::MAX).saturating_sub(now);
                Some(Duration::from_nanos(left))
            },
            mark(0),
        ) {
            now += wait.as_nanos() as u64;
        }
    }
    (None, turns)
}

#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
fn the_end_of_the_packet_dwell_moves_the_lane_without_an_idle_sample() {
    for followed in [false, true] {
        let (before, _) = lane_turns(false, followed, false, false);
        let (after, _) = lane_turns(true, followed, false, false);
        eprintln!("lane after dwell followed={followed} before={before:?} after={after:?}");
        assert!(before.unwrap() >= super::SAMPLE);
        assert!(after.unwrap() <= 30_000_000);
    }
}

#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
fn a_lasting_gap_or_a_call_never_spins_or_moves_the_lane() {
    for (gap, call) in [(true, false), (false, true), (true, true)] {
        for followed in [false, true] {
            let (without, base) = lane_turns(false, followed, gap, call);
            let (moved, turns) = lane_turns(true, followed, gap, call);
            assert!(without.is_none() && moved.is_none());
            // One further turn for each expired timer, none for a call.
            assert!(turns <= base + 3, "{turns} turns instead of {base}");
        }
    }
    for (timed, refused, gap) in [
        (false, true, true),
        (true, false, true),
        (true, true, false),
    ] {
        assert!(!super::follow_lane_timer(timed, refused, || gap));
    }
}
