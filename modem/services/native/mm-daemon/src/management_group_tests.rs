//! Synthetic notice attribution. No transport, device or worker is opened.
use super::*;
use a22x_telephony::subscription::{Line, LineState, Selection, Slot};
use calls::ims::{client::LegKey, Notice};
use std::num::NonZeroU32;

const EPOCH: u64 = 10;
const SERIAL: u64 = 23;
const KEY: LegKey = LegKey {
    position: 2,
    serial: 51,
};

fn object(owner: Binding, generation: u32) -> Id {
    let mut b = Backend::new(NonZeroU32::new(generation).unwrap());
    b.update_line(Line {
        owner,
        state: LineState::Home,
    })
    .unwrap();
    b.create_call(Selection::Explicit(owner.slot), "+555".into())
        .unwrap()
}

fn notice(binding: Binding, kind: NoticeKind, serial: Option<u64>) -> ims_adapter::Event {
    ims_adapter::Event {
        worker_epoch: EPOCH,
        registration_epoch: Some(12),
        route: ims_adapter::Route::Voice,
        notice: Notice {
            binding,
            serial,
            operation: None,
            kind,
        },
    }
}

fn command(
    binding: Binding,
    operation: calls::Operation,
    objects: Option<(Id, Id)>,
) -> GroupCommand {
    let kind = match operation {
        calls::Operation::Automatic(calls::Automatic::EnableMulti) => rt::Kind::EnableMulti,
        calls::Operation::DropAll => rt::Kind::DropAll,
        calls::Operation::Multi { .. } => rt::Kind::Multi,
        _ => panic!(),
    };
    GroupCommand {
        token: calls::Token {
            binding,
            serial: SERIAL,
            operation,
            deadline_ns: 1000,
        },
        epoch: EPOCH,
        objects,
        kind,
    }
}

fn leg(owner: Binding, key: LegKey, state: LegState, serial: Option<u64>) -> ims_adapter::Event {
    notice(
        owner,
        NoticeKind::Voice(EventKind::Leg {
            key,
            state,
            detail: None,
        }),
        serial,
    )
}

#[test]
fn group_receipt_is_specific_to_worker_object_operation_and_marker() {
    for slot in Slot::ALL {
        let owner = Binding {
            slot,
            generation: 2,
        };
        let primary = object(owner, 1);
        let target = object(owner, 2);
        let marker = Attempt::fixture(8, owner, SERIAL, 0);
        for (action, state) in [
            (MultiAction::Accept, LegState::Active),
            (MultiAction::Replace, LegState::Active),
            (MultiAction::Hold, LegState::Held),
            (MultiAction::Drop, LegState::Ended),
        ] {
            let mut j = GroupJournal::default();
            let plan = command(
                owner,
                calls::Operation::Multi { action, key: KEY },
                Some((primary, target)),
            );
            assert!(j
                .record(plan, Attempt::fixture(8, owner, SERIAL + 1, 0))
                .is_err());
            assert!(j
                .record(plan, Attempt::fixture(8, owner, SERIAL, 1))
                .is_err());
            j.record(plan, marker).unwrap();
            assert!(j.record(plan, marker).is_err());
            let mut e = leg(owner, KEY, state, Some(SERIAL));
            assert!(j.receipt(&e, Some(primary)).is_err());
            e.worker_epoch += 1;
            assert!(j.receipt(&e, Some(target)).is_err());
            e.worker_epoch = EPOCH;
            e.notice.binding.generation += 1;
            assert!(j.receipt(&e, Some(target)).is_err());
            e.notice.binding = owner;
            e.notice.serial = Some(SERIAL + 1);
            assert!(j.receipt(&e, Some(target)).is_err());
            e.notice.serial = Some(SERIAL);
            let prior = LegKey {
                serial: KEY.serial - 1,
                ..KEY
            };
            assert!(j
                .receipt(&leg(owner, prior, state, Some(SERIAL)), Some(target))
                .is_err());
            assert!(j
                .receipt(&leg(owner, prior, state, None), Some(primary))
                .unwrap()
                .is_none());
            assert!(j.holds(owner));
            assert!(j.receipt(&e, Some(target)).unwrap() == Some(marker));
        }
    }
}

#[test]
fn enabling_and_whole_group_release_have_distinct_acknowledgements() {
    for slot in Slot::ALL {
        let owner = Binding {
            slot,
            generation: 3,
        };
        let primary = object(owner, 1);
        let marker = Attempt::fixture(3, owner, SERIAL, 0);
        let mut j = GroupJournal::default();
        let ready = notice(
            owner,
            NoticeKind::Publish(EventKind::MultiReady),
            Some(SERIAL),
        );
        let done = notice(owner, NoticeKind::Voice(EventKind::MultiDone), Some(SERIAL));
        let enable = command(
            owner,
            calls::Operation::Automatic(calls::Automatic::EnableMulti),
            None,
        );
        j.record(enable, marker).unwrap();
        assert!(j.receipt(&done, Some(primary)).is_err());
        assert!(j.receipt(&ready, Some(primary)).is_err());
        assert!(j.receipt(&ready, None).unwrap() == Some(marker));
        let mut j = GroupJournal::default();
        let release = command(owner, calls::Operation::DropAll, Some((primary, primary)));
        j.record(release, marker).unwrap();
        assert!(j.receipt(&ready, None).is_err());
        assert!(j
            .receipt(&leg(owner, KEY, LegState::Ended, None), Some(primary))
            .unwrap()
            .is_none());
        assert!(j.receipt(&done, None).is_err());
        assert!(j.receipt(&done, Some(primary)).unwrap() == Some(marker));
    }
}
