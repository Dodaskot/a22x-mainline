mod common;
#[path = "common/oracle.rs"]
mod oracle;
use a22x_ims_registration::{
    dispatch::{
        adapters::sip,
        client::{Action, EventKind, Kind, Loss, Network, ResultOf, SECOND},
        Binding, Error, Feedback, Input, Key, Outcome, Output, Ports, Source,
    },
    Registration, Route,
};
use a22x_ims_service::{Delivery, Notice, NoticeKind, Operation, Receipt};
use common::*;
use composition::Availability;
use std::cell::RefCell;

fn available(registered: bool) -> Availability {
    Availability {
        network: Network {
            lte: true,
            session: Some(session()),
        },
        registered,
        cs_return_until_ns: None,
    }
}
fn notify(sub: &str) -> String {
    let xml = format!("<reginfo xmlns=\"urn:ietf:params:xml:ns:reginfo\" version=\"1\" state=\"full\"><registration id=\"r\" aor=\"{AOR}\" state=\"terminated\"><contact id=\"c\" state=\"terminated\" event=\"deactivated\"><uri>{CONTACT}</uri></contact></registration></reginfo>");
    format!("NOTIFY {CONTACT} SIP/2.0\r\nv: SIP/2.0/UDP peer.invalid;branch=branch1\r\nf: <{AOR}>;tag=peer\r\nt: {}\r\ni: {}\r\nCSeq: 1 NOTIFY\r\no: reg\r\nSubscription-State: terminated;reason=rejected\r\nm: <sip:remote.invalid>\r\nc: application/reginfo+xml\r\nl: {}\r\n\r\n{xml}", sip::header(sub, "From"), sip::header(sub,"Call-ID"), xml.len())
}
#[test]
fn both_sim_profiles_activate_subscription_before_voice_and_dispatch_one_loss() {
    let sent = RefCell::new(Vec::new());
    let mut ports = composition::Ports::new(
        |_: Binding, dest: &mut [u8]| {
            dest.fill(7);
            Ok(())
        },
        |k: Key, epoch: u64, src: Source, answer: bool, packet: &str| {
            assert_eq!(epoch, 1);
            assert_eq!(src, Source::Subscription);
            sent.borrow_mut()
                .push((k.binding, answer, packet.to_owned()));
            Outcome::Confirmed
        },
    );
    let mut sims = [Sim::new(A), Sim::new(B)];
    for s in &mut sims {
        s.grant(60);
        let owner = s.owner;
        let view = s.reg.profile(owner, 1, session(), 0).unwrap();
        assert_eq!(
            (view.home, view.ps, view.registration.port),
            (HOME, 5062, 5061)
        );
        assert_eq!(view.registration.identity, AOR);
        assert!(view.multi_config().is_ok());
        ports.grant(view, 0, available(false), &[]).unwrap();
        assert!(ports.registration(owner, 1).is_none());
        assert_eq!(ports.endpoint(owner, 1).unwrap().ps, 5062);
        let subscribe = worker(
            owner,
            EventKind::Registration(Action::Subscribe { epoch: 1 }),
        );
        let sent = one(s.d.step(owner, 0, 0, subscribe, &mut ports).unwrap());
        assert!(matches!(
            sent,
            Output::InlineReceipt {
                source: Source::Subscription,
                outcome: Outcome::Confirmed,
                ..
            }
        ));
        assert_eq!(s.d.deadline_ns(), Some(SECOND / 2));
    }
    let sub = sent.borrow()[0].2.clone();
    assert!(sub.starts_with(&format!("SUBSCRIBE {AOR} SIP/2.0")));
    assert_eq!(sip::header(&sub, "Contact"), format!("<{CONTACT}>"));
    assert_eq!(sip::headers(&sub, "Route").count(), 2);
    assert_eq!(sent.borrow().len(), 2);
    let loss = notify(&sub);
    let s = &mut sims[0];
    for n in 1..=2 {
        let input = s
            .reg
            .channel(A, 1, session(), n)
            .unwrap()
            .packet(Route::datagram(2), &loss)
            .unwrap()
            .unwrap();
        ports.advance(n).unwrap();
        let reply = s.d.step(A, n, 0, input, &mut ports).unwrap();
        assert!(matches!(
            reply[0],
            Output::InlineReceipt {
                source: Source::Subscription,
                outcome: Outcome::Confirmed,
                ..
            }
        ));
        assert_eq!(
            reply
                .iter()
                .filter(|o| matches!(
                    o,
                    Output::Observe {
                        value: Feedback::Removed {
                            epoch: 1,
                            event: Loss::Deactivated,
                            matches: true
                        },
                        ..
                    }
                ))
                .count(),
            usize::from(n == 1)
        );
        let sent = sent.borrow();
        let (owner, answer, packet) = sent.last().unwrap();
        assert_eq!(*owner, A);
        assert!(*answer && sip::status(packet) == 200);
    }
    assert_eq!(s.d.deadline_ns(), None);
    assert_eq!(sims[1].d.deadline_ns(), Some(SECOND / 2));
    ports.close(A, 1).unwrap();
    assert!(ports.endpoint(A, 1).is_none());
    assert!(ports.endpoint(B, 1).is_some());
}

#[test]
fn only_accepted_grants_reach_ports_and_expiry_is_exclusive() {
    let mut s = Sim::new(A);
    let end = s.begin();
    let ok = response(200, 2, 60);
    assert!(s
        .reg
        .respond(end.ticket, 1, backup(2), &ok, |_| panic!())
        .is_err());
    let wrong = ok.replace("branch=z9hG4bK2", "branch=stale");
    assert!(s
        .reg
        .respond(end.ticket, 1, end.path, &wrong, |_| panic!())
        .is_err());
    assert!(s
        .reg
        .respond(end.ticket, 1, end.path, &ok, |_| Err(Error::Stale))
        .is_err());
    assert!(s.reg.epoch().is_none());
    s.now = 2;
    let _ = s.receive(end.path, &ok);
    let until = 60 * SECOND + 2;
    assert_eq!(s.reg.deadline_ns(), Some(until));
    assert!(s.reg.profile(A, 1, session(), until - 1).is_ok());
    for (b, epoch, t) in [
        (B, 1, 3),
        (Binding { generation: 2, ..A }, 1, 3),
        (A, 2, 3),
        (A, 1, 1),
        (A, 1, until),
    ] {
        assert!(s.reg.profile(b, epoch, session(), t).is_err());
    }
    assert!(s
        .reg
        .respond(end.ticket, 3, end.path, &ok, |_| panic!())
        .is_err());
    s.reg.advance(A, until).unwrap();
    assert!(s.reg.profile(A, 1, session(), until - 1).is_err());
    assert_eq!(s.reg.deadline_ns(), None);
    s.reg.close(A, 1).unwrap();
    assert_eq!(s.reg.epoch(), None);
}
#[test]
fn sends_require_one_ack_and_never_repeat_after_timeout_or_unknown() {
    for late in [false, true] {
        let mut s = Sim::new(A);
        let send = s.start(1, Kind::Initial);
        let request = s.reg.submit(&send, 0).unwrap();
        assert!(s.reg.submit(&send, 0).is_err());
        assert!(s
            .reg
            .respond(
                request.ticket,
                0,
                request.path,
                &response(401, 1, 0),
                |_| panic!()
            )
            .is_err());
        assert!(s
            .reg
            .delivery(
                Key {
                    binding: B,
                    ..request.key
                },
                0,
                Outcome::Confirmed
            )
            .is_err());
        s.now = if late { request.deadline_ns } else { 1 };
        let input = s
            .reg
            .delivery(
                request.key,
                s.now,
                if late {
                    Outcome::Confirmed
                } else {
                    Outcome::Unknown
                },
            )
            .unwrap();
        assert!(matches!(
            input,
            Input::Delivery {
                outcome: Outcome::Unknown,
                ..
            }
        ));
        let out = s.step(input);
        assert!(!out.iter().any(|o| matches!(o, Output::Send { .. })));
        assert_eq!(s.reg.uncertain(), Some(request.key));
        assert!(s.reg.submit(&send, s.now).is_err());
        assert!(s.d.stopped());
    }
}
#[test]
fn dispatcher_alone_controls_retransmit_and_backup_handoff() {
    let mut s = Sim::new(A);
    let mut send = s.start(1, Kind::Initial);
    for n in 1..=3 {
        let sub = s.confirm_send(&send);
        assert!(sub.path == path(1));
        assert_eq!(sub.attempt, n);
        assert_eq!(
            s.reg.read_timeout_ns(s.now, 30 * SECOND, s.d.deadline_ns()),
            Ok(4 * SECOND)
        );
        s.now += 4 * SECOND;
        send = one(s.step(Input::Tick));
    }
    let secondary = s.confirm_send(&send);
    assert!(secondary.path == backup(20));
    assert!(s
        .reg
        .respond(
            secondary.ticket,
            s.now,
            path(1),
            &response(401, 1, 0),
            |_| panic!()
        )
        .is_err());
    let new = s.handoff(secondary.path, 1, 3, 5061);
    assert!(new.path == backup(3));
    assert_eq!(
        s.reg.read_timeout_ns(s.now, 30 * SECOND, s.d.deadline_ns()),
        Ok(6 * SECOND)
    );
    let _ = s.receive(new.path, &response(200, 2, 60));
    assert_eq!(
        s.reg
            .profile(A, 1, session(), s.now)
            .unwrap()
            .registration
            .pcscf,
        "2001:db8::3"
    );
}

fn packet(method: &str) -> String {
    format!("{method} sip:public@example.invalid SIP/2.0\r\nVia: SIP/2.0/UDP example.invalid;branch=abc\r\nCall-ID: dialog\r\nCSeq: 1 {method}\r\n\r\n")
}
#[test]
fn accepted_ticket_moves_the_whole_profile_even_at_the_same_expiry() {
    for owner in [A, B] {
        let mut s = Sim::new(owner);
        s.grant(60);
        s.confirm();
        let mut ports = composition::Ports::new((), ());
        let (initial, first) = s.reg.accepted_profile(owner, 1, session(), s.now).unwrap();
        let until = first.until_ns;
        ports.grant(first, s.now, available(true), &[]).unwrap();
        s.now = SECOND;
        let send = s.start(3, Kind::Refresh);
        let old = s.confirm_send(&send);
        let next = s.handoff(old.path, 3, 7, 5071);
        // The submitted candidate has not replaced the accepted profile.
        let (pending, prior) = s.reg.accepted_profile(owner, 1, session(), s.now).unwrap();
        assert_eq!(pending, initial);
        assert_eq!(prior.registration.identity, AOR);
        let ok = response(200, 4, 59).replace(AOR, "tel:updated").replace(
            "<sip:a.invalid;lr>,<sip:b.invalid;lr>",
            "<sip:next.invalid;lr>",
        );
        assert!(s
            .reg
            .respond(next.ticket, s.now, old.path, &ok, |_| panic!())
            .is_err());
        assert_eq!(
            s.reg
                .accepted_profile(owner, 1, session(), s.now)
                .unwrap()
                .0,
            initial
        );
        let _ = s.receive(next.path, &ok);
        let (accepted, renewed) = s.reg.accepted_profile(owner, 1, session(), s.now).unwrap();
        assert_eq!(accepted, next.ticket);
        assert_eq!(renewed.until_ns, until);
        assert_eq!(renewed.home, HOME);
        assert_eq!(renewed.registration.port, 5071);
        ports.refresh(renewed, s.now, available(false)).unwrap();
        assert!(ports.registration(owner, 1).is_none());
        let routes = ports.endpoint(owner, 1).unwrap().routes;
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0], "<sip:next.invalid;lr>");
        ports
            .availability(owner, 1, s.now, available(true))
            .unwrap();
        assert_eq!(
            ports.registration(owner, 1).unwrap().identity,
            "tel:updated"
        );
        ports.advance(until).unwrap();
        assert!(ports.registration(owner, 1).is_none());
        assert!(ports.endpoint(owner, 1).is_none());
        assert!(matches!(
            s.reg.accepted_profile(owner, 1, session(), until),
            Err(Error::Timeout)
        ));
    }
}

#[test]
fn the_same_home_and_epoch_do_not_rebind_a_previous_owners_routes() {
    for owner in [A, B] {
        let mut old = Sim::new(owner);
        old.grant(60);
        let (first, original) = old.reg.accepted_profile(owner, 1, session(), 1).unwrap();
        let mut ports = composition::Ports::new((), ());
        ports.grant(original, 1, available(true), &[]).unwrap();
        let successor = Binding {
            generation: owner.generation + 1,
            ..owner
        };
        let mut next = Sim::new(successor);
        let sub = next.begin();
        let ok = response(200, 2, 60).replace("a.invalid", "new.invalid");
        let _ = next.receive(sub.path, &ok);
        let (second, replacement) = next
            .reg
            .accepted_profile(successor, 1, session(), 1)
            .unwrap();
        assert_eq!(first.serial, second.serial);
        assert_eq!(
            (original.home, original.until_ns),
            (replacement.home, replacement.until_ns)
        );
        assert!(matches!(
            next.reg.accepted_profile(owner, 1, session(), 1),
            Err(Error::Stale)
        ));
        assert!(ports.refresh(replacement, 1, available(true)).is_err());
        ports.close(owner, 1).unwrap();
        ports.grant(replacement, 1, available(true), &[]).unwrap();
        assert!(ports.refresh(original, 1, available(true)).is_err());
        assert!(ports.close(owner, 1).is_err());
        assert!(ports.endpoint(owner, 1).is_none());
        assert_eq!(
            ports.endpoint(successor, 1).unwrap().routes[0],
            "<sip:new.invalid;lr>"
        );
    }
}

#[test]
fn rollover_adopts_only_selected_path_and_bounds_old_dialog_ownership() {
    for life in [10, 60] {
        let mut s = Sim::new(B);
        s.grant(life);
        s.confirm();
        let mut ports = composition::Ports::new((), ());
        let profile = s.reg.profile(B, 1, session(), s.now).unwrap();
        ports.grant(profile, s.now, available(true), &[]).unwrap();
        let mut channel = s.reg.channel(B, 1, session(), s.now).unwrap();
        let old = Route::datagram(2);
        assert!(channel.packet(old, &packet("INVITE")).unwrap().is_some());
        assert_eq!(channel.route(false, &packet("INVITE"), None), Ok(old));
        s.now = SECOND;
        let send = s.start(3, Kind::Refresh);
        let refresh = s.confirm_send(&send);
        let new = s.handoff(refresh.path, 3, 7, 5071);
        let mut channel = s.reg.channel(B, 1, session(), s.now).unwrap();
        assert_eq!(channel.readers().collect::<Vec<_>>(), [2, 7]);
        assert!(channel
            .packet(Route::datagram(7), &packet("INVITE"))
            .unwrap()
            .is_none());
        let ok = response(200, 4, 80)
            .replace(AOR, "tel:updated")
            .replace("a.invalid", "next.invalid");
        assert!(s
            .reg
            .respond(new.ticket, s.now, path(2), &ok, |_| panic!())
            .is_err());
        assert_eq!(
            s.reg
                .profile(B, 1, session(), s.now)
                .unwrap()
                .registration
                .identity,
            AOR
        );
        assert!(s.receive(new.path, &response(403, 4, 0)).is_empty());
        let _ = s.receive(new.path, &ok);
        let profile = s.reg.profile(B, 1, session(), s.now).unwrap();
        ports.refresh(profile, s.now, available(true)).unwrap();
        assert_eq!(ports.registration(B, 1).unwrap().identity, "tel:updated");
        assert_eq!(ports.registration(B, 1).unwrap().port, 5071);
        assert_eq!(
            ports.endpoint(B, 1).unwrap().routes[0],
            "<sip:next.invalid;lr>"
        );
        let end = (u64::from(life) * SECOND).min(33 * SECOND);
        assert_eq!(s.reg.deadline_ns(), Some(end));
        let mut channel = s.reg.channel(B, 1, session(), end - 1).unwrap();
        assert_eq!(channel.readers().collect::<Vec<_>>(), [7, 2]);
        assert!(channel.packet(old, &packet("CANCEL")).unwrap().is_some());
        assert!(channel.packet(old, &packet("OPTIONS")).unwrap().is_none());
        assert_eq!(channel.route(false, &packet("ACK"), None), Ok(old));
        let mut channel = s.reg.channel(B, 1, session(), end).unwrap();
        assert_eq!(channel.readers().collect::<Vec<_>>(), [7]);
        assert!(channel.packet(old, &packet("CANCEL")).unwrap().is_none());
        assert_eq!(
            channel.route(false, &packet("ACK"), None),
            Ok(Route::datagram(7))
        );
    }
}

#[test]
fn refused_cancelled_and_plain_refresh_preserve_the_old_profile() {
    for result in ["refused", "cancel", "plain"] {
        let mut s = Sim::new(A);
        s.grant(60);
        s.confirm();
        s.now = SECOND;
        let send = s.start(3, Kind::Refresh);
        let r = s.confirm_send(&send);
        match result {
            "refused" => {
                let _ = s.handoff(r.path, 3, 7, 5071);
                let out = one(s.receive(r.path, &response(403, 4, 0)));
                assert!(matches!(
                    out,
                    Output::Observe {
                        value: Feedback::Complete {
                            result: ResultOf::Refused,
                            ..
                        },
                        ..
                    }
                ));
            }
            "cancel" => {
                let _ = s.handoff(r.path, 3, 7, 5071);
                let cancel = one(s.action(Action::CancelExchange { ticket: r.ticket }));
                s.reg.cancel(&cancel, s.now).unwrap();
                assert!(s.reg.cancel(&cancel, s.now).is_err());
            }
            _ => {
                let ok = response(200, 3, 80).replace(AOR, "tel:ignored");
                let _ = s.receive(r.path, &ok);
            }
        }
        let (accepted, profile) = s.reg.accepted_profile(A, 1, session(), s.now).unwrap();
        assert_eq!(accepted.serial, if result == "plain" { 3 } else { 1 });
        assert_eq!(
            (profile.registration.identity, profile.registration.port),
            (AOR, 5061)
        );
        assert_eq!(
            profile.until_ns,
            if result == "plain" {
                81 * SECOND
            } else {
                60 * SECOND
            }
        );
        assert_eq!(
            s.reg
                .channel(A, 1, session(), s.now)
                .unwrap()
                .readers()
                .collect::<Vec<_>>(),
            [2]
        );
    }
}

#[test]
fn only_a_confirmed_withdrawal_removes_the_profile() {
    for code in [200, 403] {
        let mut s = Sim::new(A);
        s.grant(60);
        let send = s.start(3, Kind::Withdraw);
        let withdraw = s.confirm_send(&send);
        let _ = s.receive(withdraw.path, &response(code, 3, 0));
        assert_eq!(s.reg.epoch(), if code == 200 { None } else { Some(1) });
    }
}
#[test]
fn expired_stream_never_falls_back_to_udp() {
    let mut s = Sim::new(A);
    s.grant(60);
    let mut channel = s.reg.channel(A, 1, session(), 1).unwrap();
    let route = Route {
        path: 2,
        stream: Some(9),
    };
    let invite = packet("INVITE").replace("UDP", "TCP");
    let reply = invite.replacen(
        "INVITE sip:public@example.invalid SIP/2.0",
        "SIP/2.0 200 OK",
        1,
    );
    assert!(channel.packet(route, &invite).unwrap().is_some());
    assert_eq!(channel.route(true, &reply, None), Err(Error::Stale));
    assert_eq!(channel.route(true, &reply, Some(route)), Ok(route));
    assert!(channel
        .packet(route, &response(200, 2, 60))
        .unwrap()
        .is_none());
}

#[test]
fn service_requires_a_single_in_turn_pipe_receipt_without_mm_attribution() {
    for mode in [
        "written",
        "none",
        "ambiguous",
        "foreign",
        "attributed",
        "dispatch",
    ] {
        let mut s = Sim::new(A);
        let t = s.begin();
        let key = Key {
            binding: if mode == "foreign" { B } else { A },
            serial: 41,
        };
        let delivery = if mode == "ambiguous" {
            Delivery::Unknown
        } else {
            Delivery::Written
        };
        let serial = (mode == "attributed").then_some(1);
        let receipt = Receipt {
            key,
            serial,
            delivery,
        };
        let operation = if mode == "dispatch" {
            Operation::Dispatch(key)
        } else {
            Operation::Pipe(key)
        };
        let batch = s
            .reg
            .respond_service(t.ticket, 1, t.path, &response(200, 2, 60), |i| {
                let out = one(s.d.step(A, 1, 0, i, &mut ())?);
                assert!(matches!(
                    out,
                    Output::Observe {
                        value: Feedback::Complete {
                            result: ResultOf::Granted(_),
                            ..
                        },
                        ..
                    }
                ));
                Ok(if mode == "none" {
                    vec![]
                } else {
                    vec![Notice {
                        binding: key.binding,
                        serial,
                        operation: Some(operation),
                        kind: NoticeKind::Receipt(receipt),
                    }]
                })
            })
            .unwrap();
        assert_eq!(batch.len(), usize::from(mode != "none"));
        assert_eq!(s.reg.epoch(), (mode == "written").then_some(1));
    }
}
#[test]
fn generation_and_home_mismatch_never_form_an_offer() {
    assert!(Registration::new(Binding { generation: 0, ..A }).is_err());
    let mut s = Sim::new(A);
    let ticket = dispatch_ticket();
    let output = one(s.action(Action::Exchange {
        ticket,
        session: session(),
        requested: 7200,
        deadline_ns: 60 * SECOND,
    }));
    let paths = [path(1)];
    let mut invalid = initial(A, &paths);
    invalid.home = "00199";
    assert!(s.reg.prepare(&output, 0, leg(1), Some(invalid)).is_err());
    assert!(s
        .reg
        .prepare(&output, 0, leg(1), Some(initial(B, &paths)))
        .is_err());
    assert!(s
        .reg
        .prepare(&output, 0, leg(1), Some(initial(A, &paths)))
        .is_ok());
}
fn dispatch_ticket() -> a22x_ims_registration::dispatch::Ticket {
    a22x_ims_registration::dispatch::Ticket {
        owner: A,
        kind: Kind::Initial,
        serial: 1,
    }
}

#[test]
fn handoff_port_must_match_policy_before_submitting_any_replacement() {
    let mut s = Sim::new(A);
    let send = s.start(1, Kind::Initial);
    let first = s.confirm_send(&send);
    let next = one(s.receive(first.path, &response(401, 1, 0)));
    let handoff = s.reg.handoff().unwrap();
    assert!(handoff.selected == first.path);
    assert_eq!(handoff.client_port, 5061);
    assert!(matches!(
        s.reg.protected(&next, 0, 2, leg(2), endpoint(5071)),
        Err(Error::InvalidArgs)
    ));
    assert!(s.reg.handoff().is_some());
    let forged = Output::Protected {
        key: handoff.key,
        ticket: handoff.ticket,
        deadline_ns: handoff.deadline_ns + SECOND,
    };
    assert!(matches!(
        s.reg.protected(&forged, 0, 2, leg(2), endpoint(5061)),
        Err(Error::Stale)
    ));
    assert!(matches!(
        s.reg
            .protected(&next, handoff.deadline_ns, 2, leg(2), endpoint(5061)),
        Err(Error::Timeout)
    ));
    assert!(s.reg.handoff().is_none());
}

#[test]
fn repeated_private_receipt_cannot_confirm_a_later_ticket() {
    let mut s = Sim::new(A);
    let first = s.begin();
    let receipt = || {
        let key = Key {
            binding: A,
            serial: 21,
        };
        Notice {
            binding: A,
            serial: None,
            operation: Some(Operation::Pipe(key)),
            kind: NoticeKind::Receipt(Receipt {
                key,
                serial: None,
                delivery: Delivery::Written,
            }),
        }
    };
    let _ = s
        .reg
        .respond_service(first.ticket, 0, first.path, &response(200, 2, 60), |i| {
            let _ = one(s.d.step(A, 0, 0, i, &mut ())?);
            Ok(vec![receipt()])
        })
        .unwrap();
    assert!(s.reg.profile(A, 1, session(), 0).is_ok());
    s.confirm();
    let output = s.start(3, Kind::Refresh);
    let later = s.confirm_send(&output);
    let _ = s
        .reg
        .respond_service(
            later.ticket,
            s.now,
            later.path,
            &response(200, 3, 300),
            |i| {
                let _ = one(s.d.step(A, s.now, 0, i, &mut ())?);
                Ok(vec![receipt()])
            },
        )
        .unwrap();
    assert!(s.reg.stopped());
    assert!(s.reg.profile(A, 1, session(), s.now).is_err());
}

#[test]
fn restored_ports_require_the_exact_live_session_and_a_fresh_availability_observation() {
    let mut s = Sim::new(A);
    s.grant(60);
    let unchanged =
        composition::Session::new(session().local(), session().primary(), None).unwrap();
    let wrong =
        composition::Session::new(session().local(), session().backup().unwrap(), None).unwrap();
    assert!(s.reg.profile(A, 1, wrong, 1).is_err());
    let saved = s.reg.profile(A, 1, unchanged, 1).unwrap();
    let mut restored = composition::Ports::new((), ());
    restored.grant(saved, 1, available(false), &[]).unwrap();
    assert!(restored.endpoint(A, 1).is_some());
    assert!(restored.registration(A, 1).is_none());
    s.confirm();
    let at = s.now.max(1);
    restored
        .availability(A, 1, at, available(s.d.online()))
        .unwrap();
    assert_eq!(restored.registration(A, 1).unwrap().identity, AOR);
    restored.advance(60 * SECOND).unwrap();
    assert!(restored.endpoint(A, 1).is_none());
    assert!(restored.registration(A, 1).is_none());
}
