use super::*;

#[test]
fn legacy_validated_snapshot_and_ordered_batch() {
    let dir = Temp::new();
    let mut service = dir.bound(FIRST, NOW);
    let initial = row(1, 18, 1, 0, "history");
    assert!(legacy(&mut service, FIRST, NOW, &initial).alerts.is_empty());
    let mut text = initial;
    text.push_str(&row(2, 7, 4380, 0x22, "ник"));
    text.push_str(&row(3, 8, 2, 0, "other").replace("ipc0", "ipc1"));
    text.push_str("4 1 ipc0 0c08/3 000001cc\n");
    text.push_str(&row(5, 7, 4380, 0x12, "Синтетич"));
    text.push_str(&row(6, 9, 42, 0, "A\0B"));
    text.push_str(&row(6, 9, 42, 0, "A\0B"));
    let update = legacy(&mut service, FIRST, NOW + 1, &text);
    assert_eq!(update.owner, FIRST);
    assert_eq!(update.alerts.len(), 2);
    assert_eq!(update.missing, 0);
    assert!(!update.read_fault);
    let a = &update.alerts[0];
    assert_eq!(
        (a.owner, a.serial, a.message_serial, a.channel),
        (FIRST, 1, 7, 4380)
    );
    assert_eq!(a.title, "Екстрене сповіщення (тест)");
    assert_eq!(a.body, "Синтетичник");
    let b = &update.alerts[1];
    assert_eq!(b.title, "Екстрене сповіщення");
    assert_eq!(b.body, "A�B");
    assert!(service.reserved(FIRST, a.serial));
    assert!(service.reserved(FIRST, b.serial));
    assert!(!service.reserved(NEXT, b.serial));
    assert_eq!(
        service.complete(NEXT, b.serial, Outcome::Confirmed),
        Err(Error::Stale)
    );
    service
        .complete(FIRST, b.serial, Outcome::Rejected)
        .unwrap();
    service
        .complete(FIRST, a.serial, Outcome::Confirmed)
        .unwrap();
    assert_eq!(
        service.complete(FIRST, a.serial, Outcome::Unknown),
        Err(Error::Stale)
    );
    assert!(!service.reserved(FIRST, a.serial));
    assert!(legacy(&mut service, FIRST, NOW + 2, &text)
        .alerts
        .is_empty());
}

#[test]
fn late_unknown_rejected_and_crash_never_redeliver_on_restart() {
    for completed in [
        None,
        Some(Outcome::Unknown),
        Some(Outcome::Rejected),
        Some(Outcome::Confirmed),
    ] {
        let dir = Temp::new();
        let mut service = dir.bound(FIRST, NOW);
        let a = alert(&mut service);
        assert!(service.reserved(FIRST, a.serial));
        let before = dir.journal();
        if let Some(result) = completed {
            service.complete(FIRST, a.serial, result).unwrap();
            assert!(before != dir.journal());
        }
        drop(service);
        let mut restored = dir.bound(NEXT, NOW + 1);
        assert!(!restored.reserved(FIRST, a.serial));
        assert_eq!(
            restored.complete(NEXT, a.serial, Outcome::Confirmed),
            Err(Error::Stale)
        );
        legacy(&mut restored, NEXT, NOW + 1, "");
        let text = row(1, 0xdead, 4380, 0, "duplicate");
        assert!(legacy(&mut restored, NEXT, NOW + 2, &text)
            .alerts
            .is_empty());
        let next = legacy(
            &mut restored,
            NEXT,
            NOW + 3,
            &row(2, 0xbeef, 4380, 0, "unrelated"),
        );
        assert_eq!(next.alerts.len(), 1);
        assert!(next.alerts[0].serial > a.serial);
        let later = legacy(
            &mut restored,
            NEXT,
            NOW + DAY,
            &row(3, 0xdead, 4380, 0, "new day"),
        );
        assert_eq!(later.alerts.len(), 1);
        assert!(later.alerts[0].serial > next.alerts[0].serial);
    }
}

#[test]
fn binding_run_counter_and_time_are_independent() {
    let dir = Temp::new();
    let mut s = dir.open();
    assert_eq!(s.bind(SECOND, RUN, CARD, NOW), Err(Error::Unsupported));
    assert_eq!(
        s.bind(
            Binding {
                generation: 0,
                ..FIRST
            },
            RUN,
            CARD,
            NOW
        ),
        Err(Error::Stale)
    );
    for (run, card) in [(0, CARD), (NOW + 1, CARD), (RUN, 0), (RUN, u64::MAX)] {
        assert_eq!(s.bind(FIRST, run, card, NOW), Err(Error::InvalidArgs));
    }
    s.bind(FIRST, RUN, CARD, NOW).unwrap();
    assert_eq!(s.bind(FIRST, RUN, CARD, NOW), Err(Error::InProgress));
    assert!(matches!(
        s.process(SECOND, NOW, Event::Tick),
        Err(Error::Unsupported)
    ));
    assert!(matches!(
        s.process(NEXT, NOW, Event::Tick),
        Err(Error::Stale)
    ));
    assert!(matches!(
        s.process(FIRST, NOW - 1, Event::Tick),
        Err(Error::Stale)
    ));
    let a = alert(&mut s);
    s.interrupt(FIRST).unwrap();
    assert!(!s.reserved(FIRST, a.serial));
    assert_eq!(s.bind(FIRST, RUN, CARD, NOW + 1), Err(Error::Stale));
    assert_eq!(s.bind(NEXT, RUN, CARD - 1, NOW + 1), Err(Error::Stale));
    s.bind(NEXT, RUN, CARD + 1, NOW + 1).unwrap();
    legacy(&mut s, NEXT, NOW + 1, "");
    let next = legacy(
        &mut s,
        NEXT,
        NOW + 1,
        &row(1, 0xdead, 4380, 0, "same key new card"),
    );
    assert_eq!(next.alerts.len(), 1);
    drop(s);
    let mut s = dir.open();
    assert_eq!(s.bind(FIRST, RUN, CARD + 1, NOW), Err(Error::Stale));
    s.bind(FIRST, 1, 1, 2).unwrap();
    legacy(&mut s, FIRST, 2, "");
    assert_eq!(
        legacy(&mut s, FIRST, 2, &row(1, 0xdead, 4380, 0, "new run"))
            .alerts
            .len(),
        1
    );
}

#[test]
fn invalid_sec_and_dedicated_snapshots_are_atomic() {
    let dir = Temp::new();
    let mut s = dir.bound(FIRST, NOW);
    legacy(&mut s, FIRST, NOW, "");
    let line = row(1, 3, 7, 0, "OK");
    for bad in [
        format!("{line}broken\n"),
        format!("bad\n{line}"),
        line.trim_end().into(),
        format!("{line}{line}{line}"),
        "2 1 ipc0 0c08/3 000002bb\n".into(),
        "x".repeat(32769),
        "4294967295 0 ipc0 041a/3 00\n".into(),
    ] {
        let out = legacy(&mut s, FIRST, NOW, &bad);
        assert!(out.read_fault && out.alerts.is_empty());
        assert_eq!(s.cursor(), Some(0));
    }
    assert_eq!(legacy(&mut s, FIRST, NOW, &line).alerts.len(), 1);
    assert!(dedicated(&mut s, FIRST, NOW, 0, None).alerts.is_empty());
    for bad in [
        line.trim().into(),
        line.replace("ipc0", "ipc1"),
        "x".repeat(MAX_ROWS_BYTES + 1),
    ] {
        let out = dedicated(&mut s, FIRST, NOW, 1, Some(&bad));
        assert!(out.read_fault && out.alerts.is_empty());
        assert_eq!(s.cursor(), Some(0));
    }
    let out = dedicated(&mut s, FIRST, NOW, 1, Some(&line));
    assert!(!out.read_fault && out.alerts.is_empty());
    drop(s);
    let mut s = dir.bound(NEXT, NOW + 1);
    assert!(s.dedicated());
    assert!(legacy(&mut s, NEXT, NOW + 1, &line).read_fault);
    assert!(dedicated(&mut s, NEXT, NOW + 1, 1, Some(&line))
        .alerts
        .is_empty());
    let rows = format!("{line}{}", row(2, 4, 8, 0, "new"));
    assert_eq!(
        dedicated(&mut s, NEXT, NOW + 1, 2, Some(&rows))
            .alerts
            .len(),
        1
    );
}

#[test]
fn gap_and_interruption_clear_unfinished_pages() {
    let dir = Temp::new();
    let mut s = dir.bound(FIRST, NOW);
    dedicated(&mut s, FIRST, NOW, 0, None);
    dedicated(&mut s, FIRST, NOW, 1, Some(&row(1, 4, 7, 0x12, "lost")));
    let mut text: String = (3..34).map(|i| format!("{i} 2 ipc0 041a/3 00\n")).collect();
    text.push_str(&row(34, 4, 7, 0x22, "end"));
    let out = dedicated(&mut s, FIRST, NOW, 34, Some(&text));
    assert_eq!(out.missing, 1);
    assert!(out.alerts.is_empty());
    s.interrupt(FIRST).unwrap();
    s.bind(NEXT, RUN, CARD, NOW + 1).unwrap();
    dedicated(&mut s, NEXT, NOW + 1, 0, None);
    let out = dedicated(&mut s, NEXT, NOW + 1, 1, Some(&row(1, 4, 7, 0x12, "new")));
    assert!(out.alerts.is_empty());
}
