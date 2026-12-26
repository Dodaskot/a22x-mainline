//! All references in this test are local counters for distinct empty objects.
#[allow(dead_code)]
mod common;
use a22x_ims_registration::{
    dispatch::{
        adapters::sip,
        client::{Action, Kind, SECOND},
        Binding, Error, Output, Source, Ticket,
    },
    ClientRefs, EndpointFields, EndpointRefs, OfferPort, RefreshEnd, RefreshOffer,
    RegistrationState, Route,
};
use common::*;
use std::num::{NonZeroU16, NonZeroU64};

// The retained local Contact has MMTel features. The offer metadata
// carries only the URI, as does the response fixture.
fn advertised() -> String {
    format!("<{CONTACT}>;audio;+g.3gpp.icsi-ref=\"urn%3Aurn-7%3A3gpp-service.ims.icsi.mmtel\"")
}

fn tag(i: u64) -> NonZeroU64 {
    NonZeroU64::new(i).unwrap()
}
fn tags(i: u64) -> EndpointRefs {
    EndpointRefs {
        client: ClientRefs([tag(i), tag(i + 1), tag(i + 2)]),
        peer: [tag(i + 3), tag(i + 4)],
        peer_client_port: NonZeroU16::new(5200 + i as u16).unwrap(),
        context: [tag(i + 5), tag(i + 6), tag(i + 7), tag(i + 8)],
    }
}
#[derive(Default)]
struct Owner {
    seen: Vec<&'static str>,
    fail: bool,
}
impl OfferPort for Owner {
    fn new_client(&mut self, ticket: Ticket, port: u16) -> Result<ClientRefs, Error> {
        assert_eq!(port, 5071);
        assert_eq!(ticket.serial, 3);
        self.seen.push("allocate");
        Ok(tags(20).client)
    }
    fn compose(&mut self, offer: RefreshOffer, metadata: &str) -> Result<NonZeroU64, Error> {
        self.seen.push("compose");
        assert!(offer.path == path(2));
        assert_eq!(
            (offer.epoch, offer.previous_sequence, offer.sequence),
            (1, 2, 3)
        );
        assert_eq!((offer.server_port, offer.client_port), (5062, 5071));
        assert!(
            offer.candidate
                == EndpointRefs {
                    client: tags(20).client,
                    ..tags(1)
                }
        );
        assert_eq!(sip::header(metadata, "CSeq"), "3 REGISTER");
        assert_eq!(sip::header(metadata, "Contact"), format!("<{CONTACT}>"));
        assert_eq!(
            sip::header(metadata, "Expires"),
            offer.requested.to_string()
        );
        assert_eq!(
            offer.requested,
            if offer.ticket.kind == Kind::Withdraw {
                0
            } else {
                7200
            }
        );
        if self.fail {
            Err(Error::Protocol)
        } else {
            Ok(tag(40))
        }
    }
}

fn online(owner: Binding) -> Sim {
    let mut s = Sim::new(owner);
    let send = s.start(1, Kind::Initial);
    let first = s.confirm_send(&send);
    let open = one(s.receive(first.path, &response(401, 1, 0)));
    let input = s
        .reg
        .protected_with_refs(&open, s.now, 2, leg(2), endpoint(5061), tags(1))
        .unwrap();
    let send = one(s.d.step(owner, s.now, 0, input, &mut ()).unwrap());
    let sub = s.confirm_send(&send);
    let _ = s.receive(sub.path, &response(200, 2, 240));
    s.confirm();
    s
}
fn check(s: RegistrationState<'_>, seq: u32, proposed: bool, replaced: bool) {
    let r = s.profile.registration;
    assert_eq!(s.profile.epoch, 1);
    assert_eq!(s.profile.home, HOME);
    assert_eq!(s.profile.ps, 5062);
    assert_eq!(r.port, if proposed || replaced { 5071 } else { 5061 });
    assert_eq!(r.contact, advertised());
    assert_eq!(r.proxy_port, if replaced { 5112 } else { 5100 });
    assert_eq!(r.server, if replaced { "next" } else { "synthetic" });
    assert_eq!(
        r.identity,
        if replaced {
            "sip:other@ims.invalid"
        } else {
            AOR
        }
    );
    assert_eq!(r.routes.len(), 2);
    assert!(r.routes[0].contains(if replaced {
        "next.invalid"
    } else {
        "a.invalid"
    }));
    assert!(s.path == path(if replaced { 9 } else { 2 }));
    assert_eq!(s.sequence, seq);
    let expected = if replaced {
        tags(20)
    } else if proposed {
        EndpointRefs {
            client: tags(20).client,
            ..tags(1)
        }
    } else {
        tags(1)
    };
    assert!(s.refs == expected);
}
fn live(s: &Sim, seq: u32, replaced: bool) {
    let profile = s
        .reg
        .registration_state(s.owner, 1, session(), s.now)
        .unwrap();
    assert_eq!(profile.profile.binding, s.owner);
    check(profile, seq, false, replaced)
}
#[test]
fn refs_move_only_on_adoption_and_keep_concurrent_dialog_ownership() {
    for owner in [A, B] {
        for code in [200, 403] {
            let mut s = online(owner);
            live(&s, 2, false);
            let send = s.start(3, Kind::Refresh);
            let ticket = s.reg.ticket().unwrap();
            assert!(matches!(s.reg.submit(&send, s.now), Err(Error::WrongState)));
            let mut port = Owner::default();
            let foreign = Ticket {
                owner: if owner == A { B } else { A },
                ..ticket
            };
            assert!(matches!(
                s.reg.refresh_offer(foreign, s.now, &mut port),
                Err(Error::Stale)
            ));
            let (_, id) = s.reg.refresh_offer(ticket, s.now, &mut port).unwrap();
            assert_eq!(id, tag(40));
            assert!(matches!(
                s.reg.refresh_offer(ticket, s.now, &mut port),
                Err(Error::InProgress)
            ));
            assert_eq!(port.seen, ["allocate", "compose"]);
            check(
                s.reg.refresh_candidate(ticket, session(), s.now).unwrap(),
                2,
                true,
                false,
            );
            live(&s, 3, false);
            let first = s.confirm_send(&send);
            let open = one(s.receive(first.path, &response(401, 3, 0)));
            check(
                s.reg.refresh_candidate(ticket, session(), s.now).unwrap(),
                3,
                true,
                false,
            );
            assert!(matches!(
                s.reg.protected(&open, s.now, 9, leg(4), endpoint(5071)),
                Err(Error::Stale)
            ));
            assert!(matches!(
                s.reg
                    .protected_with_refs(&open, s.now, 9, leg(4), endpoint(5071), tags(30)),
                Err(Error::Stale)
            ));
            let next = EndpointFields {
                server: "next",
                proxy_port: 5112,
                client_port: 5071,
                naming: Default::default(),
            };
            let input = s
                .reg
                .protected_with_refs(&open, s.now, 9, leg(4), next, tags(20))
                .unwrap();
            let send = one(s.d.step(owner, s.now, 0, input, &mut ()).unwrap());
            assert!(s.reg.refresh_candidate(ticket, session(), s.now).is_err());
            let _ = s.confirm_send(&send);
            live(&s, 4, false);
            let invite="INVITE sip:x@lab.invalid SIP/2.0\r\nVia: SIP/2.0/UDP lab.invalid;branch=branch1\r\nCall-ID: lab1\r\nCSeq: 1 INVITE\r\n\r\n";
            let mut chan = s.reg.channel(owner, 1, session(), s.now).unwrap();
            assert!(chan.packet(Route::datagram(2), invite).unwrap().is_some());
            let body = response(code, 4, 120)
                .replace(AOR, "sip:other@ims.invalid")
                .replace("a.invalid", "next.invalid");
            let _ = s.receive(path(if code == 200 { 9 } else { 2 }), &body);
            let done = s.reg.poll_refresh(owner).unwrap().unwrap();
            if code == 200 {
                assert_eq!(
                    (done.result, done.release_path),
                    (RefreshEnd::Renewed, None)
                );
            } else {
                assert_eq!(
                    (done.result, done.release_path),
                    (RefreshEnd::Refused, Some(9))
                );
            }
            live(&s, 4, code == 200);
            let ch = s.reg.channel(owner, 1, session(), s.now).unwrap();
            assert_eq!(ch.transaction_count(), 1);
            assert_eq!(ch.readers().count(), if code == 200 { 2 } else { 1 });
        }
    }
}
#[test]
fn cancelling_an_unacknowledged_send_fences_the_registration() {
    for owner in [A, B] {
        let mut s = online(owner);
        let send = s.start(3, Kind::Refresh);
        let t = s.reg.ticket().unwrap();
        s.reg
            .refresh_offer(t, s.now, &mut Owner::default())
            .unwrap();
        let sub = s.reg.submit(&send, s.now).unwrap();
        let events = s.action(Action::CancelExchange { ticket: sub.ticket });
        let [failed @ Output::Declined(f), Output::Cancel { binding, ticket }] = events.as_slice()
        else {
            panic!("expected uncertain delivery followed by cancellation");
        };
        assert!(f.key == sub.key && f.source == Source::Registration);
        assert!(f.error == Error::Aborted && f.uncertain);
        assert!(*binding == owner && *ticket == sub.ticket);
        s.reg.cancel(failed, s.now).unwrap();
        assert!(s.reg.stopped());
        assert!(s.reg.uncertain() == Some(sub.key));
    }
}
#[test]
fn a_cancelled_sequence_cannot_be_reused_on_a_new_ticket() {
    for owner in [A, B] {
        let mut s = online(owner);
        let send = s.start(3, Kind::Refresh);
        let t = s.reg.ticket().unwrap();
        s.reg
            .refresh_offer(t, s.now, &mut Owner::default())
            .unwrap();
        assert!(s.confirm_send(&send).ticket == t);
        let out = one(s.action(Action::CancelExchange { ticket: t }));
        s.reg.cancel(&out, s.now).unwrap();
        assert_eq!(
            s.reg.poll_refresh(owner).unwrap().unwrap().result,
            RefreshEnd::Cancelled
        );
        let offer = one(s.action(Action::Exchange {
            ticket: Ticket { serial: 4, ..t },
            session: session(),
            requested: 7200,
            deadline_ns: s.now + 30 * SECOND,
        }));
        assert!(matches!(
            s.reg.prepare(&offer, s.now, leg(3), None),
            Err(Error::Stale)
        ));
        assert!(s.reg.ticket().is_none());
        live(&s, 3, false)
    }
}
#[test]
fn owner_failure_fences_one_offer_and_withdrawal_keeps_live_context() {
    for owner in [A, B] {
        for fail in [false, true] {
            let mut s = online(owner);
            let _send = s.start(3, Kind::Withdraw);
            let mut port = Owner {
                fail,
                ..Owner::default()
            };
            let t = s.reg.ticket().unwrap();
            let result = s.reg.refresh_offer(t, s.now, &mut port);
            if fail {
                assert!(matches!(result, Err(Error::Protocol)));
                assert!(s.reg.stopped());
            } else {
                let (offer, id) = result.unwrap();
                assert_eq!((id, offer.requested), (tag(40), 0));
                live(&s, 3, false);
            }
            assert!(s.reg.refresh_offer(t, s.now, &mut port).is_err());
            assert_eq!(port.seen, ["allocate", "compose"]);
        }
    }
}
