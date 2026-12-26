mod common;
use a22x_profile_service::*;
use common::*;

const INPUTS: Inputs<'static> = Inputs {
    data: File::Bytes(br#"{"data_profiles_v1":{"00101":["ipv4v6","Data.test"]}}"#),
    initial: File::Missing,
    mbpi: br#"<r><network-id mcc="001" mnc="01"/></r>"#,
    android: br#"<apns><apn mcc="001" mnc="01" apn="attach.test" type="default,supl"/></apns>"#,
    override_exists: false,
};

const ATTACH: Inputs<'static> = Inputs {
    initial: File::Bytes(br#"{"initial_profiles_v1":{"00101":["data.test","ATTACH.test"]}}"#),
    ..INPUTS
};

#[test]
fn indexed_requires_the_exact_home_row_even_with_a_unique_catalogue_apn() {
    let missing = Inputs {
        data: File::Missing,
        ..INPUTS
    };
    assert!(missing.select("00101", false).apn.is_some());
    for data in [
        File::Missing,
        File::Invalid,
        File::Bytes(b"{}"),
        File::Bytes(br#"{"data_profiles_v1":{"00102":["ip","other.test"]}}"#),
        File::Bytes(br#"{"data_profiles_v1":{"00101":null}}"#),
        File::Bytes(br#"{"data_profiles_v1":{"00101":["ip","ok.test"],"00102":false}}"#),
    ] {
        let inputs = Inputs { data, ..INPUTS };
        assert!(inputs.indexed("00101").is_none());
    }
}

#[test]
fn indexed_blocks_overrides_and_does_not_consume_a_foreign_home() {
    let input = Inputs {
        data: File::Bytes(br#"{"data_profiles_v1":{"00101":["ipv4v6","da\u0074a.test"],"00102":["ipv6","two.test"]}}"#),
        android: b"<invalid",
        ..INPUTS
    };
    assert_eq!(
        input.indexed("00101").unwrap().fields(),
        (6, "data.test", "", "")
    );
    assert_eq!(
        input.indexed("00102").unwrap().fields(),
        (5, "two.test", "", "")
    );
    for home in ["", "001", "00103", "001010"] {
        assert!(input.indexed(home).is_none());
    }
    let manual = Inputs {
        override_exists: true,
        ..input
    };
    assert!(manual.indexed("00101").is_none());
    assert!(manual.indexed("00102").is_none());
}

fn settings(service: &mut Service) -> Ticket {
    restore(service, INPUTS);
    let request = service
        .observe(OWNER, clock(NOW + SEC), snapshot())
        .unwrap()
        .ticket
        .unwrap();
    assert!(matches!(
        request.effect(),
        Effect::ReadSettings { roaming: false }
    ));
    request
}

fn network(cs: u8, ps: u8, cs_event: u64, ps_event: u64) -> Snapshot {
    let mut s = snapshot();
    let events = cs_event.max(ps_event);
    let row = format!("version=2 run_ns=1000000000 channel=195 boundary=1 card_event=3 cs_event={cs_event} ps_event={ps_event} epoch=1 events={events} status=READY cs={cs} ps={ps} cs_act=3 ps_act=3\n");
    s.current = Observation::parse(row.as_bytes()).unwrap();
    s.evidence.crosscheck = Some(s.current);
    s
}

#[test]
fn restored_home_is_not_the_serving_network_and_only_live_registration_returns_its_apn() {
    let mut service = Service::new(false);
    restore(&mut service, INPUTS);
    let home = service.home().unwrap();
    let conflict = network(2, 6, 4, 6);
    let roaming = network(6, 6, 7, 6);
    let lost = network(1, 1, 8, 9);
    let back = network(2, 2, 10, 11);
    let missing = Diagnosis::Registration {
        packet: Some(1),
        circuit: Some(1),
    };
    for (n, (s, gate, why, visible)) in [
        (
            conflict,
            Gate::Conflict,
            Diagnosis::Reason(Gate::Conflict),
            false,
        ),
        (
            roaming,
            Gate::Disabled,
            Diagnosis::Reason(Gate::Legacy),
            true,
        ),
        (lost, Gate::Registration, missing, false),
        (back, Gate::Disabled, Diagnosis::Reason(Gate::Legacy), true),
    ]
    .into_iter()
    .enumerate()
    {
        let now = clock(NOW + SEC + n as u64);
        let out = service.observe(OWNER, now, s).unwrap();
        assert!(out.home == HomeChange::None && out.ticket.is_none() && out.cancel.is_none());
        assert!(service.work() == Work::Resolved && service.home() == Some(home));
        assert_eq!(service.gate(), gate);
        assert_eq!(service.why(OWNER, s.current.key(), now, s, true), why);
        assert_eq!(service.diagnosis(), (!visible).then_some(why));
        assert_eq!(
            service.apn(OWNER).map(|p| p.fields().1),
            visible.then_some("data.test")
        );
    }
}

#[test]
fn diagnostic_preview_cannot_revive_an_interrupted_selection() {
    for failure in 0..8 {
        let mut service = Service::new(false);
        restore(&mut service, INPUTS);
        let now = clock(NOW + SEC);
        let mut s = snapshot();
        let (gate, reason) = match failure {
            0 => {
                s.evidence.crosscheck = None;
                (Gate::Witness, Gate::Witness)
            }
            1 => {
                s.evidence.same_bus_owned = false;
                (Gate::Bus, Gate::Legacy)
            }
            2 => {
                s.evidence.wake_offset_ns = Some(100_000_000);
                (Gate::Clock, Gate::Clock)
            }
            3 => {
                s.evidence.legacy.data_enabled = false;
                (Gate::Legacy, Gate::Legacy)
            }
            4 => {
                s.evidence.legacy.no_apn_override = false;
                (Gate::Legacy, Gate::Legacy)
            }
            5 => {
                s.evidence.registration_count = Some(0);
                (Gate::Reg1, Gate::Reg1)
            }
            6 => {
                s.evidence.objects = false;
                (Gate::Objects, Gate::Objects)
            }
            _ => {
                s.evidence.lost = Some(1);
                (Gate::Lost, Gate::Lost)
            }
        };
        assert!(service.observe(OWNER, now, s).unwrap().ticket.is_none());
        assert_eq!(service.gate(), gate);
        let why = service.why(OWNER, s.current.key(), now, s, true);
        assert_eq!(why, Diagnosis::Reason(reason));
        assert_eq!(service.diagnosis(), Some(why));
        let _ = service.why(OWNER, s.current.key(), now, snapshot(), false);
        assert!(service.home().is_some() && service.apn(OWNER).is_none());
        assert!(service
            .observe(OWNER, now, snapshot())
            .unwrap()
            .ticket
            .is_none());
        assert_eq!(service.apn(OWNER).unwrap().fields().1, "data.test");
    }
}

#[test]
fn roaming_change_retires_settings_without_replaying_the_home_lookup() {
    let mut service = Service::new(true);
    let old = settings(&mut service);
    let roaming = network(6, 6, 6, 7);
    let at = old.issued_ns() + 1;
    let out = service.observe(OWNER, clock(at), roaming).unwrap();
    assert!(out.cancel == Some(old) && out.ticket.is_none() && out.home == HomeChange::None);
    assert_eq!(out.profile_note(), Some("profile-policy"));
    assert!(matches!(
        service.complete(
            old,
            clock(at),
            Completion::Settings(decision(old, true)),
            roaming
        ),
        Err(Error::Stale)
    ));
    let due = at + SEC;
    assert!(service
        .observe(OWNER, clock(due - 1), roaming)
        .unwrap()
        .ticket
        .is_none());
    let fresh = service
        .observe(OWNER, clock(due), roaming)
        .unwrap()
        .ticket
        .unwrap();
    assert!(fresh.serial() > old.serial());
    assert!(matches!(
        fresh.effect(),
        Effect::ReadSettings { roaming: true }
    ));
    assert_eq!(service.home().unwrap().as_str(), "00101");
}

#[test]
fn a_fresh_negative_apn_policy_cannot_leave_the_restored_selection_active() {
    let blocked = File::Bytes(br#"{"data_profiles_v1":{"00101":null}}"#);
    for inputs in [
        Inputs {
            data: blocked,
            ..INPUTS
        },
        Inputs {
            override_exists: true,
            ..INPUTS
        },
    ] {
        let mut service = Service::new(true);
        let read = settings(&mut service);
        let now = clock(read.issued_ns());
        let build = service
            .complete(
                read,
                now,
                Completion::Settings(decision(read, true)),
                snapshot(),
            )
            .unwrap()
            .ticket
            .unwrap();
        assert!(service.apn(OWNER).is_some());
        let out = service
            .complete(build, now, Completion::Build(inputs), snapshot())
            .unwrap();
        assert_eq!(out.profile_note(), Some("profile-unavailable"));
        assert!(out.ticket.is_none() && out.home == HomeChange::None);
        assert!(service.home().is_some() && service.apn(OWNER).is_none());
        assert_eq!(service.deadline_ns(), Some(read.issued_ns() + 120 * SEC));
    }
}

fn attach_claim(service: &mut Service, inputs: Inputs<'_>) -> (Ticket, Ticket) {
    let read = settings(service);
    let s = snapshot();
    let now = clock(NOW + SEC);
    let build = service
        .complete(read, now, Completion::Settings(decision(read, true)), s)
        .unwrap()
        .ticket
        .unwrap();
    assert!(matches!(build.effect(), Effect::Build));
    let claim = service
        .complete(build, now, Completion::Build(inputs), s)
        .unwrap()
        .ticket
        .unwrap();
    assert!(matches!(claim.effect(), Effect::ClaimAttach));
    (build, claim)
}

fn submit(service: &mut Service, inputs: Inputs<'_>) -> (Ticket, Snapshot) {
    let (build, claim) = attach_claim(service, inputs);
    let mut s = snapshot();
    let now = clock(NOW + SEC);
    s.evidence.legacy.attach_exists = Some(true);
    let send = service
        .complete(claim, now, Completion::Claimed(Outcome::Confirmed), s)
        .unwrap()
        .ticket
        .unwrap();
    assert!(matches!(send.effect(), Effect::Submit(profile) if profile.token()==build.serial()));
    (send, s)
}

#[test]
fn secondary_requires_the_same_live_initial_revision_even_after_byte_identical_rollback() {
    let first = std::sync::Arc::new(());
    let restored = std::sync::Arc::new(());
    for (bytes, inputs) in [
        (None, INPUTS),
        (
            Some(br#"{"initial_profiles_v1":{"00101":["data.test","ATTACH.test"]}}"#.as_slice()),
            ATTACH,
        ),
    ] {
        let original = Inputs {
            initial: File::ObservedInitial {
                bytes,
                revision: &first,
            },
            ..inputs
        };
        let rollback = Inputs {
            initial: File::ObservedInitial {
                bytes,
                revision: &restored,
            },
            ..inputs
        };
        let expected = inputs.select("00101", true).body.unwrap();
        assert_eq!(original.select("00101", true).body, Some(expected));
        assert_eq!(rollback.select("00101", true).body, Some(expected));
        for (current, allowed) in [(original, true), (rollback, false), (inputs, false)] {
            let mut service = Service::new(true);
            let (ticket, s) = submit(&mut service, original);
            let now = clock(NOW + SEC);
            let result = service.authorize(ticket, now, s, Recheck::Submit(current));
            assert_eq!(
                matches!(result, Ok(Permit::Submit(body)) if *body == expected),
                allowed
            );
            assert!(service
                .authorize(ticket, now, s, Recheck::Submit(original))
                .is_err());
        }
    }
}

#[test]
fn operator_sources_are_unioned_before_prefix_resolution() {
    let fixture = b"9 19 ipc1 0a02/2 06303031303130\n";
    for data in [
        File::Bytes(br#"{"data_profiles_v1":{"00101":null}}"#),
        File::Bytes(br#"{"data_profiles_v1":{"00101":["ip","fixture.test"]}}"#),
    ] {
        let inputs = Inputs {
            data,
            mbpi: b"<r/>",
            android: b"<apns/>",
            ..INPUTS
        };
        let known = inputs.networks().unwrap();
        assert!(known.known("00101"));
        assert!(!known.known("001010"));
        assert_eq!(
            known.resolve(fixture, Slot::Two, 8, 9, 9).unwrap().as_str(),
            "00101"
        );
    }
    let ambiguous = Inputs {
        data: File::Bytes(br#"{"data_profiles_v1":{"001010":null}}"#),
        ..INPUTS
    };
    assert!(ambiguous
        .networks()
        .unwrap()
        .resolve(fixture, Slot::Two, 8, 9, 9)
        .is_err());
    for inputs in [
        Inputs {
            data: File::Invalid,
            ..INPUTS
        },
        Inputs {
            data: File::Bytes(b"{"),
            ..INPUTS
        },
        Inputs {
            android: b"<apns>",
            ..INPUTS
        },
        Inputs {
            mbpi: b"",
            ..INPUTS
        },
    ] {
        assert!(inputs.networks().is_err());
        let mut service = Service::new(false);
        restore(&mut service, inputs);
        assert!(service.home().is_none() && service.apn(OWNER).is_none());
    }
}

#[test]
fn published_home_and_apn_are_independent_and_retired_together() {
    for (data, expected) in [
        (File::Missing, Some("attach.test")),
        (File::Bytes(br#"{"data_profiles_v1":{"00101":null}}"#), None),
        (
            File::Bytes(br#"{"data_profiles_v1":{"00101":["ipv4v6","Da\u0074a.test"]}}"#),
            Some("data.test"),
        ),
    ] {
        let mut service = Service::new(false);
        restore(&mut service, Inputs { data, ..INPUTS });
        assert_eq!(service.home().unwrap().as_str(), "00101");
        assert!(service.apn(OWNER).map(|p| p.fields().1) == expected);
        assert!(service
            .observe(OWNER, clock(NOW + SEC), snapshot())
            .unwrap()
            .ticket
            .is_none());
        let other = Binding {
            slot: Slot::One,
            generation: 1,
        };
        assert!(service.apn(other).is_none());
        assert!(service.bind(other).is_err());
        let newer = Binding {
            generation: 2,
            ..OWNER
        };
        assert!(service.bind(newer).unwrap().home == HomeChange::Clear);
        assert!(service.apn(OWNER).is_none() && service.apn(newer).is_none());
        assert!(service.home().is_none());
        assert!(service.bind(OWNER).is_err());
        let _ = service.interrupt(newer).unwrap();
        assert!(service.bind(newer).is_err());
    }
}

#[test]
fn fresh_lookup_keeps_candidate_private_until_pair_claim() {
    let mut service = Service::new(true);
    let _ = service.bind(OWNER).unwrap();
    let now = clock(NOW);
    let s = snapshot();
    let inspect = service.observe(OWNER, now, s).unwrap().ticket.unwrap();
    let mut cut = reply();
    cut.head = 8;
    cut.receipts[1] = cut.receipts[0];
    let claim = service
        .complete(
            inspect,
            now,
            Completion::Inspected {
                cut,
                lookup: Lookup::Absent,
            },
            s,
        )
        .unwrap()
        .ticket
        .unwrap();
    let begin = service
        .complete(claim, now, Completion::Claimed(Outcome::Confirmed), s)
        .unwrap()
        .ticket
        .unwrap();
    assert!(matches!(
        service.authorize(begin, now, s, Recheck::Begin(cut)),
        Ok(Permit::Begin)
    ));
    assert!(service
        .authorize(begin, now, s, Recheck::Begin(cut))
        .is_err());
    let _ = service
        .complete(begin, now, Completion::Begun(Outcome::Confirmed), s)
        .unwrap();
    let due = service.deadline_ns().unwrap();
    assert_eq!(due, NOW + 200_000_000);
    let poll = service
        .observe(OWNER, clock(due), s)
        .unwrap()
        .ticket
        .unwrap();
    let _ = service
        .complete(poll, clock(due), Completion::Waiting, s)
        .unwrap();
    let due = clock(due + 80_000_000);
    let next = service.observe(OWNER, due, s).unwrap().ticket.unwrap();
    assert!(service.complete(poll, due, Completion::Waiting, s).is_err());
    let pair = service
        .complete(
            next,
            due,
            Completion::Resolved {
                cut: reply(),
                home: Home::new("00101").unwrap(),
                inputs: INPUTS,
            },
            s,
        )
        .unwrap()
        .ticket
        .unwrap();
    assert!(matches!(pair.effect(), Effect::ClaimPair(_)));
    assert!(service.home().is_none() && service.apn(OWNER).is_none());
    let out = service
        .complete(pair, due, Completion::Claimed(Outcome::Confirmed), s)
        .unwrap();
    assert!(out.close_reader && matches!(out.home, HomeChange::Publish(_)));
    assert!(service.apn(OWNER).unwrap().fields() == ("ipv4v6", "data.test", None));
}

#[test]
fn restored_policy_refusal_is_distinct_from_the_quiet_and_home_delays() {
    let mut service = Service::new(true);
    restore(&mut service, INPUTS);
    let mut s = snapshot();
    s.evidence.legacy.data_enabled = false;
    for (at, quiet, gate) in [
        (NOW, None, Gate::Quiet),
        (NOW + SEC - 1, Some(SEC), Gate::Next),
        (NOW + SEC, Some(SEC), Gate::Legacy),
    ] {
        s.evidence.quiet_since_monotonic_ns = quiet;
        let now = clock(at);
        let update = service.observe(OWNER, now, s).unwrap();
        assert!(update.ticket.is_none() && update.cancel.is_none());
        assert_eq!(service.gate(), gate);
        let why = service.why(OWNER, s.current.key(), now, s, true);
        assert_eq!(why, Diagnosis::Reason(Gate::Legacy));
        assert_eq!(service.diagnosis(), Some(why));
        assert_eq!(
            service.why(OWNER, s.current.key(), now, s, false),
            Diagnosis::Reason(Gate::Open)
        );
        assert!(service.home().is_some() && service.apn(OWNER).is_none());
    }
}

#[test]
fn policy_cancellation_retires_the_waiter_and_its_previous_apn_verdict() {
    for building in [false, true] {
        let mut service = Service::new(true);
        let read = settings(&mut service);
        let now = clock(read.issued_ns());
        let mut s = snapshot();
        let old = if building {
            service
                .complete(read, now, Completion::Settings(decision(read, true)), s)
                .unwrap()
                .ticket
                .unwrap()
        } else {
            read
        };
        assert_eq!(service.gate(), Gate::Waiting);
        assert!(service.apn(OWNER).is_some());
        let cancel = service.policy_changed(now).unwrap();
        assert!(cancel.cancel == Some(old) && cancel.ticket.is_none());
        assert_eq!(service.gate(), Gate::Next);
        let due = now.boottime_ns + 2 * SEC;
        assert_eq!(service.deadline_ns(), Some(due));
        assert_eq!(service.registration(), Registration::Packet);
        assert_eq!(
            service.why(OWNER, s.current.key(), now, s, false),
            Diagnosis::Reason(Gate::Open)
        );
        assert!(service.apn(OWNER).is_none() && service.home().is_some());

        // D18 omits bus ownership from why(). The actual check still fails.
        s.evidence.same_bus_owned = false;
        for (at, gate) in [(due - 1, Gate::Next), (due, Gate::Bus)] {
            assert!(service
                .observe(OWNER, clock(at), s)
                .unwrap()
                .ticket
                .is_none());
            assert_eq!(service.gate(), gate);
            assert_eq!(service.diagnosis(), Some(Diagnosis::Reason(Gate::Legacy)));
            assert!(service.apn(OWNER).is_none());
        }
        let next = service
            .observe(OWNER, clock(due), snapshot())
            .unwrap()
            .ticket
            .unwrap();
        assert!(
            next.serial() > old.serial() && matches!(next.effect(), Effect::ReadSettings { .. })
        );
        assert!(service.apn(OWNER).is_some() && service.diagnosis().is_none());
    }
}

#[test]
fn settings_decision_cannot_cross_owner_or_serial_or_survive_policy_change() {
    let mut service = Service::new(true);
    let read = settings(&mut service);
    let now = clock(NOW + SEC);
    for serial in [false, true] {
        let mut d = decision(read, true);
        if serial {
            d.op.serial += 1;
        } else {
            d.op.binding.generation += 1;
        }
        assert!(matches!(
            service.complete(read, now, Completion::Settings(d), snapshot()),
            Err(Error::Stale)
        ));
        assert!(service.pending() == Some(read));
    }
    assert!(matches!(
        service.complete(read, now, Completion::Build(INPUTS), snapshot()),
        Err(Error::Protocol)
    ));
    assert!(service.policy_changed(now).unwrap().cancel == Some(read));
    assert!(service
        .complete(
            read,
            now,
            Completion::Settings(decision(read, true)),
            snapshot()
        )
        .is_err());
    assert_eq!(service.deadline_ns(), Some(NOW + 3 * SEC));
}

#[test]
fn settings_drift_and_invalid_initial_file_have_different_backoffs() {
    for grant in [false, true] {
        let mut service = Service::new(true);
        let read = settings(&mut service);
        let now = clock(NOW + SEC);
        let out = service
            .complete(
                read,
                now,
                Completion::Settings(decision(read, grant)),
                snapshot(),
            )
            .unwrap();
        if grant {
            let inputs = Inputs {
                initial: File::Invalid,
                ..INPUTS
            };
            let _ = service
                .complete(
                    out.ticket.unwrap(),
                    now,
                    Completion::Build(inputs),
                    snapshot(),
                )
                .unwrap();
            assert_eq!(service.work(), Work::Unavailable);
        } else {
            assert!(out.ticket.is_none());
            assert_eq!(service.work(), Work::Policy);
        }
        let delay = if grant { 120 } else { 30 };
        assert_eq!(service.deadline_ns(), Some(now.boottime_ns + delay * SEC));
    }
}

#[test]
fn submission_requires_both_same_apn_and_full_body() {
    let different_data_same_target = Inputs {
        data: File::Bytes(br#"{"data_profiles_v1":{"00101":["ipv4v6","other.test"]}}"#),
        initial: File::Bytes(br#"{"initial_profiles_v1":{"00101":["other.test","attach.test"]}}"#),
        ..ATTACH
    };
    for changed in [
        different_data_same_target,
        INPUTS,
        Inputs {
            initial: File::Invalid,
            ..ATTACH
        },
        Inputs {
            override_exists: true,
            ..ATTACH
        },
    ] {
        let mut service = Service::new(true);
        let (ticket, s) = submit(&mut service, ATTACH);
        let now = clock(NOW + SEC);
        assert!(service
            .authorize(ticket, now, s, Recheck::Submit(changed))
            .is_err());
        assert!(service
            .authorize(ticket, now, s, Recheck::Submit(ATTACH))
            .is_err());
        let _ = service
            .complete(ticket, now, Completion::Submitted(Outcome::Rejected), s)
            .unwrap();
        assert!(!service.uncertain());
    }
}

#[test]
fn authorized_submission_is_consumed_once_and_unknown_freezes_new_generation() {
    let mut service = Service::new(true);
    let (ticket, s) = submit(&mut service, ATTACH);
    let now = clock(NOW + SEC);
    let Permit::Submit(body) = service
        .authorize(ticket, now, s, Recheck::Submit(ATTACH))
        .unwrap()
    else {
        panic!()
    };
    assert!(body[4..15] == *b"attach.test");
    assert!(service
        .authorize(ticket, now, s, Recheck::Submit(ATTACH))
        .is_err());
    let next = Binding {
        generation: 2,
        ..OWNER
    };
    let retired = service.bind(next).unwrap();
    assert!(retired.cancel == Some(ticket));
    assert!(service.uncertain() && service.home().is_none() && service.apn(OWNER).is_none());
    assert!(service
        .complete(ticket, now, Completion::Submitted(Outcome::Confirmed), s)
        .is_err());
    assert!(service
        .observe(next, now, snapshot())
        .unwrap()
        .ticket
        .is_none());
    assert!(service.reconcile(ticket, Outcome::Unknown).is_err());
    let _ = service.reconcile(ticket, Outcome::Rejected).unwrap();
    let fresh = service
        .observe(next, now, snapshot())
        .unwrap()
        .ticket
        .unwrap();
    assert!(matches!(fresh.effect(), Effect::Inspect));
    assert!(fresh.serial() > ticket.serial());
}

#[test]
fn changed_card_with_same_binding_withdraws_apn_without_a_second_permit() {
    let mut service = Service::new(true);
    let (ticket, mut s) = submit(&mut service, INPUTS);
    s.current=Observation::parse(b"version=2 run_ns=1000000000 channel=195 boundary=2 card_event=3 cs_event=4 ps_event=5 epoch=2 events=5 status=READY cs=2 ps=2 cs_act=3 ps_act=3\n").unwrap();
    s.evidence.crosscheck = Some(s.current);
    let out = service.observe(OWNER, clock(NOW + SEC), s).unwrap();
    assert!(out.home == HomeChange::Clear && out.cancel == Some(ticket));
    assert!(service.home().is_none() && service.apn(OWNER).is_none());
    assert!(service
        .authorize(ticket, clock(NOW + SEC), s, Recheck::Submit(INPUTS))
        .is_err());
}

#[test]
fn card_loss_at_authorization_hides_data_before_the_terminal_callback() {
    let mut service = Service::new(true);
    let (ticket, s) = submit(&mut service, INPUTS);
    let mut changed = s;
    changed.current=Observation::parse(b"version=2 run_ns=1000000000 channel=195 boundary=2 card_event=3 cs_event=4 ps_event=5 epoch=2 events=5 status=READY cs=2 ps=2 cs_act=3 ps_act=3\n").unwrap();
    changed.evidence.crosscheck = Some(changed.current);
    let now = clock(NOW + SEC);
    assert!(matches!(
        service.authorize(ticket, now, changed, Recheck::Submit(INPUTS)),
        Err(Error::Stale)
    ));
    assert!(service.home().is_none() && service.apn(OWNER).is_none());
    assert!(service
        .authorize(ticket, now, s, Recheck::Submit(INPUTS))
        .is_err());
    let out = service
        .complete(ticket, now, Completion::Submitted(Outcome::Rejected), s)
        .unwrap();
    assert!(out.cancel == Some(ticket) && out.home == HomeChange::Clear);
    assert!(!service.uncertain() && service.binding().is_none());
}

#[test]
fn provider_prologue_is_narrow_and_does_not_load_resources() {
    let xml = br#"<?xml version="1.0"?><!-- comment -->
      <!DOCTYPE serviceproviders SYSTEM 'serviceproviders.2.dtd'>
      <serviceproviders><network-id mcc="001" mnc="02"/></serviceproviders>"#;
    assert!(Inputs {
        mbpi: xml,
        ..INPUTS
    }
    .networks()
    .unwrap()
    .known("00102"));
    for mbpi in [
        br#"<!DOCTYPE serviceproviders SYSTEM "elsewhere.dtd"><r/>"#.as_slice(),
        br#"<!DOCTYPE serviceproviders SYSTEM "serviceproviders.2.dtd" [<!ENTITY x "x">]><r/>"#,
        br#"<!DOCTYPE serviceproviders SYSTEM "serviceproviders.2.dtd"><!DOCTYPE r><r/>"#,
        br#"<r><!DOCTYPE serviceproviders SYSTEM "serviceproviders.dtd"></r>"#,
        br#"<!-- <!entity --><!DOCTYPE serviceproviders SYSTEM "serviceproviders.dtd"><r/>"#,
    ] {
        assert!(Inputs { mbpi, ..INPUTS }.networks().is_err());
    }
}

#[test]
fn unknown_begin_and_poll_timeout_cannot_reissue_the_request() {
    for confirmed in [false, true] {
        let mut service = Service::new(true);
        let _ = service.bind(OWNER).unwrap();
        let now = clock(NOW);
        let s = snapshot();
        let inspect = service.observe(OWNER, now, s).unwrap().ticket.unwrap();
        let mut cut = reply();
        cut.head = 8;
        cut.receipts[1] = cut.receipts[0];
        let claim = service
            .complete(
                inspect,
                now,
                Completion::Inspected {
                    cut,
                    lookup: Lookup::Absent,
                },
                s,
            )
            .unwrap()
            .ticket
            .unwrap();
        let begin = service
            .complete(claim, now, Completion::Claimed(Outcome::Confirmed), s)
            .unwrap()
            .ticket
            .unwrap();
        assert!(matches!(
            service.authorize(begin, now, s, Recheck::Begin(cut)),
            Ok(Permit::Begin)
        ));
        let outcome = if confirmed {
            Outcome::Confirmed
        } else {
            Outcome::Unknown
        };
        let _ = service
            .complete(begin, now, Completion::Begun(outcome), s)
            .unwrap();
        for t in [NOW + 4_500_000_000, NOW + 10 * SEC] {
            assert!(service
                .observe(OWNER, clock(t), s)
                .unwrap()
                .ticket
                .is_none());
            assert!(service.unresolved() == Some(begin));
        }
    }
}

#[test]
fn restored_ordinal_uses_profile_home_bracketed_reader() {
    use a22x_profile_home::{self as home, Node, Source};
    struct Fixture;
    impl Source for Fixture {
        fn clocks(&self) -> Clocks {
            clock(NOW)
        }
        fn current(&self, cut: &Cut) -> bool {
            *cut == reply()
        }
        fn read(&mut self, node: Node, dst: &mut [u8]) -> home::Result<usize> {
            let raw = match node {
                Node::State=>"t_first=1000 blocked=0 error=0 stop=0 finished=0\n".to_string(),
                Node::Head=>"version=1 run_ns=1000000000 control=1 source=1000000000 head=9 continuous=1\n".to_string(),
                Node::Dual=>[193,195].into_iter().map(|ch|format!("version=1 run_ns=1000000000 channel={ch} boundary=1 card_event=3 cs_event=4 ps_event=5 epoch=1 events=5 status=READY cs=2 ps=2 cs_act=3 ps_act=3 gaps=0 card_ns=1000000000 cs_ns=1000000001 ps_ns=1000000002\n")).collect(),
                Node::Home=>concat!(
                    "version=1 run_ns=1000000000 channel=193 epoch=1 card_event=3 serial=0 phase=0 event=0\n",
                    "version=1 run_ns=1000000000 channel=195 epoch=1 card_event=3 serial=1 phase=3 event=9\n"
                ).to_string(),
                Node::Sec=>"9 19 ipc1 0a02/2 06303031303130\n".to_string(),
            };
            dst[..raw.len()].copy_from_slice(raw.as_bytes());
            Ok(raw.len())
        }
    }
    let mut src = Fixture;
    let known = INPUTS.networks().unwrap();
    let first = home::inspect(&mut src, Slot::Two).unwrap();
    let cut = first.cut();
    assert!(cut == reply());
    let pair = Pair {
        source: SEC,
        control: 1,
        serial: 1,
        event: 9,
    };
    let mut service = Service::new(false);
    let _ = service.bind(OWNER).unwrap();
    let ticket = service
        .observe(OWNER, clock(NOW), snapshot())
        .unwrap()
        .ticket
        .unwrap();
    let restore = service
        .complete(
            ticket,
            clock(NOW),
            Completion::Inspected {
                cut,
                lookup: Lookup::Existing(pair),
            },
            snapshot(),
        )
        .unwrap()
        .ticket
        .unwrap();
    let home = first
        .restore(&mut src, pair, |key| known.known(key))
        .unwrap();
    let out = service
        .complete(
            restore,
            clock(NOW),
            Completion::Resolved {
                cut,
                home,
                inputs: INPUTS,
            },
            snapshot(),
        )
        .unwrap();
    assert!(out.close_reader && service.home() == Some(home));
}

#[test]
fn independent_generation_change_retires_selection_before_rebind() {
    for line in [Some(1), Some(2), None] {
        let mut service = Service::new(false);
        restore(&mut service, INPUTS);
        assert!(service.apn(OWNER).is_some());
        let mut s = snapshot();
        s.evidence.observed_generation = Some(2);
        s.evidence.line_generation = line;
        let update = service.observe(OWNER, clock(NOW + SEC), s).unwrap();
        assert!(update.home == HomeChange::Clear && service.home().is_none());
        assert!(service.apn(OWNER).is_none() && service.bind(OWNER).is_err());
    }
}

fn held_lookup(observed: Snapshot) -> Service {
    let mut service = Service::new(true);
    let _ = service.bind(OWNER).unwrap();
    let t = service
        .observe(OWNER, clock(NOW), snapshot())
        .unwrap()
        .ticket
        .unwrap();
    let _ = service
        .complete(
            t,
            clock(NOW),
            Completion::Inspected {
                cut: reply(),
                lookup: Lookup::Unpaired,
            },
            observed,
        )
        .unwrap();
    // Without a witness nothing is decided, the card is looked at again.
    let expected = if observed.evidence.crosscheck.is_some() {
        Work::Held
    } else {
        Work::Idle
    };
    assert_eq!(service.work(), expected);
    service
}

fn held_fallback() -> (Service, Fallback) {
    let mut service = held_lookup(snapshot());
    let request = service
        .begin_fallback(OWNER, clock(NOW), snapshot())
        .unwrap()
        .unwrap();
    assert!(service.reading_home());
    assert!(service
        .begin_fallback(OWNER, clock(NOW), snapshot())
        .unwrap()
        .is_none());
    (service, request)
}

#[test]
fn missing_witness_at_completion_cannot_be_supplied_retroactively() {
    let mut missing = snapshot();
    missing.evidence.crosscheck = None;
    let mut service = held_lookup(missing);
    let now = clock(NOW + SEC);
    let out = service.observe(OWNER, now, snapshot()).unwrap();
    assert!(out.ticket.is_none_or(|t| t.effect() == Effect::Inspect));
    assert_eq!(
        service.registration_for(OWNER, snapshot()),
        Some(Registration::Packet)
    );
    assert!(!matches!(
        service.begin_fallback(OWNER, now, snapshot()),
        Ok(Some(_))
    ));
    assert!(service.home().is_none());
}

#[test]
fn fallback_is_spent_when_either_domain_advances_even_if_registration_is_unchanged() {
    for (cs, ps) in [(6, 5), (4, 6)] {
        let (mut service, request) = held_fallback();
        let mut current = snapshot();
        let row = format!("version=2 run_ns=1000000000 channel=195 boundary=1 card_event=3 cs_event={cs} ps_event={ps} epoch=1 events=6 status=READY cs=2 ps=2 cs_act=3 ps_act=3\n");
        current.current = Observation::parse(row.as_bytes()).unwrap();
        current.evidence.crosscheck = Some(current.current);
        assert_eq!(service.registration_for(OWNER, current), None);
        let now = clock(NOW + SEC);
        let update = service.observe(OWNER, now, current).unwrap();
        assert!(update.ticket.is_none() && !service.reading_home());
        assert_eq!(
            service.registration_for(OWNER, current),
            Some(Registration::Packet)
        );
        assert_eq!(service.registration_for(OWNER, snapshot()), None);
        for sample in [current, snapshot()] {
            let answer = Some(Home::new("00101").unwrap());
            assert!(matches!(
                service.complete_fallback(request, now, sample, answer, INPUTS),
                Err(Error::Stale)
            ));
        }
        assert!(service
            .begin_fallback(OWNER, now, current)
            .unwrap()
            .is_none());
        assert!(service.home().is_none() && service.apn(OWNER).is_none());
    }
}

#[test]
fn restored_witness_cannot_rearm_a_spent_fallback() {
    for wake in [false, true] {
        let (mut service, request) = held_fallback();
        if wake {
            service.interrupt_registration(OWNER).unwrap();
        } else {
            let mut lost = snapshot();
            lost.evidence.idle = false;
            lost.evidence.crosscheck = None;
            let _ = service.observe(OWNER, clock(NOW), lost).unwrap();
        }
        assert!(!service.reading_home());
        let now = clock(NOW + SEC);
        let _ = service.observe(OWNER, now, snapshot()).unwrap();
        let answer = Some(Home::new("00101").unwrap());
        assert!(matches!(
            service.complete_fallback(request, now, snapshot(), answer, INPUTS),
            Err(Error::Stale)
        ));
        assert!(service
            .begin_fallback(OWNER, now, snapshot())
            .unwrap()
            .is_none());
        assert!(service.home().is_none());
    }
}

#[test]
fn fallback_publishes_to_the_same_profile_and_preserves_settings_guards() {
    let (mut service, request) = held_fallback();
    let answer = Some(Home::new("00101").unwrap());
    let out = service
        .complete_fallback(request, clock(NOW + SEC), snapshot(), answer, INPUTS)
        .unwrap();
    assert!(matches!(out.home,HomeChange::Publish(x) if Some(x)==answer));
    assert!(!service.reading_home());
    assert_eq!(service.apn(OWNER).unwrap().fields().1, "data.test");
    assert!(service
        .complete_fallback(request, clock(NOW + SEC), snapshot(), answer, INPUTS)
        .is_err());
    let settings = service
        .observe(OWNER, clock(NOW + 2 * SEC), snapshot())
        .unwrap()
        .ticket
        .unwrap();
    assert!(matches!(settings.effect(), Effect::ReadSettings { .. }));
}
#[test]
fn fallback_failure_expiry_and_network_rejection_are_terminal() {
    for mode in 0..6 {
        let (mut service, request) = held_fallback();
        let mut inputs = INPUTS;
        let mut now = clock(NOW + SEC);
        let mut answer = Some(Home::new("00101").unwrap());
        let mut s = snapshot();
        match mode {
            0 => answer = None,
            1 => inputs.data = File::Invalid,
            2 => now = clock(NOW + 10 * SEC + 1),
            3 => now.boottime_ns += 100_000_000,
            4 => s.evidence.same_bus_owned = false,
            _ => now = clock(NOW - 1),
        }
        let result = service.complete_fallback(request, now, s, answer, inputs);
        assert_eq!(result.is_ok(), mode == 0);
        assert!(service.home().is_none() && service.apn(OWNER).is_none());
        assert!(service
            .begin_fallback(OWNER, clock(NOW + 12 * SEC), snapshot())
            .unwrap()
            .is_none());
    }
}

#[test]
fn stale_fallback_cannot_override_new_binding() {
    let (mut service, request) = held_fallback();
    let next = Binding {
        generation: 2,
        ..OWNER
    };
    let _ = service.bind(next).unwrap();
    assert!(service
        .complete_fallback(
            request,
            clock(NOW + SEC),
            snapshot(),
            Some(Home::new("00101").unwrap()),
            INPUTS
        )
        .is_err());
    assert!(service.home().is_none());
    assert!(service
        .observe(next, clock(NOW + SEC), snapshot())
        .unwrap()
        .ticket
        .is_some());
}

fn replace_line(mut s: Snapshot) -> Snapshot {
    s.evidence.observed_generation = Some(2);
    s.evidence.line_generation = Some(2);
    s
}

#[test]
fn withdrawal_cannot_consume_a_foreign_decision_or_a_different_phase() {
    let mut service = Service::new(true);
    let read = settings(&mut service);
    let now = clock(read.issued_ns());
    let changed = replace_line(snapshot());
    let mut wrong = decision(read, true);
    wrong.op.binding.slot = Slot::One;
    assert!(matches!(
        service.complete(read, now, Completion::Settings(wrong), changed),
        Err(Error::Stale)
    ));
    assert!(matches!(
        service.complete(read, now, Completion::Submitted(Outcome::Unknown), changed),
        Err(Error::Protocol)
    ));
    assert!(service.binding() == Some(OWNER) && service.pending() == Some(read));
    let out = service
        .complete(
            read,
            now,
            Completion::Settings(decision(read, true)),
            changed,
        )
        .unwrap();
    assert!(out.home == HomeChange::Clear && out.cancel.is_none());
    assert!(out.ticket.is_none() && out.profile_note().is_none());
    assert!(service.binding().is_none() && service.apn(OWNER).is_none());
    assert!(service.diagnosis().is_none() && !service.uncertain());
}

#[test]
fn generation_loss_retires_each_exact_journal_or_submit_result_once() {
    let next = Binding {
        generation: 2,
        ..OWNER
    };
    for phase in 0..3 {
        for verdict in [
            Some(Outcome::Rejected),
            Some(Outcome::Confirmed),
            Some(Outcome::Unknown),
            None,
        ] {
            let mut service = Service::new(true);
            let (ticket, s) = if phase == 0 {
                let (_, claim) = attach_claim(&mut service, ATTACH);
                let mut s = snapshot();
                s.evidence.legacy.attach_exists = Some(verdict == Some(Outcome::Confirmed));
                (claim, s)
            } else {
                submit(&mut service, ATTACH)
            };
            let now = clock(ticket.issued_ns());
            if phase == 2 {
                assert!(matches!(
                    service.authorize(ticket, now, s, Recheck::Submit(ATTACH)),
                    Ok(Permit::Submit(_))
                ));
            }
            let answer = match verdict {
                Some(outcome) if phase == 0 => Completion::Claimed(outcome),
                Some(outcome) => Completion::Submitted(outcome),
                None => Completion::Failed,
            };
            let out = service
                .complete(ticket, now, answer, replace_line(s))
                .unwrap();
            assert!(out.cancel == Some(ticket) && out.home == HomeChange::Clear);
            assert!(out.ticket.is_none() && out.profile_note().is_none());
            assert!(service.binding().is_none() && service.apn(OWNER).is_none());
            let unknown = matches!(verdict, None | Some(Outcome::Unknown))
                || (phase == 1 && verdict == Some(Outcome::Confirmed));
            assert!(service.unresolved() == unknown.then_some(ticket));
            assert!(matches!(
                service.complete(ticket, now, Completion::Failed, s),
                Err(Error::Stale)
            ));
            let _ = service.bind(next).unwrap();
            let fresh = service
                .observe(next, now, replace_line(snapshot()))
                .unwrap();
            if unknown {
                assert!(fresh.ticket.is_none() && service.unresolved() == Some(ticket));
            } else {
                assert!(matches!(
                    fresh.ticket.map(Ticket::effect),
                    Some(Effect::Inspect)
                ));
            }
        }
    }
}

#[test]
fn device_presence_and_exact_marker_are_rechecked_without_an_intermediate_observation() {
    let now = clock(NOW + SEC);
    for step in 0..4 {
        for loss in 0..3 {
            let mut service = Service::new(true);
            let mut s = snapshot();
            let claimed = step >= 2;
            s.evidence.legacy.attach_exists = Some(claimed);
            match loss {
                0 => s.evidence.legacy.device_present = false,
                1 => s.evidence.legacy.attach_exists = None,
                _ => s.evidence.legacy.attach_exists = Some(!claimed),
            }
            let (ticket, answer) = match step {
                0 => {
                    let t = settings(&mut service);
                    (t, Completion::Settings(decision(t, true)))
                }
                1 => {
                    let t = settings(&mut service);
                    let build = service
                        .complete(t, now, Completion::Settings(decision(t, true)), snapshot())
                        .unwrap()
                        .ticket
                        .unwrap();
                    (build, Completion::Build(ATTACH))
                }
                2 => {
                    let (_, t) = attach_claim(&mut service, ATTACH);
                    (t, Completion::Claimed(Outcome::Confirmed))
                }
                _ => {
                    let (t, original) = submit(&mut service, ATTACH);
                    assert!(matches!(
                        service.authorize(t, now, s, Recheck::Submit(ATTACH)),
                        Err(Error::Rejected)
                    ));
                    assert!(service
                        .authorize(t, now, original, Recheck::Submit(ATTACH))
                        .is_err());
                    (t, Completion::Submitted(Outcome::Rejected))
                }
            };
            let out = service.complete(ticket, now, answer, s).unwrap();
            assert!(out.ticket.is_none() && service.pending().is_none());
            assert!(!service.uncertain());
            if step == 0 {
                assert_eq!(out.profile_note(), Some("profile-policy"));
                assert_eq!(service.deadline_ns(), Some(now.boottime_ns + 30 * SEC));
            } else {
                assert_eq!(out.profile_note(), Some("profile-held"));
                assert!(service.deadline_ns().is_none());
            }
        }
    }
}

/// The card is pulled while the modem looks its home network up. The request
/// only reads, so the owner gives it up. The next card starts afresh.
#[test]
fn a_lookup_of_a_pulled_card_can_be_given_up_and_the_next_card_starts() {
    let mut service = Service::new(true);
    let _ = service.bind(OWNER).unwrap();
    let (now, s) = (clock(NOW), snapshot());
    let inspect = service.observe(OWNER, now, s).unwrap().ticket.unwrap();
    let mut cut = reply();
    cut.head = 8;
    cut.receipts[1] = cut.receipts[0];
    let lookup = Lookup::Absent;
    let mut step = |ticket, done| service.complete(ticket, now, done, s).unwrap().ticket;
    let claim = step(inspect, Completion::Inspected { cut, lookup }).unwrap();
    let begin = step(claim, Completion::Claimed(Outcome::Confirmed)).unwrap();
    assert!(step(begin, Completion::Begun(Outcome::Confirmed)).is_none());

    let out = service.interrupt(OWNER).unwrap();
    assert!(out.ticket.is_none());
    let left = service.unresolved().unwrap();
    assert!(left == begin && left.effect() == Effect::Begin);
    let out = service.reconcile(left, Outcome::Rejected).unwrap();
    assert!(out.ticket.is_none() && !service.uncertain());
    let next = Binding {
        generation: 2,
        ..OWNER
    };
    let _ = service.bind(next).unwrap();
    let first = service.observe(next, now, s).unwrap().ticket.unwrap();
    assert!(matches!(first.effect(), Effect::Inspect));
}

#[test]
fn rejected_registration_reason_belongs_only_to_the_live_line() {
    let mut service = Service::new(true);
    let read = settings(&mut service);
    let mut s = snapshot();
    s.evidence.crosscheck = None;
    s.evidence.mms_idle = false;
    let now = clock(read.issued_ns());
    let out = service
        .complete(read, now, Completion::Settings(decision(read, true)), s)
        .unwrap();
    assert_eq!(out.profile_note(), Some("profile-policy"));
    assert_eq!(service.diagnosis(), Some(Diagnosis::Reason(Gate::Witness)));
    assert_eq!(service.registration(), Registration::Wait);
    let clear = service.interrupt(OWNER).unwrap();
    assert!(clear.home == HomeChange::Clear && clear.profile_note().is_none());
    assert!(service.diagnosis().is_none());
}

fn packet_access(cs: u8, ps: u8, act: u8, event: u64) -> Snapshot {
    let mut s = snapshot();
    let row = format!("version=2 run_ns=1000000000 channel=195 boundary=1 card_event=3 cs_event=6 ps_event={event} epoch=1 events={event} status=READY cs={cs} ps={ps} cs_act=33 ps_act={act}\n");
    s.current = Observation::parse(row.as_bytes()).unwrap();
    s.evidence.crosscheck = Some(s.current);
    s
}

#[test]
fn retained_nr_only_reuses_an_existing_selection_without_a_profile_ticket() {
    for enabled in [false, true] {
        for code in [2, 6] {
            let mut service = Service::new(enabled);
            restore(&mut service, INPUTS);
            let home = service.home().unwrap();
            let s = packet_access(code, code, 36, 7);
            let at = clock(NOW + SEC);
            let update = service.observe(OWNER, at, s).unwrap();
            assert!(update.ticket.is_none() && update.cancel.is_none());
            assert!(update.home == HomeChange::None && service.home() == Some(home));
            assert_eq!(service.registration(), Registration::Wait);
            assert_eq!(service.gate(), Gate::Registration);
            assert!(service.apn(OWNER).is_none());
            assert!(
                service.retained_nr_apn(OWNER, s.current).is_some(),
                "data on the same PS 36"
            );
            assert!(service.pending().is_none());
        }
    }
}

#[test]
fn retained_nr_is_exactly_live_ps_nr_without_a_circuit_conflict() {
    for act in [1, 2, 3, 33, 34, 35, 36, 37, 255] {
        for cs in [1, 2, 6] {
            for ps in [1, 2, 6] {
                let mut service = Service::new(false);
                restore(&mut service, INPUTS);
                let s = packet_access(cs, ps, act, 7);
                let update = service.observe(OWNER, clock(NOW + SEC), s).unwrap();
                assert!(update.ticket.is_none() && update.cancel.is_none());
                let consistent = matches!(ps, 2 | 6) && (cs == 1 || cs == ps);
                assert_eq!(
                    service.retained_nr_apn(OWNER, s.current).is_some(),
                    act == 36 && consistent,
                    "cs {cs} ps {ps} act {act}"
                );
                assert_eq!(
                    service.apn(OWNER).is_some(),
                    matches!(act, 1..=3 | 33) && consistent
                );
            }
        }
    }
}

#[test]
fn retained_nr_does_not_restore_stale_evidence_or_open_a_cold_profile() {
    let now = clock(NOW + SEC);
    let s = packet_access(2, 2, 36, 7);
    let mut cold = Service::new(true);
    let bound = cold.bind(OWNER).unwrap();
    assert!(bound.ticket.is_none());
    let observed = cold.observe(OWNER, now, s).unwrap();
    assert!(observed.ticket.is_none() && observed.cancel.is_none());
    assert!(cold.home().is_none() && cold.retained_nr_apn(OWNER, s.current).is_none());
    for case in 0..15 {
        let mut service = Service::new(false);
        restore(&mut service, INPUTS);
        let mut cut = s;
        match case {
            0 => cut.evidence.crosscheck = None,
            1 => cut.evidence.same_bus_owned = false,
            2 => cut.evidence.wake_offset_ns = Some(100_000_000),
            3 => cut.evidence.legacy.data_enabled = false,
            4 => cut.evidence.legacy.no_apn_override = false,
            5 => cut.evidence.registration_count = Some(0),
            6 => cut.evidence.objects = false,
            7 => cut.evidence.lost = Some(1),
            8 => cut.evidence.current_line = false,
            9 => cut.evidence.port_ready = false,
            10 => cut.evidence.no_flight = false,
            11 => cut.evidence.awake = false,
            12 => cut.evidence.observed_generation = Some(2),
            13 => cut.evidence.crosscheck = Some(packet_access(2, 2, 36, 8).current),
            _ => {
                cut.evidence.line_generation = Some(2);
                cut.evidence.observed_generation = Some(2);
            }
        }
        let update = service.observe(OWNER, now, cut).unwrap();
        assert!(update.ticket.is_none());
        assert!(
            service.retained_nr_apn(OWNER, s.current).is_none(),
            "case {case}"
        );
    }
}

#[test]
fn retained_nr_is_revoked_on_policy_change_or_interruption() {
    let mut service = Service::new(false);
    restore(&mut service, INPUTS);
    let now = clock(NOW + SEC);
    let s = packet_access(2, 2, 36, 7);
    assert!(service.observe(OWNER, now, s).unwrap().ticket.is_none());
    assert!(service.retained_nr_apn(OWNER, s.current).is_some());
    let replacement = Binding {
        generation: OWNER.generation + 1,
        ..OWNER
    };
    assert!(service.retained_nr_apn(replacement, s.current).is_none());
    for other in [packet_access(2, 2, 36, 8), packet_access(2, 2, 33, 7)] {
        assert!(service.retained_nr_apn(OWNER, other.current).is_none());
    }
    assert!(service.policy_changed(now).unwrap().ticket.is_none());
    assert!(service.retained_nr_apn(OWNER, s.current).is_none());
    assert!(service.observe(OWNER, now, s).unwrap().ticket.is_none());
    assert!(service.retained_nr_apn(OWNER, s.current).is_some());
    service.interrupt_registration(OWNER).unwrap();
    assert!(service.retained_nr_apn(OWNER, s.current).is_none());
    let changed = packet_access(2, 2, 33, 8);
    assert!(service
        .observe(OWNER, now, changed)
        .unwrap()
        .ticket
        .is_none());
    assert!(service.retained_nr_apn(OWNER, s.current).is_none());
    assert!(service.apn(OWNER).is_some());
}

#[test]
fn retained_nr_preserves_the_secondary_dwell_and_final_lane_checks() {
    use a22x_network_core as net;
    for code in [2, 6] {
        let s = packet_access(code, code, 36, 7);
        let mut service = Service::new(false);
        restore(&mut service, INPUTS);
        let lane = net::Lane {
            slot: Slot::One,
            phase: 5,
            want: 0,
            step: 0,
            fail: 0,
            switches: 1,
        };
        let current = net::View {
            lane: Some(lane),
            selected: Some(Slot::Two),
            present: true,
            blocked: false,
            secondary: Some(net::Secondary {
                card: OWNER,
                ready: true,
                packet_state: code.into(),
                rat: net::PacketRat::Standalone,
                profile: net::ProfileWork::Resolved(OWNER),
            }),
        };
        assert_eq!(current.secondary.unwrap().dwell_ms(), 500);
        for case in 0..7 {
            let start = (100 + 20 * case) * SEC;
            let mut network = net::State::default();
            for (serial, now) in [(1, start), (2, start + SEC / 2 - 1), (3, start + SEC / 2)] {
                let update = service.observe(OWNER, clock(now), s).unwrap();
                assert!(update.ticket.is_none() && service.apn(OWNER).is_none());
                let mut next = current;
                let mut apn = service.retained_nr_apn(OWNER, s.current);
                assert!(apn.is_some());
                if serial == 3 {
                    match case {
                        0 => {}
                        1 => next.selected = Some(Slot::One),
                        2 => next.blocked = true,
                        3 => next.secondary.as_mut().unwrap().card.generation += 1,
                        4 => next.secondary.as_mut().unwrap().packet_state = 1,
                        5 => next.lane.as_mut().unwrap().switches += 1,
                        _ => apn = service.apn(OWNER),
                    }
                }
                let request = net::Request {
                    current,
                    confirmed: Some(next),
                    apn,
                    session: true,
                    ..Default::default()
                };
                let result = network.prepare(OWNER, serial, now, request).unwrap();
                if case == 0 && serial == 3 {
                    let net::Intent::Switch {
                        op,
                        from,
                        apn: Some(_),
                    } = result
                    else {
                        panic!("expected one selection for the confirmed packet lane");
                    };
                    assert_eq!((op.binding, from), (OWNER, lane));
                } else {
                    assert!(matches!(result, net::Intent::Idle));
                }
            }
        }
    }
}

#[test]
fn cold_secondary_sa_does_not_infer_a_home_from_serving_packet_registration() {
    use a22x_network_core as net;
    for enabled in [true, false] {
        for code in [2, 6] {
            for cs in [1, 2, 6] {
                let mut s = Service::new(enabled);
                let mut network = net::State::default();
                let _ = s.bind(OWNER).unwrap();
                let obs = packet_access(cs, code, 36, 7);
                for delay in [0, 1, 20, 60, 120] {
                    let update = s.observe(OWNER, clock(NOW + delay * SEC), obs).unwrap();
                    assert!(update.ticket.is_none() && update.cancel.is_none());
                    assert!(update.home == HomeChange::None && s.home().is_none());
                    assert_eq!(s.registration(), Registration::Wait);
                    assert_eq!(s.gate(), Gate::Registration);
                    assert!(s.pending().is_none() && s.apn(OWNER).is_none());
                    assert!(s.retained_nr_apn(OWNER, obs.current).is_none());
                    let current = net::View {
                        selected: Some(Slot::Two),
                        present: true,
                        blocked: false,
                        lane: Some(net::Lane {
                            slot: Slot::One,
                            phase: 5,
                            want: 0,
                            step: 0,
                            fail: 0,
                            switches: 0,
                        }),
                        secondary: Some(net::Secondary {
                            card: OWNER,
                            ready: true,
                            packet_state: code.into(),
                            rat: net::PacketRat::Standalone,
                            profile: net::ProfileWork::Pending,
                        }),
                    };
                    let request = net::Request {
                        current,
                        confirmed: Some(current),
                        apn: s.retained_nr_apn(OWNER, obs.current),
                        ..Default::default()
                    };
                    assert!(matches!(
                        network.prepare(OWNER, delay + 1, NOW + delay * SEC, request),
                        Ok(net::Intent::Idle)
                    ));
                    assert_eq!(network.deadline_ns(), None);
                }
                // A new CS code also requires its own new event.
                let mut allowed = snapshot();
                let updated=format!("version=2 run_ns=1000000000 channel=195 boundary=1 card_event=3 cs_event=8 ps_event=9 epoch=1 events=9 status=READY cs={code} ps={code} cs_act=33 ps_act=33\n");
                allowed.current = Observation::parse(updated.as_bytes()).unwrap();
                allowed.evidence.crosscheck = Some(allowed.current);
                let new = s.observe(OWNER, clock(NOW + 121 * SEC), allowed).unwrap();
                assert!(matches!(
                    new.ticket.map(|t| t.effect()),
                    Some(Effect::Inspect)
                ));
            }
        }
    }
}

#[test]
fn cold_diagnostic_rejects_stale_or_partial_sa_and_changes_no_timer() {
    const UNKNOWN: &str = "home network unknown";
    for code in [2, 6] {
        for case in [
            "fresh", "missing", "newer", "owner", "witness", "manual", "blocked", "busy",
            "conflict", "stopped", "changed", "legacy", "lte", "weak",
        ] {
            let mut s = Service::new(false);
            let _ = s.bind(OWNER).unwrap();
            let mut binding = OWNER;
            let mut sample = packet_access(code, code, 36, 7);
            let mut current = Some(sample.current);
            match case {
                "fresh" | "stopped" | "changed" => {}
                "missing" => current = None,
                "newer" => current = Some(packet_access(code, code, 36, 8).current),
                "owner" => binding.generation += 1,
                "witness" => sample.evidence.crosscheck = None,
                "manual" => sample.evidence.legacy.no_apn_override = false,
                "blocked" => sample.evidence.legacy.data_enabled = false,
                "busy" => sample.evidence.idle = false,
                "conflict" => sample = packet_access(8 - code, code, 36, 7),
                "legacy" => sample = packet_access(code, code, 2, 7),
                "lte" => sample = packet_access(code, code, 33, 7),
                "weak" => sample = packet_access(code, code, 37, 7),
                _ => unreachable!(),
            }
            if matches!(case, "conflict" | "legacy" | "lte" | "weak") {
                current = Some(sample.current);
            }
            let _ = s.observe(OWNER, clock(NOW), sample).unwrap();
            if case == "stopped" {
                s.interrupt_registration(OWNER).unwrap();
            }
            if case == "changed" {
                let _ = s.policy_changed(clock(NOW)).unwrap();
            }
            let prior = (s.pending(), s.deadline_ns(), s.gate(), s.registration());
            for _ in 0..3 {
                assert_eq!(
                    s.pending_home_reason(binding, current),
                    if case == "fresh" {
                        "packet SA without confirmed home"
                    } else {
                        UNKNOWN
                    },
                    "{case}"
                );
                assert!(prior == (s.pending(), s.deadline_ns(), s.gate(), s.registration()));
                assert!(s.home().is_none() && s.apn(OWNER).is_none());
                assert!(s.retained_nr_apn(OWNER, sample.current).is_none());
            }
        }
    }
}
