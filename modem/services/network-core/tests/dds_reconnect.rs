pub mod support;
use a22x_network_core::{
    dds::{
        executor::{Authorization, Preference, Recovery, Report, Scope},
        reconnect::{Phase, Planner, Survey, Witness},
        Stop, LTE, NR,
    },
    nm::{Connection, Read, Value},
    Binding, Error, FinalRead, Lane, Operation, Outcome, Slot, PORTS,
};
use support::{Fixture, ACTIVE, DEVICE, OWNER, PROFILE};

const NEXT: &str = "/org/freedesktop/NetworkManager/ActiveConnection/5";
const FIRST: u64 = 10_000_000_000;
const PLAN: u64 = FIRST + 4_000_000_000;
const UP: u64 = PLAN + 581_000_000;
const EXPIRES: u64 = UP + 10_000_000_000;

fn witness(slot: Slot, when: u64) -> Witness {
    let cards = Slot::ALL.map(|slot| Binding {
        slot,
        generation: 1,
    });
    Witness {
        scope: Scope {
            boot: 3,
            owner: 5,
            serial: 8,
            cards,
            selected: Some(slot),
            lane: Lane {
                slot,
                phase: 5,
                step: 0,
                want: 0,
                fail: 0,
                switches: 1,
            },
            previous_down: Some(cards[1 - slot as usize]),
            foreign_pending: false,
            preference: Preference::Known {
                common: Some(NR),
                per_slot: [None; 2],
            },
            authorization: Authorization::Apply,
            now_ns: when,
        },
        card_epoch: 11,
        card_event: 14,
        nm_epoch: 16,
        consent_until_ns: EXPIRES,
        data_enabled: true,
        pdn: 5,
        mm_state: if when == PLAN { 8 } else { 11 },
        bearer: when != PLAN,
    }
}

fn report(slot: Slot) -> Report {
    let mut original = [Some(NR); 2];
    original[slot as usize] = Some(LTE);
    let mut verified = original;
    verified.swap(0, 1);
    Report {
        original,
        verified,
        stop: Stop::Complete,
        recovery: Recovery::None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fault {
    None,
    Low,
    Duplicate,
    InactiveAuto,
    ChangedSecond,
    ChangedEnd,
    Version,
    ForeignOwner,
    StaleId,
    OtherDevice,
    NoProfile,
}

fn survey<T>(slot: Slot, when: u64, fault: Fault, visit: impl FnOnce(Survey<'_>) -> T) -> T {
    let mut f = Fixture::new(slot);
    f.state = if when == PLAN { 30 } else { 100 };
    f.stage = 2;
    match fault {
        Fault::ForeignOwner => f.owner = ":1.55",
        Fault::Version => {
            f.version += 1;
            f.rechecked = f.version;
        }
        Fault::StaleId => f.sim = ["a22x-slot2", "a22x-slot1"][slot as usize],
        Fault::OtherDevice => f.id = "other",
        _ => (),
    }
    f.read(|raw| {
        let mut props = raw.devices[0].props.to_vec();
        let mut root = raw.root.to_vec();
        let mut active = raw.active.to_vec();
        let path = if when == UP { NEXT } else { ACTIVE };
        let paths = [path];
        if let Some(item) = active.first_mut() {
            item.path = path;
            root.iter_mut()
                .find(|(k, _)| *k == "ActiveConnections")
                .unwrap()
                .1 = Value::Paths(&paths);
            props
                .iter_mut()
                .find(|(k, _)| *k == "ActiveConnection")
                .unwrap()
                .1 = Value::Object(path);
        }
        if fault == Fault::InactiveAuto {
            props
                .iter_mut()
                .find(|(k, _)| *k == "Autoconnect")
                .unwrap()
                .1 = Value::Bool(false);
        }
        let mut device = raw.devices[0];
        device.props = &props;
        let mut fields = raw.connection.sections.to_vec();
        let ipv4 = [
            ("method", Value::Text("auto")),
            (
                "route-metric",
                Value::I64(if fault == Fault::Low { 1041 } else { 1040 }),
            ),
        ];
        fields.push(("ipv4", &ipv4));
        let profile = Connection {
            sections: &fields,
            ..raw.connection
        };
        let profiles = [
            profile,
            Connection {
                path: "/org/freedesktop/NetworkManager/Settings/8",
                ..profile
            },
        ];
        let count = match fault {
            Fault::Duplicate => 2,
            Fault::NoProfile => 0,
            _ => 1,
        };
        let first = Read {
            root: &root,
            devices: &[device],
            active: &active,
            connection: profile,
            ..raw
        };
        let mut second = first;
        if fault == Fault::ChangedSecond {
            second.connection.version += 1;
        }
        let end = FinalRead {
            owner: f.owner,
            path: PROFILE,
            version: f.version + u64::from(fault == Fault::ChangedEnd),
            device: DEVICE,
            props: &props,
        };
        visit(Survey {
            profiles: &profiles[..count],
            first,
            second,
            end,
            modem: f.modem(),
            roaming: false,
        })
    })
}

fn remember(slot: Slot) -> Planner {
    survey(slot, FIRST, Fault::None, |s| {
        Planner::remember(slot, FIRST, witness(slot, FIRST), s)
    })
    .unwrap()
}

fn plan(p: &mut Planner, slot: Slot) -> Operation {
    survey(slot, PLAN, Fault::None, |s| {
        let a = p.plan(PLAN, report(slot), witness(slot, PLAN), s).unwrap();
        assert_eq!(a.owner, OWNER);
        assert_eq!(a.device, DEVICE);
        assert_eq!(a.version, 2);
        assert_eq!(a.target.interface, PORTS[slot as usize]);
        assert_eq!(a.target.path, Some(PROFILE));
        assert_eq!(a.op.binding.slot, slot);
        a.op
    })
}

fn cannot_repeat(p: &mut Planner, slot: Slot) {
    survey(slot, PLAN, Fault::None, |s| {
        assert_eq!(
            p.plan(PLAN, report(slot), witness(slot, PLAN), s).err(),
            Some(Error::WrongState)
        );
    })
}

#[test]
fn one_exact_profile_then_independent_nm_mm_and_bearer_confirmation() {
    for slot in Slot::ALL {
        let mut p = remember(slot);
        let op = plan(&mut p, slot);
        cannot_repeat(&mut p, slot);
        assert_eq!(p.phase(), Phase::Pending);
        p.completed(op, PLAN + 1, Outcome::Confirmed).unwrap();
        assert_eq!(p.phase(), Phase::AwaitingProof);
        cannot_repeat(&mut p, slot);
        let mut up = witness(slot, UP);
        if slot == Slot::Two {
            up.scope.cards[1].generation = 2;
        }
        let new = survey(slot, UP, Fault::None, |s| p.confirm(UP, up, s)).unwrap();
        assert_eq!(new, up.scope.cards[slot as usize]);
        assert_eq!(p.phase(), Phase::Confirmed(new));
        cannot_repeat(&mut p, slot);
    }
}

#[test]
fn unmapped_or_ambiguous_gnome_profile_never_activates() {
    let slot = Slot::Two;
    for fault in [
        Fault::Low,
        Fault::Duplicate,
        Fault::InactiveAuto,
        Fault::ChangedSecond,
        Fault::ChangedEnd,
        Fault::StaleId,
        Fault::OtherDevice,
        Fault::NoProfile,
    ] {
        assert!(survey(slot, FIRST, fault, |s| Planner::remember(
            slot,
            FIRST,
            witness(slot, FIRST),
            s
        ))
        .is_err());
    }
    for fault in [
        Fault::Low,
        Fault::Duplicate,
        Fault::InactiveAuto,
        Fault::ChangedSecond,
        Fault::ChangedEnd,
        Fault::Version,
        Fault::ForeignOwner,
        Fault::StaleId,
        Fault::OtherDevice,
        Fault::NoProfile,
    ] {
        let mut p = remember(slot);
        survey(slot, PLAN, fault, |s| {
            assert!(p.plan(PLAN, report(slot), witness(slot, PLAN), s).is_err())
        });
        cannot_repeat(&mut p, slot);
    }
}

#[test]
fn scope_or_permission_drift_cancels_the_single_opportunity() {
    let slot = Slot::Two;
    let changes: &[fn(&mut Witness)] = &[
        |w| w.scope.boot += 1,
        |w| w.scope.owner += 1,
        |w| w.scope.serial += 1,
        |w| w.scope.cards[1].generation += 1,
        |w| w.scope.cards[0].generation += 1,
        |w| w.scope.lane.switches += 1,
        |w| w.scope.lane.phase = 4,
        |w| w.scope.selected = Some(Slot::One),
        |w| w.scope.foreign_pending = true,
        |w| w.scope.now_ns = FIRST,
        |w| w.scope.authorization = Authorization::Inspect,
        |w| w.card_epoch += 1,
        |w| w.card_event += 1,
        |w| w.nm_epoch += 1,
        |w| w.consent_until_ns = PLAN,
        |w| w.data_enabled = false,
        |w| w.pdn = 4,
        |w| w.mm_state = 11,
        |w| w.bearer = true,
    ];
    for change in changes {
        let mut p = remember(slot);
        let mut down = witness(slot, PLAN);
        change(&mut down);
        survey(slot, PLAN, Fault::None, |s| {
            assert!(p.plan(PLAN, report(slot), down, s).is_err())
        });
        cannot_repeat(&mut p, slot);
    }
}

#[test]
fn only_the_verified_mode_swap_and_real_nm_disconnection_qualify() {
    let slot = Slot::Two;
    let changes: &[fn(&mut Report)] = &[
        |r| r.stop = Stop::Uncertain,
        |r| r.stop = Stop::AlreadyCorrect,
        |r| r.recovery = Recovery::Manual,
        |r| r.original = [Some(LTE); 2],
        |r| r.verified = [Some(NR); 2],
        |r| r.verified.swap(0, 1),
    ];
    for change in changes {
        let mut p = remember(slot);
        let mut result = report(slot);
        change(&mut result);
        survey(slot, PLAN, Fault::None, |s| {
            assert!(p.plan(PLAN, result, witness(slot, PLAN), s).is_err())
        });
    }
    let mut p = remember(slot);
    survey(slot, FIRST, Fault::None, |s| {
        assert!(p.plan(PLAN, report(slot), witness(slot, PLAN), s).is_err())
    });
}

#[test]
fn no_retry_after_unknown_rejected_late_or_interrupted_activation() {
    let slot = Slot::Two;
    for result in [Outcome::Rejected, Outcome::Unknown, Outcome::Confirmed] {
        let mut p = remember(slot);
        let op = plan(&mut p, slot);
        let mut foreign = op;
        foreign.serial += 1;
        assert_eq!(p.completed(foreign, PLAN + 1, result), Err(Error::Stale));
        assert_eq!(p.phase(), Phase::Pending);
        if result == Outcome::Confirmed {
            assert_eq!(
                p.completed(op, PLAN + 5_000_000_000, result),
                Err(Error::Timeout)
            );
        } else {
            p.completed(op, PLAN + 1, result).unwrap();
        }
        assert_eq!(
            p.phase(),
            if result == Outcome::Rejected {
                Phase::Stopped
            } else {
                Phase::Uncertain
            }
        );
        cannot_repeat(&mut p, slot);
    }
    let mut p = remember(slot);
    let _ = plan(&mut p, slot);
    p.interrupt();
    assert_eq!(p.phase(), Phase::Uncertain);
    cannot_repeat(&mut p, slot);
}

#[test]
fn authority_advance_requires_a_new_physical_and_profile_witness() {
    let slot = Slot::Two;
    let changes: &[fn(&mut Witness)] = &[
        |w| w.scope.now_ns = PLAN,
        |w| w.scope.boot += 1,
        |w| w.card_epoch += 1,
        |w| w.card_event += 1,
        |w| w.scope.owner += 1,
        |w| w.scope.cards[0].generation += 1,
        |w| w.mm_state = 8,
        |w| w.bearer = false,
    ];
    for change in changes {
        let mut p = remember(slot);
        let op = plan(&mut p, slot);
        p.completed(op, PLAN + 1, Outcome::Confirmed).unwrap();
        let mut up = witness(slot, UP);
        up.scope.cards[1].generation = 2;
        change(&mut up);
        assert!(survey(slot, UP, Fault::None, |s| p.confirm(UP, up, s)).is_err());
        cannot_repeat(&mut p, slot);
    }
    for (time, fault) in [
        (FIRST, Fault::None),
        (UP, Fault::Version),
        (UP, Fault::ForeignOwner),
        (UP, Fault::Duplicate),
    ] {
        let mut p = remember(slot);
        let op = plan(&mut p, slot);
        p.completed(op, PLAN + 1, Outcome::Unknown).unwrap();
        assert!(survey(slot, time, fault, |s| p.confirm(UP, witness(slot, UP), s)).is_err());
        cannot_repeat(&mut p, slot);
    }
}

#[test]
fn rejected_final_evidence_cannot_be_replaced_by_an_older_authority() {
    let slot = Slot::Two;
    let mut p = remember(slot);
    let op = plan(&mut p, slot);
    p.completed(op, PLAN + 1, Outcome::Confirmed).unwrap();
    let mut newer = witness(slot, UP);
    newer.scope.cards[1].generation = 2;
    assert!(survey(slot, UP, Fault::Version, |s| p.confirm(UP, newer, s)).is_err());
    assert_eq!(p.phase(), Phase::Uncertain);
    let mut older = witness(slot, UP);
    older.scope.now_ns += 1;
    assert_eq!(
        survey(slot, UP, Fault::None, |s| p.confirm(UP + 1, older, s)),
        Err(Error::Stale)
    );
    cannot_repeat(&mut p, slot);
    newer.scope.now_ns += 2;
    assert_eq!(
        survey(slot, UP, Fault::None, |s| p.confirm(UP + 2, newer, s)),
        Ok(newer.scope.cards[1])
    );
}
