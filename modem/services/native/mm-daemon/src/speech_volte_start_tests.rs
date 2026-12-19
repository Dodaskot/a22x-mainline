//! Synthetic line generations and nanoseconds. No clock or worker is opened.
use super::*;
use a22x_telephony::subscription::{Line, LineState, Selection, Slot};
use std::num::NonZeroU32;

fn lines() -> [Binding; 2] {
    Slot::ALL.map(|slot| Binding {
        slot,
        generation: 4,
    })
}

pub(super) fn offer(installed: bool) -> Offer {
    Offer {
        plan: Arc::default(),
        home: Home::new("00101").unwrap(),
        circuit: None,
        ims_eligible: installed,
    }
}

fn line(owner: Binding) -> (Backend, calls::Service) {
    let mut b = Backend::new(NonZeroU32::MIN);
    b.update_line(Line {
        owner,
        state: LineState::Home,
    })
    .unwrap();
    let mut voice = calls::Service::new(false, false);
    voice.seed(owner, 0).unwrap();
    voice.set_gate(calls::Gate {
        owns_bus_name: true,
        present: true,
        local_audio_ready: true,
        sec_floor: Some(1),
        ..Default::default()
    });
    voice.registration(owner, true, false, false).unwrap();
    (b, voice)
}

fn draft(owner: Binding, number: &str) -> (Backend, calls::Service, Id) {
    let (mut b, mut voice) = line(owner);
    for event in [EventKind::Ready, EventKind::Registered] {
        let notice = calls::ims::Notice {
            binding: owner,
            serial: None,
            operation: None,
            kind: NoticeKind::Publish(event),
        };
        let _ = voice
            .observe_worker(&mut b, owner, 1, 7, None, &notice)
            .unwrap();
    }
    voice.refresh_worker(owner, 7, false, true, true).unwrap();
    let id = voice
        .prepare(&mut b, owner, 1, 2, V::Create(number))
        .unwrap()
        .created
        .unwrap();
    (b, voice, id)
}

#[test]
fn worker_not_started_keeps_the_existing_first_cs_route() {
    for owner in lines() {
        let (mut b, mut service) = line(owner);
        let evidence = super::super::super::worker_gate::Evidence::default();
        assert!(!evidence.voice_available());
        evidence.apply(&mut service, owner, true).unwrap();
        let id = service
            .prepare(&mut b, owner, 1, 2, V::Create("0008"))
            .unwrap()
            .created
            .unwrap();
        crate::api::per_sim::start_call(&mut b, &service, owner, id, false, |_| Ok(())).unwrap();
        let update = service.prepare(&mut b, owner, 2, 3, V::Start(id)).unwrap();
        let Some(calls::Intent::Cs(intent)) = update.intent else {
            panic!("expected initial CS call");
        };
        service.check_cs(&b, 4, &intent).unwrap();
        assert!(matches!(intent, voice::Intent::Submit {binding, ticket, ..}
            if binding == owner && ticket.object() == id && ticket.action() == Action::Start));
    }
}

#[test]
fn local_media_absence_requires_current_cs_and_only_precedes_the_first_start() {
    let ready = ims_adapter::Readiness {
        worker: true,
        registered: true,
        voice: true,
        ..Default::default()
    };
    for owner in lines() {
        for (installed, number, ims) in [
            (true, "+9990000001", true),
            (false, "+9990000001", false),
            (true, "0008", false),
            (true, "0000000", false),
        ] {
            let (mut b, mut service, id) = draft(owner, number);
            let mut start = Start::observed(
                owner,
                7,
                Some(3),
                Some((owner, 33)),
                10,
                20,
                offer(installed),
            )
            .unwrap();
            start.check(owner, 7, Some(3), 11).unwrap();
            start.offer.circuit = Some((owner, id));
            start
                .check_destination(&b.object(id).unwrap().number, |_, _| panic!())
                .unwrap();
            for incomplete in [
                ims_adapter::Readiness {
                    worker: false,
                    ..ready
                },
                ims_adapter::Readiness {
                    registered: false,
                    ..ready
                },
                ims_adapter::Readiness {
                    voice: false,
                    ..ready
                },
            ] {
                assert_eq!(
                    start.select(&mut service, incomplete, true, id),
                    Err(Error::InProgress)
                );
            }
            if !ims {
                assert_eq!(
                    start.select(&mut service, ready, false, id),
                    Err(Error::InProgress)
                );
                let peer = lines().into_iter().find(|b| *b != owner).unwrap();
                for wrong in [
                    None,
                    Some(peer),
                    Some(Binding {
                        generation: 3,
                        ..owner
                    }),
                ] {
                    start.offer.circuit = wrong.map(|b| (b, id));
                    assert_eq!(
                        start.select(&mut service, ready, true, id),
                        Err(Error::InProgress)
                    );
                }
                start.offer.circuit = Some((owner, id));
            }
            assert!(matches!(
                b.object(id).unwrap().state,
                State::Call(CallState::Draft, _)
            ));
            assert!(service.ims_start_ready(owner).unwrap());
            crate::api::per_sim::start_call(&mut b, &service, owner, id, true, |_| Ok(())).unwrap();
            start.select(&mut service, ready, true, id).unwrap();
            let mut pending = Some(start);
            let update = service.prepare(&mut b, owner, 2, 12, V::Start(id)).unwrap();
            match update.intent.unwrap() {
                calls::Intent::Ims(t) if ims => {
                    let mut writes = 0;
                    let _ = service
                        .dispatch_ims(&mut b, t, 13, |binding, serial, command| {
                            Start::take(&mut pending, binding, 7, Some(3), 13)?;
                            assert!(matches!(command, calls::ims::Command::Dial(s) if s == number));
                            writes += 1;
                            Ok(rt::Receipt {
                                key: rt::Key {
                                    binding,
                                    serial: 99,
                                },
                                serial: Some(serial),
                                delivery: rt::Delivery::Unknown,
                            })
                        })
                        .unwrap();
                    assert_eq!(writes, 1);
                    assert_eq!(service.uncertain(), Some(t));
                }
                calls::Intent::Cs(intent) if !ims => {
                    assert_eq!(b.object(id).unwrap().number.as_str(), number);
                    assert!(matches!(
                        Start::take(&mut pending, owner, 7, Some(3), 12),
                        Err(Error::InProgress)
                    ));
                    service.check_cs(&b, 13, &intent).unwrap();
                    let voice::Intent::Submit {
                        ticket,
                        binding,
                        serial,
                    } = intent
                    else {
                        panic!("expected initial CS call")
                    };
                    assert_eq!(
                        (
                            binding,
                            serial,
                            ticket.owner(),
                            ticket.object(),
                            ticket.action()
                        ),
                        (owner, 2, owner, id, Action::Start)
                    );
                    let _ = service
                        .observe(
                            &mut b,
                            owner,
                            14,
                            calls::Event::Cs(voice::Event::Receipt {
                                ticket,
                                outcome: Outcome::Unknown,
                            }),
                        )
                        .unwrap();
                    assert_eq!(service.cs().uncertain(), Some(ticket));
                    assert!(service.check_cs(&b, 15, &intent).is_err());
                }
                _ => panic!("unexpected voice route"),
            }
            assert!(pending.is_none());
            service.refresh_worker(owner, 7, false, true, true).unwrap();
            let mut later =
                Start::observed(owner, 7, Some(3), Some((owner, 33)), 15, 25, offer(!ims)).unwrap();
            later.offer.circuit = Some((owner, id));
            assert_eq!(
                later.select(&mut service, ready, true, id),
                Err(Error::InProgress)
            );
            if let Ok(repeated) = service.prepare(&mut b, owner, 3, 16, V::Start(id)) {
                assert!(repeated.intent.is_none());
            }
        }
    }
}

#[test]
fn national_target_uses_only_exact_home_and_a_live_catalogue() {
    let rows = br#"<r><country code="us"><network-id mcc="001" mnc="01"/></country>
        <country code="ca"><network-id mcc="001" mnc="010"/></country></r>"#;
    for (owner, home, region) in [(lines()[0], "00101", "US"), (lines()[1], "001010", "CA")] {
        let seal = Arc::new(());
        let plan = live::DialPlan::shared(None, rows, b"<apns/>", &seal);
        let sampled = || {
            let mut s = Start::new(owner, 7, Some(3), Some((owner, 33)), 10, 20).unwrap();
            s.offer.plan = Arc::clone(&plan);
            s.offer.home = Home::new(home).unwrap();
            s
        };
        let mut good = sampled();
        good.check_destination("0000000", |_, actual| {
            assert_eq!(actual, region);
            Some("+9990000001".into())
        })
        .unwrap();
        assert!(good.offer.ims_eligible);
        for unavailable in [None, Some("+00".to_owned())] {
            let mut ordinary = sampled();
            ordinary
                .check_destination("0000000", |_, _| unavailable)
                .unwrap();
            assert!(!ordinary.offer.ims_eligible);
        }
        let mut revoked = sampled();
        let outcome = revoked.check_destination("0000000", |_, _| {
            drop(seal);
            Some("+9990000001".into())
        });
        assert_eq!(outcome, Err(Error::Stale));
        assert_eq!(good.live(12), Err(Error::Stale));
        assert_eq!(
            sampled().check_destination("0000000", |_, _| panic!()),
            Err(Error::Stale)
        );
    }
}

#[test]
fn raw_act_is_scoped_to_the_worker_line_and_registration() {
    for owner in lines() {
        let peer = lines().into_iter().find(|b| *b != owner).unwrap();
        let replaced = Binding {
            generation: 5,
            ..owner
        };
        let read = |radio| Start::new(owner, 7, Some(3), radio, 10, 20);
        for radio in [
            None,
            Some((peer, 33)),
            Some((replaced, 33)),
            Some((owner, 0)),
            Some((owner, 32)),
        ] {
            assert!(read(radio).is_none());
        }
        let sample = read(Some((owner, 33))).unwrap();
        for (binding, worker, grant) in [
            (peer, 7, Some(3)),
            (replaced, 7, Some(3)),
            (owner, 8, Some(3)),
            (owner, 7, None),
            (owner, 7, Some(4)),
        ] {
            assert_eq!(sample.check(binding, worker, grant, 11), Err(Error::Stale));
        }
        assert_eq!(sample.check(owner, 7, Some(3), 9), Err(Error::Stale));
        assert_eq!(sample.check(owner, 7, Some(3), 10), Ok(()));
        assert_eq!(sample.check(owner, 7, Some(3), 19), Ok(()));
        // The lease may expire between admission and the final pipe check.
        assert_eq!(sample.live(20), Err(Error::Timeout));
    }
}

#[test]
fn incomplete_worker_or_observation_never_opens_a_dial() {
    for owner in lines() {
        let radio = Some((owner, 33));
        for (worker, grant, at, until) in [
            (0, Some(3), 10, 20),
            (7, None, 10, 20),
            (7, Some(0), 10, 20),
            (7, Some(3), 0, 20),
            (7, Some(3), 10, 10),
            (7, Some(3), 10, 9),
        ] {
            assert!(Start::new(owner, worker, grant, radio, at, until).is_none());
        }
        let stale = Binding {
            generation: 0,
            ..owner
        };
        assert!(Start::new(stale, 7, Some(3), Some((stale, 33)), 10, 20).is_none());
    }
}

#[test]
fn terminal_after_hangup_still_needs_the_original_dial_receipt() {
    for owner in lines() {
        let mut b = Backend::new(NonZeroU32::MIN);
        b.update_line(Line {
            owner,
            state: LineState::Home,
        })
        .unwrap();
        let id = b
            .create_call(Selection::Explicit(owner.slot), "0".into())
            .unwrap();
        let session = ImsSession {
            owner,
            epoch: 7,
            id: Some(id),
            dial: Some(11),
            opening: Some(Attempt::fixture(8, owner, 11, 0)),
            closing: Some(Attempt::fixture(9, owner, 12, 0)),
        };
        assert_eq!(session.outgoing(owner, 7, 11), Ok(id));
        assert_eq!(session.outgoing(owner, 8, 11), Err(Error::Stale));
        assert_eq!(session.outgoing(owner, 7, 12), Err(Error::Stale));
        let peer = lines().into_iter().find(|b| *b != owner).unwrap();
        for opening in [
            None,
            session.closing,
            Some(Attempt::fixture(0, owner, 11, 0)),
            Some(Attempt::fixture(8, peer, 11, 0)),
            Some(Attempt::fixture(8, owner, 11, 1)),
        ] {
            let other = ImsSession { opening, ..session };
            assert_eq!(other.outgoing(owner, 7, 11), Err(Error::Stale));
        }
    }
}

#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
fn only_the_exact_idle_draft_can_receive_a_circuit_witness() {
    for owner in lines() {
        let (mut b, service, id) = draft(owner, "0008");
        let mut work = Work::new(None);
        work.voice = service;
        assert_eq!(work.volte_draft(&b, owner), Some((owner, id)));
        let peer = lines().into_iter().find(|b| *b != owner).unwrap();
        assert_eq!(work.volte_draft(&b, peer), None);
        let _ = work
            .voice
            .prepare(&mut b, owner, 2, 3, V::Start(id))
            .unwrap();
        assert_eq!(work.volte_draft(&b, owner), None);
    }
}

#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
fn observation_alone_cannot_create_a_registered_worker() {
    let mut work = Work::new(None);
    for owner in lines() {
        let claimed = super::super::super::ims_work::Process {
            owner,
            worker: 7,
            phase: rt::Phase::Running,
            ready: true,
            registered: true,
            registration: Some(3),
        };
        let radio = Some((owner, 33));
        for installed in [true, false] {
            work.ims_voice.2 = Start::new(owner, 7, Some(3), radio, 10, 20);
            let o = offer(installed);
            work.volte_sample(
                claimed,
                radio,
                12..22,
                installed,
                (o.home, &o.plan),
                o.circuit,
            );
            assert!(work.ims_voice.2.is_none());
            assert!(work.ims_process().unwrap().is_none());
        }
    }
}
