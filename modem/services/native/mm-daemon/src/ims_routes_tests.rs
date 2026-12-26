//! End-to-end local datagrams only. A successful write is never a
//! registration. A different worker or session cannot consume the grant.
use super::*;
use crate::engine::ims_signaling::{fixture_dispatch, fixture_line, fixture_session, Scope};
use a22x_ims_channel_native::{registration::Leg, Path};
use a22x_ims_line_native::Ids;
use handoff::{Begin, Offer, Owner, Protected, Request};
use std::os::unix::net::UnixDatagram;

#[test]
fn publication_uses_the_accepted_ticket_not_just_the_expiry() {
    for slot in rt::Slot::ALL {
        let scope = Scope {
            binding: Binding {
                slot,
                generation: 1,
            },
            worker_epoch: 7,
            registration_epoch: 1,
        };
        let old = Published {
            scope,
            ticket: 1,
            until: 99,
        };
        let next = Published { ticket: 3, ..old };
        assert_eq!(old.changed_from(old), Ok(false));
        assert_eq!(next.changed_from(old), Ok(true));
        assert_eq!(old.changed_from(next), Err(Error::Stale));
        assert_eq!(
            Published { until: 100, ..old }.changed_from(old),
            Err(Error::Stale)
        );
        for mutation in 0..3 {
            let mut changed = next;
            match mutation {
                0 => changed.scope.binding.generation += 1,
                1 => changed.scope.worker_epoch += 1,
                _ => changed.scope.registration_epoch += 1,
            }
            assert_eq!(changed.changed_from(old), Err(Error::Stale));
        }
    }
}

#[derive(Clone, Copy)]
enum Change {
    None,
    Worker,
    Registration,
    Line,
    Key,
    Ticket,
    Deadline,
    Path,
    Attempt,
    Size,
    Duration,
}

struct Local {
    change: Change,
    socket: Option<UnixDatagram>,
}

impl Owner for Local {
    fn begin(&mut self, request: Request, mut requested: u32) -> Result<Begin> {
        if matches!(self.change, Change::Duration) {
            requested += 1;
        }
        Ok(Begin {
            request,
            requested,
            leg: Leg {
                sequence: 1,
                branch: 1,
            },
            offer: Some(Offer {
                user: "local".into(),
                call: "reg@example.invalid".into(),
                paths: Ids {
                    primary: 1,
                    backup: None,
                },
            }),
        })
    }

    fn protected(&mut self, request: Request, selected: Path, client: u16) -> Result<Protected> {
        Ok(Protected {
            request,
            selected,
            route: 2,
            leg: Leg {
                sequence: 2,
                branch: 2,
            },
            client,
            proxy: 5100,
            server: "synthetic".into(),
            naming: Default::default(),
        })
    }

    fn datagram(
        &mut self,
        mut request: Request,
        mut path: Path,
        mut attempt: u8,
    ) -> Result<handoff::Record> {
        let mut bytes: Box<[u8]> = Box::from(&b"local fixture"[..]);
        match self.change {
            Change::None => (),
            Change::Line => request.scope.binding.generation += 1,
            Change::Worker => request.scope.worker_epoch += 1,
            Change::Registration => request.scope.registration_epoch += 1,
            Change::Key => request.key.serial += 1,
            Change::Ticket => request.ticket.serial += 1,
            Change::Deadline => request.deadline_ns += 1,
            Change::Path => path.peer = "2001:db8::8".parse().unwrap(),
            Change::Attempt => attempt += 1,
            Change::Size => bytes = vec![0; 65508].into_boxed_slice(),
            Change::Duration => panic!("a rejected begin cannot grant a channel"),
        }
        Ok(handoff::Record {
            request,
            path,
            attempt,
            bytes,
            channel: Some(self.socket.take().expect("only one use").into()),
        })
    }
}

fn current(s: Scope) -> Process {
    Process {
        owner: s.binding,
        worker: s.worker_epoch,
        phase: rt::Phase::Running,
        ready: true,
        registered: false,
        registration: Some(s.registration_epoch),
    }
}
fn now() -> u64 {
    super::super::now().unwrap()
}

// Only the observation callback is modeled. The separate pinned response
// peer expects completion input only, so no extra command enters its pipe.
fn receipt(b: Binding, worker: u64, pipe: u64) -> rt::Receipt {
    rt::Receipt {
        key: rt::Key {
            binding: b,
            serial: pipe,
        },
        serial: Some(worker + pipe),
        delivery: rt::Delivery::Written,
    }
}

fn observe(routes: &mut Routes, b: Binding, worker: u64, at: u64) {
    routes
        .observe(Sample::fixture(b, 2, 0), worker, "00101", at, |n| {
            assert!(n.lte && n.session == Some(fixture_session()));
            Ok(Some(receipt(b, worker, 1)))
        })
        .unwrap();
}

fn active(slot: rt::Slot, change: Change) -> (Routes, Scope, UnixDatagram) {
    let owner = Binding {
        slot,
        generation: 1,
    };
    let scope = Scope {
        binding: owner,
        worker_epoch: 7,
        registration_epoch: 1,
    };
    let (a, b) = UnixDatagram::pair().unwrap();
    b.set_nonblocking(true).unwrap();
    let mut routes = Routes {
        source: Some(Box::new(Local {
            change,
            socket: Some(a),
        })),
        ..Routes::default()
    };
    routes
        .attach(fixture_line(owner), scope.worker_epoch)
        .unwrap();
    observe(&mut routes, owner, scope.worker_epoch, now());
    routes.advance(now(), Some(current(scope))).unwrap();
    (routes, scope, b)
}
fn submit(routes: &mut Routes, scope: Scope, serial: u64) {
    let job = fixture_dispatch(scope, serial, now() + 4_000_000_000);
    assert_eq!(routes.handoff(job), Handoff::Submitted);
}

fn begin(routes: &mut Routes, scope: Scope) {
    submit(routes, scope, 1);
    assert!(matches!(routes.input().unwrap(),
        Some(Feed::Result {input:rt::Input::Begin{paths:[1],metadata,..},..}) if !metadata.is_empty()));
    assert!(routes.input().unwrap().is_none());
}
fn delivery(routes: &mut Routes, expected: rt::Outcome) {
    assert!(matches!(routes.input().unwrap(),
        Some(Feed::Result {input:rt::Input::Delivery{outcome,..},..}) if outcome==expected));
    assert!(routes.input().unwrap().is_none());
}
fn empty(peer: &UnixDatagram) {
    assert_eq!(
        peer.recv(&mut [0; 16]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn paired_submission_consumes_one_grant_and_cannot_publish_registration() {
    for slot in rt::Slot::ALL {
        let (mut routes, scope, peer) = active(slot, Change::None);
        begin(&mut routes, scope);
        submit(&mut routes, scope, 2);
        empty(&peer);
        delivery(&mut routes, rt::Outcome::Confirmed);
        let mut buf = [0; 64];
        let n = peer.recv(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"local fixture");
        empty(&peer);
        assert!(routes.grant.is_none());
        assert_eq!(
            routes.handoff(fixture_dispatch(scope, 2, now() + 4_000_000_000)),
            Handoff::Rejected
        );
        assert!(routes.input().unwrap().is_none());
        empty(&peer);
        assert!(routes
            .wire
            .with(|a| Ok(a.signal.parts().0.epoch().is_none()))
            .unwrap()
            .unwrap());
    }
}

#[test]
fn wrong_authorization_fails_before_admitting_a_descriptor_or_sending() {
    for slot in rt::Slot::ALL {
        for change in [
            Change::Line,
            Change::Worker,
            Change::Registration,
            Change::Key,
            Change::Ticket,
            Change::Deadline,
            Change::Path,
            Change::Attempt,
            Change::Size,
        ] {
            let (mut routes, scope, peer) = active(slot, change);
            begin(&mut routes, scope);
            submit(&mut routes, scope, 2);
            delivery(&mut routes, rt::Outcome::Rejected);
            empty(&peer);
            let attached = routes
                .wire
                .with(|a| Ok(a.signal.parts().1.poll_fds().count()))
                .unwrap();
            assert_eq!(attached, Some(0));
            assert!(routes.grant.is_none());
        }
    }
}

#[test]
fn refused_initial_offer_cannot_reuse_an_old_epoch_and_never_grants_a_channel() {
    for slot in rt::Slot::ALL {
        let (mut r, s, peer) = active(slot, Change::Duration);
        submit(&mut r, s, 1);
        delivery(&mut r, rt::Outcome::Rejected);
        assert_eq!(
            r.handoff(fixture_dispatch(s, 1, now() + 4_000_000_000)),
            Handoff::Rejected
        );
        let next = Scope {
            registration_epoch: 2,
            ..s
        };
        r.source = None;
        r.advance(now(), Some(current(next))).unwrap();
        submit(&mut r, next, 1);
        delivery(&mut r, rt::Outcome::Rejected);
        empty(&peer);
        assert!(r.grant.is_none());
    }
}

#[test]
fn withdrawn_line_does_not_consume_a_live_network_grant() {
    for slot in rt::Slot::ALL {
        for mutation in 0..5 {
            let (mut routes, s, peer) = active(slot, Change::None);
            begin(&mut routes, s);
            submit(&mut routes, s, 2);
            let mut p = current(s);
            match mutation {
                0 => p.owner.generation += 1,
                1 => p.worker += 1,
                2 => p.registration = Some(8),
                3 => p.ready = false,
                _ => routes.suspend(),
            }
            routes.advance(now(), Some(p)).unwrap();
            delivery(&mut routes, rt::Outcome::Rejected);
            empty(&peer);
            assert!(routes.grant.is_none());
        }
    }
}

#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "ims_access_tests.rs"]
mod access;

#[path = "ims_pipeline_tests.rs"]
mod pipeline;

#[test]
fn current_home_and_one_copy_of_the_local_observation_are_required() {
    for slot in rt::Slot::ALL {
        let (mut r, s, peer) = active(slot, Change::None);
        assert_eq!(
            r.attach(fixture_line(s.binding), s.worker_epoch + 1),
            Err(Error::InProgress)
        );
        r.suspend();
        assert!(r.lane.as_ref().unwrap().network(now()).is_none());
        r.observe(
            Sample::fixture(s.binding, 2, 0),
            s.worker_epoch,
            "00101",
            now(),
            |_| panic!("duplicate write after suspension"),
        )
        .unwrap();
        r.advance(now(), Some(current(s))).unwrap();
        begin(&mut r, s);
        submit(&mut r, s, 2);
        // The padded domain of 001001 is the same. This is a new HOME.
        assert_eq!(
            r.observe(
                Sample::fixture(s.binding, 2, 0),
                s.worker_epoch,
                "001001",
                now(),
                |_| panic!("old worker used for a new profile")
            ),
            Err(Error::Stale)
        );
        r.advance(now(), Some(current(s))).unwrap();
        delivery(&mut r, rt::Outcome::Rejected);
        empty(&peer);
        assert!(r.grant.is_none());
    }
}

#[test]
fn no_live_epoch_or_no_current_receipt_rejects_before_owner_lookup() {
    for slot in rt::Slot::ALL {
        for mutation in 0..4 {
            let (mut routes, s, peer) = active(slot, Change::None);
            let mut p = current(s);
            match mutation {
                0 => p.registration = None,
                1 => p.registration = Some(s.registration_epoch + 1),
                2 => routes
                    .observe(
                        Sample::fixture(s.binding, 3, 0),
                        s.worker_epoch,
                        "00101",
                        now(),
                        |_| Ok(None),
                    )
                    .unwrap(),
                _ => routes.suspend(),
            }
            routes.advance(now(), Some(p)).unwrap();
            assert_eq!(
                routes.handoff(fixture_dispatch(s, 1, now() + 4_000_000_000)),
                Handoff::Rejected,
            );
            assert!(routes.wire.idle() && routes.grant.is_none());
            empty(&peer);
        }
    }
}

#[test]
fn pumping_the_scheduler_does_not_extend_the_observation() {
    for slot in rt::Slot::ALL {
        let b = Binding {
            slot,
            generation: 1,
        };
        let mut r = Routes::default();
        r.attach(fixture_line(b), 7).unwrap();
        observe(&mut r, b, 7, 1);
        let sample = |at| r.lane.as_ref().unwrap().network(at);
        assert!(sample(0).is_none());
        assert!(sample(ACTIVE_NS).is_some());
        assert!(sample(1 + ACTIVE_NS).is_none());
        for at in [1, ACTIVE_NS, ACTIVE_NS + 1, 2 * ACTIVE_NS] {
            r.advance(
                at,
                Some(current(Scope {
                    binding: b,
                    worker_epoch: 7,
                    registration_epoch: 1,
                })),
            )
            .unwrap();
        }
        assert!(r.lane.as_ref().unwrap().network(2 * ACTIVE_NS).is_none());
    }
}

#[test]
fn unknown_or_misattributed_observation_blocks_new_requests() {
    for slot in rt::Slot::ALL {
        let b = Binding {
            slot,
            generation: 1,
        };
        for mutation in 0..4 {
            let mut r = Routes::default();
            r.attach(fixture_line(b), 7).unwrap();
            let mut result = receipt(b, 7, 1);
            match mutation {
                0 => result.delivery = rt::Delivery::Unknown,
                1 => result.serial = Some(7),
                2 => result.key.serial = 0,
                _ => result.key.binding.generation += 1,
            }
            assert_eq!(
                r.observe(Sample::fixture(b, 2, 0), 7, "00101", 1, |_| Ok(Some(
                    result
                ))),
                Err(Error::Aborted),
            );
            assert_eq!(
                r.observe(Sample::fixture(b, 2, 0), 7, "00101", 2, |_| panic!(
                    "a failed owner must not issue another write"
                )),
                Ok(())
            );
            assert!(r.failed() && r.lane.as_ref().unwrap().sampled_ns.is_none());
            assert!(!r.idle() && r.grant.is_none() && r.wire.idle());
        }
    }
}
