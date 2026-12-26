mod common;
use a22x_ims_worker::{
    link::{self, Reply},
    registration::ResultOf,
    service::{Intent, Service, Voice},
    session::{packet_lte, same_session, Session},
    wire::{Command, Commands, Lines, MAX_COMMANDS, MAX_LINE},
    Error, Slot,
};
use common::*;

#[test]
fn a_replacement_inherits_only_the_ticket_floor() {
    use a22x_ims_worker::registration::MAX_TICKET_FLOOR;
    for owner in [ONE, TWO] {
        for floor in [0, 1, 8, u32::MAX as u64, MAX_TICKET_FLOOR] {
            let mut s = Service::after_ticket(owner, at(0), Memory::default(), floor).unwrap();
            assert!(s.registration().pending().is_none());
            assert_eq!(s.registration().epoch(), 0);
            assert_eq!(s.voice(), None);
            let mut out = Vec::new();
            s.sample(owner, at(0), network(true, 1, 2)).unwrap();
            s.tick(owner, at(0), &mut out).unwrap();
            let first = s.registration().pending().unwrap();
            assert_eq!(first.serial, floor + 1);
            assert_eq!(first.owner, owner);
            assert_eq!(s.registration().epoch(), first.serial);
        }
        assert!(Service::after_ticket(owner, at(0), Memory::default(), u64::MAX).is_err());
    }
}

fn service() -> Service<Memory> {
    let mut service = Service::new(ONE, at(0), Memory::default()).unwrap();
    let mut out = Vec::new();
    service.sample(ONE, at(0), network(true, 1, 2)).unwrap();
    service.tick(ONE, at(0), &mut out).unwrap();
    service
        .complete(
            service.registration().pending().unwrap(),
            at(0),
            grant(120),
            &mut out,
        )
        .unwrap();
    service
        .complete(
            service.registration().pending().unwrap(),
            at(0),
            ResultOf::Confirmed,
            &mut out,
        )
        .unwrap();
    service
}
fn commands(s: &mut Service<Memory>, text: &str) -> Vec<Intent> {
    let mut q = Commands::default();
    q.feed(text.as_bytes()).unwrap();
    let mut out = Vec::new();
    s.commands(ONE, at(0), q.take(), &mut out).unwrap();
    out
}
fn lines(events: &[Intent]) -> Vec<&str> {
    events
        .iter()
        .filter_map(|e| {
            if let Intent::Line(line) = e {
                Some(line.as_str())
            } else {
                None
            }
        })
        .collect()
}

#[test]
fn fragmentation_eof_and_strict_bounds() {
    let data = b" \ncall @19 100\r\nunknown\nanswer\ncall @20 200";
    for i in 0..=data.len() {
        let mut q = Commands::default();
        q.feed(&data[..i]).unwrap();
        q.feed(&data[i..]).unwrap();
        assert!(matches!(
            q.take().as_slice(),
            [Command::Call { id: Some(19), .. }, Command::Control(_)]
        ));
        q.close();
        assert!(matches!(q.take().as_slice(), [Command::Quit]));
        assert_eq!(q.feed(b"call @21 123\n"), Err(Error::WrongState));
    }
    assert_eq!(
        Commands::default().feed(&[b'a'; MAX_LINE + 1]),
        Err(Error::TooMany)
    );
    let mut q = Commands::default();
    q.feed(&b"busy\n".repeat(MAX_COMMANDS)).unwrap();
    assert_eq!(q.feed(b"quit\n"), Err(Error::TooMany));
    for malformed in [
        b"call @1 100\rbusy\n".as_slice(),
        b"call @1 100\0\n",
        b"unknown \xff\n",
    ] {
        assert_eq!(Commands::default().feed(malformed), Err(Error::Protocol));
    }
    let mut lines = Lines::default();
    lines.feed(b"ab", |_| Ok(())).unwrap();
    assert!(lines.is_partial());
    lines
        .feed(b"c\n", |v| {
            assert_eq!(v, "abc");
            Ok(())
        })
        .unwrap();
    assert!(!lines.is_partial());
}

#[test]
fn selected_proxy_must_belong_to_both_samples_at_the_same_address() {
    let active = Session::new(peer(1), peer(2), Some(peer(3)));
    let changed = Session::new(peer(1), peer(3), Some(peer(4)));
    let moved = Session::new(peer(5), peer(3), Some(peer(4)));
    assert!(same_session(active, active, None));
    assert!(!same_session(active, changed, None));
    assert!(same_session(active, changed, Some(peer(3))));
    assert!(!same_session(active, moved, Some(peer(3))));
    for selected in [None, Some(peer(2)), Some(peer(4)), Some(peer(7))] {
        assert!(!same_session(active, changed, selected));
        assert!(!same_session(active, None, selected));
        assert!(!same_session(None, changed, selected));
        assert!(!same_session(None, None, selected));
    }
}

#[test]
fn session_parsing_lane_isolation() {
    let alias = "fe80::1 2001:db8::2 ::";
    let rows="20010db8000000000000000000000001 04 40 00 80 a22x1\n20010db8000000000000000000000009 05 40 00 80 a22x2\n";
    for (slot, local) in [(Slot::One, 1), (Slot::Two, 9)] {
        let session = Session::parse(slot, alias, rows).unwrap();
        assert_eq!(session.local(), peer(local));
        assert_eq!(session.primary(), peer(2));
        assert_eq!(session.backup(), None);
        for bad in [
            "missing",
            "a ::1 ::",
            "a ff02::5 ::ffff:192.0.2.1",
            "a :: bad",
            "a 2001:db8::1 :: extra",
        ] {
            assert!(Session::parse(slot, bad, rows).is_none());
        }
    }
    let first = "registered=8 act=33\n";
    let second = "status=READY ps=6 ps_act=33";
    assert!(packet_lte(Slot::One, first) && !packet_lte(Slot::One, second));
    assert!(packet_lte(Slot::Two, second) && !packet_lte(Slot::Two, first));
}

#[test]
fn fallback_only_from_matching_pre_invite_and_never_replay() {
    let mut s = service();
    let mut out = commands(&mut s, "call @1 100\n");
    assert!(matches!(out.as_slice(), [Intent::Voice { serial: 1, .. }]));
    assert_eq!(
        s.voice_report(TWO, 1, "fallback not-registered", &mut out),
        Err(Error::Stale)
    );
    assert_eq!(
        s.voice_report(ONE, 2, "fallback not-registered", &mut out),
        Err(Error::Stale)
    );
    s.voice_report(ONE, 1, "fallback not-a-full-number", &mut out)
        .unwrap();
    assert_eq!(lines(&out), ["out 1 fallback not-a-full-number"]);
    assert!(commands(&mut s, "call @1 100\n").is_empty());
    let mut out = commands(&mut s, "call @2 100\n");
    s.inviting(ONE, 2).unwrap();
    assert_eq!(s.inviting(ONE, 2), Err(Error::WrongState));
    assert_eq!(
        s.voice_report(ONE, 2, "fallback not-registered", &mut out),
        Err(Error::Protocol)
    );
    s.voice_report(ONE, 2, "ended failed:503", &mut out)
        .unwrap();
    assert_eq!(lines(&out), ["out 2 ended failed:503"]);
    let mut out = commands(&mut s, "call @3 100\nhangup\n");
    assert_eq!(s.inviting(ONE, 3), Err(Error::WrongState));
    assert_eq!(
        s.voice_report(ONE, 3, "fallback not-registered", &mut out),
        Err(Error::Protocol)
    );
    s.voice_report(ONE, 3, "ended local", &mut out).unwrap();
    assert_eq!(lines(&out), ["out 3 ended local"]);
}

#[test]
fn incoming_collision_handoff_and_header_injection() {
    let mut s = service();
    let mut out = commands(&mut s, "multi enable\n");
    s.incoming(ONE, s.registration().epoch(), &mut out).unwrap();
    assert_eq!(
        s.voice_report(ONE, 1, "incoming 100\nregistered", &mut out),
        Err(Error::Protocol)
    );
    s.voice_report(ONE, 1, "incoming 100", &mut out).unwrap();
    let collision = commands(&mut s, "call @123 100\n");
    assert_eq!(lines(&collision), ["out 123 fallback incoming-collision"]);
    s.voice_report(ONE, 1, "active", &mut out).unwrap();
    assert_eq!(
        s.voice_report(ONE, 1, "multi 3-4 active", &mut out),
        Err(Error::Protocol)
    );
    s.voice_report(ONE, 1, "multi 1-4 active", &mut out)
        .unwrap();
    s.voice_report(ONE, 1, "multi 2-5 waiting 200", &mut out)
        .unwrap();
    assert!(matches!(
        commands(&mut s, "multi accept 2-5\n").as_slice(),
        [Intent::Voice {
            action: Voice::Multi(_),
            ..
        }]
    ));
    assert_eq!(
        s.voice_report(ONE, 1, "multi 2-5 waiting x\nhangup", &mut out),
        Err(Error::Protocol)
    );
    s.voice_report(ONE, 1, "multi done", &mut out).unwrap();
    assert!(s.voice().is_none());
    assert_eq!(
        lines(&out),
        [
            "multi ready",
            "incoming 100",
            "active",
            "multi 1-4 active",
            "multi 2-5 waiting 200",
            "multi done"
        ]
    );
}

#[test]
fn ussi_batch_cancellation_and_quit_priority() {
    let mut s = service();
    let body="ussi start 1122334455667788 0000000000000001 1000 QUJD\nussi cancel 1122334455667788 0000000000000001\ncall @1 100\n";
    let mut out = commands(&mut s, body);
    assert!(
        matches!(out.first(),Some(Intent::Ussi{commands,voice:true,usable:true,..}) if commands.len()==2)
    );
    assert_eq!(
        s.ussi_report(ONE, 1, "ussi 0000000000000001 lost -\nactive", &mut out),
        Err(Error::Protocol)
    );
    assert_eq!(
        s.ussi_report(TWO, 1, "ussi 0000000000000001 lost -", &mut out),
        Err(Error::Stale)
    );
    s.ussi_report(ONE, 1, "ussi 0000000000000001 lost -", &mut out)
        .unwrap();
    assert_eq!(lines(&out), ["ussi 0000000000000001 lost -"]);
    let mut s = service();
    let out = commands(&mut s, &format!("{body}quit\n"));
    assert_eq!(lines(&out), ["unregistered stopped"]);
    assert!(!out
        .iter()
        .any(|e| matches!(e, Intent::Voice { .. } | Intent::Ussi { .. })));
}

#[test]
fn link_observations_require_owner_and_fresh_permit() {
    let mut s = service();
    let mut out = commands(&mut s, "call @2 100\n");
    assert!(matches!(
        link::observe(&mut s, at(0), "1 8 inviting 1", &mut out),
        Err(Error::Stale)
    ));
    assert!(matches!(
        link::observe(&mut s, at(0), "1 7 inviting 1", &mut out),
        Ok(Reply::Permit(1))
    ));
    assert!(matches!(
        link::observe(&mut s, at(0), "1 7 inviting 1", &mut out),
        Ok(Reply::Deny(1))
    ));
    assert!(matches!(
        link::observe(&mut s, at(0), "1 7 complete 1 confirmed", &mut out),
        Err(Error::Stale)
    ));
    assert!(matches!(
        link::observe(&mut s, at(0), "1 7 network 1 :: ::1 -", &mut out),
        Err(Error::Protocol)
    ));
    s.stop(ONE, at(0), &mut out).unwrap();
    let before = out.len();
    s.stop(ONE, at(1), &mut out).unwrap();
    assert_eq!(out.len(), before);
}

#[test]
fn idle_control_defers_later_dial_and_quit_cancels_it() {
    for stale in ["hangup", "answer", "busy"] {
        let mut s = service();
        assert!(commands(&mut s, &format!("{stale}\ncall @4 555\n")).is_empty());
        assert_eq!(s.deadline_ns(), Some(0));
        assert!(matches!(
            commands(&mut s, "").as_slice(),
            [Intent::Voice {
                action: Voice::Dial { .. },
                ..
            }]
        ));
        assert!(commands(&mut s, "").is_empty());
        let mut s = service();
        assert!(commands(&mut s, &format!("{stale}\ncall @4 555\n")).is_empty());
        let out = commands(&mut s, "quit\n");
        assert!(!out.iter().any(|i| matches!(i, Intent::Voice { .. })));
        assert!(s.registration().stopping());
    }
}

#[test]
fn idle_ussi_observes_upkeep_before_registration_decision() {
    let mut s = Service::new(ONE, at(0), Memory::default()).unwrap();
    s.sample(ONE, at(0), network(true, 1, 2)).unwrap();
    let out = commands(
        &mut s,
        "ussi start 1122334455667788 0000000000000001 1000 QUJD\n",
    );
    assert!(matches!(out.first(), Some(Intent::Registration(_))));
    assert!(matches!(out.last(),Some(Intent::Line(v)) if v.ends_with(" lost -")));
}

#[test]
fn overfull_turn_preserves_only_the_previously_accepted_dial() {
    let mut s = service();
    assert!(commands(&mut s, "busy\ncall @5 555\n").is_empty());
    let batch = (0..MAX_COMMANDS).map(|_| Command::EnableMulti).collect();
    let mut out = Vec::new();
    assert_eq!(s.commands(ONE, at(0), batch, &mut out), Err(Error::TooMany));
    assert!(out.is_empty());
    assert!(matches!(
        commands(&mut s, "").as_slice(),
        [Intent::Voice {
            action: Voice::Dial { multi: false, .. },
            ..
        }]
    ));
}

#[test]
fn shutdown_after_offline_loss_does_not_reset_a_closed_epoch() {
    let mut s = service();
    s.sample(ONE, at(0), network(false, 1, 2)).unwrap();
    let mut out = Vec::new();
    s.fail(ONE, at(0), &mut out).unwrap();
    assert_eq!(
        out.iter()
            .filter(|v| matches!(v, Intent::ResetUssi { .. }))
            .count(),
        1
    );
    assert!(matches!(
        out.last(),
        Some(Intent::Registration(
            a22x_ims_worker::registration::Action::Close { .. }
        ))
    ));
    assert!(commands(&mut s, "quit\n").is_empty());
    assert!(s.registration().stopped());
}

#[test]
fn same_turn_radio_sample_precedes_choice_without_reordering_effects() {
    use a22x_ims_worker::registration::{Action, Kind};
    for (old, lte) in [(true, false), (false, true)] {
        let mut s = service();
        s.sample(ONE, at(0), network(old, 1, 2)).unwrap();
        let data = format!(
            "1 7 network {} 2001:db8::1 2001:db8::2 2001:db8::8\n1 7 error 1\n",
            u8::from(lte)
        );
        let mut out = Vec::new();
        link::turn(
            &mut s,
            ONE,
            at(1),
            vec![Command::Quit],
            (&mut Lines::default(), data.as_bytes()),
            &mut out,
            |_| panic!(),
        )
        .unwrap();
        assert_eq!(lines(&out), ["unregistered stopped"]);
        assert_eq!(out.iter().any(|e|matches!(e,Intent::Registration(Action::Exchange{ticket,..}) if ticket.kind==Kind::Withdraw)),lte);
    }
    let mut s = service();
    let mut out = Vec::new();
    let data = b"2 7 network 0 -\n1 7 incoming 1\n";
    link::turn(
        &mut s,
        ONE,
        at(1),
        vec![Command::Call {
            id: Some(7),
            number: "555".into(),
        }],
        (&mut Lines::default(), data),
        &mut out,
        |reply| {
            assert!(matches!(reply, Reply::Decline(1, 486)));
            Ok(())
        },
    )
    .unwrap();
    assert!(matches!(
        out.first(),
        Some(Intent::Voice {
            action: Voice::Dial { .. },
            ..
        })
    ));
}

#[test]
fn first_multi_line_claims_extension_position_even_if_unsupported() {
    for old in ["multi unknown\n", "multi drop-all\n", "multi\n"] {
        let mut s = service();
        let out = commands(&mut s, &format!("{old}multi enable\ncall @7 555\n"));
        assert!(lines(&out).is_empty());
        assert!(matches!(
            out.as_slice(),
            [Intent::Voice {
                action: Voice::Dial { multi: false, .. },
                ..
            }]
        ));
        let mut s = service();
        let out = commands(&mut s, &format!("multi enable\n{old}call @7 555\n"));
        assert_eq!(lines(&out), ["multi ready"]);
    }
}

#[test]
fn explicit_failure_reports_are_typed_and_do_not_create_a_dialog() {
    for (code, detail) in [
        ("invalid", "ValueError"),
        ("io", "OSError"),
        ("runtime", "RuntimeError"),
        ("timeout", "TimeoutError"),
        ("session-lost", "session-lost"),
    ] {
        for active in [true, false] {
            let mut s = service();
            if active {
                commands(&mut s, "call @7 555\n");
            }
            let mut events = Vec::new();
            for frame in [
                "1 7 failure 2 - io",
                "1 8 failure 1 - io",
                "1 7 failure 1 2 io",
            ] {
                assert!(matches!(
                    link::observe(&mut s, at(1), frame, &mut events),
                    Err(Error::Stale)
                ));
            }
            assert!(matches!(
                link::observe(&mut s, at(1), "1 7 failure 1 - unknown", &mut events),
                Err(Error::Protocol)
            ));
            assert!(events.is_empty());
            let dialog = if active { "1" } else { "-" };
            let text = format!("1 7 failure 1 {dialog} {code}");
            link::observe(&mut s, at(1), &text, &mut events).unwrap();
            let prefix = if active { "out 7 " } else { "" };
            let reason = if code == "session-lost" {
                "session-lost"
            } else {
                "error"
            };
            assert_eq!(
                lines(&events),
                [
                    format!("{prefix}ended failed:{detail}"),
                    format!("unregistered {reason}")
                ]
            );
            assert_eq!(s.voice(), None);
            events.clear();
            assert!(matches!(
                link::observe(&mut s, at(1), &text, &mut events),
                Err(Error::Stale)
            ));
            assert!(events.is_empty());
        }
    }
}

fn declined_turn(s: &mut Service<Memory>, seconds: u64, id: u64) -> Vec<Intent> {
    let mut q = Commands::default();
    q.feed(format!("call @{id} 555\n").as_bytes()).unwrap();
    let mut out = Vec::new();
    s.commands(ONE, at(seconds), q.take(), &mut out).unwrap();
    s.tick(ONE, at(seconds), &mut out).unwrap();
    out
}

#[test]
fn declined_dial_ends_this_turn_and_forces_the_next_upkeep() {
    use a22x_ims_worker::registration::Action;
    for changed in [
        network(true, 4, 2),
        network(true, 1, 4),
        a22x_ims_worker::session::Network {
            lte: true,
            session: None,
        },
    ] {
        let mut s = service();
        s.sample(ONE, at(1), changed).unwrap();
        assert_eq!(
            lines(&declined_turn(&mut s, 1, 7)),
            ["out 7 fallback not-registered"]
        );
        assert!(s.registration().online());
        assert_eq!(s.deadline_ns(), Some(at(1).boot_ns));
        // A second rejected dial cannot starve the already scheduled upkeep.
        let out = declined_turn(&mut s, 1, 8);
        assert_eq!(
            lines(&out),
            [
                "out 8 fallback not-registered",
                "unregistered session-changed"
            ]
        );
        assert!(matches!(
            out.last(),
            Some(Intent::Registration(Action::Close { .. }))
        ));
        assert!(!s.registration().online());
        assert!(s.registration().pending().is_none());
    }
}

#[test]
fn rejected_dial_cannot_delay_a_live_ticket_or_stop() {
    let mut s = service();
    s.tick(ONE, at(60), &mut vec![]).unwrap();
    let ticket = s.registration().pending().unwrap();
    s.sample(ONE, at(61), network(true, 4, 2)).unwrap();
    let mut out = declined_turn(&mut s, 61, 8);
    assert_eq!(
        lines(&out),
        [
            "out 8 fallback not-registered",
            "unregistered session-changed"
        ]
    );
    assert_eq!(
        s.complete(ticket, at(61), grant(600), &mut out),
        Err(Error::Stale)
    );
    s.stop(ONE, at(61), &mut out).unwrap();
    assert_eq!(s.deadline_ns(), None);
}

#[test]
fn returning_a_refusal_never_extends_an_expired_grant() {
    let mut s = service();
    assert_eq!(
        lines(&declined_turn(&mut s, 120, 9)),
        ["out 9 fallback not-registered"]
    );
    let mut out = vec![];
    assert!(!s.registration().usable());
    assert_eq!(s.incoming(ONE, 1, &mut out), Err(Error::WrongState));
    assert!(s.deadline_ns().unwrap() <= at(120).boot_ns);
    s.tick(ONE, at(120), &mut out).unwrap();
    assert_eq!(lines(&out), ["unregistered registration-expired"]);
}

#[test]
fn reset_active_service_before_releasing_refresh_lease_on_loss() {
    use a22x_ims_worker::registration::{Action, Lease, Loss};
    for removed in [true, false] {
        let mut s = service();
        s.tick(ONE, at(60), &mut Vec::new()).unwrap();
        let mut out = Vec::new();
        let epoch = s.registration().epoch();
        if removed {
            s.removed(ONE, epoch, at(61), Loss::Rejected, true, &mut out)
                .unwrap();
        } else {
            s.fail(ONE, at(61), &mut out).unwrap();
        }
        assert!(matches!(out.as_slice(),[
            Intent::ResetUssi{withdraw:false,..},
            Intent::Registration(Action::Lease(Lease::Release)),
            Intent::Line(line),..
        ] if line.starts_with("unregistered ")));
    }
}

/// The address goes into a request line, so only a plain URI passes.
#[test]
fn a_join_names_a_plain_server_and_reports_its_members() {
    let mut s = service();
    let mut out = commands(&mut s, "multi enable\n");
    s.incoming(ONE, s.registration().epoch(), &mut out).unwrap();
    s.voice_report(ONE, 1, "incoming 100", &mut out).unwrap();
    s.voice_report(ONE, 1, "active", &mut out).unwrap();
    s.voice_report(ONE, 1, "multi 1-4 active", &mut out)
        .unwrap();
    s.voice_report(ONE, 1, "multi 2-5 waiting 200", &mut out)
        .unwrap();
    let server = "sip:mmtel@conf-factory.ims.example.invalid";
    assert!(matches!(
        commands(&mut s, &format!("multi join {server}\n")).as_slice(),
        [Intent::Voice { action: Voice::Multi(command), .. }]
            if *command == format!("join {server}")
    ));
    for wrong in [
        "",
        "100",
        "sip:example.invalid",
        "sip:@example.invalid",
        "sip:a@example.invalid;x",
        "sip:a@example.invalid?Replaces=x",
        "sip:a b@example.invalid",
        "sip:a@b>",
    ] {
        let line = format!("multi join {wrong}\n");
        assert!(commands(&mut s, &line).is_empty(), "{wrong}");
    }
    for line in ["multi 3-6 dialing", "multi 3-6 active", "multi 1-4 joined"] {
        s.voice_report(ONE, 1, line, &mut out).unwrap();
    }
    assert!(lines(&out).contains(&"multi 1-4 joined"));
}
