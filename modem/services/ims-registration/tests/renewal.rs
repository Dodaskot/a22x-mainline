//! Public owner transitions. No threads, external services or real packets.
#[allow(dead_code)]
mod common;
use a22x_ims_registration::{
    dispatch::{
        client::{Action, Kind, SECOND},
        Error,
    },
    Route,
};
use common::*;

const INVITE:&str="INVITE sip:x@lab.invalid SIP/2.0\r\nVia: SIP/2.0/UDP lab.invalid;branch=branch1\r\nCall-ID: lab\r\nCSeq: 1 INVITE\r\n\r\n";
fn overlap(mut s: Sim) -> Sim {
    s.grant(240);
    s.confirm();
    s.now = SECOND;
    let mut ch = s.reg.channel(s.owner, 1, session(), s.now).unwrap();
    assert!(ch.packet(Route::datagram(2), INVITE).unwrap().is_some());
    let send = s.start(3, Kind::Refresh);
    let first = s.confirm_send(&send);
    let replacement = s.handoff(first.path, 3, 7, 5071);
    let _ = s.receive(replacement.path, &response(200, 4, 240));
    assert_eq!(
        s.reg.poll_refresh(s.owner).unwrap().unwrap().release_path,
        None
    );
    s
}
#[test]
fn stop_releases_uncollected_candidate_before_retired_calls_exactly_once() {
    for owner in [A, B] {
        let mut s = overlap(Sim::new(owner));
        let send = s.start(5, Kind::Refresh);
        let first = s.confirm_send(&send);
        let candidate = s.handoff(first.path, 5, 8, 5061);
        let cancel = one(s.action(Action::CancelExchange {
            ticket: candidate.ticket,
        }));
        s.reg.cancel(&cancel, s.now).unwrap();
        assert_eq!(s.reg.stop_refresh(owner, 2), Err(Error::Stale));
        assert_eq!(s.reg.stop_refresh(owner, 1).unwrap(), [8, 2]);
        assert!(s.reg.stop_refresh(owner, 1).unwrap().is_empty());
        assert_eq!(s.reg.poll_refresh(owner).unwrap(), None);
        let channel = s.reg.channel(owner, 1, session(), s.now).unwrap();
        assert_eq!(channel.transaction_count(), 0);
        assert_eq!(channel.readers().collect::<Vec<_>>(), [7]);
    }
}

use a22x_ims_registration::{
    dispatch::{Binding, Input, Output, Ticket},
    RefreshEnd, RefreshOwner,
};
#[derive(Default)]
struct Owner {
    actions: Vec<String>,
    fail: Option<u64>,
    waiting: bool,
}
impl RefreshOwner for Owner {
    fn shutdown(&mut self, ticket: Ticket, wait: bool) -> Result<(), Error> {
        assert_eq!(ticket.kind, Kind::Refresh);
        self.actions.push(format!("shutdown:{wait}"));
        if self.fail == Some(0) {
            Err(Error::Protocol)
        } else {
            Ok(())
        }
    }
    fn finish_cancelled(&mut self, _: Binding, wait: bool) -> bool {
        self.actions.push(format!("drain:{wait}"));
        !self.waiting
    }
    fn release(&mut self, _: Binding, path: u64) -> Result<(), Error> {
        self.actions.push(format!("release:{path}"));
        if self.fail == Some(path) {
            Err(Error::Protocol)
        } else {
            Ok(())
        }
    }
}
fn staged(owner: Binding) -> (Sim, Output, Ticket) {
    let mut s = overlap(Sim::new(owner));
    let send = s.start(5, Kind::Refresh);
    let first = s.confirm_send(&send);
    let candidate = s.handoff(first.path, 5, 8, 5061);
    let cancel = one(s.action(Action::CancelExchange {
        ticket: candidate.ticket,
    }));
    (s, cancel, candidate.ticket)
}
#[test]
fn foreign_owner_old_epoch_and_missing_cancel_never_touch_the_port() {
    for owner in [A, B] {
        let (mut s, cancel, ticket) = staged(owner);
        let other = Binding {
            generation: owner.generation + 1,
            ..owner
        };
        let mut port = Owner::default();
        assert_eq!(
            s.reg
                .stop_refresh_with(other, 1, s.now, Some(&cancel), &mut port),
            Err(Error::Stale)
        );
        assert_eq!(
            s.reg
                .stop_refresh_with(owner, 2, s.now, Some(&cancel), &mut port),
            Err(Error::Stale)
        );
        assert_eq!(
            s.reg.stop_refresh_with(owner, 1, s.now, None, &mut port),
            Err(Error::InProgress)
        );
        assert_eq!(
            s.reg.poll_refresh_with(other, |_, _| panic!(), &mut port),
            Err(Error::Stale)
        );
        assert_eq!(s.reg.ticket(), Some(ticket));
        assert!(port.actions.is_empty());
        port.waiting = true;
        assert_eq!(
            s.reg
                .stop_refresh_with(owner, 1, s.now, Some(&cancel), &mut port),
            Err(Error::InProgress)
        );
        assert_eq!(port.actions, ["shutdown:false", "release:8", "drain:true"]);
        assert_eq!(
            s.reg
                .channel(owner, 1, session(), s.now)
                .unwrap()
                .transaction_count(),
            1
        );
        assert!(matches!(
            s.reg
                .respond(ticket, s.now, path(8), &response(200, 6, 240), |_| panic!()),
            Err(Error::Stale)
        ));
        assert_eq!(
            s.reg.cancel_refresh(owner, s.now, Some(&cancel), &mut port),
            Err(Error::Stale)
        );
        port.waiting = false;
        s.reg
            .stop_refresh_with(owner, 1, s.now, None, &mut port)
            .unwrap();
        assert_eq!(
            port.actions,
            [
                "shutdown:false",
                "release:8",
                "drain:true",
                "drain:true",
                "release:2"
            ]
        );
        let ch = s.reg.channel(owner, 1, session(), s.now).unwrap();
        assert_eq!(ch.transaction_count(), 0);
        assert_eq!(ch.readers().collect::<Vec<_>>(), [7]);
    }
}
#[test]
fn failed_external_cleanup_is_fenced_and_never_issued_again() {
    for owner in [A, B] {
        for bad in [0, 8, 2] {
            let (mut s, cancel, _) = staged(owner);
            let mut port = Owner {
                fail: Some(bad),
                ..Owner::default()
            };
            assert_eq!(
                s.reg
                    .stop_refresh_with(owner, 1, s.now, Some(&cancel), &mut port),
                Err(Error::Protocol)
            );
            assert!(s.reg.stopped());
            let count = port.actions.len();
            assert_eq!(
                count,
                match bad {
                    0 => 1,
                    8 => 2,
                    _ => 4,
                }
            );
            assert_eq!(
                s.reg.stop_refresh_with(owner, 1, s.now, None, &mut port),
                Err(Error::Aborted)
            );
            assert_eq!(
                s.reg.poll_refresh_with(owner, |_, _| panic!(), &mut port),
                Ok(None)
            );
            assert_eq!(count, port.actions.len());
        }
    }
}
#[test]
fn poll_advances_only_a_live_ticket_then_closes_the_rejected_candidate_once() {
    for owner in [A, B] {
        let mut s = overlap(Sim::new(owner));
        let mut port = Owner::default();
        let send = s.start(5, Kind::Refresh);
        let first = s.confirm_send(&send);
        let candidate = s.handoff(first.path, 5, 8, 5061);
        let now = s.now;
        let d = &mut s.d;
        let result = s.reg.poll_refresh_with(
            owner,
            |reg, ticket| {
                assert_eq!(ticket, candidate.ticket);
                reg.respond(ticket, now, first.path, &response(403, 6, 0), |i| {
                    d.step(owner, now, 0, i, &mut ())
                })?;
                Ok(())
            },
            &mut port,
        );
        assert_eq!(result, Ok(Some(RefreshEnd::Refused)));
        assert_eq!(
            s.reg.poll_refresh_with(owner, |_, _| panic!(), &mut port),
            Ok(None)
        );
        assert_eq!(port.actions, ["shutdown:true", "release:8"]);
        let ch = s.reg.channel(owner, 1, session(), now).unwrap();
        assert_eq!(ch.readers().collect::<Vec<_>>(), [7, 2]);
        assert_eq!(ch.transaction_count(), 1);
    }
}
#[test]
fn refresh_offer_uses_a_fresh_client_without_modifying_the_live_snapshot() {
    for owner in [A, B] {
        let mut s = Sim::new(owner);
        s.grant(240);
        s.confirm();
        s.now = SECOND;
        let ticket = Ticket {
            owner,
            kind: Kind::Refresh,
            serial: 3,
        };
        let deadline_ns = s.now + 30 * SECOND;
        let output = one(s.action(Action::Exchange {
            ticket,
            session: session(),
            requested: 7200,
            deadline_ns,
        }));
        let mut port = Owner {
            waiting: true,
            ..Owner::default()
        };
        assert!(s
            .reg
            .start_refresh_with(&output, s.now, leg(3), || port
                .finish_cancelled(owner, false))
            .unwrap()
            .is_none());
        assert_eq!(s.reg.ticket(), None);
        port.waiting = false;
        let input = s
            .reg
            .start_refresh_with(&output, s.now, leg(3), || {
                port.finish_cancelled(owner, false)
            })
            .unwrap()
            .unwrap();
        assert!(matches!(input, Input::Begin { paths: [2], .. }));
        assert_eq!(s.reg.refresh_client_port(ticket, s.now), Ok(5071));
        assert_eq!(
            s.reg
                .profile(owner, 1, session(), s.now)
                .unwrap()
                .registration
                .port,
            5061
        );
        assert!(s
            .reg
            .start_refresh_with(&output, s.now, leg(3), || panic!())
            .unwrap()
            .is_none());
        assert_eq!(
            s.reg.refresh_client_port(ticket, deadline_ns),
            Err(Error::Timeout)
        );
        assert_eq!(port.actions, ["drain:false", "drain:false"]);
    }
}
#[test]
fn expired_offer_does_not_consume_or_query_an_unrelated_drain() {
    for owner in [A, B] {
        let mut s = Sim::new(owner);
        s.grant(240);
        s.confirm();
        s.now = SECOND;
        let ticket = Ticket {
            owner,
            kind: Kind::Refresh,
            serial: 3,
        };
        let deadline_ns = s.now + 30 * SECOND;
        let output = one(s.action(Action::Exchange {
            ticket,
            session: session(),
            requested: 7200,
            deadline_ns,
        }));
        assert!(matches!(
            s.reg
                .start_refresh_with(&output, deadline_ns, leg(3), || panic!()),
            Err(Error::Timeout)
        ));
        assert!(matches!(
            s.reg
                .start_refresh_with(&output, s.now, leg(3), || panic!()),
            Err(Error::Stale)
        ));
        assert_eq!(s.reg.ticket(), None);
    }
}

#[test]
fn withdrawal_also_uses_an_isolated_offer_after_expiry() {
    for owner in [A, B] {
        let mut s = Sim::new(owner);
        s.grant(60);
        s.now = 61 * SECOND;
        let _send = s.start(3, Kind::Withdraw);
        let ticket = s.reg.ticket().unwrap();
        assert_eq!(s.reg.refresh_client_port(ticket, s.now), Ok(5071));
        assert_eq!(
            s.reg.refresh_client_port(
                Ticket {
                    serial: 4,
                    ..ticket
                },
                s.now
            ),
            Err(Error::Stale)
        );
        assert!(matches!(
            s.reg.profile(owner, 1, session(), s.now),
            Err(Error::Timeout)
        ));
    }
}

#[test]
fn revoked_generation_never_yields_a_queued_success_or_releases_its_paths() {
    for owner in [A, B] {
        for passive in [false, true] {
            let mut s = Sim::new(owner);
            s.grant(240);
            s.confirm();
            s.now = SECOND;
            let send = s.start(3, Kind::Refresh);
            let first = s.confirm_send(&send);
            let fresh = s.handoff(first.path, 3, 7, 5071);
            let _ = s.receive(fresh.path, &response(200, 4, 240));
            assert_eq!(s.reg.ticket(), None);
            s.reg.interrupt(owner).unwrap();
            let mut port = Owner::default();
            if passive {
                let done = s.reg.poll_refresh(owner).unwrap().unwrap();
                assert_eq!(
                    (done.ticket, done.result, done.release_path),
                    (fresh.ticket, RefreshEnd::Unknown, None)
                );
            } else {
                assert_eq!(
                    s.reg.poll_refresh_with(owner, |_, _| panic!(), &mut port),
                    Ok(Some(RefreshEnd::Unknown))
                );
            }
            assert!(s.reg.stopped() && port.actions.is_empty());
            assert_eq!(s.reg.poll_refresh(owner).unwrap(), None);
        }
    }
}

#[test]
fn expired_live_grant_does_not_consume_a_detached_owner() {
    for owner in [A, B] {
        let mut s = Sim::new(owner);
        s.grant(12);
        s.confirm();
        s.now = 12 * SECOND;
        let ticket = Ticket {
            owner,
            kind: Kind::Refresh,
            serial: 3,
        };
        let output = one(s.action(Action::Exchange {
            ticket,
            session: session(),
            requested: 7200,
            deadline_ns: s.now + 30 * SECOND,
        }));
        assert!(matches!(
            s.reg.start_refresh_with(&output, s.now, leg(3), || panic!(
                "drain before checking grant"
            )),
            Err(Error::Stale)
        ));
        assert_eq!(s.reg.ticket(), None);
    }
}
