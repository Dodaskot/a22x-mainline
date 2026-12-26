mod common;
use a22x_ims_outgoing::{
    dispatch::{
        mo::{Driver, Input, Output},
        Outcome,
    },
    AccessReply, AccessRequest, AccessSource, Binding, Calls, Context, DialPlan, Error, LiveAccess,
    Outgoing,
};
use common::{context, fixture::*, formatting, owner, seed, PLANS};
use std::cell::{Cell, RefCell};
use std::sync::Arc;

fn view(ctx: Context<'_>) -> a22x_ims_ports::ProfileView<'_> {
    a22x_ims_ports::ProfileView {
        binding: ctx.binding,
        epoch: ctx.epoch,
        registration: ctx.registration,
        ps: ctx.ps,
        policy: ctx.policy,
        until_ns: 2 * SECOND,
        home: "00101",
    }
}

fn request(ctx: Context<'_>) -> AccessRequest {
    AccessRequest {
        binding: ctx.binding,
        epoch: ctx.epoch,
        dialog: ctx.dialog,
        now_ns: ctx.now_ns,
    }
}

fn report(key: AccessRequest, body: &[u8]) -> AccessReply<'_> {
    AccessReply {
        binding: key.binding,
        epoch: key.epoch,
        dialog: key.dialog,
        sequence: 10,
        observed_ns: key.now_ns,
        lte: true,
        body,
    }
}

fn network(binding: Binding) -> [u8; 37] {
    let mut body = [0; 37];
    body[0] = 1;
    body[1..7].copy_from_slice(if binding == ONE { b"00103#" } else { b"001030" });
    body[7] = if binding == ONE { 0x21 } else { 0x23 };
    body[8] = 1;
    body[12] = 2;
    body
}

#[test]
fn first_matching_network_reply_reaches_the_invite_once_or_is_omitted() {
    for binding in [ONE, TWO] {
        for malformed in [true, false] {
            let source = config(binding, false);
            let ctx = context(binding, &source.profile, &[]);
            let key = request(ctx);
            let mut calls =
                Calls::new(Arc::default(), formatting, || 1).with_access(LiveAccess::default());
            calls.accepted(view(ctx), 0);
            let snapshot = AccessSource {
                started_ns: READY - 249_999_999,
                watermark: 9,
                lte: true,
                replies: Box::new(move |visit| {
                    let body = network(binding);
                    let other = if binding == ONE { TWO } else { ONE };
                    visit(AccessReply {
                        binding: other,
                        ..report(key, &body)
                    });
                    visit(AccessReply {
                        binding: Binding {
                            generation: binding.generation + 1,
                            ..binding
                        },
                        ..report(key, &body)
                    });
                    visit(AccessReply {
                        epoch: 2,
                        ..report(key, &body)
                    });
                    visit(AccessReply {
                        dialog: 2,
                        ..report(key, &body)
                    });
                    visit(AccessReply {
                        sequence: 9,
                        ..report(key, &body)
                    });
                    visit(report(key, if malformed { &[] } else { &body }));
                    visit(AccessReply {
                        sequence: 11,
                        ..report(key, &network(other))
                    });
                }),
            };
            calls.offer_access(key, Some(snapshot)).unwrap();
            let cfg = calls.outgoing(ctx, NUMBER, false, &mut seed).unwrap();
            let (driver, initial) = Driver::new(binding, DIALOG, 0, cfg).unwrap();
            assert!(initial.is_empty());
            let mut owner = Owner {
                driver,
                binding,
                now: READY,
                last_serial: 0,
            };
            owner.prepare();
            let output = owner.step(Input::Permit(true));
            let invite = packet(&output);
            let header = "P-Access-Network-Info: ";
            assert_eq!(invite.matches(header).count(), usize::from(!malformed));
            if !malformed {
                let expected = if binding == ONE {
                    "3GPP-E-UTRAN-FDD;utran-cell-id-3gpp=0010300010000002"
                } else {
                    "3GPP-E-UTRAN-TDD;utran-cell-id-3gpp=00103000010000002"
                };
                assert!(invite.contains(&format!("{header}{expected}\r\n")));
            }
            let next = Context { dialog: 2, ..ctx };
            let stale = AccessSource {
                started_ns: READY,
                watermark: 9,
                lte: true,
                replies: Box::new(|_| panic!("already consumed reply")),
            };
            calls.offer_access(request(next), Some(stale)).unwrap();
            let cfg = calls.outgoing(next, NUMBER, false, &mut seed).unwrap();
            assert!(cfg.session.pani.is_none());
        }
    }
}

#[test]
fn no_read_outside_authorized_turn_and_no_header_after_lte_or_clock_loss() {
    for binding in [ONE, TWO] {
        let source = config(binding, false);
        let ctx = context(binding, &source.profile, &[]);
        for case in 0..10 {
            let mut key = request(ctx);
            let mut calls =
                Calls::new(Arc::default(), formatting, || 1).with_access(LiveAccess::default());
            calls.accepted(view(ctx), 1);
            let mut snapshot = AccessSource {
                started_ns: READY - 1,
                watermark: 9,
                lte: true,
                replies: Box::new(|_| panic!("not authorized to consume the source")),
            };
            match case {
                0 => snapshot.started_ns = READY - 250_000_000,
                1 => snapshot.started_ns = 0,
                2 => snapshot.started_ns = READY + 1,
                3 => snapshot.lte = false,
                4 => key.dialog += 1,
                5 => key.now_ns -= 1,
                6 => {}
                _ => {
                    snapshot.replies = Box::new(move |visit| {
                        let body = network(binding);
                        let mut row = report(key, &body);
                        match case {
                            7 => row.observed_ns = READY + 1,
                            8 => row.observed_ns = READY - 2,
                            _ => row.lte = false,
                        }
                        visit(row);
                        visit(AccessReply {
                            sequence: 11,
                            ..report(key, &body)
                        });
                    })
                }
            }
            calls.offer_access(key, Some(snapshot)).unwrap();
            let number = if case == 6 { "12" } else { NUMBER };
            let cfg = calls.outgoing(ctx, number, false, &mut seed).unwrap();
            assert!(cfg.session.pani.is_none());
            let next = Context { dialog: 2, ..ctx };
            assert!(calls
                .outgoing(next, NUMBER, false, &mut seed)
                .unwrap()
                .session
                .pani
                .is_none());
        }
    }
}

#[test]
fn exact_home_never_inherits_a_serving_hint_or_a_replaced_plan() {
    let plan = Arc::new(DialPlan::from_xml(Some(PLANS), None));
    for binding in [ONE, TWO] {
        let source = config(binding, false);
        let mut ctx = context(binding, &source.profile, &[]);
        let mut calls = Calls::new(
            Arc::clone(&plan),
            |_, country| {
                assert_eq!(country, "US");
                Some("+9990000001".into())
            },
            || 1,
        )
        .with_access(LiveAccess::default());
        calls.bind(binding, Some("001020")).unwrap();
        calls.install_plan(Arc::clone(&plan));
        calls.accepted(view(ctx), 0);
        calls.install_plan(Arc::clone(&plan));
        assert_eq!(
            calls
                .outgoing(ctx, "0000000", false, &mut seed)
                .unwrap()
                .normalized
                .as_deref(),
            Some("+9990000001")
        );
        for replacement in [
            Arc::new(DialPlan::from_xml(Some(PLANS), None)),
            Arc::clone(&plan),
            Arc::default(),
        ] {
            calls.install_plan(replacement);
            assert!(matches!(
                calls.outgoing(ctx, "0000000", false, &mut ()),
                Err(Error::Stale)
            ));
            ctx.dialog += 1;
            assert!(calls
                .outgoing(ctx, "0000000", false, &mut ())
                .unwrap()
                .normalized
                .is_none());
        }
        ctx.dialog += 1;
        assert_eq!(
            calls
                .outgoing(ctx, "+9990000001", false, &mut seed)
                .unwrap()
                .normalized
                .as_deref(),
            Some("+9990000001")
        );
    }
}

#[test]
fn catalogue_loss_during_setup_spends_the_dialog_without_an_invite() {
    let source = config(ONE, false);
    let ctx = context(ONE, &source.profile, &[]);
    for during_entropy in [true, false] {
        let seal = Arc::new(());
        let plan = DialPlan::shared(None, PLANS, b"<apns/>", &seal);
        let owner = RefCell::new(Some(seal));
        let mut calls = Calls::new(plan, formatting, || panic!()).with_access(|_, _, _, _| {
            assert!(!during_entropy);
            owner.take();
            None
        });
        calls.bind(ONE, Some("001010")).unwrap();
        let mut entropy = |b, bytes: &mut [u8]| {
            if during_entropy {
                owner.take();
            }
            seed(b, bytes)
        };
        let cfg = calls
            .outgoing(ctx, &NUMBER[2..], false, &mut entropy)
            .unwrap();
        assert!(owner.borrow().is_none() && cfg.normalized.is_none() && cfg.session.pani.is_none());
        let (_, events) = Driver::new(ONE, ctx.dialog, 0, cfg).unwrap();
        assert_eq!(reports(&events), ["fallback not-a-full-number"]);
        assert!(matches!(
            calls.outgoing(ctx, NUMBER, false, &mut seed),
            Err(Error::Stale)
        ));
    }
}

#[test]
fn normalization_and_route_snapshot_keep_the_correct_binding() {
    let source = config(ONE, false);
    let second = config(TWO, true);
    let plan = Arc::new(DialPlan::from_xml(Some(PLANS), None));
    let regions = RefCell::new(Vec::new());
    let mut calls = Calls::new(
        plan,
        |n, region| {
            regions.borrow_mut().push(region.to_owned());
            formatting(n, region)
        },
        || 0x123,
    );
    for (b, key) in [(ONE, "001010"), (TWO, "001020")] {
        calls.bind(b, Some(key)).unwrap();
    }
    let mut routes = source.session.routes.clone();
    let ctx = context(ONE, &source.profile, &routes);
    assert_eq!((ctx.registration.port, ctx.ps), (4321, 4322));
    let a = calls.outgoing(ctx, &NUMBER[2..], false, &mut seed).unwrap();
    let mut ctx = context(TWO, &second.profile, &routes);
    ctx.ps = 5382;
    assert_eq!(ctx.registration.port, 4321);
    let b = calls.outgoing(ctx, &NUMBER[2..], true, &mut seed).unwrap();
    assert_eq!(&*regions.borrow(), &["US", "CA"]);
    routes.clear();
    assert!(!a.multi && b.multi);
    assert!(Arc::ptr_eq(&a.profile, &source.profile));
    assert!(Arc::ptr_eq(&b.profile, &second.profile));
    for (c, port) in [(a, 4322), (b, 5382)] {
        assert_eq!(c.normalized.as_deref(), Some(NUMBER));
        let s = c.session;
        assert_eq!(s.routes, source.session.routes);
        assert_eq!(s.identity, source.session.identity);
        assert_eq!(s.contact, source.session.contact);
        assert_eq!(s.server, source.session.server);
        assert_eq!((s.me, s.pcscf), (source.session.me, source.session.pcscf));
        assert_eq!((s.port, s.proxy_port), (port, 5060));
        assert_eq!((s.call_id, s.from_tag, s.sdp_id), (0xab, 0xcd, 7));
        assert_eq!((s.fresh_branch)(), 0x123);
        assert!(s.pani.is_none());
    }
}

#[test]
fn generation_change_drops_the_regional_hint_and_fences_old_calls() {
    let source = config(ONE, false);
    let mut ctx = context(ONE, &source.profile, &[]);
    let mut calls = Calls::new(
        Arc::new(DialPlan::from_xml(Some(PLANS), None)),
        formatting,
        || 1,
    );
    for key in ["", "00101", "0010100", "00101a"] {
        assert_eq!(calls.bind(ONE, Some(key)), Err(Error::InvalidArgs));
    }
    calls.bind(ONE, Some("001010")).unwrap();
    assert_eq!(calls.bind(ONE, Some("001020")), Err(Error::Stale));
    assert!(calls
        .outgoing(ctx, &NUMBER[2..], false, &mut seed)
        .unwrap()
        .normalized
        .is_some());
    let replacement = Binding {
        generation: ONE.generation + 1,
        ..ONE
    };
    let next = config(replacement, false);
    ctx = context(replacement, &next.profile, &[]);
    let result = calls.outgoing(ctx, &NUMBER[2..], false, &mut ()).unwrap();
    assert!(result.normalized.is_none());
    assert_eq!(calls.bind(ONE, Some("001010")), Err(Error::Stale));
    assert!(matches!(
        calls.outgoing(context(ONE, &source.profile, &[]), NUMBER, false, &mut seed),
        Err(Error::Stale)
    ));
    ctx.dialog += 1;
    assert_eq!(
        calls
            .outgoing(ctx, NUMBER, false, &mut seed)
            .unwrap()
            .normalized
            .as_deref(),
        Some(NUMBER)
    );
}

#[test]
fn ordinary_dialing_never_uses_access_entropy_or_an_invite() {
    let source = config(ONE, false);
    let mut ctx = context(ONE, &source.profile, &[]);
    let mut calls = Calls::new(
        Arc::new(DialPlan::from_xml(Some(PLANS), None)),
        |_, _| Some("+123\nX".into()),
        || panic!(),
    )
    .with_access(|_, _, _, _| panic!("no radio observation for a fallback"));
    calls.bind(ONE, Some("001010")).unwrap();
    for number in [
        "",
        "12",
        "1234567890",
        "*123#",
        "+12\r\nX",
        "１２３４５６７８９",
    ] {
        let cfg = calls.outgoing(ctx, number, false, &mut ()).unwrap();
        assert_eq!(cfg.normalized, None);
        let (driver, out) = Driver::new(ONE, ctx.dialog, 0, cfg).unwrap();
        assert!(driver.done() && out.len() == 1);
        assert_eq!(reports(&out), ["fallback not-a-full-number"]);
        ctx.dialog += 1;
    }
}

#[test]
fn entropy_failure_spends_one_dialog_and_never_looks_up_access() {
    let source = config(ONE, false);
    let mut ctx = context(ONE, &source.profile, &[]);
    let requests = Cell::new(0);
    let mut entropy = |b: Binding, bytes: &mut [u8]| {
        assert_eq!((b, bytes.len()), (ONE, 12));
        requests.set(requests.get() + 1);
        Err(Error::Aborted)
    };
    let mut calls = Calls::new(Arc::default(), formatting, || 1).with_access(|_, _, _, _| panic!());
    assert!(matches!(
        calls.outgoing(ctx, NUMBER, false, &mut entropy),
        Err(Error::Aborted)
    ));
    calls.bind(ONE, None).unwrap();
    assert!(matches!(
        calls.outgoing(ctx, NUMBER, false, &mut entropy),
        Err(Error::Stale)
    ));
    ctx.dialog += 1;
    ctx.now_ns -= 1;
    assert!(matches!(
        calls.outgoing(ctx, NUMBER, false, &mut entropy),
        Err(Error::Stale)
    ));
    assert_eq!(requests.get(), 1);
}

#[test]
fn invalid_transport_is_rejected_before_callbacks() {
    let source = config(ONE, false);
    let ctx = context(ONE, &source.profile, &[]);
    let mut calls = Calls::new(Arc::default(), formatting, || 1);
    for i in 0..6 {
        let mut bad = ctx;
        bad.dialog += i;
        match i {
            0 => bad.registration.me = "::",
            1 => bad.registration.pcscf = "ff02::1",
            2 => bad.registration.me = "192.0.2.1",
            3 => bad.registration.port = 0,
            4 => bad.registration.proxy_port = 0,
            _ => bad.ps = 0,
        }
        assert!(matches!(
            calls.outgoing(bad, NUMBER, false, &mut ()),
            Err(Error::Protocol)
        ));
    }
}

#[test]
fn a_single_scoped_observation_is_optional_and_validated() {
    let source = config(ONE, false);
    let mut ctx = context(ONE, &source.profile, &[]);
    let mut calls = Calls::new(Arc::default(), formatting, || 1).with_access(|b, e, d, now| {
        assert_eq!((b, e, now), (ONE, 1, READY));
        let mut info = [0; 37];
        if d == 1 {
            info[0] = 1;
            info[1..7].copy_from_slice(b"00101#");
            info[7] = 0x21;
            info[8] = 1;
            info[12] = 2;
        }
        Some(info)
    });
    let config = calls.outgoing(ctx, NUMBER, false, &mut seed).unwrap();
    assert_eq!(
        config.session.pani.as_deref(),
        Some("3GPP-E-UTRAN-FDD;utran-cell-id-3gpp=0010100010000002")
    );
    ctx.dialog += 1;
    assert!(calls
        .outgoing(ctx, NUMBER, false, &mut seed)
        .unwrap()
        .session
        .pani
        .is_none());
}

#[test]
fn active_registration_loss_cleans_up_once_with_or_without_a_pending_release() {
    use a22x_ims_adapters::worker::{registration::Loss, service::Voice};

    for binding in [ONE, TWO] {
        for multi in [false, true] {
            for pending_release in [false, true] {
                let mut call = owner(binding, multi, 2);
                let active = call.active();
                if multi {
                    // A refused handoff leaves the original driver responsible.
                    assert!(matches!(active.last(), Some(Output::Handoff { .. })));
                    assert!(call.complete(Outcome::Rejected).is_empty());
                }
                // D18 ignores a late refusal of the already accepted INVITE.
                // It cannot cancel the talk timer or enter CS fallback.
                let refresh = call.driver.deadline_ns().unwrap();
                call.now += SECOND;
                let late = response(603, "", "");
                assert!(call.step(Input::Packet(&late)).is_empty());
                assert_eq!(call.driver.deadline_ns(), Some(refresh));
                let removed = Voice::BindingRemoved(Loss::Rejected);
                let result = call.step(Input::Control {
                    action: &removed,
                    rejected: pending_release,
                });
                if pending_release {
                    assert_eq!(result.len(), 1);
                    assert!(packet(&result).contains("CSeq: 2 BYE\r\n"));
                    assert_eq!(
                        call.driver.pending_release_deadline_ns(),
                        Some(call.now + 2 * SECOND)
                    );
                } else {
                    assert!(result.is_empty());
                }
                let mut out = call.step(Input::Control {
                    action: &Voice::SessionLost,
                    rejected: false,
                });
                if pending_release {
                    assert!(out.is_empty());
                    out = call.confirm();
                }
                // The worker has already taken ownership of the terminal
                // line. Driver output is strictly the two cleanup plans.
                for expected in ["media stop", "list None"] {
                    assert_eq!(out.len(), 1);
                    let Output::Plan { serial, plan } = out.pop().unwrap() else {
                        panic!("expected only local cleanup");
                    };
                    assert_eq!(plan_event(binding, serial, plan).as_deref(), Some(expected));
                    out = call.confirm();
                }
                assert!(out.is_empty());
                assert!(call.driver.done());
                assert_eq!(call.driver.pending(), None);
                assert_eq!(call.driver.deadline_ns(), None);
            }
        }
    }
}

#[test]
fn unknown_invite_receipt_never_reenters_delivery() {
    for binding in [ONE, TWO] {
        let mut owner = owner(binding, true, 9);
        owner.prepare();
        let invite = owner.step(Input::Permit(true));
        assert!(packet(&invite).starts_with("INVITE "));
        let result = owner.complete(Outcome::Unknown);
        assert!(matches!(
            &result[..],
            [Output::Failed {
                uncertain: true,
                ..
            }]
        ));
        assert!(owner.driver.done());
        assert!(matches!(
            owner
                .driver
                .step(binding, DIALOG, READY + SECOND, Input::Tick),
            Err(Error::Stale)
        ));
    }
}

#[test]
fn a_second_call_shares_the_dialog_owner_but_never_its_identifiers() {
    let source = config(ONE, true);
    let routes = source.session.routes.clone();
    let mut calls = Calls::new(Arc::new(DialPlan::default()), formatting, || 0x123)
        .with_access(LiveAccess::default());
    let mut fill = 0;
    let mut entropy = |_: Binding, bytes: &mut [u8]| {
        fill += 1;
        bytes.fill(fill);
        Ok(())
    };
    let ctx = context(ONE, &source.profile, &routes);
    // The first call of a group can be an incoming one: no setup before.
    let a = calls.second(ctx, NUMBER, &mut entropy).unwrap();
    let first = calls.outgoing(ctx, NUMBER, true, &mut entropy).unwrap();
    assert!(calls.outgoing(ctx, NUMBER, true, &mut entropy).is_err());
    let b = calls.second(ctx, NUMBER, &mut entropy).unwrap();
    for c in [&a, &b] {
        assert!(c.multi && Arc::ptr_eq(&c.profile, &source.profile));
        assert_eq!(c.normalized.as_deref(), Some(NUMBER));
        assert_ne!(c.session.call_id, first.session.call_id);
        assert!(c.session.pani.is_none());
    }
    assert_ne!(a.session.call_id, b.session.call_id);
    // A replaced card or an older turn is refused.
    let mut stale = ctx;
    stale.now_ns = ctx.now_ns.wrapping_sub(1);
    assert!(calls.second(stale, NUMBER, &mut entropy).is_err() || ctx.now_ns == 0);
    let mut other = ctx;
    other.binding.generation += 1;
    assert_eq!(
        calls.second(other, NUMBER, &mut entropy).err(),
        Some(Error::Stale)
    );
}
