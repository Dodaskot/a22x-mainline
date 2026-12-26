//! All values originate in these fixtures. No socket, file, IPC or worker.
use super::super::{Feed, Handoff, Process, Routes, Sample, Transport};
use super::*;
use crate::engine::ims_signaling::{fixture_dispatch, fixture_line, fixture_session};
use std::{cell::Cell, rc::Rc};

fn request(slot: rt::Slot, serial: u64) -> Request {
    let binding = rt::Binding {
        slot,
        generation: 1,
    };
    Request {
        scope: Scope {
            binding,
            worker_epoch: 7,
            registration_epoch: 1,
        },
        ticket: Ticket {
            owner: binding,
            serial: 1,
            kind: Kind::Initial,
        },
        session: fixture_session(),
        key: rt::Key { binding, serial },
        deadline_ns: u64::MAX,
    }
}

fn begin(r: Request) -> Grant {
    Grant::Begin(Begin {
        request: r,
        requested: if r.ticket.kind == Kind::Withdraw {
            0
        } else {
            7200
        },
        leg: Leg {
            sequence: 1,
            branch: 1,
        },
        offer: (r.ticket.kind == Kind::Initial).then(|| Offer {
            user: "local".into(),
            call: "reg@example.invalid".into(),
            paths: Ids {
                primary: 1,
                backup: None,
            },
        }),
    })
}

fn path(r: Request) -> Path {
    Path {
        id: 1,
        peer: r.session.primary(),
    }
}

fn provider(r: Request, take: impl FnMut(Need) -> Result<Grant> + 'static) -> Box<dyn Owner> {
    let mut slot = None;
    install(&mut slot, r.scope.binding, r.scope.worker_epoch, take).unwrap();
    slot.unwrap()
}

#[test]
fn incoming_grants_belong_to_the_bound_session_and_cannot_reopen_after_withdrawal() {
    for slot in rt::Slot::ALL {
        let r = request(slot, 1);
        let mut close = request(slot, 2);
        close.ticket.kind = Kind::Withdraw;
        close.ticket.serial = 2;
        let called = Rc::new(Cell::new(0));
        let count = called.clone();
        let incoming = provider(r, move |need| match need {
            Need::Begin(q, 7200) if q == r => Ok(begin(r)),
            Need::Begin(q, 0) if q == close => Ok(begin(close)),
            Need::Inbound(scope, session) if scope == r.scope && session == r.session => {
                count.set(count.get() + 1);
                Ok(Grant::Inbound(None))
            }
            _ => panic!("unbound grant lookup"),
        });
        let mut source = Some(incoming);
        bind(&mut source, r.scope.binding, r.scope.worker_epoch).unwrap();
        let owner = source.as_mut().unwrap();
        assert!(matches!(
            owner.inbound(r.scope, r.session),
            Err(Error::Stale)
        ));
        owner.begin(r, 7200).unwrap();
        let mut next = r.scope;
        next.worker_epoch += 1;
        assert!(matches!(owner.inbound(next, r.session), Err(Error::Stale)));
        assert!(owner.inbound(r.scope, r.session).unwrap().is_none());
        owner.begin(close, 0).unwrap();
        assert!(matches!(
            owner.inbound(r.scope, r.session),
            Err(Error::Stale)
        ));
        assert_eq!(called.get(), 1);
    }
}

#[test]
fn install_requires_one_worker_and_keeps_the_first_owner() {
    for slot in rt::Slot::ALL {
        let r = request(slot, 1);
        let b = r.scope.binding;
        let mut source = None;
        let never = |_: Need| -> Result<Grant> { panic!("unexpected lookup") };
        assert_eq!(install(&mut source, b, 0, never), Err(Error::Stale));
        assert_eq!(
            install(&mut source, rt::Binding { generation: 0, ..b }, 7, never),
            Err(Error::Stale)
        );
        let mut original = Some(begin(r));
        install(&mut source, b, 7, move |need| {
            assert!(matches!(need, Need::Begin(q, 7200) if q == r));
            original.take().ok_or(Error::Rejected)
        })
        .unwrap();
        assert_eq!(install(&mut source, b, 7, never), Err(Error::InProgress));
        let mut owner = source.unwrap();
        let mut other = r;
        other.scope.worker_epoch += 1;
        assert!(matches!(owner.begin(other, 7200), Err(Error::Stale)));
        other = r;
        other.scope.binding.generation += 1;
        other.ticket.owner = other.scope.binding;
        other.key.binding = other.scope.binding;
        assert!(matches!(owner.begin(other, 7200), Err(Error::Stale)));
        assert!(owner.begin(r, 7200).is_ok());
        assert!(matches!(owner.begin(r, 7200), Err(Error::Stale)));
    }
}

#[test]
fn lookup_failure_or_substitution_consumes_the_request_without_fallback() {
    for slot in rt::Slot::ALL {
        let r = request(slot, 1);
        for mutation in 0..10 {
            let mut other = r;
            match mutation {
                0 => other.scope.worker_epoch += 1,
                1 => other.scope.binding.generation += 1,
                2 => other.scope.registration_epoch += 1,
                3 => other.ticket.serial += 1,
                4 => other.key.serial += 1,
                5 => other.deadline_ns -= 1,
                6 => {
                    other.session =
                        Session::new(r.session.local(), "2001:db8::8".parse().unwrap(), None)
                            .unwrap()
                }
                _ => {}
            }
            let mut answer = Some(match mutation {
                7 => Err(Error::Rejected),
                8 => Ok(Grant::Record(Record {
                    request: r,
                    path: path(r),
                    attempt: 1,
                    bytes: Box::default(),
                    channel: None,
                })),
                9 => {
                    let Grant::Begin(mut grant) = begin(r) else {
                        unreachable!()
                    };
                    grant.requested += 1;
                    Ok(Grant::Begin(grant))
                }
                _ => Ok(begin(other)),
            });
            let mut owner = provider(r, move |_| answer.take().expect("single lookup"));
            assert!(owner.begin(r, 7200).is_err());
            assert!(matches!(owner.begin(r, 7200), Err(Error::Stale)));
            assert!(matches!(
                owner.begin(request(slot, 2), 7200),
                Err(Error::Stale)
            ));
            assert!(matches!(
                owner.datagram(request(slot, 3), path(r), 1),
                Err(Error::Stale)
            ));
        }
    }
}

#[test]
fn a_new_initial_does_not_inherit_the_rejected_epoch() {
    for slot in rt::Slot::ALL {
        let first = request(slot, 1);
        let mut next = request(slot, 2);
        next.ticket.serial = 2;
        next.scope.registration_epoch = 2;
        let mut answer = Some(begin(next));
        let mut owner = provider(first, move |need| match need {
            Need::Begin(q, _) if q == first => Err(Error::Rejected),
            Need::Begin(q, _) if q == next => Ok(answer.take().unwrap()),
            _ => panic!("wrong epoch"),
        });
        assert!(matches!(owner.begin(first, 7200), Err(Error::Rejected)));
        assert!(owner.begin(next, 7200).is_ok());
        assert!(matches!(
            owner.datagram(request(slot, 3), path(first), 1),
            Err(Error::Stale)
        ));
    }
}

#[test]
fn original_values_move_once_and_only_within_the_ticket_and_session() {
    for slot in rt::Slot::ALL {
        let first = request(slot, 1);
        let p = path(first);
        let second = request(slot, 2);
        let third = request(slot, 3);
        let mut refresh = request(slot, 4);
        refresh.ticket.kind = Kind::Refresh;
        refresh.ticket.serial = 2;
        let mut close = request(slot, 5);
        close.ticket.kind = Kind::Withdraw;
        close.ticket.serial = 3;
        let bytes = b"synthetic".to_vec().into_boxed_slice();
        let address = bytes.as_ptr();
        let mut initial = Some(begin(first));
        let mut value = Some(Grant::Record(Record {
            request: second,
            path: p,
            attempt: 1,
            bytes,
            channel: None,
        }));
        let mut target = Some(Grant::Protected(Protected {
            request: third,
            selected: p,
            route: 2,
            leg: Leg {
                sequence: 2,
                branch: 2,
            },
            client: 5000,
            proxy: 5100,
            server: "synthetic".into(),
            naming: Default::default(),
        }));
        let mut renewal = Some(begin(refresh));
        let mut end = Some(begin(close));
        let mut owner = provider(first, move |need| {
            match need {
                Need::Begin(q, 7200) if q == first => initial.take(),
                Need::Record(q, route, 1) if q == second && route == p => value.take(),
                Need::Protected(q, selected, 5000) if q == third && selected == p => target.take(),
                Need::Begin(q, 7200) if q == refresh => renewal.take(),
                Need::Begin(q, 0) if q == close => end.take(),
                _ => panic!("wrong lookup"),
            }
            .ok_or(Error::Rejected)
        });
        assert!(owner.begin(first, 7200).is_ok());
        let moved = owner.datagram(second, p, 1).unwrap();
        assert!(moved.bytes.as_ptr() == address && moved.channel.is_none());
        assert!(matches!(owner.datagram(second, p, 1), Err(Error::Stale)));
        assert!(owner.protected(third, p, 5000).is_ok());
        assert!(owner.begin(refresh, 7200).unwrap().offer.is_none());
        assert!(owner.begin(close, 0).unwrap().offer.is_none());
        let mut late = close;
        late.key.serial += 1;
        late.session =
            Session::new(first.session.local(), "2001:db8::9".parse().unwrap(), None).unwrap();
        assert!(matches!(owner.datagram(late, p, 1), Err(Error::Stale)));
    }
}

#[test]
fn scheduler_reservation_precedes_lookup_and_never_grants_registration() {
    for slot in rt::Slot::ALL {
        for mode in 0..3 {
            let r = request(slot, 1);
            let s = r.scope;
            let mut routes = Routes::default();
            routes
                .attach(fixture_line(s.binding), s.worker_epoch)
                .unwrap();
            let count = Rc::new(Cell::new(0));
            if mode != 0 {
                let seen = count.clone();
                let mut grant = Some(begin(r));
                install(&mut routes.source, s.binding, s.worker_epoch, move |need| {
                    assert!(matches!(need, Need::Begin(q, 7200) if q == r));
                    seen.set(seen.get() + 1);
                    Ok(grant.take().expect("one local value"))
                })
                .unwrap();
            }
            let now = || rt::clock().unwrap().boot_ns;
            routes
                .observe(
                    Sample::fixture(s.binding, 2, 0),
                    s.worker_epoch,
                    "00101",
                    now(),
                    |_| {
                        Ok(Some(rt::Receipt {
                            key: r.key,
                            serial: Some(s.worker_epoch + 1),
                            delivery: rt::Delivery::Written,
                        }))
                    },
                )
                .unwrap();
            routes
                .advance(
                    now(),
                    Some(Process {
                        owner: s.binding,
                        worker: s.worker_epoch,
                        phase: rt::Phase::Running,
                        ready: true,
                        registered: false,
                        registration: Some(s.registration_epoch),
                    }),
                )
                .unwrap();
            assert_eq!(
                routes.handoff(fixture_dispatch(s, 1, r.deadline_ns)),
                Handoff::Submitted
            );
            assert_eq!(count.get(), 0);
            if mode == 2 {
                routes.suspend();
            }
            let Some(Feed::Result { input, .. }) = routes.input().unwrap() else {
                panic!("missing result")
            };
            if mode == 1 {
                assert!(matches!(input, rt::Input::Begin { paths: [1], .. }));
                assert_eq!(count.get(), 1);
            } else {
                assert!(matches!(
                    input,
                    rt::Input::Delivery {
                        outcome: rt::Outcome::Rejected,
                        ..
                    }
                ));
                assert_eq!(count.get(), 0);
            }
            assert!(routes.input().unwrap().is_none());
            assert!(routes.grant.is_none());
        }
    }
}
