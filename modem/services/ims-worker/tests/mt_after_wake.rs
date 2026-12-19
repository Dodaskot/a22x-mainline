mod common;
use a22x_ims_worker::{
    link::{self, Reply},
    registration::{Action, Kind, Lease, ResultOf, Ticket},
    service::{Intent, Service, Voice},
    Binding, Clock, Error, SECOND,
};
use common::*;

// A BOOTTIME alarm after 60s in suspend, with no passage of MONOTONIC time.
fn awake(seconds: u64) -> Clock {
    Clock {
        boot_ns: seconds * SECOND,
        mono_ns: 0,
    }
}

fn refreshing(owner: Binding) -> (Service<Memory>, Ticket) {
    let mut service = Service::new(owner, at(0), Memory::default()).unwrap();
    let mut out = vec![];
    service.sample(owner, at(0), network(true, 1, 2)).unwrap();
    service.tick(owner, at(0), &mut out).unwrap();
    for result in [grant(120), ResultOf::Confirmed] {
        let ticket = service.registration().pending().unwrap();
        service.complete(ticket, at(0), result, &mut out).unwrap();
    }
    assert!(service.registration().usable());
    assert_eq!(service.registration().alarm_ns(), Some(60 * SECOND));
    out.clear();
    service.tick(owner, awake(60), &mut out).unwrap();
    let ticket = service.registration().pending().unwrap();
    assert_eq!(ticket.kind, Kind::Refresh);
    assert!(matches!(
        out.as_slice(),
        [
            Intent::Registration(Action::Exchange { .. }),
            Intent::Registration(Action::Lease(Lease::Exchange))
        ]
    ));
    (service, ticket)
}

fn incoming(service: &mut Service<Memory>, now: Clock, accept: bool) {
    let reg = service.registration();
    let owner = reg.owner();
    let epoch = reg.epoch();
    let frame = format!(
        "{} {} incoming {epoch}",
        owner.slot.number(),
        owner.generation
    );
    let mut out = vec![];
    let result = link::observe(service, now, &frame, &mut out).unwrap();
    if accept {
        assert!(matches!(result, Reply::None));
        assert!(matches!(
            out.as_slice(),
            [Intent::Voice {
                serial: 1,
                action: Voice::Incoming { .. }
            }]
        ));
        assert_eq!(service.voice(), Some(1));
    } else {
        assert!(matches!(result, Reply::Decline(e, 480) if e == epoch));
        assert!(out.is_empty() && service.voice().is_none());
    }
}

#[test]
fn positive_refresh_during_idle_lte_gap_allows_mt_only_after_same_bearer_returns() {
    for owner in [ONE, TWO] {
        for already_checked in [false, true] {
            let (mut service, ticket) = refreshing(owner);
            let epoch = service.registration().epoch();
            let mut out = vec![];
            service
                .sample(owner, awake(61), network(false, 1, 2))
                .unwrap();
            if already_checked {
                service.tick(owner, awake(61), &mut out).unwrap();
            }
            service
                .complete(ticket, awake(62), grant(120), &mut out)
                .unwrap();
            assert!(
                service.registration().online(),
                "SIM{} lost a confirmed same-session refresh",
                owner.slot.number()
            );
            assert!(!service.registration().usable());
            assert_eq!(service.registration().alarm_ns(), Some(122 * SECOND));
            assert_eq!(service.registration().valid_until(), Some(182 * SECOND));
            assert!(matches!(
                out.as_slice(),
                [Intent::Registration(Action::Lease(Lease::Release))]
            ));
            out.clear();
            incoming(&mut service, awake(63), false);
            service.tick(owner, awake(63), &mut out).unwrap();
            assert!(out.is_empty());
            assert_eq!(
                service.complete(ticket, awake(63), grant(120), &mut out),
                Err(Error::Stale)
            );
            service
                .sample(owner, awake(105), network(true, 1, 2))
                .unwrap();
            incoming(&mut service, awake(105), true);
            service.tick(owner, awake(105), &mut out).unwrap();
            assert_eq!(service.registration().epoch(), epoch);
            assert!(service.registration().usable() && out.is_empty());
        }
    }
}

#[test]
fn refresh_cannot_postpone_original_radio_grace_or_the_grant_expiry() {
    for owner in [ONE, TWO] {
        for (life, deadline) in [(120, 106), (2, 64)] {
            for before_tick in [false, true] {
                let (mut service, ticket) = refreshing(owner);
                let mut out = vec![];
                service
                    .sample(owner, awake(61), network(false, 1, 2))
                    .unwrap();
                if before_tick {
                    service.tick(owner, awake(61), &mut out).unwrap();
                }
                service
                    .complete(ticket, awake(62), grant(life), &mut out)
                    .unwrap();
                service
                    .sample(owner, awake(63), network(false, 1, 2))
                    .unwrap();
                service.tick(owner, awake(63), &mut out).unwrap();
                assert!(service.registration().online());
                assert!(service.deadline_ns().unwrap() <= deadline * SECOND);
                out.clear();
                let now = awake(deadline);
                service.sample(owner, now, network(true, 1, 2)).unwrap();
                incoming(&mut service, now, false);
                service.tick(owner, now, &mut out).unwrap();
                assert!(!service.registration().online());
                assert!(out
                    .iter()
                    .any(|e| matches!(e, Intent::Registration(Action::Unregistered { .. }))));
                assert!(!out.iter().any(|e| matches!(e, Intent::Voice { .. })));
            }
        }
    }
}

#[test]
fn a_refresh_never_resurrects_a_changed_path_or_an_active_call_or_unknown_receipt() {
    for owner in [ONE, TWO] {
        for case in [
            "local", "proxy", "none", "voice", "unknown", "timeout", "refused",
        ] {
            let (mut service, ticket) = refreshing(owner);
            if case == "voice" {
                incoming(&mut service, awake(60), true);
            }
            let sample = match case {
                "local" => network(false, 3, 2),
                "proxy" => network(false, 1, 3),
                "none" => Default::default(),
                _ => network(false, 1, 2),
            };
            let result = match case {
                "unknown" => ResultOf::Unknown,
                "refused" => ResultOf::Refused,
                _ => grant(120),
            };
            let now = awake(if case == "timeout" { 92 } else { 62 });
            service.sample(owner, awake(61), sample).unwrap();
            let mut out = vec![];
            service.complete(ticket, now, result, &mut out).unwrap();
            assert!(!service.registration().online(), "{case}");
            assert!(out
                .iter()
                .any(|e| matches!(e, Intent::Registration(Action::Unregistered { .. }))));
            assert_eq!(
                out.iter()
                    .filter(|e| matches!(
                        e,
                        Intent::Voice {
                            action: Voice::SessionLost,
                            ..
                        }
                    ))
                    .count(),
                usize::from(case == "voice")
            );
            assert_eq!(
                out.iter()
                    .filter(|e| matches!(e, Intent::Registration(Action::Lease(Lease::Release))))
                    .count(),
                1
            );
            out.clear();
            assert_eq!(
                service.complete(ticket, now, grant(120), &mut out),
                Err(Error::Stale)
            );
            service.sample(owner, now, network(true, 1, 2)).unwrap();
            incoming(&mut service, now, false);
            if matches!(case, "unknown" | "timeout") {
                service.tick(owner, awake(3600), &mut out).unwrap();
                assert!(out.is_empty() && service.registration().pending().is_none());
            }
        }
    }
}
