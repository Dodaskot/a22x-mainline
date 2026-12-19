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
