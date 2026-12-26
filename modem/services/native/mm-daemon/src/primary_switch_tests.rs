//! Synthetic lane and profile records. These tests never open a real port.
use super::*;
use crate::data::Binding;

const OP: Operation = Operation {
    binding: Binding {
        slot: Slot::One,
        generation: 1,
    },
    serial: 3,
};
const LANE: files::Lane = files::Lane {
    slot: Slot::Two,
    want: 0,
    phase: 4,
    fail: 0,
    step: 0,
    switches: 1,
};
const RAW: &str =
    "type=0x06 apn=data.test auth=0x00 user_len=0 pass_len=0 pending=0 set=19 reopen=0\n";

fn view() -> files::Snapshot {
    files::Snapshot {
        selected: Some(Slot::One),
        explicit: Some(Slot::One),
        owner: a22x_network_core::data_owner(Some(LANE), Some(Slot::One)),
        lane: Some(LANE),
        radio_on: true,
        mobile_enabled: true,
        ..Default::default()
    }
}

fn proof(op: Operation, run: u64, lane: files::Lane, raw: &str) -> Option<PrimarySwitch> {
    let selected = files::Apn::new(6, "data.test", "", "").unwrap();
    let template = Template::parse(op.binding, run, raw.as_bytes()).ok()?;
    PrimarySwitch::observe(
        op,
        lane,
        files::Snapshot {
            lane: Some(lane),
            ..view()
        },
        template,
        &selected,
        false,
    )
}

#[test]
fn matching_readback_needs_explicit_sim1_selection_and_a_stable_sim2_lane() {
    assert!(PrimarySwitch::accepts(OP, LANE, view()));
    for case in 0..11 {
        let mut op = OP;
        let mut lane = LANE;
        let mut sample = view();
        match case {
            0 => sample.explicit = None,
            1 => sample.selected = Some(Slot::Two),
            2 => sample.radio_on = false,
            3 => sample.mobile_enabled = false,
            4 => sample.lane = None,
            5 => sample.lane.as_mut().unwrap().switches += 1,
            6 => {
                lane.slot = Slot::One;
                sample.lane = Some(lane);
            }
            7 => {
                lane.want = 1;
                sample.lane = Some(lane);
            }
            8 => op.binding.slot = Slot::Two,
            9 => op.binding.generation = 0,
            _ => op.serial = 0,
        }
        assert!(!PrimarySwitch::accepts(op, lane, sample));
    }
}

#[test]
fn the_same_operation_must_match_after_reserve() {
    let original = || proof(OP, 17, LANE, RAW).unwrap();
    assert!(original().confirms(original()));
    for case in 0..5 {
        let mut op = OP;
        let mut run = 17;
        let mut lane = LANE;
        let mut raw = RAW.to_string();
        match case {
            0 => op.serial += 1,
            1 => op.binding.generation += 1,
            2 => run += 1,
            3 => lane.switches += 1,
            _ => raw = raw.replace("set=19", "set=20"),
        }
        assert!(!original().confirms(proof(op, run, lane, &raw).unwrap()));
    }
}

#[test]
fn apn_change_or_override_does_not_authorize_an_existing_template() {
    for (from, to) in [
        ("type=0x06", "type=0x02"),
        ("data.test", "other.test"),
        ("auth=0x00", "auth=0x80"),
        ("pending=0", "pending=1"),
        ("reopen=0", "reopen=1"),
    ] {
        assert!(proof(OP, 17, LANE, &RAW.replace(from, to)).is_none());
    }
    let template = Template::parse(OP.binding, 17, RAW.as_bytes()).unwrap();
    let manual = files::Apn::new(6, "data.test", "u", "").unwrap();
    assert!(PrimarySwitch::observe(OP, LANE, view(), template, &manual, false).is_none());
}

#[test]
fn service_switch_and_template_share_the_operation_without_claiming_a_connected_bearer() {
    use a22x_data_service as service;
    let b = OP.binding;
    let peer = Binding {
        slot: Slot::Two,
        generation: 4,
    };
    let mut service = service::Service::default();
    for owner in [b, peer] {
        let _ = service.bind(owner).unwrap();
    }
    let state = |time| {
        let sample = view();
        let files = service::Files {
            lane: sample.lane,
            owner: sample.owner,
            selected: sample.selected,
            explicit: sample.explicit,
            radio_on: true,
            mobile_enabled: true,
            now_ns: time,
            monotonic_ms: time / 1_000_000,
            ..Default::default()
        };
        let lines = [b, peer].map(|owner| {
            let mut line = service::Line::new(owner);
            line.ready = true;
            line.present = true;
            line.visible = true;
            line.state = 8;
            line.unlock_required = 1;
            line.modem.device_id = service::DEVICE_IDS[owner.slot as usize].into();
            Some(line)
        });
        service::Snapshot { files, lines }
    };
    let time = 2_000_000_000;
    let update = service.observe(b, time, state(time)).unwrap();
    assert!(update.effects.is_empty());
    let mut update = service.confirm(b, time, state(time), None).unwrap();
    assert_eq!(update.effects.len(), 1);
    let service::Effect::Switch { op, from } = update.effects.pop().unwrap() else {
        panic!("wrong data action")
    };
    assert_eq!(service.pending(), Some(op));
    let proposed = proof(op, 17, from, RAW).unwrap();
    assert!(proposed.confirms(proof(op, 17, from, RAW).unwrap()));
    assert!(!service.projection(b).unwrap().config.connected());
    assert!(!service.projection(peer).unwrap().config.connected());
    let _ = service
        .complete(op, time, service::Outcome::Unknown, state(time))
        .unwrap();
    assert_eq!(service.uncertain(), Some(op));
    let future = time + 180_000_000_000;
    let update = service.confirm(b, future, state(future), None).unwrap();
    assert!(update.effects.is_empty());
    assert_eq!(service.uncertain(), Some(op));
    assert!(!service.projection(b).unwrap().config.connected());
}

#[test]
fn a_default_return_is_not_a_reversible_profile_installation() {
    use a22x_n084_io::{apn_idle, ApnSet};

    let blank = "type=0x06 apn= auth=0x00 user_len=0 pass_len=0 pending=0 set=0 reopen=0\n";
    let original = || proof(OP, 17, LANE, blank).unwrap();
    assert!(original().template.control.network_default());
    assert!(original().confirms(original()));
    // A separate SET would advance the device-wide revision. Neither
    // writing a blank sentinel nor accepting a blank at a nonzero revision
    // is part of the current transport contract.
    for name in ["", "-"] {
        assert!(ApnSet::new(6, name, false).is_err());
    }
    let restored = blank.replace("set=0", "set=2");
    assert!(apn_idle(restored.as_bytes()).is_none());
    assert!(Template::parse(OP.binding, 17, restored.as_bytes()).is_err());

    // The next card may select a different verified APN. It cannot inherit
    // the old return ticket, or approve an anonymous but mismatching name.
    let mut replacement = OP;
    replacement.binding.generation += 1;
    let fresh = proof(replacement, 17, LANE, blank).unwrap();
    assert!(!original().confirms(fresh));
    let retained = RAW.replace("apn=", "apn=old.").replace("set=19", "set=1");
    assert_eq!(apn_idle(retained.as_bytes()), Some(1));
    assert!(proof(replacement, 17, LANE, &retained).is_none());
}

#[test]
fn primary_session_requires_an_unchanged_credential_free_selection() {
    let blank = "type=0x06 apn= auth=0x00 user_len=0 pass_len=0 pending=0 set=0 reopen=0\n";
    let observe = |kind, name, user, pass| {
        let selected = files::Apn::new(kind, name, user, pass).unwrap();
        let template = Template::parse(OP.binding, 17, blank.as_bytes()).unwrap();
        PrimarySwitch::observe(OP, LANE, view(), template, &selected, false)
    };
    let original = || proof(OP, 17, LANE, blank).unwrap();
    assert!(proof(OP, 17, LANE, RAW).unwrap().profile.is_none());
    assert!(original().confirmed(original()).unwrap().profile.is_some());
    for (kind, name) in [(6, "other.test"), (5, "data.test"), (2, "data.test")] {
        assert!(!original().confirms(observe(kind, name, "", "").unwrap()));
    }
    for (name, user, pass) in [
        ("a..b", "", ""),
        ("data.test", "u", ""),
        ("data.test", "", "p"),
    ] {
        assert!(observe(6, name, user, pass).is_none());
    }
}
