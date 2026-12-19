use super::*;

fn added(id: Id, owner: Binding) -> Change {
    Change::Added {
        id,
        owner,
        direction: Direction::Incoming,
        state: State::Sms(SmsState::Received),
    }
}

#[test]
fn same_text_on_both_lines_needs_two_receipts_and_each_grant_is_single_use() {
    let mut h = Harness::new(false);
    let batch = format!("1 0 {SMS}\n2 1 {SMS}\n");
    let accepted = h.receive(&batch, None);
    assert_eq!(accepted.added.len(), 2);
    let changes: Vec<_> = h.b.drain().collect();
    assert_eq!(changes.len(), 2);
    h.accept(&accepted);
    h.accept(&accepted);
    let mut slots = Vec::new();
    for change in changes {
        let n = h.apply(change, None).unwrap();
        assert_eq!((n.kind, n.event), (Kind::Sms, Event::Added));
        assert_eq!(h.b.object(n.id).unwrap().owner, n.owner);
        slots.push(n.owner.slot);
        assert!(h.apply(change, None).is_none());
    }
    slots.sort();
    assert_eq!(slots, [Slot::One, Slot::Two]);
    let again = h.receive(&batch, None);
    assert!(again.added.is_empty());
    assert_eq!(h.b.drain().count(), 0);
    assert!(h.dir.calls().is_empty());
}

#[test]
fn no_grant_from_an_object_alone_or_an_unrelated_change() {
    let mut h = Harness::new(false);
    let foreign =
        h.b.incoming(ONE, 1, String::new(), Some("outside".into()))
            .unwrap();
    let spoof = InboxUpdate {
        added: vec![foreign],
        ..Default::default()
    };
    assert_eq!(h.port.observe(&h.b, &h.inbox, &spoof), Err(Error::Stale));
    assert!(h.apply(added(foreign, ONE), None).is_none());
    let fake = Change::Added {
        id: foreign,
        owner: ONE,
        direction: Direction::Outgoing,
        state: State::Sms(SmsState::Draft),
    };
    assert!(h.apply(fake, None).is_none());
}

#[test]
fn lost_client_denied_authority_and_clock_regression_cannot_be_retried() {
    for mode in 0..4 {
        let mut h = Harness::new(false);
        let accepted = h.receive(&format!("1 0 {SMS}\n"), None);
        if mode == 0 {
            h.port.set_desktop(false);
        }
        h.accept(&accepted);
        if mode == 1 {
            h.port.set_desktop(false);
        }
        let change = added(accepted.added[0], ONE);
        if mode == 3 {
            h.port.poll(NOW).unwrap();
            assert!(matches!(
                h.port
                    .change(&h.b, &h.inbox, None, change, NOW - 1, |_| panic!()),
                Err(Error::Stale)
            ));
        } else {
            assert!(h
                .port
                .change(&h.b, &h.inbox, None, change, NOW, |_| {
                    assert_eq!(mode, 2);
                    false
                })
                .unwrap()
                .is_none());
        }
        h.port.set_desktop(true);
        h.accept(&accepted);
        assert!(h.apply(change, None).is_none());
        let _deleted = h.delete(accepted.added[0]);
        let changes: Vec<_> = h.b.drain().collect();
        for change in changes {
            assert!(h.apply(change, None).is_none());
        }
    }
}

#[test]
fn replacement_and_interrupt_retire_only_the_original_binding() {
    for explicit in [false, true] {
        let mut h = Harness::new(false);
        let accepted = h.receive(&format!("1 0 {SMS}\n2 1 {SMS}\n"), None);
        h.accept(&accepted);
        let changes: Vec<_> = h.b.drain().collect();
        if explicit {
            h.port.interrupt(ONE).unwrap();
            h.inbox.interrupt(ONE).unwrap();
        }
        h.b.update_line(Line {
            owner: NEXT,
            state: LineState::Home,
        })
        .unwrap();
        let notices: Vec<_> = changes
            .into_iter()
            .filter_map(|c| h.apply(c, None))
            .collect();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].owner, TWO);
        let old = h.inbox.poll(&mut h.b, clock(), &mut || panic!()).unwrap();
        h.accept(&old);
        let changes: Vec<_> = h.b.drain().collect();
        for c in changes {
            assert!(h.apply(c, None).is_none());
        }
    }
}

#[test]
fn binary_publish_requires_live_collector_and_withdrawal_keeps_its_spool() {
    let mut h = Harness::new(false);
    let mut m = activate();
    let update = h.receive(&format!("1 0 {WAP}\n2 1 {WAP}\n"), Some(&mut m));
    h.accept(&update);
    assert_eq!(update.added.len(), 1);
    let text = update.added[0];
    assert_eq!(h.b.object(text).unwrap().owner, TWO);
    assert!(h.inbox.data(text).is_none());
    let binary = h.publish(&mut m);
    assert_eq!(h.inbox.data(binary), Some(DATA));
    assert!(m
        .finish(ONE, NOW, registration(), &h.inbox.held(ONE))
        .unwrap()
        .is_empty());
    let changes: Vec<_> = h.b.drain().collect();
    assert_eq!(changes.len(), 2);
    for c in changes {
        let n = h.apply(c, Some(&m)).unwrap();
        assert_eq!(n.kind, if n.id == binary { Kind::Mms } else { Kind::Sms });
        assert!(h.apply(c, Some(&m)).is_none());
    }
    let removed = h.withdraw(&mut m);
    assert_eq!(removed.removed, [binary]);
    assert!(h.inbox.owns(text));
    assert_eq!(h.inbox.held(ONE).len(), 1);
    assert_eq!(
        fs::read_dir(h.dir.path.join("spool/inbox"))
            .unwrap()
            .count(),
        2
    );
    h.accept(&removed);
    let c = h.b.drain().next().unwrap();
    let n = h.apply(c, Some(&m)).unwrap();
    assert_eq!(
        (n.owner, n.id, n.kind, n.event),
        (ONE, binary, Kind::Mms, Event::Deleted)
    );
    assert!(h.apply(c, Some(&m)).is_none());
}

#[test]
fn binary_cannot_be_announced_by_inbox_alone_or_after_its_lease() {
    for check_expiry in [false, true] {
        let mut h = Harness::new(false);
        let mut m = activate();
        let update = h.receive(&format!("1 0 {WAP}\n"), Some(&mut m));
        h.accept(&update);
        let id = h.publish(&mut m);
        let mut other = Port::new(None);
        other.set_desktop(true);
        let fake = InboxUpdate {
            added: vec![id],
            ..Default::default()
        };
        assert_eq!(other.observe(&h.b, &h.inbox, &fake), Err(Error::Protocol));
        let c = h.b.drain().next().unwrap();
        let now = if check_expiry { END } else { NOW };
        let mms = check_expiry.then_some(&m);
        assert!(h
            .port
            .change(&h.b, &h.inbox, mms, c, now, |_| panic!())
            .unwrap()
            .is_none());
        assert!(h
            .port
            .change(&h.b, &h.inbox, Some(&m), c, now, |_| panic!())
            .unwrap()
            .is_none());
        let _removed = h.withdraw(&mut m);
        let c = h.b.drain().next().unwrap();
        assert!(h
            .port
            .change(&h.b, &h.inbox, Some(&m), c, now, |_| panic!())
            .unwrap()
            .is_none());
    }
}

#[test]
fn unknown_writer_ack_preserves_only_the_metadata_barrier_and_never_announces() {
    let mut h = Harness::new(false);
    let batch = format!("1 0 {WAP}\n");
    h.inbox.queue(&mut h.b, clock(), batch.as_bytes()).unwrap();
    let mut attempts = 0;
    wait_until(|| {
        match h.inbox.poll_writer(&mut h.b, |owner, seq| {
            attempts += 1;
            assert_eq!((owner, seq), (ONE, 1));
            Err(Error::Timeout)
        }) {
            Ok(false) => false,
            Err(Error::Aborted) => true,
            _ => panic!("unconfirmed input accepted"),
        }
    });
    assert_eq!(attempts, 1);
    assert_eq!(
        h.inbox.poll_writer(&mut h.b, |_, _| panic!()),
        Err(Error::Aborted)
    );
    assert!(matches!(
        h.inbox.poll(&mut h.b, clock(), &mut || panic!()),
        Err(Error::Aborted)
    ));
    assert_eq!(h.b.drain().count(), 0);
    let bytes = fs::read(h.dir.path.join("journal/pending.inbox")).unwrap();
    assert_eq!(bytes.len(), 32);
    assert_eq!(&bytes[..6], b"MMWR01");
    assert!(!bytes.windows(DATA.len()).any(|s| s == DATA));
    assert_eq!(fs::read_dir(h.dir.path.join("journal")).unwrap().count(), 1);
    assert!(h.dir.calls().is_empty());
}

#[test]
fn deletion_before_dispatch_does_not_invent_an_add_or_withdrawal() {
    let mut h = Harness::new(false);
    let accepted = h.receive(&format!("1 0 {SMS}\n"), None);
    h.accept(&accepted);
    let id = accepted.added[0];
    assert_eq!(h.delete(id).removed, [id]);
    let changes: Vec<_> = h.b.drain().collect();
    assert_eq!(changes.len(), 2);
    for change in changes {
        assert!(h
            .port
            .change(&h.b, &h.inbox, None, change, NOW, |_| panic!())
            .unwrap()
            .is_none());
    }
    assert!(h.dir.calls().is_empty());
}
