//! Drive the same withdrawal and deferred completion path as update().
//! No bus, device, timer or filesystem. Only local tickets are constructed.
use super::{Backend, Binding, Error, Work};
use a22x_telephony::subscription::{Line, LineState, Slot};
use std::num::NonZeroU32;

#[test]
fn interrupt_revokes_the_reader_before_transport_teardown() {
    use a22x_sms_core::{Event, Request, Step};
    for slot in Slot::ALL {
        let owner = Binding {
            slot,
            generation: 1,
        };
        let mut work = Work::new(None);
        let mut b = Backend::new(NonZeroU32::MIN);
        b.update_line(Line {
            owner,
            state: LineState::Home,
        })
        .unwrap();
        let id = b
            .draft_sms(owner, "00".into(), "x".into(), Default::default())
            .unwrap();
        let job = work.sms.prepare(&mut b, owner, 1, 1, id).unwrap();
        let ticket = work.sms.next(&mut b, 2).unwrap().unwrap();
        work.sms_floor.bind(owner, 5);
        assert!(matches!(
            work.sms.request(&mut b, ticket, 5, 2),
            Ok(Request::Lookup { .. })
        ));
        // No transport attached. Work can revoke reader metadata even if
        // the normal transport withdrawal path has yet to run.
        work.interrupt(&mut b, owner).unwrap();
        assert_eq!(work.sms_floor.cursor(owner), None);
        let late = Event {
            slot,
            sequence: Some(6),
            command: 0x040a,
            kind: 2,
            data: &[1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        };
        assert_eq!(work.sms.observe(&mut b, owner, 3, late), Ok(Step::Ignored));
        assert_eq!(work.sms.head(), Some(job));
        assert!(work.completed.is_empty());
        work.withdraw_sms(&mut b, owner, 4, false).unwrap();
        assert_eq!(work.completed.len(), 1);
        assert_eq!(work.completed[0].serial, job.serial);
        assert_eq!(
            work.completed[0].result.as_ref().err().copied(),
            Some(Error::Aborted)
        );
        assert!(work.sms.head().is_none() && b.unresolved().is_none());
    }
}

#[test]
fn sms_withdrawal_only_preserves_a_follower_before_handoff_on_a_healthy_transport() {
    for slot in Slot::ALL {
        let old = Binding {
            slot,
            generation: 1,
        };
        let other = Binding {
            slot: Slot::ALL[1 - slot as usize],
            generation: 4,
        };
        for (ready, handed_off) in [(true, false), (true, true), (false, false)] {
            let mut work = Work::new(None);
            let mut b = Backend::new(NonZeroU32::MIN);
            for (owner, serial) in [(old, 1), (other, 2)] {
                b.update_line(Line {
                    owner,
                    state: LineState::Home,
                })
                .unwrap();
                let id = b
                    .draft_sms(owner, "00".into(), "x".into(), Default::default())
                    .unwrap();
                work.sms.prepare(&mut b, owner, serial, serial, id).unwrap();
            }
            if handed_off {
                assert!(work.sms.next(&mut b, 3).unwrap().is_some());
            }
            work.withdraw_sms(&mut b, old, 4, ready).unwrap();
            assert!(work.authority_changed);
            assert!(work.message.is_none() && work.previous_part.is_none());
            assert!(b.unresolved().is_none() && work.sms.issued(&b).is_none());
            b.update_line(Line {
                owner: Binding {
                    generation: 2,
                    ..old
                },
                state: LineState::Home,
            })
            .unwrap();
            let kept = ready && !handed_off;
            assert_eq!(work.completed.len(), if kept { 1 } else { 2 });
            for (i, response) in work.completed.iter().enumerate() {
                assert_eq!(response.owner, [old, other][i]);
                assert_eq!(response.serial, i as u64 + 1);
                assert_eq!(
                    response.result.as_ref().err().copied(),
                    Some(if kept {
                        Error::WrongState
                    } else {
                        Error::Aborted
                    })
                );
            }
            assert_eq!(
                work.sms.head().map(|h| (h.owner, h.serial)),
                kept.then_some((other, 2))
            );
            assert_eq!(
                work.sms.next(&mut b, 5).unwrap().map(|t| t.owner()),
                kept.then_some(other)
            );
            assert!(work.sms.pop_completion().is_none());
        }
    }
}
