//! A preferred SIM can change while a call is in progress. The CP transport
//! must never use that preference to withdraw somebody else's call list.
#[path = "ownership/common.rs"]
mod common;
use a22x_ims_group_driver::{
    self as group, cp, worker::Slot, Binding, Driver, Error, Output, PlanControl, Voice,
};
use common::*;

fn pairs() -> [(Binding, Binding); 2] {
    let a = Binding {
        slot: Slot::One,
        generation: 2,
    };
    let b = Binding {
        slot: Slot::Two,
        generation: 3,
    };
    [(a, b), (b, a)]
}

#[test]
fn reject_cross_slot_or_retired_profile_before_handoff() {
    for (owner, other) in pairs() {
        for wrong in [
            other,
            Binding {
                generation: owner.generation + 1,
                ..owner
            },
        ] {
            let profile = profile(wrong);
            let mut port = Executor::new(owner);
            let trace = port.trace.clone();
            assert!(matches!(
                PlanControl::new(owner, DIALOG, LOCAL, &profile, &mut port),
                Err(Error::Stale)
            ));
            assert_eq!(trace.borrow().reservations, 0);
            assert_eq!(trace.borrow().packets, 0);
        }
    }
}

#[test]
fn a_new_owner_or_dialog_cannot_dismiss_an_earlier_notification() {
    for (owner, other) in pairs() {
        let profile = profile(owner);
        let mut port = Executor::new(owner);
        let advertised = port.current.clone();
        let trace = port.trace.clone();
        let mut io = PlanControl::new(owner, DIALOG, LOCAL, &profile, &mut port).unwrap();
        let (mut driver, _) =
            Driver::new_planned(owner, DIALOG, 1, config(), primary(owner), &mut io).unwrap();
        for wrong in [
            (other, DIALOG),
            (owner, DIALOG + 1),
            (
                Binding {
                    generation: owner.generation + 1,
                    ..owner
                },
                DIALOG,
            ),
        ] {
            for change_port in [false, true] {
                let (binding, dialog) = if change_port {
                    advertised.set(wrong);
                    (owner, DIALOG)
                } else {
                    advertised.set((owner, DIALOG));
                    wrong
                };
                assert!(matches!(
                    driver.step_planned(binding, dialog, 1, control(&Voice::Quit), &mut io),
                    Err(Error::Stale)
                ));
                assert_eq!(trace.borrow().reservations, 0);
                assert_eq!(trace.borrow().packets, 0);
                assert!(!driver.done() && !io.blocked());
            }
        }
        advertised.set((owner, DIALOG));
        let out = driver
            .step_planned(owner, DIALOG, 1, control(&Voice::Quit), &mut io)
            .unwrap();
        assert!(driver.done() && !io.blocked());
        assert!(
            matches!(out.as_slice(),[Output::Line(a),Output::Line(b)] if a=="multi 1-41 ended local" && b=="multi done")
        );
        let trace = trace.borrow();
        assert_eq!(
            trace
                .steps
                .iter()
                .filter(|(_, cmd)| *cmd == cp::Command::CallList)
                .count(),
            1
        );
        assert!(trace
            .steps
            .iter()
            .all(|(t, _)| t.binding == owner && t.dialog == DIALOG));
    }
}

#[test]
fn owner_change_or_unknown_release_never_submits_a_clear_or_retries() {
    for (owner, other) in pairs() {
        for fault in 0..3 {
            let profile = profile(owner);
            let mut port = Executor::new(owner);
            match fault {
                0 => port.on_reserve = Some(other),
                1 => port.on_completion = Some(other),
                _ => port.uncertain = true,
            }
            let trace = port.trace.clone();
            let mut io = PlanControl::new(owner, DIALOG, LOCAL, &profile, &mut port).unwrap();
            let (mut driver, _) =
                Driver::new_planned(owner, DIALOG, 1, config(), primary(owner), &mut io).unwrap();
            let result = driver
                .step_planned(owner, DIALOG, 1, control(&Voice::Quit), &mut io)
                .unwrap();
            assert!(driver.done() && io.blocked());
            assert!(matches!(
                result.last(),
                Some(Output::Failed {
                    serial: DIALOG,
                    uncertain: true,
                    ..
                })
            ));
            assert!(io.fault().is_some_and(|f| f.uncertain));
            assert!(matches!(
                driver.step_planned(owner, DIALOG, 2, control(&Voice::Quit), &mut io),
                Err(Error::Stale | Error::WrongState)
            ));
            let trace = trace.borrow();
            assert_eq!(trace.reservations, 1);
            assert_eq!(trace.packets, 1);
            // Strict stop has three different, single-use cleanup steps.
            // An unknown verdict must not start another plan.
            let steps: Vec<_> = trace.steps.iter().map(|(_, cmd)| *cmd).collect();
            if fault == 0 {
                assert!(steps.is_empty());
            } else {
                assert_eq!(
                    steps,
                    [
                        cp::Command::Media,
                        cp::Command::Channel,
                        cp::Command::Activity
                    ]
                );
            }
            assert!(trace
                .steps
                .iter()
                .all(|(ticket, cmd)| ticket.binding == owner && *cmd != cp::Command::CallList));
        }
    }
}
