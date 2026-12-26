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
            // Model only. The emergency number goes to the circuit path.
            (true, "112", false),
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
                    start.select(&mut service, incomplete, true, true, id),
                    Err(Error::InProgress)
                );
            }
            if !ims {
                assert_eq!(
                    start.select(&mut service, ready, false, false, id),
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
                        start.select(&mut service, ready, true, true, id),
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
            start.select(&mut service, ready, true, true, id).unwrap();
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
                later.select(&mut service, ready, true, true, id),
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
            work.ims_voice.2[owner.slot as usize] = Start::new(owner, 7, Some(3), radio, 10, 20);
            let o = offer(installed);
            work.volte_sample(
                claimed,
                radio,
                12..22,
                installed,
                (o.home, &o.plan),
                o.circuit,
            );
            assert!(work.ims_voice.2[owner.slot as usize].is_none());
            assert!(work.ims_process().unwrap().is_none());
        }
    }
}

/// The real handoff with its journal. The worker has a registration for the
/// voice service, but the line sample was not there in time, as on the phone
/// on 22.12.2026: "Core.Timeout" 2.5 ms after "start, IMS handoff".
#[cfg(all(feature = "service", not(feature = "guest")))]
fn keeps_its_draft(owner: Binding) {
    for sampled in [false, true] {
        let (mut b, service, id) = draft(owner, "+9990000001");
        let (io, root) = Transport::interface_fixture(owner);
        let mut work = Work::new(Some(io));
        work.voice = service;
        if sampled {
            // Taken for the start, and too old when the disk was done.
            work.ims_voice.2[owner.slot as usize] =
                Start::new(owner, 7, Some(3), Some((owner, 33)), 10, 20);
        }
        assert_eq!(work.untouched_draft(&b), Some((owner, id)));
        b.drain().for_each(drop);
        for _ in 0..3 {
            let serial = 10 + work.next_serial().unwrap();
            let now = boottime().unwrap();
            let update = work
                .voice
                .prepare(&mut b, owner, serial, now, V::Start(id))
                .unwrap();
            let Some(calls::Intent::Ims(token)) = update.intent else {
                panic!("expected the IMS route");
            };
            assert!(work.issue_ims_voice(&mut b, token).is_err());
            assert_eq!(work.untouched_draft(&b), Some((owner, id)));
            assert_eq!(b.drain().count(), 0);
            assert!(work.completed.is_empty() && work.ims_voice.idle());
            work.io().unwrap().journal_idle().unwrap();
        }
        std::fs::remove_dir(root).unwrap();
    }
}

#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
fn a_dial_without_a_fresh_sample_on_sim1_keeps_its_draft_and_a_clean_journal() {
    keeps_its_draft(lines()[0]);
}

#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
fn a_dial_without_a_fresh_sample_on_sim2_keeps_its_draft_and_a_clean_journal() {
    keeps_its_draft(lines()[1]);
}

/// The circuit handoff with its journal, against a port that refuses to
/// take the frame.
#[cfg(all(feature = "service", not(feature = "guest")))]
fn keeps_its_circuit_draft(owner: Binding) {
    let (mut b, mut service) = line(owner);
    let id = service
        .prepare(&mut b, owner, 1, 2, V::Create("0008"))
        .unwrap()
        .created
        .unwrap();
    let (io, root) = Transport::interface_fixture(owner);
    let mut work = Work::new(Some(io));
    work.voice = service;
    b.drain().for_each(drop);
    for _ in 0..3 {
        let serial = 10 + work.next_serial().unwrap();
        let now = boottime().unwrap();
        let update = work
            .voice
            .prepare(&mut b, owner, serial, now, V::Start(id))
            .unwrap();
        let Some(calls::Intent::Cs(voice::Intent::Submit { ticket, .. })) = update.intent else {
            panic!("expected the circuit path");
        };
        assert!(work.issue_call(&mut b, ticket, serial, None).is_err());
        assert_eq!(work.untouched_draft(&b), Some((owner, id)));
        assert_eq!(b.drain().count(), 0);
        assert!(work.completed.is_empty() && work.call.is_none());
        work.io().unwrap().journal_idle().unwrap();
    }
    std::fs::remove_dir(root).unwrap();
}

#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
fn a_circuit_dial_the_port_refused_on_sim1_keeps_its_draft_and_a_clean_journal() {
    keeps_its_circuit_draft(lines()[0]);
}

#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
fn a_circuit_dial_the_port_refused_on_sim2_keeps_its_draft_and_a_clean_journal() {
    keeps_its_circuit_draft(lines()[1]);
}

/// LTE is gone, 2G is there and the client has not ended yet. The call is
/// one circuit dial, and the observation is for no other draft or line.
#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
fn a_dial_just_after_lte_is_a_circuit_call_and_never_one_over_ims() {
    let ready = ims_adapter::Readiness {
        worker: true,
        registered: true,
        voice: true,
        ..Default::default()
    };
    for owner in lines() {
        let (mut b, mut service, id) = draft(owner, "+9990000001");
        let o = offer(true);
        let older = |line, sampled, draft| Start::older(line, sampled, (o.home, &o.plan), draft);
        let line = (owner, 7, Some(3));
        let peer = lines().into_iter().find(|b| *b != owner).unwrap();
        assert!(older((owner, 7, None), 10..20, (owner, id)).is_none());
        assert!(older((owner, 0, Some(3)), 10..20, (owner, id)).is_none());
        assert!(older(line, 10..10, (owner, id)).is_none());
        assert!(older(line, 10..20, (peer, id)).is_none());
        let mut start = older(line, 10..20, (owner, id)).unwrap();
        assert_eq!(start.check(owner, 7, Some(3), 20), Err(Error::Timeout));
        assert_eq!(start.check(owner, 8, Some(3), 12), Err(Error::Stale));
        // A number which IMS could take does not bring the IMS route back.
        start
            .check_destination("+9990000001", |_, _| Some("+9990000001".into()))
            .unwrap();
        assert!(!start.offer.ims_eligible);
        let lost = start.select(&mut service, ready, false, false, id);
        assert_eq!(lost, Err(Error::InProgress));
        start.select(&mut service, ready, true, true, id).unwrap();
        let update = service.prepare(&mut b, owner, 2, 12, V::Start(id)).unwrap();
        assert!(matches!(
            update.intent,
            Some(calls::Intent::Cs(voice::Intent::Submit { .. }))
        ));
        let mut pending = older(line, 10..20, (owner, id));
        assert!(Start::take(&mut pending, owner, 7, Some(3), 12).is_err());
    }
}

/// Flight mode, or a cellar: the line has its registration over Wi-Fi and no
/// mobile network. It dials there, and nowhere without that registration.
#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
fn a_line_with_wifi_alone_dials_over_ims() {
    for owner in lines() {
        for air in [false, true] {
            let (mut b, mut service, id) = draft(owner, "+9990000001");
            b.update_line(Line {
                owner,
                state: LineState::Searching,
            })
            .unwrap();
            b.serve_over_wifi(owner.slot, air);
            assert_eq!(b.in_service(owner), air);
            let start = service.prepare(&mut b, owner, 2, 12, V::Start(id));
            if !air {
                assert!(start.is_err());
                continue;
            }
            assert!(matches!(start.unwrap().intent, Some(calls::Intent::Ims(_))));
            // The next change of the radio ends it until it is said again.
            for state in [LineState::Home, LineState::Searching] {
                b.update_line(Line { owner, state }).unwrap();
                assert_eq!(b.in_service(owner), state == LineState::Home);
            }
        }
    }
}

/// LTE is gone, 2G is there and the client has not ended yet: a number for
/// help does not wait for the client any more. It is the same dial as with a
/// sample of LTE, and there is one of it.
#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
fn a_call_for_help_just_after_lte_leaves_at_once_and_once_only() {
    const LTE: u32 = 1 << 14;
    const EDGE: u32 = 1 << 4;
    let ready = ims_adapter::Readiness {
        worker: true,
        registered: true,
        voice: true,
        ..Default::default()
    };
    for owner in lines() {
        for number in ["112", "110", "+9990000001"] {
            let (mut b, service, id) = draft(owner, number);
            let mut work = Work::new(None);
            work.voice = service;
            // Without an observation it waits, as it did until the end of
            // the client.
            let object = b.object(id).unwrap();
            let waits = work.volte_start(owner, true, object, 12);
            assert_eq!(waits, Err(Error::InProgress));
            assert_eq!(work.start_stage, "no line sample");
            let peer = lines().into_iter().find(|b| *b != owner).unwrap();
            // No circuit domain, the one of the other SIM, LTE, or nothing.
            for (circuit, access) in [
                (None, EDGE),
                (Some(peer), EDGE),
                (Some(owner), LTE),
                (Some(owner), LTE | EDGE),
                (Some(owner), 0),
            ] {
                let taken = work.volte_older_draft(&b, owner, circuit, access);
                assert_eq!(taken, None, "{number}");
            }
            let taken = work.volte_older_draft(&b, owner, Some(owner), EDGE);
            assert_eq!(taken, Some((owner, id)), "{number}");
            let o = offer(true);
            let line = (owner, 7, Some(3));
            let numbering = (o.home, &o.plan);
            let mut start = Start::older(line, 10..20, numbering, taken.unwrap()).unwrap();
            start.check(owner, 7, Some(3), 12).unwrap();
            start.check_destination(number, |_, _| None).unwrap();
            let mut service = std::mem::replace(&mut work.voice, calls::Service::new(false, false));
            start.select(&mut service, ready, true, true, id).unwrap();
            let update = service.prepare(&mut b, owner, 2, 12, V::Start(id)).unwrap();
            assert!(
                matches!(update.intent, Some(calls::Intent::Cs(voice::Intent::Submit {
                    ticket, .. })) if ticket.owner() == owner && ticket.object() == id)
            );
            // Asked again, there is no second dial and no second draft.
            let again = service.prepare(&mut b, owner, 3, 13, V::Start(id));
            assert!(again.is_err() || again.is_ok_and(|u| u.intent.is_none()));
            work.voice = service;
            assert_eq!(
                work.volte_older_draft(&b, owner, Some(owner), EDGE),
                None,
                "{number}"
            );
        }
    }
}

/// Registered with IMS on LTE, without the circuit domain. The emergency
/// number takes the circuit path which it takes with that domain.
#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
fn without_the_circuit_domain_only_an_emergency_number_keeps_the_circuit_path() {
    let ready = ims_adapter::Readiness {
        worker: true,
        registered: true,
        voice: true,
        ..Default::default()
    };
    for owner in lines() {
        for (number, emergency) in [("112", true), ("110", true), ("0008", false)] {
            let (mut b, mut service, id) = draft(owner, number);
            let radio = Some((owner, 33));
            let mut start = Start::observed(owner, 7, Some(3), radio, 10, 20, offer(true)).unwrap();
            start.check_destination(number, |_, _| None).unwrap();
            assert!(!start.offer.ims_eligible);
            let mut work = Work::new(None);
            work.voice = service;
            let line = work.emergency_line(&b, owner);
            assert_eq!(line, emergency.then_some(owner));
            service = work.voice;
            start.offer.circuit = line.map(|owner| (owner, id));
            let lane = voice::wire::emergency(number, true);
            let chosen = start.select(&mut service, ready, lane, false, id);
            if !emergency {
                assert_eq!(chosen, Err(Error::InProgress));
                continue;
            }
            chosen.unwrap();
            let update = service.prepare(&mut b, owner, 2, 12, V::Start(id)).unwrap();
            assert!(
                matches!(update.intent, Some(calls::Intent::Cs(voice::Intent::Submit {
                ticket, .. })) if ticket.owner() == owner && ticket.object() == id)
            );
        }
    }
}

/// IMS-06, a card of a foreign operator abroad. The visited network gives no
/// IMS connection, so there is no worker and no registration. The circuit
/// network, here only 2G, takes the call and the refusal is not a wait.
#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
fn abroad_without_ims_a_call_takes_the_circuit_or_ends_at_once() {
    for owner in lines() {
        for circuit in [true, false] {
            let (mut b, mut service) = line(owner);
            let state = if circuit {
                LineState::Roaming
            } else {
                LineState::Searching
            };
            b.update_line(Line { owner, state }).unwrap();
            service.registration(owner, circuit, false, false).unwrap();
            let created = service.prepare(&mut b, owner, 1, 2, V::Create("+9990000001"));
            if !circuit {
                // Refused at once: no draft, nothing to send or to repeat.
                assert!(matches!(created, Err(calls::Error::WrongState)));
                assert_eq!(service.current_call(&b, owner).unwrap(), None);
                continue;
            }
            let id = created.unwrap().created.unwrap();
            let started = service.prepare(&mut b, owner, 2, 3, V::Start(id)).unwrap();
            assert!(matches!(
                started.intent,
                Some(calls::Intent::Cs(voice::Intent::Submit { .. }))
            ));
        }
    }
}
