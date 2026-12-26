//! Public consequences of the n084 card report. No subscriber information.
use super::*;

const LIVE: &[u8] = b"registered=12 domain=3 state=2 act=33 scg=1";
const SECOND: &str = "SIM2 PUK_REQUIRED events=7 latest=PUK_REQUIRED query=NOT_SENT\n";

fn card(state: &str, event: u32) -> String {
    format!("SIM1 {state} events={event} latest={state} query=NOT_SENT\n{SECOND}")
}

fn paired(input: &str) -> Option<Radio> {
    let report = primary_card(input.as_bytes());
    Primary::publish(LIVE, report, report)
}

#[test]
fn unlock_required_is_derived_from_the_first_card_only() {
    for (state, line, lock) in [
        ("READY", LineState::Home, 1),
        ("PIN_REQUIRED", LineState::Pin, 2),
        ("PUK_REQUIRED", LineState::Puk, 4),
        ("CARD_BLOCKED", LineState::Pin, 0),
        ("SIM_LOCK_REQUIRED", LineState::Pin, 0),
        ("LOCK_FD", LineState::Pin, 0),
        ("LOCK_PN", LineState::Pin, 0),
        ("LOCK_PU", LineState::Pin, 0),
        ("LOCK_PP", LineState::Pin, 0),
        ("LOCK_PC", LineState::Pin, 0),
        ("LOCK_SC", LineState::Pin, 0),
    ] {
        let row = card(state, 6);
        for latest in [state, "INIT_COMPLETE", "PB_INIT_COMPLETE"] {
            let input = row.replacen(&format!("latest={state}"), &format!("latest={latest}"), 1);
            let radio = paired(&input).unwrap();
            assert_eq!(radio.owner, Witness::Primary(6));
            assert_eq!((radio.status, radio.unlock), (line, lock));
            if lock == 1 {
                assert_eq!((radio.state(), radio.registration, radio.packet), (8, 1, 2));
            } else {
                assert_eq!((radio.state(), radio.registration, radio.packet), (2, 4, 0));
                assert!(!radio.circuit && radio.access == 0 && radio.packet_code.is_none());
            }
        }
    }
}

#[test]
fn absent_or_ambiguous_evidence_never_becomes_an_unlocked_line() {
    let row = card("PIN_REQUIRED", 6);
    let primary = row.strip_suffix(SECOND).unwrap();
    for invalid in [
        row.replace("SIM2", "SIM1"),
        primary.into(),
        format!("{primary}{SECOND}{SECOND}"),
        row.replace("SIM2 ", "SIM2  "),
        row.replace("SIM1 ", "SIM1  "),
        row.replace("PUK_REQUIRED", "UNDEFINED"),
        row.replace("events=6", "events=06"),
        row.replace("events=6", "events=+6"),
        row.replace("latest=PIN_REQUIRED", "latest=READY"),
        card("UNKNOWN", 6),
        card("LOCKED", 6),
        card("ABSENT", 6),
        card("READY", 0),
    ] {
        assert_eq!(primary_card(invalid.as_bytes()), Err(Fault::Malformed));
    }
    for status in ["CARD_ERROR", "INSIDE_PF_ERROR", "CARD_NOT_PRESENT"] {
        assert!(paired(&card(status, 6)).is_none());
    }
    assert!(paired(&card("NO_REPORT", 0)).is_none());
    let good = primary_card(row.as_bytes());
    let next = primary_card(card("READY", 7).as_bytes());
    for unreadable in [Err(Fault::Source), Err(Fault::Malformed), next] {
        assert!(Primary::publish(LIVE, good, unreadable).is_none());
        assert!(Primary::publish(LIVE, unreadable, good).is_none());
    }
}

#[test]
fn contradictory_or_older_status_cannot_release_an_existing_lock() {
    let mut last = None;
    let locked = Primary::observe(&mut last, card("PIN_REQUIRED", 9).as_bytes()).unwrap();
    for event in [8, 9] {
        assert_eq!(
            Primary::observe(&mut last, card("READY", event).as_bytes()),
            Err(Fault::Incoherent)
        );
        assert_eq!(last, Some(locked));
    }
    let fresh = Primary::observe(&mut last, card("READY", 10).as_bytes()).unwrap();
    assert!(Primary::publish(LIVE, Ok(locked), Ok(fresh)).is_none());
    assert_eq!(
        Primary::publish(LIVE, Ok(fresh), Ok(fresh)).unwrap().unlock,
        1
    );
    let last_event = Primary::observe(&mut last, card("READY", u32::MAX).as_bytes());
    assert!(Primary::publish(LIVE, last_event, last_event).is_none());
    assert_eq!(
        Primary::observe(&mut last, card("READY", 11).as_bytes()),
        Err(Fault::Incoherent)
    );
}

#[test]
fn primary_scg_cannot_follow_a_voice_only_registration_or_a_new_card() {
    use a22x_radio_core::access::{LTE, NR};
    let current = primary_card(card("READY", 6).as_bytes()).unwrap();
    let previous = primary_card(card("READY", 5).as_bytes()).unwrap();
    for state in [2, 6] {
        for (mask, domain, act, access) in [
            (4, 2, 33, LTE),
            (12, 2, 33, LTE),
            (8, 3, 33, LTE | NR),
            (12, 3, 33, LTE | NR),
            (4, 2, 36, 0),
            (12, 2, 36, 0),
            (8, 3, 36, NR),
            (12, 3, 36, NR),
        ] {
            let row = format!("registered={mask} domain={domain} state={state} act={act} scg=1");
            let publish = |prior| {
                Source::primary_at_publish(
                    row.as_bytes(),
                    row.as_bytes(),
                    Some(prior),
                    Ok(current),
                    Ok(current),
                )
                .unwrap()
            };
            let report = publish(current);
            assert_eq!(report.access, access);
            assert_eq!(report.packet_code, (domain == 3).then_some(state));
            assert_eq!(publish(previous).access, access & !NR);
        }
    }
}

const PS1: &str = "d17d_run=1000000 d17e_run=1000000\nregistered=12 domain=2 state=2 act=33 scg=1 rsrp=-92 nr_rsrp=-116\nps1_v=1 ps1_valid=1 ps1_run=1000000 ps1_owner=1 ps1_epoch=2 ps1_boundary=3 ps1_card=5 ps1_card_ns=1000001 ps1_event=6 ps1_ns=1000002 ps1_latest=7 ps1_code=6 ps1_act=36\n";

fn ps1_pair(first: &str, last: &str) -> Radio {
    let c = primary_card(card("READY", 10).as_bytes()).unwrap();
    Source::primary_at_publish(first.as_bytes(), last.as_bytes(), Some(c), Ok(c), Ok(c)).unwrap()
}

/// Live 25.12.2026: SIM1 at home, the voice domain reported last, and every
/// request for data was refused until the next packet report.
#[test]
fn the_packet_report_counts_whichever_domain_reported_last() {
    use a22x_radio_core::access::{LTE, NR};
    for latest in [
        PS1.to_owned(),
        PS1.replace("registered=12", "registered=8")
            .replace("state=2", "state=0"),
    ] {
        for scg in [0, 1, 255] {
            let row = latest.replace("scg=1", &format!("scg={scg}"));
            let report = ps1_pair(&row, &row);
            assert_eq!(report.access, NR);
            assert_eq!(
                (report.registration, report.status),
                (5, LineState::Roaming)
            );
            // Its own code, not the one of the voice domain.
            assert_eq!(report.packet_code, Some(6));
            assert_eq!((report.packet, report.quality), (2, (10, true)));
        }
    }
    let lte = PS1
        .replace("act=33 ", "act=36 ")
        .replace("ps1_act=36", "ps1_act=33");
    assert_eq!(ps1_pair(&lte, &lte).access, LTE);
    let loss = PS1
        .replace("registered=12", "registered=4")
        .replace("ps1_code=6", "ps1_code=0");
    let report = ps1_pair(&loss, &loss);
    assert_eq!(
        (report.access, report.packet, report.packet_code),
        (LTE, 1, None)
    );
    let stale = PS1.replace("ps1_latest=7", "ps1_latest=8");
    assert_eq!(ps1_pair(PS1, &stale).access & NR, 0);
}

#[test]
fn the_journal_names_the_order_of_the_reports_once_per_change() {
    let voice = FRESH
        .replace("registered=8 domain=3", "registered=12 domain=2")
        .replace("ps1_latest=6", "ps1_latest=7");
    let mut order = Order::default();
    // Every report has a witness of its own (25.12.2026: 440 equal lines).
    let mut event = 0;
    let mut say = |row: &str| {
        event += 1;
        let line = Radio {
            owner: Witness::Primary(event),
            ..ps1_pair(row, row)
        };
        order.note(Some(line), row.as_bytes())
    };
    let first = say(FRESH).unwrap();
    assert_eq!(
        first,
        "SIM1 the packet domain reported last, packet registration home"
    );
    assert_eq!(say(FRESH), None);
    let next = say(&voice).unwrap();
    assert_eq!(
        next,
        "SIM1 the voice domain reported last, packet registration home"
    );
    // Not without end, whatever the network does.
    let more = (0..50).filter(|n| say(if n % 2 == 0 { FRESH } else { &voice }).is_some());
    assert_eq!(more.count(), 4);
    assert_eq!(order.note(None, FRESH.as_bytes()), None);
}

#[test]
fn ps1_rejects_malformed_or_stale_even_when_legacy_row_would_show_sa() {
    use a22x_radio_core::access::NR;
    let sa = PS1
        .replace("domain=2 state=2 act=33", "domain=3 state=6 act=36")
        .replace("ps1_latest=7", "ps1_latest=6");
    assert_eq!(ps1_pair(&sa, &sa).access, NR);
    for (before, after) in [
        ("ps1_v=1", "ps1_v=2"),
        ("ps1_valid=1", "ps1_valid=0"),
        ("ps1_owner=1", "ps1_owner=0"),
        ("ps1_owner=1", "ps1_owner=4294967295"),
        ("ps1_epoch=2", "ps1_epoch=4"),
        ("ps1_card=5", "ps1_card=6"),
        ("ps1_card_ns=1000001", "ps1_card_ns=999999"),
        ("ps1_run=1000000", "ps1_run=1000001"),
        ("d17e_run=1000000", "d17e_run=2000000"),
        ("ps1_event=6", "ps1_event=5"),
        ("ps1_ns=1000002", "ps1_ns=1000000"),
        ("ps1_ns=1000002", "ps1_ns=18446744073709551614"),
        ("ps1_latest=6", "ps1_latest=7"),
        ("ps1_code=6", "ps1_code=2"),
        ("ps1_act=36", "ps1_act=33"),
        ("ps1_act=36", "ps1_act=036"),
        ("ps1_act=36", "ps1_act=36 ps1_extra=1"),
        ("ps1_act=36", "ps1_act=36 ps1_act=36"),
        ("ps1_act=36", ""),
        ("ps1_v=1 ", ""),
    ] {
        let row = sa.replace(before, after);
        let report = ps1_pair(&row, &row);
        assert_eq!(report.access & NR, 0, "{before}");
        assert_eq!(report.packet_code, None, "{before}");
    }
    let old = sa.split("ps1_v=").next().unwrap();
    assert_eq!(ps1_pair(old, old).access, NR);
    let newer = format!("{old}ps1_v=1 ps1_valid=0\n");
    assert_eq!(ps1_pair(&newer, &newer).access & NR, 0);
    for other in [
        old.to_owned(),
        sa.replace("ps1_owner=1", "ps1_owner=2"),
        sa.replace("ps1_card=5", "ps1_card=4"),
        sa.replace("ps1_epoch=2", "ps1_epoch=1"),
    ] {
        assert_eq!(ps1_pair(&sa, &other).access & NR, 0);
        assert_eq!(ps1_pair(&other, &sa).access & NR, 0);
    }
}

#[test]
fn ps1_deregistration_with_no_previous_lte_scg_keeps_the_card() {
    let lost = PS1
        .replace(
            "registered=12 domain=2 state=2 act=33 scg=1",
            "registered=0 domain=3 state=0 act=36 scg=255",
        )
        .replace("ps1_latest=7 ps1_code=6", "ps1_latest=6 ps1_code=0");
    let r = ps1_pair(&lost, &lost);
    assert_eq!(
        (r.registration, r.packet, r.access, r.quality),
        (2, 1, 0, (0, false))
    );
    assert_eq!(r.card, Status::Ready);
}

#[test]
fn ge1_home_active_survives_only_unchanged_registered_forward_reports() {
    use a22x_data_service::{bearer as b, Binding, Outcome};
    let owner = Binding {
        slot: Slot::One,
        generation: 1,
    };
    let established = b::Snapshot {
        selected: Some(owner.slot),
        owner: Some(owner.slot),
        mobile_enabled: true,
        radio_on: true,
        visible: true,
        present: true,
        peer_idle: true,
        session: Some(b::Session::parse("test 2001:db8::1 v4=192.0.2.1").unwrap()),
        registration: Some(b::Registration {
            binding: owner,
            packet: 2,
            advertised: 1,
        }),
        ..Default::default()
    };
    let home = b::Request::SimpleConnect(b::Options {
        family: None,
        roaming: b::Roaming::Home,
    });
    let ps = "d17d_run=1000000 d17e_run=1000000\nregistered=12 domain=3 state=2 act=33 scg=0\nps1_v=1 ps1_valid=1 ps1_run=1000000 ps1_owner=1 ps1_epoch=2 ps1_boundary=3 ps1_card=5 ps1_card_ns=1000001 ps1_event=6 ps1_ns=1000002 ps1_latest=6 ps1_code=2 ps1_act=33\n";
    let cs = ps
        .replace("domain=3", "domain=2")
        .replace("ps1_latest=6", "ps1_latest=7");
    let later = ps.replace(
        "ps1_event=6 ps1_ns=1000002 ps1_latest=6",
        "ps1_event=8 ps1_ns=1000003 ps1_latest=8",
    );
    let mut lost = vec![];
    for (name, first, last) in [
        ("stable CS", cs.as_str(), cs.as_str()),
        ("PS to CS", ps, cs.as_str()),
        ("fresh PS", ps, later.as_str()),
    ] {
        let mut state = b::State::default();
        let _ = state
            .observe(owner, 1, b::Event::Snapshot(established))
            .unwrap();
        let _ = state.prepare(owner, 1, 2, home).unwrap();
        let _ = state
            .observe(
                owner,
                3,
                b::Event::Completed {
                    serial: 1,
                    outcome: Outcome::Confirmed,
                    activation: None,
                    snapshot: established,
                },
            )
            .unwrap();
        assert!(state.connected(Slot::One));
        let radio = ps1_pair(first, last);
        // Between two different reports nothing is admitted.
        assert_eq!(radio.packet_code.is_some(), first == last, "{name}");
        let card = Some(Primary {
            event: 10,
            card: Status::Ready,
        });
        let mut history = packet::History::default();
        let initial = packet::Evidence::read(ps);
        assert!(history.observe(initial, card));
        let code = history.continuing(
            [
                initial,
                packet::Evidence::read(first),
                packet::Evidence::read(last),
            ],
            card,
        );
        assert!(state.set_primary_watch(code.map(|v| (owner, v))));
        let next = b::Snapshot {
            registration: radio.packet_code.map(|packet| b::Registration {
                binding: owner,
                packet,
                advertised: radio.registration,
            }),
            ..established
        };
        let update = state.observe(owner, 4, b::Event::Snapshot(next)).unwrap();
        if update.withdrawn.is_some() || !state.connected(Slot::One) {
            lost.push(name);
        }
        assert_eq!(state.prepare(owner, 2, 5, home).is_ok(), first == last);
    }
    assert!(lost.is_empty(), "unexpected withdrawal {lost:?}");
}

#[test]
fn continuity_requires_three_current_reports_of_one_positive_registration() {
    let owner = Some(Primary {
        event: 10,
        card: Status::Ready,
    });
    for act in [33, 36] {
        for code in [2, 6] {
            let start = PS1
                .replace("ps1_act=36", &format!("ps1_act={act}"))
                .replace("ps1_code=6", &format!("ps1_code={code}"));
            let later = start.replace("ps1_latest=7", "ps1_latest=8");
            let first = packet::Evidence::read(&start);
            let fresh = packet::Evidence::read(&later);
            let mut h = packet::History::default();
            assert!(h.continuing([fresh; 3], owner).is_none());
            assert!(h.observe(first, owner));
            assert_eq!(h.continuing([first, fresh, fresh], owner), Some(code));
            assert_eq!(h.continuing([fresh; 3], owner), Some(code));
            assert!(h.continuing([fresh, first, fresh], owner).is_none());
            assert!(h.continuing([fresh; 3], None).is_none());
            assert!(h
                .continuing(
                    [fresh; 3],
                    Some(Primary {
                        event: 11,
                        card: Status::Ready
                    })
                )
                .is_none());
            let next = later.replace(
                "ps1_event=6 ps1_ns=1000002 ps1_latest=8",
                "ps1_event=9 ps1_ns=1000003 ps1_latest=10",
            );
            let replaced = next.replace(
                "ps1_card=5 ps1_card_ns=1000001",
                "ps1_card=8 ps1_card_ns=1000003",
            );
            for bad in [
                next.replace("ps1_owner=1", "ps1_owner=2"),
                next.replace("ps1_ns=1000003", "ps1_ns=1000001"),
                next.replace("ps1_ns=1000003", "ps1_ns=18446744073709551614"),
                next.replace("ps1_valid=1", "ps1_valid=0"),
                next.replace(&format!("ps1_act={act}"), &format!("ps1_act={}", 69 - act)),
                next.replace(
                    &format!("ps1_code={code}"),
                    &format!("ps1_code={}", 8 - code),
                ),
                next.replace("registered=12", "registered=4")
                    .replace(&format!("ps1_code={code}"), "ps1_code=0"),
                replaced.clone(),
                replaced.replace("ps1_epoch=2 ps1_boundary=3", "ps1_epoch=3 ps1_boundary=8"),
                next.split("ps1_v=").next().unwrap().to_string(),
            ] {
                let bad = packet::Evidence::read(&bad);
                for i in 0..3 {
                    let mut samples = [fresh; 3];
                    samples[i] = bad;
                    assert!(h.continuing(samples, owner).is_none());
                }
            }
        }
    }
}

/// SIM1 a moment after its registration on LTE. The report of the second
/// cell group (SCG) is a message of its own and comes later.
const FRESH: &str = "d17d_run=1000000 d17e_run=1000000\nregistered=8 domain=3 state=2 act=33 scg=255 rsrp=-92 nr_rsrp=0\nps1_v=1 ps1_valid=1 ps1_run=1000000 ps1_owner=1 ps1_epoch=2 ps1_boundary=3 ps1_card=5 ps1_card_ns=1000001 ps1_event=6 ps1_ns=1000002 ps1_latest=6 ps1_code=2 ps1_act=33\n";

#[test]
fn a_new_registration_before_the_first_scg_report_keeps_the_card() {
    use a22x_radio_core::access::LTE;
    let c = primary_card(card("READY", 10).as_bytes()).unwrap();
    let publish = |row: &str| {
        Source::primary_at_publish(row.as_bytes(), row.as_bytes(), Some(c), Ok(c), Ok(c))
    };
    let circuit = FRESH
        .replace("registered=8 domain=3", "registered=12 domain=2")
        .replace("ps1_latest=6", "ps1_latest=7");
    let unknown = format!(
        "{}ps1_v=1 ps1_valid=0\n",
        FRESH.split("ps1_v=").next().unwrap()
    );
    for row in [FRESH, &circuit, &unknown] {
        let line = publish(row).expect("SIM1 withdrawn");
        assert_eq!((line.card, line.unlock), (Status::Ready, 1));
        assert_eq!(line.access & !LTE, 0);
        // Exactly what the same report says once the SCG is known absent.
        let known = publish(&row.replace("scg=255", "scg=0")).unwrap();
        assert!(line == known);
    }
    // Any other value is still no report at all.
    assert!(publish(&FRESH.replace("scg=255", "scg=2")).is_none());
}

#[test]
fn a_withheld_report_between_two_views_of_the_same_one_keeps_the_registration() {
    let owner = Some(Primary {
        event: 10,
        card: Status::Ready,
    });
    // Seven records of phones: invalid/lte/lte, the same card.
    let withheld = "registered=8 domain=3 state=2 act=33 scg=0\nps1_v=1 ps1_valid=0\n";
    assert!(packet::withheld(withheld.as_bytes()));
    for other in [
        FRESH,
        "ps1_v=1 ps1_valid=0",
        "x\nps1_v=1 ps1_valid=0 \n",
        "",
    ] {
        assert!(!packet::withheld(other.as_bytes()));
    }
    let same = packet::Evidence::read(FRESH);
    let mut h = packet::History::default();
    assert_eq!(h.unmoved([same; 2], owner), None);
    assert!(h.observe(same, owner));
    // Before: any gap withdrew the bearer.
    assert_eq!(
        h.continuing([packet::Evidence::Unavailable, same, same], owner),
        None
    );
    assert_eq!(h.unmoved([same; 2], owner), Some(2));
    // A circuit report may have followed, the packet report is the same.
    let circuit = packet::Evidence::read(
        &FRESH
            .replace("registered=8 domain=3", "registered=12 domain=2")
            .replace("ps1_latest=6", "ps1_latest=7"),
    );
    assert_eq!(h.unmoved([circuit; 2], owner), Some(2));
    // A newer packet report: the service may have been lost in between.
    let newer = packet::Evidence::read(&FRESH.replace(
        "ps1_event=6 ps1_ns=1000002 ps1_latest=6",
        "ps1_event=8 ps1_ns=1000003 ps1_latest=8",
    ));
    assert_eq!(h.continuing([same, newer, newer], owner), Some(2));
    let lost = packet::Evidence::Unavailable;
    for bad in [[newer, newer], [same, newer], [lost, same], [same, lost]] {
        assert_eq!(h.unmoved(bad, owner), None);
    }
    let other = Some(Primary {
        event: 11,
        card: Status::Ready,
    });
    assert_eq!(h.unmoved([same; 2], other), None);
    assert_eq!(h.unmoved([same; 2], None), None);
}

/// Live 25.12.2026: every one of these ended a connection of SIM1, 17 in a
/// day, mostly after a call. The report which follows is a newer one.
#[test]
fn a_report_which_the_module_cannot_vouch_for_is_a_doubt_and_no_loss() {
    let owner = Some(Primary {
        event: 10,
        card: Status::Ready,
    });
    let old = FRESH.to_owned();
    let later = |n: u32| {
        FRESH.replace(
            "ps1_event=6 ps1_ns=1000002 ps1_latest=6",
            &format!("ps1_event={n} ps1_ns=100000{n} ps1_latest={n}"),
        )
    };
    let (new, newest) = (later(8), later(9));
    let open = "registered=8 domain=3 state=2 act=33 scg=0\nps1_v=1 ps1_valid=0\n".to_owned();
    let mut h = packet::History::default();
    let ask = |h: packet::History, rows: [&String; 3], card| {
        let reports = rows.map(|r| packet::Evidence::read(r));
        assert_eq!(h.continuing(reports, card), None);
        h.doubtful(rows.map(|r| r.as_bytes()), card)
    };
    // Without an accepted registration there is nothing to keep.
    assert_eq!(ask(h, [&open, &new, &new], owner), None);
    assert!(h.observe(packet::Evidence::read(&old), owner));
    for rows in [
        [&open, &new, &new],
        [&open, &open, &new],
        [&old, &open, &new],
        [&old, &open, &old],
        [&old, &new, &open],
        [&new, &newest, &open],
        [&open, &open, &open],
    ] {
        assert_eq!(ask(h, rows, owner), Some(2));
        // The card is another one, or nobody knows which it is.
        for card in [
            None,
            Some(Primary {
                event: 11,
                card: Status::Ready,
            }),
        ] {
            assert_eq!(ask(h, rows, card), None);
        }
    }
    let gone = new
        .replace("registered=8", "registered=0")
        .replace("state=2", "state=0")
        .replace("ps1_code=2", "ps1_code=0");
    let away = new
        .replace("state=2", "state=6")
        .replace("ps1_code=2", "ps1_code=6");
    let nr = new.replace("act=33", "act=36");
    let other = new.replace(
        "ps1_card=5 ps1_card_ns=1000001",
        "ps1_card=7 ps1_card_ns=1000003",
    );
    let broken = new.replace("ps1_v=1", "ps1_v=3");
    for bad in [&gone, &away, &nr, &other, &broken] {
        // Each is what it says and no accident of the replacement.
        let known = matches!(packet::Evidence::read(bad), packet::Evidence::Known(_));
        assert_eq!(known, bad != &broken, "{bad}");
        for rows in [
            [&open, bad, bad],
            [bad, bad, &open],
            [&old, &open, bad],
            [&open, &open, bad],
        ] {
            assert_eq!(ask(h, rows, owner), None, "{bad}");
        }
    }
    // An older report than the accepted one, and three sure ones.
    assert!(h.observe(packet::Evidence::read(&newest), owner));
    assert_eq!(ask(h, [&open, &new, &new], owner), None);
    let missing = "registered=8 domain=3 state=2 act=33 scg=0\n".to_owned();
    assert_eq!(ask(h, [&open, &missing, &newest], owner), None);
    let reports = [packet::Evidence::read(&newest); 3];
    assert_eq!(h.continuing(reports, owner), Some(2));
    assert_eq!(h.doubtful([newest.as_bytes(); 3], owner), None);
}

#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
fn the_journal_names_why_a_shown_sim_is_missing() {
    let good = primary_card(card("READY", 10).as_bytes());
    let next = primary_card(card("READY", 11).as_bytes());
    let away = primary_card(card("CARD_ERROR", 10).as_bytes());
    let row = FRESH.as_bytes();
    let why = |a, b| primary_loss([row, row], a, b);
    assert_eq!(why(Err(Fault::Source), good), "card unreadable");
    assert_eq!(why(good, next), "card changed");
    assert_eq!(why(away, away), "card not usable");
    assert_eq!(
        why(good, good),
        "registration record, scg [Some(255), Some(255)]"
    );
}
