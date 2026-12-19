use a22x_telephony::{
    backend::{Action, Backend, SmsState, Start, State, Ticket},
    sms_status::{Event, Phase, Protocol, Request, Step},
    subscription::{
        Binding, Line, LineState,
        Selection::Explicit,
        Slot::{self, One, Two},
    },
    Error,
};
use std::num::NonZeroU32;

const PREFIX: [u8; 12] = [3, 0x91, 0x21, 0xf3, 0, 0, 0, 0, 0, 0, 0, 0];

fn line(slot: Slot, generation: u64) -> Line {
    Line {
        owner: Binding { slot, generation },
        state: LineState::Home,
    }
}

fn backend() -> Backend {
    let mut core = Backend::new(NonZeroU32::new(7).unwrap());
    core.update_line(line(One, 11)).unwrap();
    core.update_line(line(Two, 12)).unwrap();
    core
}

fn start(core: &mut Backend, slot: Slot, len: usize) -> Ticket {
    let id = core
        .create_sms(Explicit(slot), "00000001".into(), "a".repeat(len))
        .unwrap();
    let Start::Submit(ticket) = core.begin(id, Action::Send, 100).unwrap() else {
        panic!("no submission")
    };
    ticket
}

fn centre(slot: Slot, seq: u64) -> Event<'static> {
    Event {
        slot,
        sequence: Some(seq),
        command: 0x040a,
        kind: 2,
        data: &PREFIX,
    }
}
fn ack(slot: Slot, seq: u64) -> Event<'static> {
    Event {
        slot,
        sequence: Some(seq),
        command: 0x0401,
        kind: 3,
        data: &[0, 0, 0, 29],
    }
}

fn lookup(core: &mut Backend, p: &mut Protocol, t: Ticket) {
    assert!(matches!(p.request(core,t,100,101), Ok(Request::Lookup{owner}) if owner==t.owner()));
    assert_eq!(
        p.observe(core, centre(t.owner().slot, 101), 102),
        Ok(Step::Ready)
    );
}
fn submit(core: &mut Backend, p: &mut Protocol, t: Ticket, floor: u64, now: u64, n: u8) {
    let Request::Submit {
        owner,
        centre,
        part,
    } = p.request(core, t, floor, now).unwrap()
    else {
        panic!("no part")
    };
    assert_eq!(owner, t.owner());
    assert_eq!(centre, &PREFIX[..4]);
    assert_eq!(part.number, n);
    assert!(!part.bytes.is_empty());
}

#[test]
fn searching_keeps_only_the_existing_receipt_window() {
    for slot in Slot::ALL {
        for expected in [
            Step::Confirmed { reference: 29 },
            Step::Rejected,
            Step::Timeout,
        ] {
            let mut b = backend();
            let mut p = Protocol::default();
            let t = start(&mut b, slot, 1);
            let update = |state| Line {
                owner: t.owner(),
                state,
            };
            assert!(matches!(
                p.request(&mut b, t, 100, 101),
                Ok(Request::Lookup { .. })
            ));
            b.update_line(update(LineState::Searching)).unwrap();
            assert_eq!(p.observe(&mut b, centre(slot, 101), 102), Ok(Step::Ready));
            assert_eq!(p.expire(&mut b, 103), Ok(Step::Ignored));
            assert_eq!(
                p.request(&mut b, t, 101, 103).err(),
                Some(Error::WrongState)
            );
            b.update_line(update(LineState::Roaming)).unwrap();
            submit(&mut b, &mut p, t, 101, 104, 1);
            b.update_line(update(LineState::Searching)).unwrap();
            assert_eq!(p.expire(&mut b, t.deadline() - 1), Ok(Step::Ignored));
            assert_eq!(
                p.observe(&mut b, ack(slot, 101), t.deadline() - 1),
                Ok(Step::Ignored)
            );
            let mut reply = ack(slot, 102);
            if expected == Step::Rejected {
                reply.data = &[0, 1, 0, 29];
            }
            let when = t.deadline() - u64::from(expected != Step::Timeout);
            assert_eq!(p.observe(&mut b, reply, when), Ok(expected));
            assert_eq!(b.unresolved(), (expected == Step::Timeout).then_some(t));
            let object = b.object(t.object()).unwrap();
            let (state, reference) = match expected {
                Step::Confirmed { reference } => (SmsState::Sent, Some(reference)),
                Step::Rejected => (SmsState::Failed, None),
                Step::Timeout => (SmsState::Uncertain, None),
                _ => unreachable!(),
            };
            assert_eq!(object.state, State::Sms(state));
            assert_eq!(object.sms_reference, reference);
            b.update_line(update(LineState::Home)).unwrap();
            assert_eq!(
                p.observe(&mut b, ack(slot, 103), t.deadline()),
                Ok(Step::Ignored)
            );
            assert_eq!(
                p.request(&mut b, t, 103, t.deadline()).err(),
                Some(Error::Stale)
            );
        }
    }
}

#[test]
fn centre_cache_and_lane_cursor_are_bound_to_the_card() {
    let mut b = backend();
    let mut p = Protocol::default();
    for slot in [Two, One] {
        let first = start(&mut b, slot, 1);
        lookup(&mut b, &mut p, first);
        submit(&mut b, &mut p, first, 101, 103, 1);
        assert_eq!(
            p.observe(&mut b, ack(slot, 102), 104),
            Ok(Step::Confirmed { reference: 29 })
        );
    }
    for slot in [One, Two] {
        let second = start(&mut b, slot, 1);
        assert_eq!(
            p.request(&mut b, second, 101, 110).err(),
            Some(Error::Stale)
        );
        submit(&mut b, &mut p, second, 102, 111, 1);
        assert_eq!(
            p.observe(&mut b, ack(slot, 103), 112),
            Ok(Step::Confirmed { reference: 29 })
        );
        b.update_line(line(slot, 42)).unwrap();
        let third = start(&mut b, slot, 1);
        // No cache reuse across a generation boundary, even on the same slot.
        assert!(matches!(
            p.request(&mut b, third, 1, 115),
            Ok(Request::Lookup { .. })
        ));
        assert_eq!(p.write_failed(&mut b, third, 116), Ok(Step::Aborted));
        assert_eq!(b.unresolved(), None);
    }
}

#[test]
fn cursor_and_deadline_are_rechecked_between_lookup_and_each_part() {
    let mut b = backend();
    let mut p = Protocol::default();
    let t = start(&mut b, One, 307);
    lookup(&mut b, &mut p, t);
    assert_eq!(p.request(&mut b, t, 101, 101).err(), Some(Error::Protocol));
    assert_eq!(p.request(&mut b, t, 100, 102).err(), Some(Error::Stale));
    submit(&mut b, &mut p, t, 101, 103, 1);
    assert_eq!(
        p.request(&mut b, t, 102, 103).err(),
        Some(Error::InProgress)
    );
    assert_eq!(p.cursor_failed(&mut b, t), Err(Error::InProgress));
    // A mismatched response consumes this observed sequence, never a part.
    assert_eq!(p.observe(&mut b, centre(One, 102), 104), Ok(Step::Ignored));
    assert_eq!(p.observe(&mut b, ack(One, 102), 105), Ok(Step::Ignored));
    assert_eq!(p.observe(&mut b, ack(One, 103), 106), Ok(Step::Ready));
    assert_eq!(p.request(&mut b, t, 102, 106).err(), Some(Error::Stale));
    assert_eq!(
        p.request(&mut b, t, 103, t.deadline()).err(),
        Some(Error::Timeout)
    );
    assert_eq!(p.expire(&mut b, t.deadline()), Ok(Step::Timeout));
    assert_eq!(b.unresolved(), None);
    assert_eq!(
        b.object(t.object()).unwrap().state,
        State::Sms(SmsState::Failed)
    );
    assert_eq!(
        b.begin(t.object(), Action::Send, t.deadline()),
        Err(Error::WrongState)
    );
}

#[test]
fn never_fence_a_lookup_or_a_confirmed_prefix_without_a_live_submit() {
    for progress in 0..=2 {
        for replace in [false, true] {
            let mut b = backend();
            let mut p = Protocol::default();
            let t = start(&mut b, Two, 161);
            if progress > 0 {
                lookup(&mut b, &mut p, t);
            }
            if progress > 1 {
                submit(&mut b, &mut p, t, 101, 103, 1);
                assert_eq!(p.observe(&mut b, ack(Two, 102), 104), Ok(Step::Ready));
            }
            if replace {
                b.update_line(line(Two, 44)).unwrap();
            }
            if replace && progress > 0 {
                assert_eq!(p.expire(&mut b, 105), Ok(Step::Aborted));
            } else {
                assert_eq!(p.cursor_failed(&mut b, t), Ok(Step::Aborted));
            }
            assert_eq!(b.unresolved(), None);
            assert_eq!(p.observe(&mut b, ack(Two, 103), 106), Ok(Step::Ignored));
            assert_eq!(p.request(&mut b, t, 103, 107).err(), Some(Error::Stale));
        }
    }
}

#[test]
fn unconfirmed_part_cannot_be_resent_after_failed_write_or_late_reply() {
    for failed_write in [false, true] {
        let mut b = backend();
        let mut p = Protocol::default();
        let t = start(&mut b, One, 161);
        lookup(&mut b, &mut p, t);
        submit(&mut b, &mut p, t, 101, 103, 1);
        assert_eq!(p.phase(), Some(Phase::Submit));
        assert_eq!(p.expire(&mut b, 102), Err(Error::Protocol));
        if failed_write {
            assert_eq!(p.write_failed(&mut b, t, 104), Ok(Step::Aborted));
        } else {
            assert_eq!(
                p.observe(&mut b, ack(One, 102), t.deadline()),
                Ok(Step::Timeout)
            );
        }
        assert_eq!(p.phase(), None);
        assert_eq!(
            p.observe(&mut b, ack(One, 103), t.deadline() + 1),
            Ok(Step::Ignored)
        );
        assert_eq!(p.cursor_failed(&mut b, t), Err(Error::Stale));
        assert_eq!(b.unresolved(), Some(t));
        assert_eq!(
            b.object(t.object()).unwrap().state,
            State::Sms(SmsState::Uncertain)
        );
        let next = b
            .create_sms(Explicit(Two), "00000002".into(), "text".into())
            .unwrap();
        assert_eq!(
            b.begin(next, Action::Send, t.deadline() + 2),
            Err(Error::InProgress)
        );
    }
}
