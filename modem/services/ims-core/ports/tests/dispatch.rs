//! Synthetic dispatch only. No pipes, process, clock, devices or network.
use a22x_ims_dispatch::{
    adapters::sip,
    client::{Action, Event, EventKind, Kind, ResultOf, Session, Slot, SECOND},
    reg_event, ussi, Binding, Dispatcher, Error, Feedback, Input, Key, Outcome, Output, Ports,
    Source, Ticket,
};
use a22x_ims_ports::{EndpointFields, Leg, Path, Prepared, Profile, Snapshot, View};

const A: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};
const B: Binding = Binding {
    slot: Slot::Two,
    generation: 1,
};
const NEW: Binding = Binding {
    slot: Slot::One,
    generation: 2,
};
fn bearer() -> Session {
    Session::new(
        "2001:db8::1".parse().unwrap(),
        "2001:db8::2".parse().unwrap(),
        Some("2001:db8::3".parse().unwrap()),
    )
    .unwrap()
}
fn path(id: u64) -> Path {
    Path {
        id,
        peer: bearer().primary(),
    }
}
fn leg(sequence: u32) -> Leg {
    Leg {
        sequence,
        branch: sequence.into(),
    }
}
fn profile(owner: Binding) -> Profile<'static> {
    Profile {
        owner,
        domain: "ims.invalid",
        user: "local",
        call_id: "reg@ims.invalid",
        policy: sip::VoicePolicy::default(),
    }
}
fn fields(port: u16) -> EndpointFields<'static> {
    EndpointFields {
        client_port: port,
        proxy_port: 5100,
        server: "synthetic",
        naming: Default::default(),
    }
}
fn event(binding: Binding, kind: EventKind) -> Input<'static> {
    Input::Worker(Event {
        binding,
        serial: None,
        kind,
    })
}
fn response(code: u16, n: u32, duration: u32) -> String {
    format!("SIP/2.0 {code} Test\r\nVia: SIP/2.0/UDP [2001:db8::1]:5062;branch=z9hG4bK{n:x};rport=5062\r\nCall-ID: reg@ims.invalid\r\nCSeq: {n} REGISTER\r\nContact: <sip:local@[2001:db8::1]:5062>;expires={duration}\r\nP-Associated-URI: <sip:public@ims.invalid>, <tel:test>\r\nService-Route: <sip:route-a.invalid;lr>,\r\n <sip:route-b.invalid;lr>\r\nContent-Length: 0\r\n\r\n")
}
fn prepare(owner: Binding, serial: u64, kind: Kind) -> Output {
    Output::Prepare {
        key: Key {
            binding: owner,
            serial,
        },
        ticket: Ticket {
            owner,
            serial,
            kind,
        },
        session: bearer(),
        requested: if kind == Kind::Withdraw { 0 } else { 7200 },
        deadline_ns: 5 * SECOND,
    }
}
fn handoff(owner: Binding, serial: u64, kind: Kind) -> Output {
    Output::Protected {
        key: Key {
            binding: owner,
            serial: serial + 1,
        },
        ticket: Ticket {
            owner,
            serial,
            kind,
        },
        deadline_ns: 5 * SECOND,
    }
}
fn first(owner: Binding) -> Prepared {
    Prepared::initial(
        &prepare(owner, 1, Kind::Initial),
        0,
        profile(owner),
        &[path(1)],
        leg(1),
    )
    .unwrap()
}
fn second(owner: Binding) -> Prepared {
    first(owner)
        .protected(&handoff(owner, 1, Kind::Initial), 1, path(1), 2, leg(2))
        .unwrap()
}
fn confirmed() -> Snapshot {
    second(A)
        .projection(path(2), 2, &response(200, 2, 60), Some(fields(5061)))
        .unwrap()
}

/// Implement the read ports by delegation. Capture outgoing messages in
/// memory solely to assert the reg-event adapter sees the correct snapshot.
struct Read<'a> {
    view: View<'a>,
    packets: Vec<String>,
}
impl Ports for Read<'_> {
    fn endpoint(&self, owner: Binding, epoch: u64) -> Option<reg_event::Endpoint<'_>> {
        self.view.endpoint(owner, epoch)
    }
    fn registration(&self, owner: Binding, epoch: u64) -> Option<ussi::Registration<'_>> {
        self.view.registration(owner, epoch)
    }
    fn entropy(&mut self, _: Binding, dest: &mut [u8]) -> Result<(), Error> {
        dest.fill(7);
        Ok(())
    }
    fn inline(&mut self, _: Key, source: Source, answer: bool, message: &str) -> Outcome {
        assert_eq!(source, Source::Subscription);
        assert!(!answer);
        self.packets.push(message.to_owned());
        Outcome::Confirmed
    }
}

fn one(mut out: Vec<Output>) -> Output {
    assert_eq!(out.len(), 1);
    out.pop().unwrap()
}
fn send(d: &mut Dispatcher, owner: Binding, p: &Prepared, now: u64) -> (Key, Path) {
    let output = one(d
        .step(owner, now, 0, p.input(owner, now).unwrap(), &mut ())
        .unwrap());
    let path = p.path_for(&output, now).unwrap();
    let Output::Send { key, .. } = output else {
        panic!()
    };
    (key, path)
}
fn setup(owner: Binding) -> (Dispatcher, Prepared) {
    let mut d = Dispatcher::new(owner).unwrap();
    let result = one(d
        .step(owner, 0, 0, event(owner, EventKind::Ready), &mut ())
        .unwrap());
    assert!(matches!(result, Output::Publish(_)));
    let ticket = Ticket {
        owner,
        serial: 1,
        kind: Kind::Initial,
    };
    let prepare = one(d
        .step(
            owner,
            0,
            0,
            event(
                owner,
                EventKind::Registration(Action::Exchange {
                    ticket,
                    session: bearer(),
                    requested: 7200,
                    deadline_ns: 60 * SECOND,
                }),
            ),
            &mut (),
        )
        .unwrap());
    let p = Prepared::initial(&prepare, 0, profile(owner), &[path(1)], leg(1)).unwrap();
    (d, p)
}

#[test]
fn real_dispatch_begin_handoff_final_and_subscription_both_lanes() {
    for owner in [A, B, NEW] {
        let (mut d, initial) = setup(owner);
        let (key, selected) = send(&mut d, owner, &initial, 0);
        let challenge = response(401, 1, 0);
        assert!(matches!(
            d.step(
                owner,
                0,
                0,
                initial.response(selected, &challenge).unwrap(),
                &mut ()
            ),
            Err(Error::Stale)
        ));
        assert!(d
            .step(
                owner,
                0,
                0,
                Input::Delivery {
                    key,
                    outcome: Outcome::Confirmed
                },
                &mut ()
            )
            .unwrap()
            .is_empty());
        let next = one(d
            .step(
                owner,
                1,
                0,
                initial.response(selected, &challenge).unwrap(),
                &mut (),
            )
            .unwrap());
        let protected = initial.protected(&next, 1, selected, 2, leg(2)).unwrap();
        let (key, new) = send(&mut d, owner, &protected, 1);
        assert!(d
            .step(
                owner,
                1,
                0,
                Input::Delivery {
                    key,
                    outcome: Outcome::Confirmed
                },
                &mut ()
            )
            .unwrap()
            .is_empty());
        let ok = response(200, 2, 60);
        let refused = protected.response(
            Path {
                id: new.id,
                peer: bearer().backup().unwrap(),
            },
            &ok,
        );
        assert!(matches!(refused, Err(Error::Stale)));
        let reply = protected.response(new, &ok).unwrap();
        let result = one(d.step(owner, 2, 0, reply, &mut ()).unwrap());
        let Output::Observe {
            binding,
            value:
                Feedback::Complete {
                    ticket,
                    result: ResultOf::Granted(grant),
                },
        } = result
        else {
            panic!()
        };
        assert_eq!(binding, owner);
        assert_eq!(ticket, protected.ticket());
        assert_eq!(grant.lifetime, 60);
        assert!(grant.subscribe && !grant.sole_aor);
        let published = protected
            .projection(new, 2, &ok, Some(fields(5061)))
            .unwrap();
        assert_eq!(published.until_ns(), 60 * SECOND + 2);
        let mut read = Read {
            view: published.view(owner, 1, bearer(), 3).unwrap(),
            packets: vec![],
        };
        let reg = read.registration(owner, 1).unwrap();
        assert_eq!(
            (reg.identity, reg.port, reg.proxy_port),
            ("sip:public@ims.invalid", 5061, 5100)
        );
        assert_eq!(
            reg.routes,
            ["<sip:route-a.invalid;lr>", "<sip:route-b.invalid;lr>"]
        );
        assert_eq!(read.endpoint(owner, 1).unwrap().ps, 5062);
        let action = event(
            owner,
            EventKind::Registration(Action::Subscribe { epoch: 1 }),
        );
        let sent = one(d.step(owner, 3, 0, action, &mut read).unwrap());
        assert!(matches!(
            sent,
            Output::InlineReceipt {
                source: Source::Subscription,
                outcome: Outcome::Confirmed,
                ..
            }
        ));
        assert_eq!(read.packets.len(), 1);
        let sub = &read.packets[0];
        assert!(sub.starts_with("SUBSCRIBE sip:public@ims.invalid SIP/2.0\r\n"));
        assert!(sip::header(sub, "Via").contains("]:5062;"));
        assert_eq!(
            sip::headers(sub, "Route").collect::<Vec<_>>(),
            ["<sip:route-a.invalid;lr>", "<sip:route-b.invalid;lr>"]
        );
        assert_eq!(
            sip::header(sub, "Contact"),
            "<sip:local@[2001:db8::1]:5062>"
        );
        assert!(!d.online()); // The dispatcher still requires separate CP confirmation.
    }
}

#[test]
fn unknown_delivery_stops_the_dispatcher_without_a_second_send() {
    let (mut d, p) = setup(A);
    let (key, _) = send(&mut d, A, &p, 0);
    let out = d
        .step(
            A,
            1,
            0,
            Input::Delivery {
                key,
                outcome: Outcome::Unknown,
            },
            &mut (),
        )
        .unwrap();
    assert!(out.iter().all(|o| !matches!(o, Output::Send { .. })));
    assert_eq!(d.uncertain(), Some((A, key.serial)));
    assert!(d.step(A, 2, 0, Input::Tick, &mut ()).is_err());
}

#[test]
fn reject_binding_path_and_deadline_mixups() {
    let o = prepare(A, 1, Kind::Initial);
    let invalid = Path {
        id: 1,
        peer: "2001:db8::4".parse().unwrap(),
    };
    assert!(Prepared::initial(&o, 0, profile(B), &[path(1)], leg(1)).is_err());
    assert!(Prepared::initial(&o, 0, profile(A), &[invalid], leg(1)).is_err());
    assert!(Prepared::initial(&o, 0, profile(A), &[path(1), path(2)], leg(1)).is_err());
    let p = first(A);
    assert!(p.input(B, 0).is_err());
    assert!(p.input(NEW, 0).is_err());
    assert!(p.input(A, 5 * SECOND).is_err());
    let other = handoff(B, 1, Kind::Initial);
    assert!(p.protected(&other, 1, path(1), 2, leg(2)).is_err());
    let right = handoff(A, 1, Kind::Initial);
    assert!(p.protected(&right, 1, path(1), 1, leg(2)).is_err());
    assert!(p.protected(&right, 1, path(1), 2, leg(1)).is_err());
    assert!(p
        .projection(path(1), 1, &response(200, 1, 60), Some(fields(5061)))
        .is_err());
}
#[test]
fn refresh_without_replacement_keeps_established_routing() {
    let active = confirmed();
    let p = Prepared::renew(&prepare(A, 3, Kind::Refresh), 3, &active, leg(3)).unwrap();
    let msg = response(200, 3, 45)
        .replace("sip:public@", "sip:other@")
        .replace("route-a", "route-new");
    let renewed = p.projection(path(2), 4, &msg, None).unwrap();
    let view = renewed.view(A, 1, bearer(), 4).unwrap();
    assert_eq!(
        view.registration_fields().identity,
        "sip:public@ims.invalid"
    );
    assert_eq!(view.endpoint_fields().routes[0], "<sip:route-a.invalid;lr>");
    assert_eq!(renewed.until_ns(), 4 + 45 * SECOND);
    assert_eq!(active.until_ns(), 2 + 60 * SECOND);
    assert!(p.projection(path(2), 4, &msg, Some(fields(5071))).is_err());
    assert!(Prepared::renew(&prepare(B, 4, Kind::Refresh), 5, &active, leg(4)).is_err());
}
#[test]
fn refresh_replacement_updates_only_the_new_snapshot() {
    let active = confirmed();
    let p = Prepared::renew(&prepare(A, 3, Kind::Refresh), 3, &active, leg(3)).unwrap();
    let p = p
        .protected(&handoff(A, 3, Kind::Refresh), 4, path(2), 7, leg(4))
        .unwrap();
    let msg = response(200, 4, 40).replace("sip:public@", "sip:next@");
    assert!(p.response(path(2), &response(403, 4, 0)).is_ok());
    assert!(p.response(path(2), &msg).is_err());
    assert!(p.projection(path(7), 5, &msg, Some(fields(5061))).is_err());
    let new = p.projection(path(7), 5, &msg, Some(fields(5071))).unwrap();
    assert!(new.path() == path(7));
    let tel = EndpointFields {
        naming: sip::Naming::Tel,
        ..fields(5071)
    };
    let named = p.projection(path(7), 5, &msg, Some(tel)).unwrap();
    let named = named.view(A, 1, bearer(), 6).unwrap();
    assert_eq!(named.registration_fields().identity, "tel:test");
    let view = new.view(A, 1, bearer(), 6).unwrap();
    assert_eq!(view.registration_fields().port, 5071);
    assert_eq!(view.registration_fields().identity, "sip:next@ims.invalid");
    assert_eq!(view.endpoint_fields().ps, 5062);
    assert_eq!(
        active
            .view(A, 1, bearer(), 6)
            .unwrap()
            .registration_fields()
            .identity,
        "sip:public@ims.invalid"
    );
}
#[test]
fn stale_and_withdrawn_metadata_cannot_publish() {
    let active = confirmed();
    let view = active.view(A, 1, bearer(), 3).unwrap();
    assert!(view.endpoint(B, 1).is_none());
    assert!(view.registration(A, 2).is_none());
    assert!(active.view(A, 1, bearer(), active.until_ns()).is_err());
    assert!(active.view(A, 1, bearer(), 1).is_err());
    let changed = Session::new(bearer().local(), bearer().backup().unwrap(), None).unwrap();
    assert!(active.view(A, 1, changed, 3).is_err());
    let backup = Session::new(bearer().local(), bearer().primary(), None).unwrap();
    assert!(active.view(A, 1, backup, 3).is_ok());
    let w = Prepared::renew(&prepare(A, 3, Kind::Withdraw), 3, &active, leg(3)).unwrap();
    assert!(w
        .projection(path(2), 4, &response(200, 3, 0), None)
        .is_err());
}

fn voice(owner: Binding) -> a22x_ims_ports::VoiceProfile {
    use a22x_ims_dispatch::cp::Templates;
    let codec = "aa".repeat(32);
    let channel = format!("{}<mno>", "11".repeat(45));
    let templates = Templates {
        call_info: "fa<local>bb",
        codec: &codec,
        codec_nb: &codec,
        dtmf: "a1a2a3a4a5a6",
        rtcp: "000091050000db010000aa",
        rtcp_mt: "0033445566778899aabbff",
        media_reset: &channel,
        media_tail: "0a<mno>",
        media_end: &channel,
    };
    a22x_ims_ports::VoiceProfile::from_templates(owner, templates, None, &[]).unwrap()
}

fn outbound() -> a22x_ims_ports::OutgoingFields {
    a22x_ims_ports::OutgoingFields {
        sdp_id: 123,
        call_id: 12,
        from_tag: 9,
        fresh_branch: || panic!("a projection must not invoke this callback"),
        access: None,
    }
}
fn inbound() -> a22x_ims_ports::IncomingFields {
    a22x_ims_ports::IncomingFields {
        sdp_id: 123,
        sdp_version: 42,
        tag: "synthetic".into(),
        bye_branch: 8,
        bye_cseq: 90,
    }
}

#[test]
fn three_voice_configs_consume_the_same_selected_path_after_refresh() {
    let a = confirmed();
    let r = Prepared::renew(&prepare(A, 3, Kind::Refresh), 3, &a, leg(3)).unwrap();
    let p = r
        .protected(&handoff(A, 3, Kind::Refresh), 4, path(2), 7, leg(4))
        .unwrap();
    let next = p
        .projection(path(7), 5, &response(200, 4, 50), Some(fields(5071)))
        .unwrap();
    let v = next.view(A, 1, bearer(), 6).unwrap();
    let profile = voice(A);
    let mo = v.outgoing_config(&profile, outbound(), None, true).unwrap();
    let mt = v
        .incoming_config(
            &profile,
            inbound(),
            "INVITE sip:local@ims.invalid SIP/2.0\r\n\r\n".into(),
            true,
        )
        .unwrap();
    let g = v.group_path(8).unwrap();
    let reg = v.registration_fields();
    assert_eq!(mo.session.identity, reg.identity);
    assert_eq!(mo.session.routes, reg.routes);
    assert_eq!(reg.port, 5071);
    assert_eq!((mo.session.port, mt.pc, g.path.pc), (5062, 5071, 5071));
    assert_eq!(v.endpoint_fields().ps, 5062);
    assert_eq!(mo.session.contact, mt.incoming.contact);
    assert_eq!(g.path.contact, reg.contact);
    assert_eq!(mo.session.contact, reg.contact);
    assert_eq!(
        reg.contact,
        a.view(A, 1, bearer(), 6)
            .unwrap()
            .registration_fields()
            .contact
    );
    assert_eq!(mo.session.server, mt.security_verify);
    assert_eq!(mt.security_verify, g.path.server);
    assert_eq!(mt.incoming.owner, A);
    assert_eq!(mt.incoming.session.sdp_ver, 42);
    assert_eq!(g.last_serial, 8);
    assert_eq!(
        g.path.ringing_ns,
        u64::from(mt.incoming.ringing_secs) * SECOND
    );
    assert!(mo.multi && mt.incoming.multi);
}

#[test]
fn config_rejects_mixed_profile_generation_and_invalid_header_fields() {
    let a = confirmed();
    let v = a.view(A, 1, bearer(), 6).unwrap();
    for b in [B, NEW] {
        assert!(matches!(
            v.outgoing_config(&voice(b), outbound(), None, false),
            Err(Error::Stale)
        ));
        assert!(matches!(
            v.incoming_config(&voice(b), inbound(), "INVITE test".into(), false),
            Err(Error::Stale)
        ));
    }
    let mut invalid = outbound();
    invalid.access = Some("test\r\nInjected: invalid".into());
    assert!(v.outgoing_config(&voice(A), invalid, None, false).is_err());
    let mut invalid = inbound();
    invalid.bye_branch = 1 << 48;
    assert!(v
        .incoming_config(&voice(A), invalid, "INVITE test".into(), false)
        .is_err());
    assert!(v.group_path(u64::MAX).is_err());
}

#[test]
fn backup_peer_stays_bound_through_replacement_and_clock_checks() {
    let second = Path {
        id: 20,
        peer: bearer().backup().unwrap(),
    };
    let p = Prepared::initial(
        &prepare(A, 1, Kind::Initial),
        1,
        profile(A),
        &[path(10), second],
        leg(1),
    )
    .unwrap();
    let Input::Begin { paths, .. } = p.input(A, 1).unwrap() else {
        panic!()
    };
    assert_eq!(paths, &[10, 20]);
    assert!(matches!(p.input(A, 0), Err(Error::Stale)));
    let out = handoff(A, 1, Kind::Initial);
    assert!(matches!(
        p.protected(&out, 0, second, 30, leg(2)),
        Err(Error::Stale)
    ));
    let p = p.protected(&out, 2, second, 30, leg(2)).unwrap();
    let new = Path {
        id: 30,
        peer: second.peer,
    };
    let msg = response(200, 2, 60);
    assert!(p.projection(path(30), 3, &msg, Some(fields(5061))).is_err());
    assert!(p.projection(new, 1, &msg, Some(fields(5061))).is_err());
    let snapshot = p.projection(new, 3, &msg, Some(fields(5061))).unwrap();
    let mut view = snapshot.view(A, 1, bearer(), 4).unwrap();
    assert_eq!(view.registration_fields().pcscf, "2001:db8::3");
    assert!(matches!(view.group_config(B, 1, 1, 0), Err(Error::Stale)));
    assert!(matches!(view.group_config(A, 2, 1, 0), Err(Error::Stale)));
    assert_eq!(view.group_config(A, 1, 1, 8).unwrap().last_serial, 8);
}
