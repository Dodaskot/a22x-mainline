//! No bus, clocks, journal files, physical devices or worker processes.
use super::*;
use a22x_telephony::{
    backend::Reason,
    subscription::{Line, LineState, Slot},
};
use calls::ims::{client::Fallback, Command, Notice};
use std::num::NonZeroU32;

const EPOCH: u64 = 10;
const ROUTE: Route = Route {
    epoch: EPOCH,
    observed_ns: 5,
    enabled: true,
    cs: true,
    uncertain: false,
};

struct Fixture {
    b: Backend,
    service: calls::Service,
    journal: ImsJournal,
    owner: Binding,
    id: Id,
}

fn ims(u: calls::Update<'_>) -> calls::Token {
    assert!(u.reply.is_none());
    let Some(calls::Intent::Ims(t)) = u.intent else {
        panic!("expected IMS")
    };
    t
}

impl Fixture {
    fn new(slot: Slot) -> Self {
        let owner = Binding {
            slot,
            generation: 4,
        };
        let mut b = Backend::new(NonZeroU32::new(1).unwrap());
        b.update_line(Line {
            owner,
            state: LineState::Home,
        })
        .unwrap();
        let mut service = calls::Service::new(false, false);
        service.seed(owner, 0).unwrap();
        service.set_gate(calls::Gate {
            owns_bus_name: true,
            present: true,
            local_audio_ready: true,
            sec_floor: Some(1),
            ..Default::default()
        });
        service.registration(owner, true, false, false).unwrap();
        for event in [EventKind::Ready, EventKind::Registered] {
            let n = Notice {
                binding: owner,
                serial: None,
                operation: None,
                kind: NoticeKind::Publish(event),
            };
            let _ = service
                .observe_worker(&mut b, owner, 1, EPOCH, None, &n)
                .unwrap();
        }
        service
            .refresh_worker(owner, EPOCH, true, true, true)
            .unwrap();
        let id = service
            .prepare(&mut b, owner, 1, 1, V::Create("0008"))
            .unwrap()
            .created
            .unwrap();
        Self {
            b,
            service,
            owner,
            id,
            journal: ImsJournal::default(),
        }
    }

    fn start(&mut self, delivery: rt::Delivery) -> calls::Token {
        let token = ims(self
            .service
            .prepare(&mut self.b, self.owner, 2, 2, V::Start(self.id))
            .unwrap());
        assert!(matches!(self.journal.prepare(token, 0), Err(Error::Stale)));
        let (mut session, kind) = self.journal.prepare(token, EPOCH).unwrap();
        assert_eq!(kind, rt::Kind::Dial);
        assert_eq!(
            (session.owner, session.id, session.dial),
            (self.owner, Some(self.id), Some(2))
        );
        session.opening = Some(Attempt::fixture(8, self.owner, 2, 0));
        let mut sample = Start::new(self.owner, EPOCH, Some(1), Some((self.owner, 33)), 1, 5);
        let mut issued = 0;
        let reply = self
            .service
            .dispatch_ims_timed(
                &mut self.b,
                token,
                3,
                || Ok(3),
                |binding, serial, command| {
                    let admission = Start::take(&mut sample, binding, EPOCH, Some(1), 3)?;
                    admission.live(3)?;
                    assert!(matches!(command, Command::Dial("0008")));
                    issued += 1;
                    Ok(rt::Receipt {
                        key: rt::Key {
                            binding,
                            serial: 99,
                        },
                        serial: Some(serial),
                        delivery,
                    })
                },
            )
            .unwrap()
            .reply
            .unwrap();
        self.journal.0[self.owner.slot as usize] = Some(session);
        assert_eq!(issued, 1);
        assert!(matches!(
            Start::take(&mut sample, self.owner, EPOCH, Some(1), 3),
            Err(Error::InProgress)
        ));
        assert_eq!(reply.binding, self.owner);
        assert_eq!(reply.serial, token.serial);
        assert_eq!(
            reply.result,
            if delivery == rt::Delivery::Written {
                Ok(())
            } else {
                Err(Error::Timeout)
            }
        );
        assert!(self.service.take_ims(&self.b, token, 3).is_err());
        assert!(matches!(
            self.journal.prepare(token, EPOCH),
            Err(Error::InProgress)
        ));
        assert!(matches!(
            self.journal.prepare(token, EPOCH + 1),
            Err(Error::Stale)
        ));
        token
    }

    fn outgoing(&mut self, event: CallEvent) -> Result<calls::Update<'static>> {
        let n = Notice {
            binding: self.owner,
            serial: Some(2),
            operation: None,
            kind: NoticeKind::Voice(EventKind::Outgoing { dial: 2, event }),
        };
        self.service
            .observe_worker(&mut self.b, self.owner, 4, EPOCH, Some(self.id), &n)
    }

    fn candidate(&mut self) -> calls::Candidate {
        self.start(rt::Delivery::Written);
        self.outgoing(CallEvent::Fallback(Fallback::NotRegistered))
            .unwrap()
            .candidate
            .unwrap()
    }

    fn session(&self) -> ImsSession {
        self.journal.0[self.owner.slot as usize].unwrap()
    }

    fn failed(&self) {
        assert!(matches!(
            self.b.object(self.id).unwrap().state,
            State::Call(CallState::Ended, Reason::Failed)
        ));
    }
}

#[test]
fn repeated_active_does_not_invalidate_the_same_mm_call_twice() {
    for slot in Slot::ALL {
        let mut f = Fixture::new(slot);
        f.start(rt::Delivery::Written);
        let first = f.outgoing(CallEvent::Active).unwrap();
        assert!(first.audio_changed);
        assert_eq!(f.service.active(&f.b), Some((f.owner, f.id)));
        f.b.drain().for_each(drop);
        let duplicate = f.outgoing(CallEvent::Active).unwrap();
        assert!(!duplicate.audio_changed);
        assert!(duplicate.intent.is_none() && duplicate.reply.is_none());
        assert_eq!(f.service.active(&f.b), Some((f.owner, f.id)));
        assert!(f.b.drain().next().is_none());
        let mut work = Work::new(None);
        work.voice = f.service;
        work.voice_update(duplicate).unwrap();
        assert!(!work.authority_changed && work.announce.is_empty());
    }
}

#[test]
fn anonymous_mt_cannot_retire_a_call_before_line_admission() {
    for slot in Slot::ALL {
        for proposed in [false, true] {
            let mut f = Fixture::new(slot);
            if proposed {
                let _ = f.candidate();
            }
            let prior = f.b.object(f.id).unwrap().state;
            f.b.update_line(Line {
                owner: f.owner,
                state: LineState::Searching,
            })
            .unwrap();
            f.b.drain().for_each(drop);
            let n = Notice {
                binding: f.owner,
                serial: None,
                operation: None,
                kind: NoticeKind::Voice(EventKind::Incoming(None)),
            };
            let target = f.service.incoming_target(f.owner, EPOCH, &n).unwrap();
            assert_eq!(target, None);
            assert_eq!(
                f.service
                    .observe_worker(&mut f.b, f.owner, 5, EPOCH, target, &n)
                    .err(),
                Some(Error::WrongState)
            );
            assert_eq!(f.b.object(f.id).unwrap().state, prior);
            assert_eq!(f.service.current_call(&f.b, f.owner), Ok(Some(f.id)));
            assert_eq!(f.service.pending(f.id), proposed);
            assert!(!f.service.owns_ims());
            assert!(f.b.drain().next().is_none());
        }
    }
}

struct Synthetic {
    candidate: calls::Candidate,
    outcome: Outcome,
    stamp: Result<u64>,
    lost_receipt: bool,
    sequence: Vec<u8>,
}

impl Synthetic {
    fn new(candidate: calls::Candidate) -> Self {
        Self {
            candidate,
            outcome: Outcome::Confirmed,
            stamp: Ok(6),
            lost_receipt: false,
            sequence: Vec::new(),
        }
    }
}

impl Transfer for Synthetic {
    fn reserve_audio(&mut self, token: calls::Token) -> Result<u64> {
        assert_eq!(token.binding, self.candidate.binding);
        assert_eq!(token.operation, calls::Operation::Fallback(self.candidate));
        self.sequence.push(1);
        self.stamp
    }
    fn submit(&mut self, token: calls::Token, number: &str) -> Outcome {
        assert_eq!(token.binding, self.candidate.binding);
        assert_eq!(token.serial, 3);
        assert_eq!(number, "0008");
        self.sequence.push(2);
        self.outcome
    }
    fn finish(&mut self, token: calls::Token, _: Outcome) -> Result<()> {
        assert_eq!(token.binding, self.candidate.binding);
        self.sequence.push(3);
        if self.lost_receipt {
            Err(Error::Protocol)
        } else {
            Ok(())
        }
    }
}

#[test]
fn start_and_hangup_are_single_use_through_terminal() {
    for slot in Slot::ALL {
        let mut f = Fixture::new(slot);
        f.start(rt::Delivery::Written);
        let token = ims(f
            .service
            .prepare(&mut f.b, f.owner, 3, 4, V::Hangup(f.id))
            .unwrap());
        let index = slot as usize;
        let mut bad = f.session();
        bad.opening = Some(Attempt::fixture(8, f.owner, 22, 0));
        assert_eq!(bad.volte_hangup(3), Err(Error::Stale));
        let (mut closing, kind) = f.journal.prepare(token, EPOCH).unwrap();
        assert_eq!(kind, rt::Kind::Hangup);
        closing.closing = Some(Attempt::fixture(9, f.owner, 3, 0));
        let update = f
            .service
            .dispatch_ims(&mut f.b, token, 5, |binding, serial, command| {
                assert!(matches!(command, Command::Hangup));
                Ok(rt::Receipt {
                    key: rt::Key {
                        binding,
                        serial: 100,
                    },
                    serial: Some(serial),
                    delivery: rt::Delivery::Written,
                })
            })
            .unwrap();
        assert_eq!(update.reply.unwrap().result, Ok(()));
        f.journal.0[index] = Some(closing);
        assert!(f.journal.holds(f.owner));
        assert!(matches!(
            f.journal.prepare(token, EPOCH),
            Err(Error::InProgress)
        ));
        assert!(f.service.take_ims(&f.b, token, 6).is_err());
        let terminal = Notice {
            binding: f.owner,
            serial: Some(3),
            operation: None,
            kind: NoticeKind::Voice(EventKind::Outgoing {
                dial: 2,
                event: CallEvent::Ended("ended".into()),
            }),
        };
        assert_eq!(
            f.service
                .observe_worker(&mut f.b, f.owner, 6, EPOCH, None, &terminal)
                .err(),
            Some(Error::Stale)
        );
        let end = f
            .service
            .observe_worker(&mut f.b, f.owner, 6, EPOCH, Some(f.id), &terminal)
            .unwrap();
        assert!(end.intent.is_none() && end.candidate.is_none());
        assert!(matches!(
            f.b.object(f.id).unwrap().state,
            State::Call(CallState::Ended, _)
        ));

        let mut uncertain = Fixture::new(slot);
        let opening = uncertain.start(rt::Delivery::Unknown);
        assert_eq!(uncertain.service.uncertain(), Some(opening));
        assert!(uncertain.journal.holds(uncertain.owner));
        for (serial, request) in [(3, V::Start(uncertain.id)), (4, V::Hangup(uncertain.id))] {
            if let Ok(u) =
                uncertain
                    .service
                    .prepare(&mut uncertain.b, uncertain.owner, serial, 4, request)
            {
                assert!(u.intent.is_none() && u.candidate.is_none());
            }
            assert_eq!(uncertain.service.uncertain(), Some(opening));
        }
    }
}

#[test]
fn disabled_cs_pending_end_and_uncertainty_consume_only_the_exact_offer() {
    for slot in Slot::ALL {
        for mode in 0..5 {
            let mut f = Fixture::new(slot);
            let candidate = f.candidate();
            let mut session = f.session();
            let mut port = Synthetic::new(candidate);
            let mut route = ROUTE;
            match mode {
                1 => route.enabled = false,
                2 => route.cs = false,
                3 => route.uncertain = true,
                4 => session.closing = Some(Attempt::fixture(9, f.owner, 3, 0)),
                _ => (),
            }
            let transfer: Option<&mut dyn Transfer> =
                if mode == 0 { None } else { Some(&mut port) };
            let u = route
                .resolve(&mut f.b, &mut f.service, session, candidate, 3, transfer)
                .unwrap();
            assert!(u.reply.is_none() && u.intent.is_none() && u.audio_changed);
            assert!(port.sequence.is_empty());
            f.failed();
        }
        let mut f = Fixture::new(slot);
        f.start(rt::Delivery::Written);
        let _ = f.outgoing(CallEvent::Progress).unwrap();
        assert!(f
            .outgoing(CallEvent::Fallback(Fallback::NotRegistered))
            .unwrap()
            .candidate
            .is_none());
        f.failed();

        let mut f = Fixture::new(slot);
        let candidate = f.candidate();
        let session = f.session();
        let mut port = Synthetic::new(candidate);
        let stop = f
            .service
            .prepare(&mut f.b, f.owner, 3, 5, V::Hangup(f.id))
            .unwrap();
        assert!(stop.intent.is_none());
        assert_eq!(
            ROUTE
                .resolve(
                    &mut f.b,
                    &mut f.service,
                    session,
                    candidate,
                    4,
                    Some(&mut port)
                )
                .err(),
            Some(Error::Stale)
        );
        assert!(port.sequence.is_empty());
    }
}

#[test]
fn all_preinvite_reasons_require_separate_authority_on_the_original_line() {
    for slot in Slot::ALL {
        for reason in [
            Fallback::NotRegistered,
            Fallback::NotFullNumber,
            Fallback::IncomingCollision,
        ] {
            let mut f = Fixture::new(slot);
            f.start(rt::Delivery::Written);
            let c = f
                .outgoing(CallEvent::Fallback(reason))
                .unwrap()
                .candidate
                .unwrap();
            let s = f.session();
            assert_eq!(
                (c.binding, c.id, c.serial, c.reason),
                (f.owner, f.id, 2, reason)
            );
            let update = ROUTE
                .resolve(&mut f.b, &mut f.service, s, c, 3, None)
                .unwrap();
            assert!(update.intent.is_none() && update.reply.is_none());
            f.failed();
            let mut transfer = Synthetic::new(c);
            assert_eq!(
                ROUTE
                    .resolve(&mut f.b, &mut f.service, s, c, 4, Some(&mut transfer))
                    .err(),
                Some(Error::Stale)
            );
            assert!(transfer.sequence.is_empty());
        }
    }
}

#[test]
fn replacing_the_origin_after_an_offer_never_reserves_or_transfers() {
    for slot in Slot::ALL {
        let mut f = Fixture::new(slot);
        let c = f.candidate();
        let session = f.session();
        let mut port = Synthetic::new(c);
        let next = Binding {
            generation: f.owner.generation + 1,
            ..f.owner
        };
        f.b.update_line(Line {
            owner: next,
            state: LineState::Home,
        })
        .unwrap();
        assert!(f.b.object(c.id).is_err());
        assert_eq!(
            ROUTE
                .resolve(&mut f.b, &mut f.service, session, c, 3, Some(&mut port))
                .err(),
            Some(Error::Stale)
        );
        let mut work = Work::new(None);
        work.voice = f.service;
        work.ims_voice = f.journal;
        assert_eq!(
            work.volte_fallback(&mut f.b, c, EPOCH, true, Some(&mut port)),
            Err(Error::Aborted)
        );
        assert!(work.authority_changed);
        assert!(work.ims_voice.holds(f.owner));
        assert!(!work.ims_voice.holds(next));
        assert!(port.sequence.is_empty());
    }
}

#[test]
fn an_explicit_transfer_can_only_borrow_its_own_original_destination_once() {
    for slot in Slot::ALL {
        let mut f = Fixture::new(slot);
        let c = f.candidate();
        let peer = Binding {
            slot: Slot::ALL[1 - slot as usize],
            ..c.binding
        };
        f.b.update_line(Line {
            owner: peer,
            state: LineState::Home,
        })
        .unwrap();
        let update = f
            .service
            .prepare(
                &mut f.b,
                f.owner,
                3,
                5,
                calls::Request::Fallback {
                    candidate: c,
                    allowed: true,
                },
            )
            .unwrap();
        let Some(calls::Intent::CsFallback(t)) = update.intent else {
            panic!()
        };
        for wrong in [
            calls::Candidate { binding: peer, ..c },
            calls::Candidate {
                serial: c.serial + 1,
                ..c
            },
            calls::Candidate {
                reason: Fallback::IncomingCollision,
                ..c
            },
        ] {
            assert_eq!(
                crate::api::per_sim::fallback_dial(&f.b, &mut f.service, wrong, t, 6),
                Err(Error::Stale)
            );
        }
        assert_eq!(
            crate::api::per_sim::fallback_dial(&f.b, &mut f.service, c, t, 6),
            Ok("0008")
        );
        assert_eq!(
            crate::api::per_sim::fallback_dial(&f.b, &mut f.service, c, t, 6),
            Err(Error::Stale)
        );
        let u = f
            .service
            .observe(
                &mut f.b,
                f.owner,
                7,
                calls::Event::Handoff {
                    token: t,
                    outcome: Outcome::Unknown,
                },
            )
            .unwrap();
        assert_eq!(u.reply.unwrap().result, Err(Error::Timeout));
        assert_eq!(f.service.uncertain(), Some(t));
        assert_eq!(
            crate::api::per_sim::fallback_dial(&f.b, &mut f.service, c, t, 8),
            Err(Error::Stale)
        );
    }
}

#[test]
fn exact_receipt_explicit_audio_and_only_one_same_line_handoff() {
    for slot in Slot::ALL {
        for mode in 0..7 {
            let mut f = Fixture::new(slot);
            let candidate = f.candidate();
            let session = f.session();
            let mut port = Synthetic::new(candidate);
            let foreign = Binding {
                generation: 5,
                ..f.owner
            };
            for mismatch in [
                ImsSession {
                    owner: foreign,
                    ..session
                },
                ImsSession {
                    epoch: EPOCH + 1,
                    ..session
                },
                ImsSession {
                    id: None,
                    ..session
                },
                ImsSession {
                    dial: Some(7),
                    ..session
                },
                ImsSession {
                    opening: None,
                    ..session
                },
                ImsSession {
                    opening: Some(Attempt::fixture(8, foreign, 2, 0)),
                    ..session
                },
                ImsSession {
                    opening: Some(Attempt::fixture(8, f.owner, 8, 0)),
                    ..session
                },
            ] {
                assert_eq!(
                    ROUTE
                        .resolve(
                            &mut f.b,
                            &mut f.service,
                            mismatch,
                            candidate,
                            3,
                            Some(&mut port)
                        )
                        .err(),
                    Some(Error::Stale)
                );
            }
            assert!(port.sequence.is_empty());
            match mode {
                1 => port.outcome = Outcome::Rejected,
                2 => port.outcome = Outcome::Unknown,
                3 => port.stamp = Err(Error::Rejected),
                4 => port.stamp = Ok(4),
                5 => port.stamp = Ok(u64::MAX),
                6 => port.lost_receipt = true,
                _ => (),
            }
            let result = ROUTE.resolve(
                &mut f.b,
                &mut f.service,
                session,
                candidate,
                3,
                Some(&mut port),
            );
            match mode {
                2 => assert_eq!(result.err(), Some(Error::Timeout)),
                6 => assert_eq!(result.err(), Some(Error::Aborted)),
                _ => assert!(result.unwrap().reply.is_none()),
            }
            if matches!(mode, 1 | 3 | 4 | 5) {
                f.failed();
            }
            assert_eq!(f.service.uncertain().is_some(), matches!(mode, 2 | 6));
            let expected: &[u8] = match mode {
                3 => &[1],
                4 | 5 => &[1, 3],
                _ => &[1, 2, 3],
            };
            assert_eq!(port.sequence, expected);
            let later = Route {
                observed_ns: 7,
                ..ROUTE
            };
            assert!(later
                .resolve(
                    &mut f.b,
                    &mut f.service,
                    session,
                    candidate,
                    4,
                    Some(&mut port)
                )
                .is_err());
            assert_eq!(port.sequence, expected);
        }
    }
}
