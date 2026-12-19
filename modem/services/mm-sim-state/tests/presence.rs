// SPDX-License-Identifier: MIT
mod support;
use a22x_mm_sim_state::{PresenceEffect::*, *};
use support::*;

fn inventory(calls: &[CallAtWithdrawal]) -> PresenceResources<'_> {
    PresenceResources {
        sim_linked: true,
        sim_registered: true,
        modem_interfaces: 2,
        registrations: 3,
        secondary_data: true,
        outbox: true,
        multi_active_or_draining: true,
        authority: true,
        calls,
    }
}

#[test]
fn startup_announces_only_a_fully_exported_modem() {
    for fail in [
        None,
        Some(ExportSim),
        Some(ExportBearer),
        Some(ExportModem(1)),
    ] {
        let mut s = State::default();
        let mut log = vec![];
        let mut objects = inventory(&[]);
        objects.sim_registered = false;
        let (updates, result) = s
            .set_present(true, Some(14))
            .unwrap()
            .apply(objects, |item| {
                log.push(item);
                if Some(item) == fail {
                    Err(Error::Aborted)
                } else {
                    Ok(())
                }
            });
        assert!(updates.is_empty());
        if let Some(item) = fail {
            assert_eq!(log.last(), Some(&item));
            assert_eq!(result, Err(Error::Aborted));
            assert!(!log.contains(&SetVisible(true)));
        } else {
            result.unwrap();
            assert_eq!(
                log,
                [
                    RestoreModes(14),
                    ExportSim,
                    ExportBearer,
                    ExportModem(0),
                    ExportModem(1),
                    SetVisible(true),
                    InterfacesAdded
                ]
            );
        }
        let (_, result) = s
            .set_present(true, Some(6))
            .unwrap()
            .apply(inventory(&[]), |_| panic!());
        result.unwrap();
    }
}

#[test]
fn restore_refusal_and_unsettled_outcome_are_distinct() {
    for reason in [Error::Rejected, Error::InProgress, Error::Stale] {
        let mut s = State::default();
        let mut log = vec![];
        let (_, result) = s
            .set_present(true, Some(2))
            .unwrap()
            .apply(inventory(&[]), |item| {
                log.push(item);
                if item == RestoreModes(2) {
                    Err(reason)
                } else {
                    Ok(())
                }
            });
        if reason == Error::Rejected {
            result.unwrap();
            assert_eq!(
                log,
                [
                    RestoreModes(2),
                    ExportBearer,
                    ExportModem(0),
                    ExportModem(1),
                    SetVisible(true),
                    InterfacesAdded
                ]
            );
        } else {
            assert_eq!(result, Err(reason));
            assert_eq!(log, [RestoreModes(2)]);
        }
    }
}

#[test]
fn down_orders_side_effects_and_keeps_withdrawals_even_on_failure() {
    for pending in [false, true] {
        for fault in [false, true] {
            let mut s = State::default();
            let one = start(&mut s, Slot::One);
            let two = start(&mut s, Slot::Two);
            let calls = [
                CallAtWithdrawal::Ended,
                CallAtWithdrawal::Active,
                CallAtWithdrawal::Volte {
                    hangup_pending: pending,
                },
            ];
            let mut log = vec![];
            let (updates, result) =
                s.set_present(false, None)
                    .unwrap()
                    .apply(inventory(&calls), |item| {
                        log.push(item);
                        if fault && item == RefreshAudio {
                            Err(Error::Rejected)
                        } else {
                            Ok(())
                        }
                    });
            assert_eq!(
                updates
                    .iter()
                    .filter_map(|u| u.need_withdraw)
                    .collect::<Vec<_>>(),
                [one.owner, two.owner]
            );
            let mut expected = vec![
                ResetMms,
                ForgetNetwork,
                WithdrawInternet,
                WithdrawSecondary,
                ClearAlias,
                AbortOutbox,
                ClearCircuitState,
                DropMulti,
                FinishMulti,
                Terminate {
                    index: 1,
                    reason: 6,
                },
                ClearVolte(2),
            ];
            if !pending {
                expected.push(HangupVolte(2));
            }
            expected.extend([
                Terminate {
                    index: 2,
                    reason: 6,
                },
                RefreshAudio,
            ]);
            if fault {
                assert_eq!(result, Err(Error::Rejected));
            } else {
                result.unwrap();
                expected.extend([
                    SetVisible(false),
                    WithdrawAuthority(Slot::One),
                    WithdrawAuthority(Slot::Two),
                    InterfacesRemoved,
                    UnexportSim,
                    Unregister(0),
                    Unregister(1),
                    Unregister(2),
                ]);
            }
            assert_eq!(log, expected);
            log.clear();
            let (updates, result) =
                s.set_present(false, None)
                    .unwrap()
                    .apply(PresenceResources::default(), |item| {
                        log.push(item);
                        Ok(())
                    });
            result.unwrap();
            assert!(updates.is_empty());
            assert_eq!(log, [ResetMms, ForgetNetwork, WithdrawInternet, ClearAlias]);
        }
    }
}
