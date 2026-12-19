use super::*;

const START: u64 = 10;
const END: u64 = START + 5_000_000_000;
const OK_ROW: &str = "1 102 ipc0 8001/2 041a030080\n";

fn pending(logged_ms: u64) -> State {
    let mut s = State::default();
    let Intent::Apply(change) = s
        .prepare(OWNER, 1, START, request(&profile(9), START))
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(change.owner, OWNER);
    assert_eq!(change.serial, 1);
    assert_eq!(change.payload(), &[1, 2, 0, 0, 0, 1, 0, 3, 1, 255, 255]);
    assert!(s
        .observe(
            OWNER,
            START,
            Event::Published {
                serial: 1,
                logged_ms
            }
        )
        .unwrap()
        .verdict
        .is_none());
    assert_eq!(s.deadline_ns(), Some(END + 1));
    s
}

fn read(s: &mut State, now: u64, high: u64, rows: &str, seen_ms: u64) -> Update {
    s.observe(
        OWNER,
        now,
        Event::Dedicated {
            head: &format!("v1 {high} 9\n"),
            rows: Some(rows),
            seen_ms,
        },
    )
    .unwrap()
}

fn finish(s: &mut State, now: u64) -> Update {
    s.observe(
        OWNER,
        now,
        Event::Finalize {
            serial: 1,
            context: context().active(CONDITIONS),
        },
    )
    .unwrap()
}

#[test]
fn external_smoke_accept_refuse_and_unresolved_dispatch() {
    for (response, expected, outcome) in [
        ("041a030080", Verdict::Accepted, Outcome::Confirmed),
        ("041a031234", Verdict::Refused(0x3412), Outcome::Rejected),
    ] {
        let mut s = pending(100);
        let mut text = format!("1 101 ipc0 8001/2 {response}\n");
        text.push_str(&row(2, &frame(1, 4380, 0, "synthetic")));
        let result = read(&mut s, 12, 2, &text, 101);
        assert_eq!(result.owner, OWNER);
        assert_eq!(result.recheck, Some(1));
        assert!(result.verdict.is_none());
        assert_eq!(result.alerts[0].body, "synthetic");
        let done = finish(&mut s, 13);
        assert_eq!(done.verdict, Some((1, expected)));
        assert_eq!(expected.outcome(), outcome);
        assert_eq!(s.deadline_ns(), None);
        assert!(matches!(
            s.prepare(OWNER, 2, 15, request(&profile(14), 15)),
            Ok(Intent::Unchanged)
        ));
        assert!(matches!(
            s.prepare(OWNER, 3, 15, request(&profile(14), 15)),
            Err(Error::Stale)
        ));
        let changed = profile(16).replace("[259,65535]", "[260,310]");
        assert!(matches!(
            s.prepare(OWNER, 4, 17, request(&changed, 17)),
            Ok(Intent::Apply(_))
        ));
    }
    let mut s = State::default();
    s.prepare(OWNER, 7, 10, request(&profile(9), 10)).unwrap();
    let result = s
        .observe(OWNER, 11, Event::DispatchUnknown { serial: 7 })
        .unwrap();
    assert_eq!(
        result.verdict,
        Some((7, Verdict::Unknown(Reason::Dispatch)))
    );
    assert_eq!(result.verdict.unwrap().1.outcome(), Outcome::Unknown);
    assert_eq!(s.deadline_ns(), None);
    assert!(matches!(
        s.prepare(OWNER, 8, 13, request(&profile(12), 13)),
        Err(Error::WrongState)
    ));
    assert!(matches!(
        s.observe(
            OWNER,
            14,
            Event::Published {
                serial: 7,
                logged_ms: 1
            }
        ),
        Err(Error::Stale)
    ));
}

#[test]
fn stale_binding_and_serial_do_not_take_over_or_clear_an_unknown() {
    let mut s = pending(0);
    let next = Binding {
        generation: 2,
        ..OWNER
    };
    assert!(matches!(
        s.observe(next, 11, Event::Tick),
        Err(Error::Stale)
    ));
    assert!(matches!(
        s.observe(
            Binding {
                slot: Slot::Two,
                ..OWNER
            },
            11,
            Event::Tick
        ),
        Err(Error::Unsupported)
    ));
    assert!(matches!(
        s.observe(OWNER, 11, Event::DispatchUnknown { serial: 2 }),
        Err(Error::Stale)
    ));
    assert!(matches!(
        s.prepare(OWNER, 2, 12, request(&profile(11), 12)),
        Err(Error::InProgress)
    ));
    assert_eq!(
        s.interrupt(OWNER).unwrap().verdict,
        Some((1, Verdict::Unknown(Reason::Interrupted)))
    );
    assert!(matches!(
        s.observe(OWNER, 14, Event::Tick),
        Err(Error::Stale)
    ));
    assert!(matches!(
        s.prepare(next, 2, 15, request(&profile(14), 15)),
        Err(Error::WrongState)
    ));
    assert_eq!(s.unknown(), Some((1, Reason::Interrupted)));
}

#[test]
fn invalid_offer_burns_grant_and_a_second_observation_is_mandatory() {
    let mut s = State::default();
    let data = profile(4);
    let mut req = request(&data, 6);
    req.mode = "disabled";
    assert!(matches!(
        s.prepare(OWNER, 1, 6, req),
        Err(Error::Unsupported)
    ));
    let mut req = request(&data, 6);
    req.first.context = None;
    assert!(matches!(s.prepare(OWNER, 1, 6, req), Err(Error::Rejected)));
    assert!(matches!(
        s.prepare(OWNER, 1, 7, request(&data, 7)),
        Err(Error::Stale)
    ));
    s.observe(OWNER, 8, Event::ContextLost).unwrap();
    assert!(matches!(
        s.prepare(OWNER, 1, 10, request(&profile(8), 10)),
        Err(Error::Stale)
    ));
    let data = profile(10);
    let other = profile(11);
    let mut req = request(&data, 12);
    req.boundary = Boundary::Missing;
    assert!(matches!(
        s.prepare(OWNER, 1, 12, req),
        Err(Error::WrongState)
    ));
    let mut req = request(&data, 12);
    req.second = check(&other, 12);
    assert!(matches!(s.prepare(OWNER, 1, 12, req), Err(Error::Stale)));
    let mut req = request(&data, 12);
    req.second.document = None;
    assert!(matches!(s.prepare(OWNER, 1, 12, req), Err(Error::Rejected)));
    assert!(matches!(
        s.prepare(OWNER, 1, 13, request(&other, 13)),
        Err(Error::Stale)
    ));
    let data = profile(13).replace("20000000000", "16");
    assert!(matches!(
        s.prepare(OWNER, 1, 16, request(&data, 15)),
        Err(Error::Stale)
    ));
    assert_eq!(s.deadline_ns(), None);
}

#[test]
fn dedicated_snapshot_is_atomic_even_at_counter_limits() {
    assert_eq!(cb_head("v1 18446744073709551615 0\n"), Some(u64::MAX));
    for head in [
        "v2 0 0\n",
        "v1 +1 0\n",
        "v1 1 0",
        "v1 1 0 0\n",
        "v1 0 18446744073709551616\n",
    ] {
        assert_eq!(cb_head(head), None);
    }
    let mut s = State::default();
    assert!(!read(&mut s, 10, 0, "", 0).read_fault);
    let good = row(1, &frame(1, 1, 0, "A"));
    for rows in [
        format!("{good}2 0 ipc0 041a/3 00"),
        format!("{good}2 0 ipc1 041a/3 00\n"),
        format!("{good}2 0 ipc0 041a/3 EE\n"),
        format!("{good}3 0 ipc0 041a/3 00\n"),
        format!("{good}2 4294967296 ipc0 041a/3 00\n"),
        format!("{good}2 0 ipc0 040d/3 00\n"),
        format!("{good}2 0 ipc0 8001/2\n"),
        good.clone(),
        good.repeat(33),
    ] {
        let out = read(&mut s, 11, 2, &rows, 1);
        assert!(out.read_fault);
        assert!(out.alerts.is_empty());
        assert_eq!(s.cursor(), Some(0));
    }
    let out = read(&mut s, 12, 2, &format!("{good}2 0 ipc0 041a/3 01\n"), 1);
    assert_eq!(out.alerts.len(), 1);
    let max_rows: String = (u64::MAX - 31..=u64::MAX)
        .map(|seq| format!("{seq} 1 ipc0 041a/3 00\n"))
        .collect();
    let out = read(&mut s, 13, u64::MAX, &max_rows, 0);
    assert!(!out.read_fault);
    assert_eq!(out.missing, u64::MAX - 34);
    assert_eq!(s.cursor(), Some(u64::MAX));
    read(&mut s, 14, 0, "", 0);
    assert_eq!(s.cursor(), Some(0));
    assert!(read(&mut s, 15, 1, &good, 0).alerts.is_empty());
}

#[test]
fn ambiguous_suffix_head_race_and_gap_still_deliver_pages_once() {
    let page = row(3, &frame(22, 3, 0, "A"));
    for (high, second, expected) in [
        (3, "2 103 ipc0 8001/2 041a030080\n", Reason::Ambiguous),
        (2, "2 103 ipc0 041a/3 00\n", Reason::HeadChanged),
    ] {
        let mut s = pending(100);
        let text = format!("{OK_ROW}{second}{page}");
        let update = read(&mut s, 11, high, &text, 103);
        assert_eq!(update.verdict, Some((1, Verdict::Unknown(expected))));
        assert_eq!(update.recheck, None);
        assert_eq!(update.alerts[0].body, "A");
        assert!(read(&mut s, 12, 3, &text, 103).alerts.is_empty());
    }
    let mut s = pending(100);
    let mut text: String = (2..=32)
        .map(|seq| format!("{seq} 1 ipc0 041a/3 00\n"))
        .collect();
    text.push_str(&row(33, &frame(1, 2, 0, "B")));
    let out = read(&mut s, 11, 33, &text, 103);
    assert_eq!(out.missing, 1);
    assert_eq!(out.verdict, Some((1, Verdict::Unknown(Reason::Gap))));
    assert_eq!(out.alerts.len(), 1);
}

#[test]
fn independent_clocks_wrap_deadline_and_context_recheck() {
    let mut s = pending(u32::MAX as u64);
    assert_eq!(
        read(&mut s, END, 1, "1 0 ipc0 8001/2 041a030080\n", 1u64 << 32).recheck,
        Some(1)
    );
    assert_eq!(finish(&mut s, END).verdict, Some((1, Verdict::Accepted)));
    for (logged, seen, rows, why) in [
        (102, 105, OK_ROW, Reason::Timing),
        (100, 101, OK_ROW, Reason::Timing),
        (100, 99, OK_ROW, Reason::Timing),
        (1, 5002, "1 5002 ipc0 8001/2 041a030080\n", Reason::Timing),
        (1, 102, "1 102 ipc0 8001/2 041a040080\n", Reason::Ambiguous),
    ] {
        let mut s = pending(logged);
        assert_eq!(
            read(&mut s, 12, 1, rows, seen).verdict,
            Some((1, Verdict::Unknown(why)))
        );
    }
    let mut s = pending(100);
    assert_eq!(read(&mut s, END, 1, OK_ROW, 102).recheck, Some(1));
    assert_eq!(
        finish(&mut s, END + 1).verdict,
        Some((1, Verdict::Unknown(Reason::Deadline)))
    );
    let mut s = pending(100);
    read(&mut s, 11, 1, OK_ROW, 102);
    let out = s
        .observe(
            OWNER,
            12,
            Event::Finalize {
                serial: 1,
                context: None,
            },
        )
        .unwrap();
    assert_eq!(out.verdict, Some((1, Verdict::Unknown(Reason::Context))));
    for now in [START - 1, END + 1] {
        let mut s = pending(100);
        let out = s.observe(OWNER, now, Event::ReadFault).unwrap();
        assert!(out.read_fault);
        assert_eq!(out.verdict, Some((1, Verdict::Unknown(Reason::Deadline))));
        assert!(s
            .observe(OWNER, now, Event::Tick)
            .unwrap()
            .verdict
            .is_none());
    }
}

#[test]
fn legacy_sec_cursor_and_dedicated_ring_never_mix() {
    let mut s = State::default();
    let history = row(1, &frame(1, 1, 0, "old"));
    assert!(s
        .observe(OWNER, 1, Event::Legacy(&history))
        .unwrap()
        .alerts
        .is_empty());
    let live = format!(
        "2 0 ipc1 040d/3\n3 0 ipc0 0c08/3 000008\n{}5 1 ipc0 041a/3 00",
        row(4, &frame(2, 1, 0, "B"))
    );
    let out = s.observe(OWNER, 2, Event::Legacy(&live)).unwrap();
    assert_eq!(out.alerts.len(), 1);
    assert_eq!(out.missing, 1);
    assert_eq!(s.cursor(), Some(4));
    let doc = profile(8);
    let mut req = request(&doc, 10);
    req.boundary = Boundary::Legacy(&live);
    assert!(matches!(
        s.prepare(OWNER, 1, 10, req),
        Err(Error::WrongState)
    ));
    let mut req = request(&doc, 10);
    req.boundary = Boundary::Legacy("4 1 ipc0 041a/3 00\n");
    s.prepare(OWNER, 1, 10, req).unwrap();
    s.observe(
        OWNER,
        11,
        Event::Published {
            serial: 1,
            logged_ms: 1,
        },
    )
    .unwrap();
    let out = s
        .observe(OWNER, 12, Event::Legacy("5 102 ipc0 8001/2 041a030080\n"))
        .unwrap();
    assert!(out.verdict.is_none() && out.recheck.is_none());
    assert_eq!(
        read(&mut s, 13, 0, "", 0).verdict,
        Some((1, Verdict::Unknown(Reason::SourceChanged)))
    );
    assert!(s.dedicated());
    assert!(
        s.observe(OWNER, 14, Event::Legacy(&live))
            .unwrap()
            .read_fault
    );
    assert_eq!(s.cursor(), Some(0));
    let duplicate = row(1, &frame(2, 1, 0, "B"));
    assert!(read(&mut s, 15, 1, &duplicate, 0).alerts.is_empty());
}

#[test]
fn deduplication_history_is_generation_and_boot_time_scoped() {
    let mut s = State::default();
    read(&mut s, 0, 0, "", 0);
    let data = row(1, &frame(2, 1, 0, "A"));
    let out = read(&mut s, 10, 1, &data, 0);
    assert_eq!(out.alerts.len(), 1);
    let history: Vec<_> = s.receipts().collect();
    assert_eq!(history.len(), 1);
    let mut restored = State::default();
    assert_eq!(restored.restore(OWNER, 9, &history), Err(Error::Stale));
    assert_eq!(
        restored.restore(
            Binding {
                generation: 2,
                ..OWNER
            },
            12,
            &history
        ),
        Err(Error::Stale)
    );
    assert_eq!(
        restored.restore(OWNER, 12, &[history[0]; 2]),
        Err(Error::Stale)
    );
    assert_eq!(
        restored.restore(OWNER, 12, &[history[0]; 257]),
        Err(Error::TooMany)
    );
    restored.restore(OWNER, 12, &history).unwrap();
    assert_eq!(
        restored.restore(OWNER, 12, &history),
        Err(Error::WrongState)
    );
    read(&mut restored, 13, 0, "", 0);
    assert!(read(&mut restored, 14, 1, &data, 0).alerts.is_empty());
    restored.interrupt(OWNER).unwrap();
    assert_eq!(restored.receipts().count(), 0);
    let mut expired = State::default();
    expired
        .restore(OWNER, 86_400_000_000_010, &history)
        .unwrap();
    assert_eq!(expired.receipts().count(), 0);
}

#[test]
fn legacy_dispatch_boundary_compares_the_last_complete_tokens() {
    let doc = profile(9);
    for (tail, accepted) in [
        ("1 1 ipc0 041a/3 00\n", true),
        ("1   1   ipc0 041a/3 00\n", true),
        ("1 1 ipc0 041a/3 01\n", false),
        ("1 1 ipc0 041a/3 00", false),
        ("bad\n", false),
    ] {
        let text = format!("1 1 ipc0 041a/3 00\n{tail}");
        let mut req = request(&doc, 10);
        req.boundary = Boundary::Legacy(&text);
        let mut s = State::default();
        assert_eq!(s.prepare(OWNER, 1, 10, req).is_ok(), accepted);
        assert_eq!(s.cursor(), accepted.then_some(1));
    }
}
