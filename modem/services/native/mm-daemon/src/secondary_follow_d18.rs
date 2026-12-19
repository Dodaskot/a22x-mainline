// SPDX-License-Identifier: GPL-2.0-or-later
// Run the MM timer and both handoff checks. The injected retirement sink
// and delivery sink log only calls. No new power policy or device is used.
fn reference_edge(
    owner: &mut AutomaticSecond,
    event: Primary,
    variant: d18::Edge,
    number: u64,
    log: &mut Vec<String>,
) -> Timer {
    let serial = event.attempt.serial;
    let at = event.obs.boot_ns;
    let update = owner
        .flight_changed(AUTH, event, |run, effects| {
            assert_eq!(run, RUN);
            assert!(effects.clear_registration && effects.stop_receivers);
            if variant != d18::Edge::NoProfile {
                log.push("interrupt".into());
            }
            if variant != d18::Edge::NoLine {
                log.push("stop_receivers".into());
                if variant != d18::Edge::WithoutInbox {
                    log.push("close".into());
                }
            }
            true
        })
        .unwrap();
    assert!(!update.effects.stop_receivers && !update.effects.clear_registration);
    let timer = owner.timer().unwrap().clone();
    // Rust uses global MM serials. The saved trace counts only flight edges.
    assert_eq!(timer.0.due.edge, serial);
    assert_eq!(update.effects.follow, Some(timer.0.due));
    log.push(format!("timer={}:{}", timer.at_ns() - at, number));
    timer
}

fn reference_sample(
    case: d18::Follow,
    dispatch: bool,
    mut owner: Binding,
    power: Power,
    at: Observation,
) -> Result<Check> {
    use d18::Follow::*;
    if case == ReadFailed {
        return Err(Error::Protocol);
    }
    if case == MissingGeneration {
        owner.generation = 0;
    }
    let mut auth = AUTH;
    if case == NoOwner || dispatch && case == SecondOwnerLost {
        auth.owns_name = false;
    }
    let mut awake = power == Power::On;
    if case == MarkerChanged || dispatch && case == SecondMarkerChanged {
        awake = !awake;
    }
    let raw = if case == NoPort || dispatch && case == SecondPortLost {
        STATUS.replace("d17c_ready=1", "d17c_ready=0")
    } else {
        STATUS.to_owned()
    };
    Check::checked(auth, owner, RUN, at, Some(awake), raw.as_bytes())
}

fn reference_follow(
    case: d18::Follow,
    owner: &mut AutomaticSecond,
    work: &mut Work,
    old: &Timer,
    log: &mut Vec<String>,
) {
    let current = owner.timer().unwrap().clone();
    let timer = if case == d18::Follow::Replaced {
        old
    } else {
        &current
    };
    let at = later(current.0.confirmed.boot_ns - OBS.boot_ns + case.age());
    let binding = owner.radio.binding(Slot::Two).unwrap();
    let check = |dispatch| reference_sample(case, dispatch, binding, current.0.power, at);
    let result = owner.follow(work, timer, at.boot_ns, |_| check(false));
    if case == d18::Follow::Replaced {
        assert!(result.is_err());
        assert!(Arc::ptr_eq(&owner.timer().unwrap().0, &current.0));
        return;
    }
    assert!(owner.timer().is_none() && owner.radio.service.pending_follow().is_none());
    assert!(owner.follow(work, timer, at.boot_ns, |_| panic!()).is_err());
    let Ok(update) = result else { return };
    let attempt = decision(update);
    let delivery = owner.dispatch_follow(
        work,
        attempt,
        |_| check(true),
        |_, actual| {
            assert_eq!(actual, attempt);
            log.push(
                if actual.power == Power::Off {
                    "off"
                } else {
                    "on"
                }
                .into(),
            );
            Ok(if case == d18::Follow::SinkFailed {
                Delivery::Unknown
            } else {
                Delivery::Written
            })
        },
    );
    assert!(owner
        .dispatch_follow(work, attempt, |_| panic!(), |_, _| panic!())
        .is_err());
    if matches!(delivery, Ok(Delivery::Unknown)) {
        let held = owner
            .radio
            .complete(AUTH, attempt, at, Outcome::Unknown, 0)
            .unwrap();
        assert!(held.effects.uncertain.is_some());
    }
}

#[test]
fn flight_and_follow_against_the_frozen_d18_column() {
    use d18::{Case, Edge, Follow};
    let table = include_str!("../../../profile-primary/tests/second_owner/expected.tsv");
    let all = d18::cases();
    assert_eq!((all.len(), table.lines().count()), (94, 94));
    let mut counts = [0; 2];
    for (case, line) in all.into_iter().zip(table.lines()) {
        let mut fields = line.split('\t');
        assert_eq!(fields.next().unwrap(), case.name());
        let expected = fields.next().unwrap();
        let variant = match case {
            Case::Flight(edge) => edge,
            Case::Follow(_) => Edge::Confirm,
            _ => continue,
        };
        let mut log = Vec::new();
        let (mut owner, mut work, p) = primary(true, true);
        let first = reference_edge(&mut owner, p, variant, 1, &mut log);
        owner.radio.bind(AUTH, SECOND).unwrap();
        let second = variant == Edge::Reverse
            || matches!(case, Case::Follow(Follow::Reverse | Follow::Replaced));
        let (number, binding) = if second {
            let p = reverse(&mut owner, &mut work);
            let next = reference_edge(&mut owner, p, variant, 2, &mut log);
            assert_eq!(next.at_ns(), first.at_ns() + 1);
            let two = Binding { generation: 3, ..B };
            owner.radio.bind(AUTH, two).unwrap();
            (2, two)
        } else {
            (1, SECOND)
        };
        if let Case::Follow(callback) = case {
            counts[1] += 1;
            *work.io().unwrap() = Transport::interface_fixture(binding).0;
            log.clear();
            reference_follow(callback, &mut owner, &mut work, &first, &mut log);
        } else {
            counts[0] += 1;
        }
        let pending = owner.timer().map(|t| d18::NOW + (t.at_ns() - OBS.boot_ns));
        assert_eq!(
            d18::flight(&log, number, pending),
            expected,
            "{}",
            case.name()
        );
    }
    assert_eq!(counts, [6, 15]);
}
