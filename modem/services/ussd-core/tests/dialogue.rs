//! External MM-side probes. No transport, service, D-Bus or private inputs.
use a22x_ussd_core::*;

const A: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};
const B: Binding = Binding {
    slot: Slot::Two,
    generation: 2,
};
const MENU: &[u8] = &[2, 0x44, 4, b'M', b'e', b'n', b'u', 0xff];
const FINAL: &[u8] = &[1, 0x48, 4, 0, b'O', 0, b'K'];
const MS: u64 = 1_000_000;

fn pair() -> State {
    let mut s = State::default();
    s.bind(A).unwrap();
    s.bind(B).unwrap();
    s
}
fn prepare(
    s: &mut State,
    owner: Binding,
    serial: u64,
    now: u64,
    request: Request<'_>,
) -> codec::Frame {
    s.boundary(owner, s.cursor().unwrap_or(0), (now / MS) as u32)
        .unwrap();
    let intent = s.prepare(owner, serial, now, request).unwrap();
    assert_eq!(
        (intent.owner, intent.serial, intent.deadline_ns),
        (owner, serial, now + WAIT_NS)
    );
    s.check_dispatch(owner, serial, now).unwrap();
    assert_eq!(s.check_dispatch(owner, serial, now), Err(Error::InProgress));
    let Action::Cs(frame) = intent.action else {
        panic!("expected CS")
    };
    frame
}
fn receipt(s: &mut State, binding: Binding, serial: u64, now: u64, outcome: Outcome) -> Update {
    s.observe(binding, now, Event::Dispatch { serial, outcome })
        .unwrap()
}
fn row(sequence: u32, kind: Sec<'_>) -> Event<'_> {
    Event::Sec {
        sequence,
        stamp_ms: sequence,
        kind,
    }
}
fn start(s: &mut State, owner: Binding) {
    let frame = prepare(s, owner, 1, 0, Request::Initiate("*00#"));
    assert_eq!(&frame[..3], &[1, 0x0f, 4]);
    assert!(!s.bound(owner));
    let u = receipt(s, owner, 1, 0, Outcome::Confirmed);
    assert!(u.completed.is_none() && u.changed.state);
    assert_eq!(s.properties(owner.slot).state.mm(), 2);
    assert_eq!(s.deadline_ns(), Some(WAIT_NS));
    assert!(s.bound(owner));
}
#[test]
fn two_lines_single_interactive_session() {
    for (owner, other) in [(A, B), (B, A)] {
        let mut s = pair();
        start(&mut s, owner);
        assert!(matches!(
            s.prepare(other, 2, 1, Request::Initiate("*00#")),
            Err(Error::WrongState)
        ));
        assert!(matches!(
            s.prepare(other, 2, 1, Request::Respond("1")),
            Err(Error::WrongState)
        ));
        assert!(matches!(
            s.prepare(other, 2, 1, Request::Cancel).unwrap().action,
            Action::Noop
        ));
        assert!(matches!(
            s.prepare(owner, 3, 1, Request::Respond("1")),
            Err(Error::InProgress)
        ));
        assert!(matches!(
            s.observe(
                owner,
                1,
                Event::Dispatch {
                    serial: 1,
                    outcome: Outcome::Confirmed
                }
            ),
            Err(Error::Stale)
        ));
        let wrong = s.observe(other, MS, row(1, Sec::Indication(MENU))).unwrap();
        assert_eq!(wrong.changed, Changed::default());
        assert!(!s.bound(other));
        let menu = s
            .observe(owner, 2 * MS, row(2, Sec::Indication(MENU)))
            .unwrap();
        let reply = menu.completed.unwrap();
        assert_eq!((reply.owner, reply.serial), (owner, 1));
        assert_eq!(reply.result.as_deref(), Ok("Menu"));
        assert!(menu.changed.network_request && menu.changed.state);
        assert!(!menu.changed.network_notification);
        assert_eq!(s.properties(owner.slot).network_request, "Menu");
        assert_eq!(s.properties(owner.slot).state.mm(), 3);
        assert_eq!(s.deadline_ns(), None);
        assert!(s.bound(owner));
        assert!(matches!(
            s.prepare(owner, 3, 2 * MS, Request::Initiate("*00#")),
            Err(Error::WrongState)
        ));
        let frame = prepare(&mut s, owner, 3, 3 * MS, Request::Respond("1"));
        assert_eq!(&frame[..4], &[2, 0x0f, 1, b'1']);
        let u = receipt(&mut s, owner, 3, 3 * MS, Outcome::Confirmed);
        assert!(u.changed.state && u.completed.is_none());
        let done = s
            .observe(owner, 4 * MS, row(3, Sec::Indication(FINAL)))
            .unwrap();
        let reply = done.completed.unwrap();
        assert_eq!((reply.owner, reply.serial), (owner, 3));
        assert_eq!(reply.result.as_deref(), Ok("OK"));
        assert!(done.changed.network_notification);
        assert_eq!(s.properties(owner.slot).network_notification, "OK");
        assert_eq!(s.properties(owner.slot).state.mm(), 1);
        assert!(!s.bound(owner));
        assert!(matches!(
            s.prepare(owner, 4, 4 * MS, Request::Cancel).unwrap().action,
            Action::Noop
        ));
    }
}

#[test]
fn unknown_dispatch_is_fenced_across_generation_until_exact_reconciliation() {
    let mut s = pair();
    let _frame = prepare(&mut s, A, 1, 0, Request::Initiate("*00#"));
    let u = receipt(&mut s, A, 1, 0, Outcome::Unknown);
    assert_eq!(u.completed.unwrap().result, Err(Failure::Unknown));
    let ticket = s.uncertain().unwrap();
    assert_eq!((ticket.owner, ticket.serial), (A, 1));
    assert!(matches!(
        s.prepare(B, 2, 0, Request::Initiate("*00#")),
        Err(Error::InProgress)
    ));
    assert!(s.interrupt(A).unwrap().completed.is_none());
    let new = Binding { generation: 3, ..A };
    s.bind(new).unwrap();
    assert_eq!(
        s.reconcile(
            Uncertain {
                owner: new,
                ..ticket
            },
            Outcome::Confirmed
        ),
        Err(Error::Stale)
    );
    assert_eq!(s.reconcile(ticket, Outcome::Unknown), Err(Error::Timeout));
    assert!(s.uncertain().is_some());
    s.reconcile(ticket, Outcome::Confirmed).unwrap();
    assert!(s.uncertain().is_none());
    assert_eq!(s.reconcile(ticket, Outcome::Confirmed), Err(Error::Stale));
    assert!(matches!(
        s.prepare(new, 1, 0, Request::Initiate("*00#")),
        Err(Error::Stale)
    ));
    assert!(matches!(
        s.prepare(new, 2, 0, Request::Initiate("*00#")),
        Err(Error::WrongState)
    ));
    let _frame = prepare(&mut s, new, 2, WAIT_NS, Request::Initiate("*00#"));
    let u = receipt(&mut s, new, 2, WAIT_NS, Outcome::Rejected);
    assert_eq!(u.completed.unwrap().result, Err(Failure::Rejected));
    assert!(!s.bound(new));
}

#[test]
fn cancel_is_a_separate_reply_and_never_acts_on_the_other_modem() {
    let mut s = pair();
    start(&mut s, A);
    let intent = s.prepare(A, 2, 1, Request::Cancel).unwrap();
    let Action::Cs(frame) = intent.action else {
        panic!()
    };
    assert_eq!(frame[0], 3);
    assert!(frame[1..].iter().all(|&b| b == 0));
    s.check_dispatch(A, 2, 1).unwrap();
    let u = receipt(&mut s, A, 2, 1, Outcome::Rejected);
    assert_eq!(u.cancel_reply.unwrap().result, Err(Failure::Rejected));
    assert!(u.completed.is_none() && s.bound(A));
    let _intent = s.prepare(A, 3, 1, Request::Cancel).unwrap();
    s.check_dispatch(A, 3, 1).unwrap();
    let u = receipt(&mut s, A, 3, 1, Outcome::Confirmed);
    let pending = u.completed.unwrap();
    let cancelled = u.cancel_reply.unwrap();
    assert_eq!(
        (pending.owner, pending.serial, pending.result),
        (A, 1, Err(Failure::Cancelled))
    );
    assert_eq!(
        (cancelled.owner, cancelled.serial, cancelled.result),
        (A, 3, Ok(()))
    );
    assert_eq!(s.owner(), None);
    let late = s.observe(A, MS, row(1, Sec::Indication(MENU))).unwrap();
    assert!(late.completed.is_none() && !s.bound(A));
    assert!(matches!(
        s.prepare(A, 4, MS, Request::Respond("1")),
        Err(Error::WrongState)
    ));
}

#[test]
fn replacement_during_capture_or_after_issue() {
    for issued in [false, true] {
        let mut s = pair();
        s.boundary(A, 0, 0).unwrap();
        let _intent = s.prepare(A, 1, 0, Request::Initiate("*00#")).unwrap();
        if issued {
            s.check_dispatch(A, 1, 0).unwrap();
        }
        let u = s.interrupt_at(A, MS.into()).unwrap();
        assert_eq!(u.completed.unwrap().result, Err(Failure::OwnerChanged));
        assert_eq!(s.uncertain().is_some(), issued);
        assert_eq!(s.check_dispatch(A, 1, MS), Err(Error::Stale));
        assert_eq!(s.bind(A), Err(Error::Stale));
        assert!(u.cleanup.is_none());
    }
}

#[test]
fn stale_and_queued_indications_cannot_cross_card_replacement() {
    let mut s = pair();
    start(&mut s, B);
    let u = s.interrupt_at(B, MS.into()).unwrap();
    assert_eq!(u.completed.unwrap().result, Err(Failure::OwnerChanged));
    let new = Binding { generation: 3, ..B };
    s.bind(new).unwrap();
    assert!(matches!(
        s.observe(B, MS, row(1, Sec::Indication(MENU))),
        Err(Error::Stale)
    ));
    let u = s
        .observe(new, WAIT_NS + 2 * MS, row(1, Sec::Indication(MENU)))
        .unwrap();
    assert_eq!(u.changed, Changed::default());
    assert!(s.properties(new.slot).network_request.is_empty());
    let u = s
        .observe(
            new,
            WAIT_NS + 2 * MS,
            Event::Sec {
                sequence: 2,
                stamp_ms: 30_001,
                kind: Sec::Indication(FINAL),
            },
        )
        .unwrap();
    assert!(u.completed.is_none() && u.changed.network_notification);
    assert_eq!(s.properties(new.slot).network_notification, "OK");
    assert!(s.interrupt(new).unwrap().changed.network_notification);
    assert!(s.properties(new.slot).network_notification.is_empty());
}

#[test]
fn boundary_is_complete_single_use_and_independent_from_deferred_calls() {
    let mut s = pair();
    assert_eq!(
        s.bind(Binding {
            slot: Slot::One,
            generation: 0
        }),
        Err(Error::Stale)
    );
    assert!(matches!(
        s.prepare(A, 1, 0, Request::Initiate("*00#")),
        Err(Error::WrongState)
    ));
    s.boundary(A, 4, 0).unwrap();
    assert_eq!(s.boundary(A, 3, 0), Err(Error::Stale));
    assert!(matches!(
        s.prepare(A, 1, 0, Request::Initiate("*00#")),
        Err(Error::WrongState)
    ));
    assert_eq!(s.boundary(A, u32::MAX, 0), Err(Error::Stale));
    s.boundary(A, 5, 0).unwrap();
    assert!(matches!(
        s.prepare(A, 1, 0, Request::Initiate("ї")),
        Err(Error::InvalidArgs)
    ));
    assert!(matches!(
        s.prepare(A, 1, 0, Request::Initiate("*00#")),
        Err(Error::WrongState)
    ));
    let _frame = prepare(&mut s, A, 1, 0, Request::Initiate("*00#"));
    assert!(matches!(
        s.observe(
            B,
            0,
            Event::Dispatch {
                serial: 1,
                outcome: Outcome::Confirmed
            }
        ),
        Err(Error::Stale)
    ));
    let _u = receipt(&mut s, A, 1, 0, Outcome::Confirmed);
    assert_eq!(s.boundary(A, 6, 0), Err(Error::InProgress));
    assert!(matches!(
        s.observe(A, MS, row(5, Sec::Indication(MENU))),
        Err(Error::Stale)
    ));
    assert!(matches!(
        s.observe(A, MS, row(6, Sec::Indication(&[2, 0x44, 3, 65]))),
        Err(Error::Protocol)
    ));
    assert_eq!(s.cursor(), Some(5));
    let u = s
        .observe(A, MS, row(6, Sec::Indication(&[1, 0x44, 1, 0])))
        .unwrap();
    assert_eq!(u.completed.unwrap().result, Err(Failure::InvalidResponse));
}

#[test]
fn status_and_verdict_mapping() {
    for status in 0..=u8::MAX {
        let mut s = pair();
        start(&mut s, A);
        let ok = s
            .observe(A, MS, row(1, Sec::Verdict(&[12, 8, 1, 0, 128])))
            .unwrap();
        assert!(ok.completed.is_none() && s.bound(A));
        let u = s
            .observe(A, 2 * MS, row(2, Sec::Indication(&[status, 15, 0])))
            .unwrap();
        let result = u.completed.unwrap().result;
        if status < 3 {
            assert_eq!(result, Ok(String::new()));
        } else {
            assert_eq!(result, Err(Failure::Network(status)));
        }
        assert_eq!(s.bound(A), status == 2);
    }
    for code in [0x8101u16, 0x8124, 0xffff, 0] {
        let mut s = pair();
        start(&mut s, B);
        let [lo, hi] = code.to_le_bytes();
        let u = s
            .observe(B, MS, row(1, Sec::Verdict(&[12, 8, 1, lo, hi])))
            .unwrap();
        assert_eq!(u.completed.unwrap().result, Err(Failure::Refused(code)));
    }
}

#[test]
fn deadlines_and_resume() {
    let mut s = pair();
    start(&mut s, A);
    let sample = Clock {
        boot_ns: 120 * WAIT_NS,
        monotonic_ns: MS,
    };
    let u = s.observe_at(A, sample, Event::Tick).unwrap();
    assert!(u.completed.is_none() && s.bound(A));
    assert_eq!(s.deadline_ns(), Some(sample.boot_ns + WAIT_NS - MS));
    let u = s
        .observe_at(
            A,
            Clock {
                boot_ns: sample.boot_ns + WAIT_NS,
                monotonic_ns: WAIT_NS,
            },
            Event::Tick,
        )
        .unwrap();
    assert_eq!(u.completed.unwrap().result, Err(Failure::Timeout));
    assert_eq!(s.deadline_ns(), None);
    assert!(matches!(
        s.observe_at(A, sample, Event::Tick),
        Err(Error::Protocol)
    ));
    let mut s = pair();
    let _frame = prepare(&mut s, A, 1, 0, Request::Initiate("*00#"));
    let u = s.observe(A, WAIT_NS, Event::Tick).unwrap();
    assert_eq!(u.completed.unwrap().result, Err(Failure::Unknown));
    assert!(s.uncertain().is_some());
    let mut s = pair();
    s.boundary(A, 0, 0).unwrap();
    assert!(matches!(
        s.prepare(A, 1, u64::MAX, Request::Initiate("*00#")),
        Err(Error::Protocol)
    ));
}

#[test]
fn transport_cannot_confirm_before_the_dispatch_clock() {
    let mut s = pair();
    s.boundary(A, 0, 0).unwrap();
    let _intent = s.prepare(A, 1, 0, Request::Initiate("*00#")).unwrap();
    s.check_dispatch(A, 1, MS).unwrap();
    assert!(matches!(
        s.observe(
            A,
            0,
            Event::Dispatch {
                serial: 1,
                outcome: Outcome::Confirmed
            }
        ),
        Err(Error::Protocol)
    ));
    let u = receipt(&mut s, A, 1, MS, Outcome::Confirmed);
    assert!(u.completed.is_none() && s.bound(A));
}
