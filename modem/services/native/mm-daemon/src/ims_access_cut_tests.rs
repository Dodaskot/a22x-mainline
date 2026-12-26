// SPDX-License-Identifier: GPL-2.0-or-later
use super::*;
use a22x_ims_line_native::access::lifecycle::{Services, Usage};
use a22x_ims_line_native::{
    access::{
        Assigned, Calls, Choice, Destination, Installed, Media, Sample, Selector, Uplink, Work,
    },
    Line as ImsLine, Scope,
};
use a22x_ims_runtime::Phase;
use a22x_telephony::subscription::LineState;
use std::net::IpAddr;
use std::num::NonZeroU32;

fn nz(n: u64) -> NonZeroU64 {
    NonZeroU64::new(n).unwrap()
}

fn evidence(slot: Slot) -> Evidence {
    let owner = Binding {
        slot,
        generation: 1,
    };
    let home = Home::new(if slot == Slot::One { "34512" } else { "001001" }).unwrap();
    Evidence {
        line: Line {
            owner,
            state: LineState::Searching,
        },
        home,
        worker_idle: true,
        cellular_absent: Some(true),
        policy: Policy {
            owner,
            home,
            epoch: nz(2),
            wifi: Some(WifiProfile {
                ims_pdn: Some(true),
                wifi_enabled: Some(true),
                wifi_services: Services {
                    mmtel: Some(true),
                    smsip: None,
                },
                usage: Usage::Home,
            }),
            enabled: true,
            carrier: Some(true),
            provisioned: Some(true),
            location_allowed: Some(true),
        },
    }
}

fn running(owner: Binding) -> Process {
    Process {
        owner,
        worker: 3,
        phase: Phase::Running,
        ready: true,
        registered: true,
        registration: Some(5),
    }
}

#[test]
fn no_provider_cannot_authorize_iwlan_or_infer_cellular_loss() {
    for slot in Slot::ALL {
        let b = evidence(slot).line.owner;
        let absent = project(slot, Some(b), None, None, None).unwrap();
        assert_eq!(absent.cellular, Cellular::Unknown);
        assert!(absent.permit.is_none());
        let present = project(slot, Some(b), Some(running(b)), Some((b, 3)), None).unwrap();
        assert_eq!(present.cellular, Cellular::Registered);
        assert!(present.permit.is_none());
        assert!(project(slot, None, None, None, None).is_none());
        assert!(project(
            slot,
            Some(Binding {
                slot,
                generation: 0
            }),
            None,
            None,
            None
        )
        .is_none());
    }
}

#[test]
fn running_worker_and_grant_must_match_the_active_card() {
    for slot in Slot::ALL {
        let proof = evidence(slot);
        let b = proof.line.owner;
        let stale = Binding { generation: 2, ..b };
        for phase in [
            Phase::Starting,
            Phase::Running,
            Phase::Stopping,
            Phase::Terminating,
            Phase::Killing,
            Phase::Exited,
        ] {
            for bits in 0..128 {
                let mut p = running(b);
                p.phase = phase;
                if bits & 1 != 0 {
                    p.owner = stale;
                }
                if bits & 2 != 0 {
                    p.worker = 0;
                }
                if bits & 4 != 0 {
                    p.ready = false;
                }
                if bits & 8 != 0 {
                    p.registered = false;
                }
                if bits & 16 != 0 {
                    p.registration = None;
                }
                if bits & 32 != 0 {
                    p.registration = Some(0);
                }
                let selected = if bits & 64 != 0 { stale } else { b };
                let expected = if phase == Phase::Running && bits == 0 {
                    Cellular::Registered
                } else {
                    Cellular::Unknown
                };
                for extra in [None, Some(proof)] {
                    let s = project(slot, Some(b), Some(p), Some((selected, 3)), extra).unwrap();
                    assert_eq!(s.cellular, expected);
                }
            }
        }
        for (p, r) in [(Some(running(b)), None), (None, Some((b, 3)))] {
            let line = project(slot, Some(b), p, r, Some(proof)).unwrap();
            assert_eq!(line.cellular, Cellular::Unknown);
        }
    }
}

#[test]
fn current_unlocked_sim_home_and_subscription_are_required() {
    for slot in Slot::ALL {
        for missing in 0..15 {
            let mut proof = evidence(slot);
            let b = proof.line.owner;
            match missing {
                0 => proof.line.owner.generation += 1,
                1 => proof.line.state = LineState::Pin,
                2 => proof.line.state = LineState::Offline,
                3 => proof.policy.owner.generation += 1,
                4 => proof.policy.home = Home::new("345012").unwrap(),
                5 => proof.policy.enabled = false,
                6 => proof.policy.carrier = None,
                7 => proof.policy.carrier = Some(false),
                8 => proof.policy.provisioned = None,
                9 => proof.policy.provisioned = Some(false),
                10 => proof.policy.location_allowed = None,
                11 => proof.policy.location_allowed = Some(false),
                12 => proof.cellular_absent = None,
                13 => proof.cellular_absent = Some(false),
                _ => proof.worker_idle = false,
            }
            let s = project(slot, Some(b), None, None, Some(proof)).unwrap();
            assert_eq!(s.cellular, Cellular::Unknown);
            assert_eq!(s.permit.is_some(), missing >= 12);
        }
    }
}

#[test]
fn confirmed_mobile_peer_stays_up_during_a_synthetic_iwlan_offer() {
    for active in 0..2 {
        let dst = Slot::ALL[1 - active];
        let peer = Slot::ALL[active];
        let lines = Slot::ALL.map(|slot| {
            let e = evidence(slot);
            let b = e.line.owner;
            let with_worker = slot == peer;
            project(
                slot,
                Some(b),
                with_worker.then(|| running(b)),
                with_worker.then_some((b, 3)),
                Some(e),
            )
        });
        let sample = Sample {
            sampled_ns: 5,
            until_ns: 100,
            calls: Calls::Idle,
            wlan: Some(Uplink {
                epoch: nz(5),
                ifindex: NonZeroU32::new(1).unwrap(),
            }),
            lines,
        };
        let mut selector = Selector::new(nz(7));
        let mut turn = selector.turn(5, sample).unwrap();
        assert_eq!(turn.reserve(peer, 25), Ok(None));
        let Some(Work::Connect(t)) = turn.reserve(dst, 25).unwrap() else {
            panic!()
        };
        let line = ImsLine::new(t.binding(), evidence(dst).home.as_str(), None).unwrap();
        assert!(line.home_epdg(t.binding()).is_ok());
        let local: IpAddr = "2001:db8::1".parse().unwrap();
        let endpoints = ["2001:db8::a".parse().unwrap()];
        let tunnel = turn
            .connected(
                Assigned {
                    ticket: t,
                    child: nz(9),
                    established_ns: 5,
                    until_ns: 80,
                    authenticated: true,
                    local,
                    pcscf: &endpoints,
                },
                Installed {
                    ticket: t,
                    child: nz(9),
                    sampled_ns: 5,
                    until_ns: 70,
                    wlan_ifindex: NonZeroU32::new(1).unwrap(),
                    tunnel_ifindex: NonZeroU32::new(2),
                    enforced: true,
                    local,
                    protected_peers: &endpoints,
                },
            )
            .unwrap();
        assert_eq!(turn.reserve(dst, 35), Ok(Some(Work::Register(t))));
        let scope = Scope {
            binding: t.binding(),
            worker_epoch: 8,
            registration_epoch: 9,
        };
        let session = turn.attach(t, scope, &tunnel).unwrap();
        assert!(IpAddr::V6(session.session.primary()) == endpoints[0]);
        turn.registered(t, scope, 60).unwrap();
        assert!(turn.choice(dst, Destination::Ordinary, None) == Choice::Registered);
        let media = Some(Media {
            ticket: t,
            scope,
            until_ns: 65,
        });
        assert!(matches!(
            turn.choice(dst, Destination::Ordinary, media),
            Choice::Wifi { until_ns: 60, .. }
        ));
        assert!(turn.choice(dst, Destination::Emergency, media) == Choice::CellularOnly);
        assert!(turn.choice(peer, Destination::Ordinary, media) == Choice::CellularOnly);
        let mut busy = sample;
        busy.calls = Calls::Busy;
        let mut turn = selector.turn(7, busy).unwrap();
        for slot in Slot::ALL {
            assert_eq!(turn.reserve(slot, 30), Ok(None));
            assert!(turn.choice(slot, Destination::Ordinary, media) == Choice::Hold);
        }
    }
}

#[test]
fn process_projection_belongs_to_the_original_line_worker_and_registration() {
    use a22x_ims_line_native::access::lifecycle::{Process as State, Progress};
    let mut count = 0;
    for slot in Slot::ALL {
        let owner = evidence(slot).line.owner;
        let expected = Scope {
            binding: owner,
            worker_epoch: 3,
            registration_epoch: 5,
        };
        let other_slot = Slot::ALL[1 - slot as usize];
        for phase in [
            Phase::Starting,
            Phase::Running,
            Phase::Stopping,
            Phase::Terminating,
            Phase::Killing,
            Phase::Exited,
        ] {
            for observed in [
                owner,
                Binding {
                    slot: other_slot,
                    ..owner
                },
                Binding {
                    generation: 0,
                    ..owner
                },
                Binding {
                    generation: 2,
                    ..owner
                },
            ] {
                for worker in [0, 3, 7] {
                    for ready in [true, false] {
                        for registered in [true, false] {
                            for registration in [None, Some(0), Some(5), Some(9)] {
                                let p = Process {
                                    owner: observed,
                                    worker,
                                    phase,
                                    ready,
                                    registered,
                                    registration,
                                };
                                let state = State::from(p);
                                let progress = state.progress(expected);
                                let granted =
                                    registered_peer(p, owner, 3) && registration == Some(5);
                                assert_eq!(progress == Progress::Registered, granted);
                                if observed != owner
                                    || worker != 3
                                    || p.closing()
                                    || registration.is_some_and(|epoch| epoch != 5)
                                {
                                    assert_eq!(progress, Progress::Unknown);
                                }
                                assert_eq!(
                                    state.progress(Scope {
                                        worker_epoch: 0,
                                        ..expected
                                    }),
                                    Progress::Unknown
                                );
                                assert_eq!(
                                    state.progress(Scope {
                                        registration_epoch: 0,
                                        ..expected
                                    }),
                                    Progress::Unknown
                                );
                                count += 1;
                            }
                        }
                    }
                }
            }
        }
    }
    assert_eq!(count, 2304);
}

#[test]
fn wifi_voice_needs_the_active_profile_and_separate_roaming_decisions() {
    let values = [None, Some(false), Some(true)];
    let mut contexts = vec![Usage::Home, Usage::Unknown];
    for user_allowed in values {
        for carrier_allowed in values {
            contexts.push(Usage::Roaming {
                user_allowed,
                carrier_allowed,
            });
        }
    }
    let mut total = 0;
    let mut allowed = 0;
    for slot in Slot::ALL {
        let mut proof = evidence(slot);
        let b = proof.line.owner;
        proof.policy.wifi = None;
        assert!(project(slot, Some(b), None, None, Some(proof))
            .unwrap()
            .permit
            .is_none());
        for ims_pdn in values {
            for wifi_enabled in values {
                for mmtel in values {
                    for smsip in values {
                        for (index, &usage) in contexts.iter().enumerate() {
                            proof.policy.wifi = Some(WifiProfile {
                                ims_pdn,
                                wifi_enabled,
                                wifi_services: Services { mmtel, smsip },
                                usage,
                            });
                            let expected = [ims_pdn, wifi_enabled, mmtel]
                                .into_iter()
                                .all(|v| v == Some(true))
                                && (index == 0 || index == contexts.len() - 1);
                            let line = project(slot, Some(b), None, None, Some(proof)).unwrap();
                            assert_eq!(line.permit.is_some(), expected);
                            assert_eq!(line.cellular == Cellular::Unavailable, expected);
                            let active =
                                project(slot, Some(b), Some(running(b)), Some((b, 3)), Some(proof))
                                    .unwrap();
                            assert_eq!(active.cellular, Cellular::Registered);
                            total += 1;
                            allowed += usize::from(line.permit.is_some());
                        }
                    }
                }
            }
        }
    }
    assert_eq!((total, allowed), (1782, 12));
}
