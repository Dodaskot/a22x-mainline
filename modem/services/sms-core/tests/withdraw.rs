//! Synthetic card withdrawal on either side of the first scheduler handoff.
use a22x_sms_core::{Event, Request, State, Step};
use a22x_telephony::{
    backend::{Backend, SmsState},
    subscription::{Binding, Line, LineState, Slot},
    Error,
};
use std::num::NonZeroU32;

const LINES: [Binding; 2] = [
    Binding {
        slot: Slot::One,
        generation: 1,
    },
    Binding {
        slot: Slot::Two,
        generation: 9,
    },
];

fn ready() -> Backend {
    let mut b = Backend::new(NonZeroU32::MIN);
    for owner in LINES {
        b.update_line(Line {
            owner,
            state: LineState::Home,
        })
        .unwrap();
    }
    b
}

fn prepare(b: &mut Backend, q: &mut State, owner: Binding, serial: u64) -> a22x_sms_core::Intent {
    let id = b
        .draft_sms(owner, "00".into(), "x".repeat(161), Default::default())
        .unwrap();
    q.prepare(b, owner, serial, serial, id).unwrap()
}

fn replace(b: &mut Backend, owner: Binding) {
    b.update_line(Line {
        owner: Binding {
            generation: owner.generation + 1,
            ..owner
        },
        state: LineState::Home,
    })
    .unwrap();
}

#[cfg_attr(test, test)]
fn local_withdrawal_preserves_the_next_confirmed_owner_and_deadline() {
    for old in LINES {
        let other = LINES[1 - old.slot as usize];
        for after in [false, true] {
            let mut b = ready();
            let mut q = State::default();
            let first = prepare(&mut b, &mut q, old, 1);
            let stale = prepare(&mut b, &mut q, old, 2);
            let next = prepare(&mut b, &mut q, other, 3);
            // The daemon interrupts the old line before updating Backend.
            // A standalone service can observe the replacement first.
            if after {
                replace(&mut b, old);
            }
            assert_eq!(q.withdraw(&mut b, other, 4), Err(Error::Stale));
            assert_eq!(q.withdraw(&mut b, old, 2), Err(Error::Protocol));
            assert_eq!(q.head(), Some(first));
            assert_eq!(q.withdraw(&mut b, old, 4), Ok(Step::Rejected));
            assert!(b.unresolved().is_none() && q.issued(&b).is_none());
            if !after {
                assert_eq!(q.state(&b, first.id), Ok(SmsState::Failed));
                replace(&mut b, old);
            }
            let ticket = q.next(&mut b, 5).unwrap().unwrap();
            assert_eq!(
                (ticket.owner(), ticket.object(), ticket.deadline()),
                (other, next.id, next.deadline_ns)
            );
            for expired in [first, stale] {
                let reply = q.pop_completion().unwrap();
                assert_eq!(reply.intent, expired);
                assert_eq!(reply.result, Err(Error::WrongState));
                assert!(!reply.uncertain);
            }
            assert!(q.pop_completion().is_none());
            assert!(q.issued(&b).is_none());
            assert_eq!(q.withdraw(&mut b, old, 6), Err(Error::Stale));
            assert_eq!(q.head(), Some(next));
        }
    }
}

#[cfg_attr(test, test)]
fn withdrawal_cannot_skip_reserved_lookup_submit_or_an_accepted_prefix() {
    for owner in LINES {
        for phase in 0..=4 {
            let mut b = ready();
            let mut q = State::default();
            let first = prepare(&mut b, &mut q, owner, 1);
            let other = prepare(&mut b, &mut q, LINES[1 - owner.slot as usize], 2);
            let ticket = q.next(&mut b, 3).unwrap().unwrap();
            if phase >= 1 {
                assert!(matches!(
                    q.request(&mut b, ticket, 10, 4),
                    Ok(Request::Lookup { .. })
                ));
            }
            if phase >= 2 {
                let reply = Event {
                    slot: owner.slot,
                    sequence: Some(11),
                    command: 0x040a,
                    kind: 2,
                    data: &[3, 0x91, 0x21, 0xf3, 0, 0, 0, 0, 0, 0, 0, 0],
                };
                assert_eq!(q.observe(&mut b, owner, 5, reply), Ok(Step::Ready));
            }
            if phase >= 3 {
                assert!(matches!(
                    q.request(&mut b, ticket, 11, 6),
                    Ok(Request::Submit { .. })
                ));
            }
            if phase == 4 {
                let reply = Event {
                    slot: owner.slot,
                    sequence: Some(12),
                    command: 0x0401,
                    kind: 3,
                    data: &[0, 0, 0, 1],
                };
                assert_eq!(q.observe(&mut b, owner, 7, reply), Ok(Step::Ready));
            }
            assert_eq!(q.withdraw(&mut b, owner, 8), Ok(Step::Aborted));
            let uncertain = phase == 3;
            assert_eq!(q.uncertain_ticket(owner.slot), uncertain.then_some(ticket));
            assert_eq!(b.unresolved(), uncertain.then_some(ticket));
            for expected in [first, other] {
                let reply = q.pop_completion().unwrap();
                assert_eq!(reply.intent, expected);
                assert_eq!(reply.result, Err(Error::Aborted));
                assert_eq!(reply.uncertain, uncertain && expected == first);
            }
            assert_eq!(q.next(&mut b, 9), Ok(None));
            assert_eq!(q.withdraw(&mut b, owner, 9), Err(Error::Stale));
            assert!(q.pop_completion().is_none());
        }
    }
}

// Also usable as a small standalone Rust check against the same rlibs.
#[cfg(not(test))]
fn main() {
    local_withdrawal_preserves_the_next_confirmed_owner_and_deadline();
    withdrawal_cannot_skip_reserved_lookup_submit_or_an_accepted_prefix();
    println!("PASS local=4 reserved_or_issued=10 unresolved=2");
}
