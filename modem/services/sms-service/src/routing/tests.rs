use super::*;
use crate::{Admission, Call, Context, Intent, Method, Targets};
use a22x_telephony::subscription::{Line, LineState, Service as Preference};
use std::num::NonZeroU32;

const A: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};
const B: Binding = Binding {
    slot: Slot::Two,
    generation: 7,
};
const OPEN: Context = Context {
    now_ns: 1,
    gate: Gate {
        owns_bus_name: true,
        present: true,
        blocked: false,
    },
};

fn backend(status: LineState) -> Backend {
    let mut b = Backend::new(NonZeroU32::MIN);
    for owner in [A, B] {
        b.update_line(Line {
            owner,
            state: status,
        })
        .unwrap();
    }
    b
}

fn replace(b: &mut Backend, previous: Binding) -> Binding {
    let owner = Binding {
        generation: previous.generation + 1,
        ..previous
    };
    b.update_line(Line {
        owner,
        state: LineState::Home,
    })
    .unwrap();
    owner
}

fn draft() -> Method {
    Method::Create {
        number: "00".into(),
        text: "x".into(),
        options: SmsOptions::default(),
    }
}

fn create(s: &mut Service, b: &mut Backend, owner: Binding) -> Message {
    let call = Call { owner, serial: 0 };
    let Admission::Created(msg) = s.prepare(b, None, call, OPEN, draft()).unwrap() else {
        panic!()
    };
    msg
}

fn enqueue(s: &mut Service, b: &mut Backend, owner: Binding, serial: u64) -> Intent {
    let id = create(s, b, owner).id;
    let call = Call { owner, serial };
    let Admission::Sending(job) = s.prepare(b, None, call, OPEN, Method::Send(id)).unwrap() else {
        panic!()
    };
    job
}

#[test]
fn preference_is_lazy_and_applies_to_one_new_legacy_draft() {
    for value in ["", "1", "02", "two", "2 2", "2\0"] {
        assert_eq!(
            preferred_sms_lane(Some(sms_setting(value)), || panic!()),
            Slot::One
        );
    }
    assert_eq!(preferred_sms_lane(None, || None), Slot::One);
    assert_eq!(
        preferred_sms_lane(None, || Some(sms_setting(" \t2\n"))),
        Slot::Two
    );
    for routing in [
        Routing::Explicit,
        Routing::LegacySend,
        Routing::LegacyMirror,
    ] {
        let mut b = backend(LineState::Home);
        let mut s = Service::new(routing);
        b.prefer(Preference::Voice, B.slot);
        let first = create(&mut s, &mut b, A);
        b.prefer(Preference::Messaging, sms_setting("invalid"));
        let second = create(&mut s, &mut b, A);
        let third = create(&mut s, &mut b, B);
        assert_eq!(
            first.owner,
            if routing == Routing::Explicit { A } else { B }
        );
        assert_eq!((second.owner, third.owner), (A, B));
        assert_eq!(
            first.targets,
            if routing == Routing::LegacyMirror {
                Targets::Both
            } else {
                Targets::One
            }
        );
        assert_eq!(s.view(&b, None, first.id).unwrap().message, first);
        assert!(first.message_signal(&b, false).eq([A]));
        if routing == Routing::LegacyMirror {
            assert!(first.message_signal(&b, true).eq([A, B]));
        } else {
            assert!(first.message_signal(&b, true).eq([A]));
            assert!(third.message_signal(&b, false).next().is_none());
        }
        let call = Call {
            owner: A,
            serial: 1,
        };
        let Admission::Deleted(removed) = s
            .prepare(&mut b, None, call, OPEN, Method::Delete(first.id))
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(removed, first);
        assert_eq!(
            s.prepare(&mut b, None, call, OPEN, Method::Delete(first.id)),
            Err(Error::NotFound)
        );
        replace(&mut b, A);
        assert!(!removed
            .message_signal(&b, true)
            .any(|line| line.slot == A.slot));
        replace(&mut b, B);
        assert!(removed.message_signal(&b, true).next().is_none());
    }
}

#[test]
fn malformed_line_hints_do_not_select_or_fall_back_to_the_other_card() {
    let mut b = backend(LineState::Home);
    let mut s = Service::new(Routing::LegacySend);
    b.prefer(Preference::Voice, B.slot);
    for hint in [
        "SIM2",
        "+2",
        "02",
        "2.0",
        "2\n1",
        "2\u{200b}",
        "٢",
        "２",
        "2\0",
    ] {
        let sms = sms_setting(hint);
        assert_eq!(
            preferred_sms_lane(Some(sms), || panic!("voice fallback")),
            A.slot
        );
        b.prefer(Preference::Messaging, sms);
        assert_eq!(create(&mut s, &mut b, A).owner, A);
    }
    // A real preference for an unavailable SIM2 must refuse Create.
    // It may not silently use the working primary or its voice setting.
    b.prefer(Preference::Voice, A.slot);
    b.update_line(Line {
        owner: Binding {
            generation: B.generation + 1,
            ..B
        },
        state: LineState::Absent,
    })
    .unwrap();
    b.prefer(Preference::Messaging, sms_setting(" \t2\n"));
    let before = b.objects().count();
    assert_eq!(
        s.prepare(
            &mut b,
            None,
            Call {
                owner: A,
                serial: 0
            },
            OPEN,
            draft()
        ),
        Err(Error::WrongState)
    );
    assert_eq!(b.objects().count(), before);
    assert!(s.outbox().head().is_none() && b.unresolved().is_none());
}

#[test]
fn changed_primary_cannot_inherit_a_live_secondary_alias() {
    let mut b = backend(LineState::Home);
    let mut s = Service::new(Routing::LegacySend);
    b.prefer(Preference::Messaging, B.slot);
    let msg = create(&mut s, &mut b, A);
    let new = replace(&mut b, A);
    for slot in Slot::ALL {
        assert!(s.list(&b, slot).is_empty());
    }
    assert!(msg.message_signal(&b, true).next().is_none());
    for (owner, method) in [(new, Method::Delete(msg.id)), (B, Method::Send(msg.id))] {
        assert_eq!(
            s.prepare(&mut b, None, Call { owner, serial: 3 }, OPEN, method),
            Err(Error::Stale)
        );
    }
    assert!(b.unresolved().is_none());
}

#[test]
fn only_confirmed_explicit_drafts_work_before_registration() {
    for owner in [A, B] {
        let mut b = backend(LineState::Searching);
        let mut s = Service::default();
        let msg = create(&mut s, &mut b, owner);
        assert_eq!(msg.owner, owner);
        assert!(msg.message_signal(&b, true).eq([owner]));
        let call = Call { owner, serial: 1 };
        assert_eq!(
            s.prepare(&mut b, None, call, OPEN, Method::Send(msg.id)),
            Err(Error::WrongState)
        );
        assert!(b.unresolved().is_none() && s.outbox().head().is_none());
        b.update_line(Line {
            owner,
            state: LineState::Roaming,
        })
        .unwrap();
        assert!(s.send_next(&mut b, OPEN).unwrap().next.is_none());
        assert!(matches!(
            s.prepare(&mut b, None, call, OPEN, Method::Send(msg.id)),
            Ok(Admission::Sending(_))
        ));
    }
}

#[test]
fn only_unreserved_obsolete_heads_are_skipped_in_order() {
    for (old, live) in [(A, B), (B, A)] {
        for poll_first in [false, true] {
            let mut b = backend(LineState::Home);
            let mut s = Service::default();
            let first = enqueue(&mut s, &mut b, old, 1);
            let second = enqueue(&mut s, &mut b, old, 2);
            let last = enqueue(&mut s, &mut b, live, 3);
            replace(&mut b, old);
            let mut done = Vec::new();
            if poll_first {
                let (update, _) = s.poll(&mut b, OPEN, None).unwrap();
                assert!(update.next.is_none() && update.journal.is_none());
                done.extend(update.replies);
            }
            let update = s.send_next(&mut b, OPEN).unwrap();
            assert!(update.journal.is_none());
            done.extend(update.replies);
            assert_eq!(done.len(), 2);
            assert!(done.iter().map(|r| r.intent).eq([first, second]));
            assert!(done
                .iter()
                .all(|r| !r.uncertain && r.result == Err(Error::WrongState)));
            let next = update.next.unwrap();
            assert_eq!(next.intent, last);
            assert_eq!(next.ticket.owner(), live);
            assert_eq!(s.outbox().head(), Some(last));
            assert!(s.issued(&b).is_none());
            let again = s.send_next(&mut b, OPEN).unwrap();
            assert!(again.replies.is_empty() && again.next.is_none());
        }
    }
}

#[cfg(feature = "d18-records")]
#[test]
fn legacy_notice_is_once_per_owner_without_dropping_anonymous_rows() {
    use crate::records::{Batch, Record, D18};
    let mut b = backend(LineState::Home);
    let mut d = D18::new(Routing::Explicit);
    let packet = &[
        2, 1, 0, 0, 0, 16, 0, 0, 0, 129, 0, 8, 98, 33, 81, 33, 67, 101, 0, 2, 0, 65,
    ];
    let row = |name, owner| Record {
        name,
        owner,
        packet,
        mtime_ns: 1,
    };
    let mut scan = |b: &mut Backend, rows: &[Record<'_>], expected: (usize, bool)| {
        let batch = Batch {
            inbox: rows,
            read: &[],
            realtime_ns: 1,
        };
        let tick = d.sms_poll(b, OPEN, batch, &mut ()).unwrap();
        assert_eq!(tick.result, Ok(()));
        assert_eq!((tick.unattributed, tick.note_unattributed), expected);
        assert!(tick.repeated.is_empty());
        assert_eq!(tick.added.len(), rows.len());
    };
    scan(&mut b, &[row("x.sim2.hex", B)], (0, false));
    scan(&mut b, &[row("a.hex", A), row("b.hex", A)], (2, true));
    scan(&mut b, &[row("c.hex", A)], (1, false));
    let fresh = replace(&mut b, A);
    scan(&mut b, &[row("d.hex", fresh)], (1, false));
}
