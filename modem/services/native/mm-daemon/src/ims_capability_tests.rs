// SPDX-License-Identifier: GPL-2.0-or-later
use super::super::{client, EventKind, NoticeKind, Slot};
use super::Availability::{Available, Unavailable, Unknown};
use super::*;

const FULL: Services = Services {
    voice: Available,
    sms: Available,
    video: Unavailable,
};
const TEXT: Services = Services {
    voice: Unavailable,
    sms: Available,
    video: Unknown,
};
const CALL: Services = Services {
    voice: Available,
    sms: Unavailable,
    video: Unknown,
};

fn line(slot: Slot) -> (Worker, Report) {
    let owner = Binding {
        slot,
        generation: 1,
    };
    let mut worker = Worker::new(owner, 1);
    let sample = Report {
        scope: Scope {
            binding: owner,
            worker_epoch: worker.epoch,
            registration_epoch: 1,
        },
        observed_ns: 10,
        valid_until_ns: 30,
        services: FULL,
    };
    worker.public(&NoticeKind::Publish(EventKind::Ready), None);
    worker.public(
        &NoticeKind::Publish(EventKind::Registered),
        Some(sample.scope.registration_epoch),
    );
    (worker, sample)
}

fn read(worker: &Worker, at: u64, reports: &[Report]) -> Option<Services> {
    let current = worker.published?;
    let ready = worker.readiness(true, Some(current), true, true, true);
    worker.reported_services(ready, current, at, reports)
}

#[test]
fn no_lane_and_no_report_are_distinct() {
    let controller = Controller::new(0);
    for slot in Slot::ALL {
        let (worker, sample) = line(slot);
        assert!(controller
            .reported_services(worker.owner, 10, &[sample])
            .is_none());
        assert_eq!(read(&worker, 10, &[]), Some(Services::default()));
        assert_eq!(read(&worker, 10, &[sample]), Some(FULL));
    }
}

#[test]
fn all_ternary_service_combinations_are_independent() {
    let states = [Unknown, Unavailable, Available];
    let mut count = 0;
    for slot in Slot::ALL {
        let (worker, mut sample) = line(slot);
        for voice in states {
            for sms in states {
                for video in states {
                    sample.services = Services { voice, sms, video };
                    assert_eq!(read(&worker, 10, &[sample]), Some(sample.services));
                    count += 1;
                }
            }
        }
    }
    assert_eq!(count, 54);
}

#[test]
fn simultaneous_registrations_do_not_share_samples_or_revoke_the_peer() {
    for slot in Slot::ALL {
        let (mut first, mut a) = line(slot);
        let (second, mut b) = line(if slot == Slot::One {
            Slot::Two
        } else {
            Slot::One
        });
        a.services = CALL;
        b.services = TEXT;
        for reports in [[a, b], [b, a]] {
            assert_eq!(read(&first, 10, &reports), Some(CALL));
            assert_eq!(read(&second, 10, &reports), Some(TEXT));
        }
        assert_eq!(read(&second, 10, &[a]), Some(Services::default()));
        first.public(
            &NoticeKind::Withdraw(EventKind::Unregistered(client::Reason::Stopped)),
            None,
        );
        let withdrawn = first.readiness(true, Some(1), true, true, true);
        assert!(first.reported_services(withdrawn, 1, 10, &[a, b]).is_none());
        assert_eq!(read(&second, 10, &[a, b]), Some(TEXT));
        first.public(&NoticeKind::Publish(EventKind::Registered), Some(2));
        assert_eq!(read(&first, 10, &[a, b]), Some(Services::default()));
        a.scope.registration_epoch = 2;
        assert_eq!(read(&first, 10, &[a, b]), Some(CALL));
    }
}

#[test]
fn replacing_a_card_process_or_registration_rejects_old_reports() {
    for slot in Slot::ALL {
        let (worker, report) = line(slot);
        for variant in 0..3 {
            let mut stale = report;
            match variant {
                0 => stale.scope.binding.generation += 1,
                1 => stale.scope.worker_epoch += 1,
                _ => stale.scope.registration_epoch += 1,
            }
            stale.observed_ns += 1;
            stale.services = TEXT;
            assert_eq!(read(&worker, 12, &[stale]), Some(Services::default()));
            assert_eq!(read(&worker, 12, &[report, stale]), Some(FULL));
        }
    }
}

#[test]
fn latest_update_replaces_every_service_even_when_the_clock_ties() {
    for slot in Slot::ALL {
        let (worker, report) = line(slot);
        let revoked = Report {
            observed_ns: 12,
            services: TEXT,
            ..report
        };
        for reports in [[report, revoked], [revoked, report]] {
            assert_eq!(read(&worker, 13, &reports), Some(TEXT));
        }
        let other = Report {
            services: CALL,
            ..revoked
        };
        for reports in [[revoked, other], [other, revoked]] {
            assert_eq!(read(&worker, 13, &reports), Some(Services::default()));
        }
        assert_eq!(read(&worker, 13, &[revoked, revoked]), Some(TEXT));
        let next = Report {
            observed_ns: 14,
            services: Services::default(),
            ..revoked
        };
        assert_eq!(
            read(&worker, 15, &[report, next]),
            Some(Services::default())
        );
    }
}

#[test]
fn invalid_or_expired_latest_sample_never_revives_an_earlier_positive() {
    for slot in Slot::ALL {
        let (worker, old) = line(slot);
        assert_eq!(read(&worker, 9, &[old]), Some(Services::default()));
        assert_eq!(read(&worker, 10, &[old]), Some(FULL));
        assert_eq!(read(&worker, 29, &[old]), Some(FULL));
        assert_eq!(read(&worker, 30, &[old]), Some(Services::default()));
        let zero = Report {
            observed_ns: 0,
            ..old
        };
        assert_eq!(read(&worker, 10, &[zero]), Some(Services::default()));
        for (observed_ns, valid_until_ns) in [(12, 12), (12, 11), (12, 15), (16, 20)] {
            let latest = Report {
                observed_ns,
                valid_until_ns,
                services: TEXT,
                ..old
            };
            for reports in [[old, latest], [latest, old]] {
                assert_eq!(read(&worker, 15, &reports), Some(Services::default()));
            }
        }
    }
}

#[test]
fn reported_services_never_grant_or_deny_a_voice_route() {
    for slot in Slot::ALL {
        let (worker, sample) = line(slot);
        for transport in [false, true] {
            let ready = worker.readiness(true, Some(1), true, transport, true);
            assert!(ready.registered);
            assert_eq!(ready.voice, transport);
            for features in [CALL, TEXT, FULL, Services::default()] {
                let report = Report {
                    services: features,
                    ..sample
                };
                assert_eq!(
                    worker.reported_services(ready, 1, 10, &[report]),
                    Some(features)
                );
                assert_eq!(
                    worker.readiness(true, Some(1), true, transport, true),
                    ready
                );
            }
        }
    }
}

#[test]
fn incomplete_or_retired_workers_cannot_publish_capability_evidence() {
    for slot in Slot::ALL {
        let (mut worker, report) = line(slot);
        for state in [
            worker.readiness(false, Some(1), true, true, true),
            worker.readiness(true, None, true, true, true),
            worker.readiness(true, Some(2), true, true, true),
            worker.readiness(true, Some(1), false, true, true),
        ] {
            assert!(worker.reported_services(state, 1, 10, &[report]).is_none());
        }
        let ready = worker.readiness(true, Some(1), true, true, true);
        assert!(worker.reported_services(ready, 0, 10, &[report]).is_none());
        worker.revoked = true;
        assert!(read(&worker, 10, &[report]).is_none());
        worker.revoked = false;
        worker.epoch = 0;
        assert!(read(&worker, 10, &[report]).is_none());
        worker.epoch = 1;
        worker.owner.generation = 0;
        assert!(read(&worker, 10, &[report]).is_none());
    }
}
