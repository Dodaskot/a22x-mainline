//! Public in-memory fixtures already used by the registration and group crates.
//! No worker is launched. The service receives synthetic clock observations.
#[rustfmt::skip]
#[path = "../../ims-media/tests/support/mod.rs"]
mod media_fixture;
#[rustfmt::skip]
#[path = "../../ims-registration/tests/common/mod.rs"]
mod registration;
#[rustfmt::skip]
#[path = "../../ims-ports/tests/support/mod.rs"]
mod support;

use a22x_ims_live_ports::{
    self as live,
    dispatch::client::{Kind, SECOND},
    Availability, Binding, DialPlan, Error, Key, Local, Outcome, Source,
};
use a22x_ims_runtime::{self as rt, Ports as _};
use registration::{response, Sim, A, AOR, B, HOME};
use std::sync::Arc;
use support::{ready, templates, Random, Recorder};

const POLICY: &[(&str, &str)] = &[(HOME, "online")];
const NEXT_A: Binding = Binding { generation: 2, ..A };
const NEXT_B: Binding = Binding { generation: 2, ..B };

fn registered_home(owner: Binding, home: &str) -> Sim {
    use live::dispatch::{adapters::sip, client::Action, Ticket};
    use registration::{backup, initial, leg, one, path, session};
    let mut sim = Sim::new(owner);
    let open = one(sim.action(Action::Exchange {
        ticket: Ticket {
            owner,
            kind: Kind::Initial,
            serial: 1,
        },
        session: session(),
        requested: 7200,
        deadline_ns: 60 * SECOND,
    }));
    let domain = sip::registration_domain(home).unwrap();
    let paths = [path(1), backup(20)];
    let mut setup = initial(owner, &paths);
    setup.home = home;
    setup.profile.domain = &domain;
    let input = sim
        .reg
        .prepare(&open, sim.now, leg(1), Some(setup))
        .unwrap();
    let send = one(sim.d.step(owner, sim.now, 0, input, &mut ()).unwrap());
    let first = sim.confirm_send(&send);
    let next = sim.handoff(first.path, 1, 2, 5061);
    assert!(matches!(
        one(sim.receive(next.path, &response(200, 2, 60))),
        live::dispatch::Output::Observe { .. }
    ));
    assert_eq!(sim.reg.epoch(), Some(1));
    sim.confirm();
    sim
}

fn synthetic_access(request: live::AccessRequest) -> live::AccessSource {
    live::AccessSource {
        started_ns: request.now_ns,
        watermark: 4,
        lte: true,
        replies: Box::new(move |visit| {
            let mut body = [0; 37];
            body[0] = 1;
            body[1..7].copy_from_slice(b"00103#");
            body[7] = 0x21;
            body[8] = 1;
            body[12] = request.binding.slot.number();
            visit(live::AccessReply {
                binding: request.binding,
                epoch: request.epoch,
                dialog: request.dialog,
                sequence: 5,
                observed_ns: request.now_ns,
                lte: true,
                body: &body,
            });
        }),
    }
}

#[test]
fn live_plan_uses_independent_exact_homes_and_a_single_scoped_serving_snapshot() {
    const XML: &[u8] = br#"<serviceproviders>
        <country code="us"><network-id mcc="001" mnc="01"/></country>
        <country code="ca"><network-id mcc="001" mnc="010"/></country>
    </serviceproviders>"#;
    let mut ports = live::new(
        Random,
        Recorder::default(),
        Arc::default(),
        |_, country| match country {
            "US" => Some("+9990000001".into()),
            "CA" => Some("+9990000002".into()),
            _ => panic!(),
        },
        || 42,
    );
    live::install_plan(&mut ports, DialPlan::from_xml(Some(XML), None).into());
    let sims = [registered_home(A, "00101"), registered_home(B, "001010")];
    let now_ns = sims[0].now.max(sims[1].now);
    let request = |binding, dialog| live::AccessRequest {
        binding,
        epoch: 1,
        dialog,
        now_ns,
    };
    for sim in &sims {
        let b = sim.owner;
        live::grant(&mut ports, &sim.reg, b, 1, now_ns, ready(true), POLICY).unwrap();
        ports.set_voice(b, 1, templates(), &[]).unwrap();
        let key = request(b, 1);
        live::offer_access(&mut ports, key, Some(synthetic_access(key))).unwrap();
        assert_eq!(
            live::offer_access(&mut ports, key, Some(synthetic_access(key))),
            Err(Error::Stale)
        );
    }
    for (b, expected) in [(B, "+9990000002"), (A, "+9990000001")] {
        let call = ports.outgoing(b, 1, 1, "0000000", false).unwrap();
        assert_eq!(call.normalized.as_deref(), Some(expected));
        let suffix = format!("001030001000000{}", b.slot.number());
        assert!(call.session.pani.is_some_and(|s| s.ends_with(&suffix)));
        ports.voice_setup_failed(b, 1, 1);
        let next = ports.outgoing(b, 1, 2, "0000000", false).unwrap();
        assert_eq!(next.normalized.as_deref(), Some(expected));
        assert!(next.session.pani.is_none());
        ports.voice_setup_failed(b, 1, 2);
    }

    live::close(&mut ports, A, 1).unwrap();
    let next = registered_home(NEXT_A, "00103");
    live::grant(
        &mut ports,
        &next.reg,
        NEXT_A,
        1,
        now_ns,
        ready(true),
        POLICY,
    )
    .unwrap();
    ports.set_voice(NEXT_A, 1, templates(), &[]).unwrap();
    assert_eq!(live::close(&mut ports, A, 1), Err(Error::Stale));
    let old = request(A, 3);
    assert_eq!(
        live::offer_access(&mut ports, old, Some(synthetic_access(old))),
        Err(Error::Stale)
    );
    let result = ports.outgoing(NEXT_A, 1, 1, "0000000", false).unwrap();
    assert!(result.normalized.is_none() && result.session.pani.is_none());
    let other = ports.outgoing(B, 1, 3, "0000000", false).unwrap();
    assert_eq!(other.normalized.as_deref(), Some("+9990000002"));
    ports.voice_setup_failed(B, 1, 3);
    live::install_plan(&mut ports, Arc::default());
    assert!(ports
        .outgoing(B, 1, 4, "0000000", false)
        .unwrap()
        .normalized
        .is_none());
}

#[test]
fn missing_source_unavailable_bearer_and_wrong_epoch_revoke_or_reject_offers() {
    for b in [A, B] {
        let sim = registered_home(b, HOME);
        let mut ports = live::new(
            Random,
            Recorder::default(),
            Arc::default(),
            |_, _| None,
            || 42,
        );
        live::grant(&mut ports, &sim.reg, b, 1, sim.now, ready(true), POLICY).unwrap();
        ports.set_voice(b, 1, templates(), &[]).unwrap();
        for dialog in 1..=4 {
            let key = live::AccessRequest {
                binding: b,
                epoch: 1,
                dialog,
                now_ns: sim.now,
            };
            let mut source = synthetic_access(key);
            source.replies = Box::new(|_| panic!("revoked source must never be read"));
            if dialog == 3 {
                let stale = live::AccessRequest { epoch: 2, ..key };
                assert_eq!(
                    live::offer_access(&mut ports, stale, Some(source)),
                    Err(Error::Stale)
                );
            } else {
                live::offer_access(&mut ports, key, Some(source)).unwrap();
                match dialog {
                    1 => live::offer_access(&mut ports, key, None).unwrap(),
                    2 => {
                        live::availability(&mut ports, b, 1, sim.now, Availability::default())
                            .unwrap();
                        assert_eq!(
                            live::offer_access(&mut ports, key, Some(synthetic_access(key))),
                            Err(Error::Stale)
                        );
                        live::availability(&mut ports, b, 1, sim.now, ready(true)).unwrap();
                    }
                    _ => live::refresh(&mut ports, &sim.reg, b, 1, sim.now, ready(true)).unwrap(),
                }
            }
            let cfg = ports.outgoing(b, 1, dialog, "+9990000001", false).unwrap();
            assert!(cfg.session.pani.is_none());
            ports.voice_setup_failed(b, 1, dialog);
        }
    }
}

fn anonymous_start(ports: &mut impl rt::Ports) {
    let mut service = rt::service::Service::new();
    assert!(service.step(0, 0, ports).is_empty());
    assert_eq!(service.poll_fds(), [-1; 4]);
    for binding in [A, B, NEXT_A, NEXT_B] {
        assert!(ports.endpoint(binding, 1).is_none());
        assert!(ports.registration(binding, 1).is_none());
        assert!(ports.ussi_policy(binding, 1).is_none());
        assert_eq!(ports.entropy(binding, &mut [0; 8]), Err(Error::Stale));
        assert_eq!(
            ports.inline(key(binding, 1), Source::Ussi, false, "test"),
            Outcome::Rejected
        );
        assert!(matches!(
            ports.outgoing(binding, 1, 1, "+9990000000", false),
            Err(Error::Stale)
        ));
        assert!(matches!(
            ports.incoming(binding, 1, 1, String::new(), false),
            Err(Error::Stale)
        ));
    }
}

fn key(binding: Binding, serial: u64) -> Key {
    Key { binding, serial }
}

#[test]
fn empty_start_uses_runtime_trait_without_calling_the_owner() {
    let mut ports = live::new(
        |_: Binding, _: &mut [u8]| -> Result<(), Error> { panic!("entropy before grant") },
        |_: Key, _: u64, _: Source, _: bool, _: &str| -> Outcome { panic!("inline before grant") },
        Default::default(),
        |_, _| panic!("format before grant"),
        || panic!("branch before grant"),
    );
    ports.advance(0).unwrap();
    anonymous_start(&mut ports);
    for binding in [A, B] {
        let reg = live::Registration::new(binding).unwrap();
        assert_eq!(
            live::grant(&mut ports, &reg, binding, 1, 0, ready(false), POLICY),
            Err(Error::WrongState)
        );
        assert_eq!(ports.deadline_ns(binding), None);
    }
    ports.advance(1).unwrap();
    assert_eq!(ports.advance(0), Err(Error::Stale));
}

#[test]
fn borrow_accepted_registration_and_refresh_each_lane_independently() {
    let mut ports = live::new(
        Random,
        Recorder::default(),
        Default::default(),
        live::normalize_national,
        || 1,
    );
    let mut sims = [Sim::new(A), Sim::new(B)];
    for sim in &mut sims {
        let b = sim.owner;
        sim.grant(60);
        let other = if b == A { B } else { A };
        assert_eq!(
            live::grant(&mut ports, &sim.reg, other, 1, 0, ready(false), POLICY),
            Err(Error::Stale)
        );
        assert_eq!(
            live::grant(&mut ports, &sim.reg, b, 2, 0, ready(false), POLICY),
            Err(Error::Stale)
        );
        assert_eq!(
            live::grant(
                &mut ports,
                &sim.reg,
                b,
                1,
                0,
                Availability::default(),
                POLICY
            ),
            Err(Error::Stale)
        );
        live::grant(&mut ports, &sim.reg, b, 1, 0, ready(false), POLICY).unwrap();
        assert!(ports.endpoint(b, 1).is_some());
        assert!(ports.registration(b, 1).is_none());
        assert_eq!(ports.deadline_ns(b), Some(60 * SECOND));
        assert_eq!(
            ports.inline(key(b, 1), Source::Ussi, false, "test"),
            Outcome::Rejected
        );
        assert_eq!(
            ports.inline(key(b, 2), Source::Subscription, false, "subscribe"),
            Outcome::Confirmed
        );
    }
    for sim in &mut sims {
        let b = sim.owner;
        sim.confirm();
        ports.availability(b, 1, sim.now, ready(true)).unwrap();
        assert_eq!(ports.registration(b, 1).unwrap().identity, AOR);
        assert!(ports.ussi_policy(b, 1).is_some());
        assert!(ports.ussi_policy(b, 1).is_none());
    }
    ports.advance(SECOND).unwrap();
    for sim in &mut sims {
        let b = sim.owner;
        sim.now = SECOND;
        let send = sim.start(3, Kind::Refresh);
        let pending = sim.confirm_send(&send);
        let next = sim.handoff(pending.path, 3, 7, 5071);
        let updated = format!("sip:line{}@example.invalid", b.slot.number());
        sim.receive(next.path, &response(200, 4, 80).replace(AOR, &updated));
        let mut stale = ready(true);
        stale.network.session = live::Session::new(
            "2001:db8::8".parse().unwrap(),
            "2001:db8::2".parse().unwrap(),
            None,
        );
        assert_eq!(
            live::refresh(&mut ports, &sim.reg, b, 1, sim.now, stale),
            Err(Error::Stale)
        );
        assert_eq!(ports.registration(b, 1).unwrap().identity, AOR);
        assert_eq!(ports.deadline_ns(b), Some(60 * SECOND));
        live::refresh(&mut ports, &sim.reg, b, 1, sim.now, ready(true)).unwrap();
        let fresh = ports.registration(b, 1).unwrap();
        assert_eq!((fresh.identity, fresh.port), (updated.as_str(), 5071));
        assert_eq!(ports.deadline_ns(b), Some(81 * SECOND));
        assert!(ports.ussi_policy(b, 1).is_none());
        if b == A {
            assert_eq!(ports.registration(B, 1).unwrap().identity, AOR);
        }
    }
    let mut lost = ready(true);
    lost.network.lte = false;
    ports.availability(A, 1, SECOND, lost).unwrap();
    assert!(ports.endpoint(A, 1).is_none());
    assert!(ports.usable(B, 1));
    ports.availability(A, 1, SECOND, ready(true)).unwrap();
    ports.advance(81 * SECOND).unwrap();
    for sim in sims {
        assert!(!ports.usable(sim.owner, 1));
        assert_eq!(
            live::refresh(&mut ports, &sim.reg, sim.owner, 1, 81 * SECOND, ready(true)),
            Err(Error::Timeout)
        );
        ports.close(sim.owner, 1).unwrap();
    }
}

#[test]
fn unknown_inline_blocks_only_its_lane_even_across_card_replacement() {
    for (first, other, replacement) in [(A, B, NEXT_A), (B, A, NEXT_B)] {
        let mut ports = live::new(
            Random,
            Recorder::default(),
            Default::default(),
            live::normalize_national,
            || 1,
        );
        let mut owners = [first, other, replacement].map(Sim::new);
        for sim in &mut owners {
            sim.grant(60);
            sim.confirm();
        }
        let grant = |ports: &mut live::LivePorts<'_, Random, Recorder>, sim: &Sim| {
            live::grant(ports, &sim.reg, sim.owner, 1, sim.now, ready(true), POLICY)
        };
        grant(&mut ports, &owners[0]).unwrap();
        grant(&mut ports, &owners[1]).unwrap();
        let lost = key(first, 1);
        ports.inline_mut().verdict = Outcome::Unknown;
        assert_eq!(
            ports.inline(lost, Source::Ussi, true, "reply"),
            Outcome::Unknown
        );
        assert_eq!(ports.uncertain(first), Some(lost));
        assert_eq!(
            ports.inline(lost, Source::Ussi, true, "reply"),
            Outcome::Rejected
        );
        assert_eq!(
            ports.inline(key(first, 2), Source::Subscription, false, "next"),
            Outcome::Rejected
        );
        assert!(ports.registration(first, 1).is_none());
        ports.inline_mut().verdict = Outcome::Rejected;
        assert_eq!(
            ports.inline(key(other, 1), Source::Ussi, false, "refused"),
            Outcome::Rejected
        );
        ports.inline_mut().verdict = Outcome::Confirmed;
        assert_eq!(
            ports.inline(key(other, 2), Source::Ussi, false, "next"),
            Outcome::Confirmed
        );
        ports.close(first, 1).unwrap();
        assert_eq!(grant(&mut ports, &owners[2]), Err(Error::Aborted));
        assert_eq!(
            ports.reconcile(key(replacement, 1), Outcome::Confirmed),
            Err(Error::Stale)
        );
        assert_eq!(
            ports.reconcile(lost, Outcome::Unknown),
            Err(Error::InvalidArgs)
        );
        assert_eq!(ports.uncertain(first), Some(lost));
        ports.reconcile(lost, Outcome::Rejected).unwrap();
        assert_eq!(grant(&mut ports, &owners[0]), Err(Error::Stale));
        grant(&mut ports, &owners[2]).unwrap();
        assert!(ports.usable(replacement, 1));
        assert!(ports.usable(other, 1));
        assert_eq!(
            ports.inline(lost, Source::Ussi, true, "reply"),
            Outcome::Rejected
        );
        assert_eq!(
            ports.inline(key(replacement, 1), Source::Ussi, true, "new"),
            Outcome::Confirmed
        );
        assert_eq!(
            ports.inline_mut().writes,
            [
                (lost, 1, Source::Ussi, true, "reply".to_owned()),
                (key(other, 1), 1, Source::Ussi, false, "refused".to_owned()),
                (key(other, 2), 1, Source::Ussi, false, "next".to_owned()),
                (key(replacement, 1), 1, Source::Ussi, true, "new".to_owned()),
            ]
        );
    }
}

/// 22.12.2026, SIM1: four calls over IMS, one over the circuit network, a new
/// client. It counts its calls from one, and the next four were refused.
#[test]
fn a_new_client_of_the_same_card_calls_and_answers_at_once() {
    let plan = Arc::new(DialPlan::from_xml(None, None));
    let mut ports = live::new(Random, Recorder::default(), plan, |_, _| None, || 42);
    let invite = || "INVITE sip:local@example.invalid SIP/2.0\r\n\r\n".to_owned();
    for b in [A, B] {
        let mut sim = Sim::new(b);
        sim.grant(60);
        sim.confirm();
        let client = |ports: &mut live::LivePorts<'_, Random, Recorder>, epoch, calls| {
            let view = |reg| live::checked_view(reg, b, 1, sim.now, ready(true)).unwrap();
            // A new process continues the tickets of the old one, so its
            // registration has a higher epoch. The rest is the same line.
            let view = live::ProfileView {
                epoch,
                ..view(&sim.reg)
            };
            ports.grant(view, sim.now, ready(true), POLICY).unwrap();
            ports.outgoing_mut(b.slot).accepted(view, sim.now);
            ports.set_voice(b, epoch, templates(), &[]).unwrap();
            for dialog in 1..=calls {
                let owner = if dialog % 2 == 1 {
                    let call = ports.outgoing(b, epoch, dialog, "+9990000003", false);
                    call.map(|c| c.session.me)
                } else {
                    let call = ports.incoming(b, epoch, dialog, invite(), false);
                    call.map(|c| c.incoming.session.me)
                };
                assert!(owner.is_ok(), "{b:?} epoch {epoch} call {dialog}");
                let version = 2 + dialog;
                let seen = rt::Output::SdpVersion {
                    binding: b,
                    dialog,
                    version,
                };
                ports.observe(&seen).unwrap();
            }
            live::close(ports, b, epoch).unwrap();
        };
        // One ends before it ever registered.
        live::next_client(&mut ports, b).unwrap();
        // The first client ends without a single call over IMS.
        client(&mut ports, 1, 0);
        live::next_client(&mut ports, b).unwrap();
        client(&mut ports, 2, 4);
        // Twice in a row, and with a call that still rings.
        live::next_client(&mut ports, b).unwrap();
        live::next_client(&mut ports, b).unwrap();
        client(&mut ports, 3, 1);
        live::next_client(&mut ports, b).unwrap();
        client(&mut ports, 4, 4);
        // The end of a client of another card changes nothing here.
        let other = Binding {
            generation: b.generation + 1,
            ..b
        };
        live::next_client(&mut ports, other).unwrap();
        // Nothing of an older client fits, whatever number it has.
        for epoch in 1..=4 {
            let late = ports.outgoing(b, epoch, 9, "+9990000003", false);
            assert!(late.is_err());
            assert!(ports.incoming(b, epoch, 9, invite(), false).is_err());
        }
    }
}

#[test]
fn a_ringing_call_of_an_ended_client_does_not_block_the_next_one() {
    let plan = Arc::new(DialPlan::from_xml(None, None));
    let mut ports = live::new(Random, Recorder::default(), plan, |_, _| None, || 42);
    for b in [A, B] {
        let mut sim = Sim::new(b);
        sim.grant(60);
        sim.confirm();
        for epoch in [1, 2] {
            let view = live::ProfileView {
                epoch,
                ..live::checked_view(&sim.reg, b, 1, sim.now, ready(true)).unwrap()
            };
            ports.grant(view, sim.now, ready(true), POLICY).unwrap();
            ports.outgoing_mut(b.slot).accepted(view, sim.now);
            ports.set_voice(b, epoch, templates(), &[]).unwrap();
            // Rings, and its client is gone before any receipt.
            let invite = "INVITE sip:local@example.invalid SIP/2.0\r\n\r\n".to_owned();
            assert!(ports.incoming(b, epoch, 1, invite, false).is_ok());
            assert_eq!(live::next_client(&mut ports, b), Err(Error::InProgress));
            live::close(&mut ports, b, epoch).unwrap();
            live::next_client(&mut ports, b).unwrap();
            let late = rt::Output::SdpVersion {
                binding: b,
                dialog: 1,
                version: 9,
            };
            assert!(ports.observe(&late).is_err());
        }
    }
}

#[test]
fn two_card_generations_use_their_own_voice_profile_and_media_owner() {
    const PLANS: &[u8] = br#"<serviceproviders>
        <country code="us"><network-id mcc="001" mnc="01"/></country>
        <country code="ca"><network-id mcc="001" mnc="02"/></country>
    </serviceproviders>"#;
    let plan = Arc::new(DialPlan::from_xml(Some(PLANS), None));
    let owners = [A, B, NEXT_A, NEXT_B];
    let mut media = owners.map(|b| media_fixture::Synthetic::new(b, 1, 2));
    let mut controls: Vec<_> = owners
        .into_iter()
        .zip(&mut media)
        .map(|(b, (owner, log))| (Local::new(b, 1, owner).unwrap(), log))
        .collect();
    let mut profiles = owners.map(|_| None);
    let mut ports = live::new(
        Random,
        Recorder::default(),
        plan,
        |number, region| {
            assert_eq!(number, "0000000");
            match region {
                "US" => Some("+9990000001".into()),
                "CA" => Some("+9990000002".into()),
                _ => panic!("unexpected region"),
            }
        },
        || 42,
    );

    for ((b, (control, log)), storage) in owners.into_iter().zip(&mut controls).zip(&mut profiles) {
        let mut sim = Sim::new(b);
        sim.grant(60);
        sim.confirm();
        let observed = ready(true);
        live::grant(&mut ports, &sim.reg, b, 1, sim.now, observed, POLICY).unwrap();
        let profile: &Arc<_> = storage.insert(ports.set_voice(b, 1, templates(), &[]).unwrap());
        let view = live::checked_view(&sim.reg, b, 1, sim.now, observed).unwrap();
        let group = control
            .attach(view.multi_config().unwrap(), profile.as_ref())
            .unwrap();
        ports.set_group(b, 1, group).unwrap();
        let invite = "INVITE sip:local@example.invalid SIP/2.0\r\n\r\n".to_owned();
        let incoming = ports.incoming(b, 1, 1, invite, false).unwrap();
        assert_eq!(incoming.incoming.owner, b);
        assert!(Arc::ptr_eq(&incoming.profile, profile));
        assert_eq!(incoming.incoming.session.sdp_ver, 2);
        ports
            .observe(&rt::Output::SdpVersion {
                binding: b,
                dialog: 1,
                version: 4,
            })
            .unwrap();

        // A public numbering key is attached only at the first grant. A
        // replacement must never inherit the previous card's region.
        let number = if b.generation == 1 {
            let prefix = if b == A { "001010" } else { "001020" };
            ports.outgoing_mut(b.slot).bind(b, Some(prefix)).unwrap();
            "0000000"
        } else {
            "+9990000003"
        };
        let outgoing = ports.outgoing(b, 1, 2, number, true).unwrap();
        let expected = match b {
            A => Some("+9990000001"),
            B => Some("+9990000002"),
            _ => Some(number),
        };
        assert_eq!(outgoing.normalized.as_deref(), expected);
        assert!(Arc::ptr_eq(&outgoing.profile, profile));
        assert_eq!(outgoing.session.sdp_id, incoming.incoming.session.sdp_id);
        assert_eq!(ports.outgoing_sdp_version(b, 1, 2), 4);
        assert!(ports.group(b, 1, 2).is_none());
        let config = ports.group_config(b, 1, 2, 6).unwrap();
        assert_eq!(config.last_serial, 6);
        assert_eq!(config.path.pc, view.registration.port);
        assert!(ports.group(b, 1, 2).is_some());
        assert!(ports.group_config(b, 1, 2, 6).is_err());
        ports
            .observe(&rt::Output::SdpVersion {
                binding: b,
                dialog: 2,
                version: 7,
            })
            .unwrap();
        log.borrow_mut().lost = true;
        ports.availability(b, 1, sim.now, ready(false)).unwrap();
        let cleanup = ports.group(b, 1, 2).unwrap();
        assert!(cleanup.binding_loss());
        assert!(cleanup.release());
        assert!(cleanup.release());
        assert_eq!(log.borrow().keys.len(), 1);
        assert_eq!(log.borrow().keys[0].scope.binding, b);
        assert_eq!(log.borrow().keys[0].action, live::media::Action::Media);
        if b.generation == 2 {
            log.borrow_mut().lost = false;
            ports.availability(b, 1, sim.now, ready(true)).unwrap();
            let fallback = ports.outgoing(b, 1, 3, "0000000", false).unwrap();
            assert!(fallback.normalized.is_none());
            assert_eq!(ports.outgoing_sdp_version(b, 1, 3), 7);
            assert!(ports.group(b, 1, 2).is_none());
            ports.voice_setup_failed(b, 1, 3);
        }
        ports.close(b, 1).unwrap();
        assert!(ports.group(b, 1, 2).is_none());
    }
    assert!(ports.inline_mut().writes.is_empty());
}

#[test]
fn dispatcher_and_mm_observe_the_same_inline_disposition() {
    use live::dispatch::client::{Action, EventKind};
    for binding in [A, B] {
        for verdict in [Outcome::Rejected, Outcome::Unknown, Outcome::Confirmed] {
            let mut sim = Sim::new(binding);
            sim.grant(60);
            let mut journal = Vec::new();
            let handoff = |key: Key, epoch: u64, source: Source, answer: bool, packet: &str| {
                assert_eq!(
                    (key.binding, epoch, source, answer),
                    (binding, 1, Source::Subscription, false)
                );
                assert!(packet.starts_with(&format!("SUBSCRIBE {AOR} SIP/2.0")));
                journal.push(key);
                verdict
            };
            let mut ports = live::new(
                Random,
                handoff,
                Default::default(),
                live::normalize_national,
                || 1,
            );
            live::grant(&mut ports, &sim.reg, binding, 1, 0, ready(false), POLICY).unwrap();
            let input = registration::worker(
                binding,
                EventKind::Registration(Action::Subscribe { epoch: 1 }),
            );
            let out = sim.d.step(binding, 0, 0, input, &mut ports).unwrap();
            let rt::Output::InlineReceipt {
                key,
                source: Source::Subscription,
                outcome,
            } = out[0]
            else {
                panic!("missing subscription receipt")
            };
            assert_eq!(outcome, verdict);
            let unknown = verdict == Outcome::Unknown;
            assert_eq!(ports.uncertain(binding), unknown.then_some(key));
            assert_eq!(sim.d.uncertain(), unknown.then_some((binding, key.serial)));
            if verdict != Outcome::Confirmed {
                assert!(matches!(out.get(1), Some(rt::Output::Declined(f)) if f.key == key));
                ports.advance(SECOND).unwrap();
                let later = sim.d.step(binding, SECOND, 0, rt::Input::Tick, &mut ports);
                assert_eq!(later.is_err(), unknown);
            }
            assert_eq!(journal, [key]);
        }
    }
}

/// The only OS resource is the local kernel random source. The registration,
/// CP templates and handoff remain in-memory fixtures. No generated value is
/// recorded, printed, or sent to the synthetic inline recorder.
#[cfg(target_os = "linux")]
#[test]
fn linux_constructor_accepts_the_mm_owner_before_any_card_is_present() {
    let mut ports = live::linux(Recorder::default()).unwrap();
    ports.advance(0).unwrap();
    anonymous_start(&mut ports);
    for b in [A, B] {
        let mut sim = Sim::new(b);
        sim.grant(60);
        sim.confirm();
        live::grant(&mut ports, &sim.reg, b, 1, sim.now, ready(true), POLICY).unwrap();
        ports.set_voice(b, 1, templates(), &[]).unwrap();
        let config = ports.outgoing(b, 1, 1, "+9990000000", false).unwrap();
        let _ = (config.session.fresh_branch)();
        ports.voice_setup_failed(b, 1, 1);
        ports.close(b, 1).unwrap();
    }
    assert!(ports.inline_mut().writes.is_empty());
}
