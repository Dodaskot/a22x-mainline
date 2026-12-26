//! Synthetic notices and calls. Only the hold hint fixture opens a private
//! Unix datagram. No device or worker is opened.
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
        calls::Operation::Multi { .. } | calls::Operation::Add { .. } => rt::Kind::Multi,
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

#[cfg(not(feature = "service"))]
#[test]
fn the_hold_hint_requires_a_live_local_path_for_resume_and_swap() {
    use crate::{
        transport::{Configuration, Transport},
        voice_fixture::{ticket, Rig, ONE, R, TWO},
    };
    use std::{
        fs,
        os::unix::{
            fs::{DirBuilderExt, MetadataExt, PermissionsExt},
            net::UnixDatagram,
        },
    };
    let root = std::env::temp_dir().join(format!("h{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    let peer = UnixDatagram::bind(root.join("peer.sock")).unwrap();
    fs::set_permissions(root.join("peer.sock"), fs::Permissions::from_mode(0o600)).unwrap();
    let io = Transport::attach(
        Configuration::Datagram(&root),
        fs::metadata(&root).unwrap().uid(),
        1,
    )
    .unwrap();
    let mut work = Work::new(Some(io));
    work.enable_multi().unwrap();
    // The last service observation had audio. No local media route is
    // attached to the owner at the subsequent D-Bus read.
    let mut actual = vec![];
    for owner in [ONE, TWO] {
        let mut r = Rig::new(owner, false);
        let a = r.draft();
        let start = ticket(r.req(R::Start(a)).unwrap());
        let _ = r.cs_write(start);
        let _ = r.frame(1, &[2, 6, 2, 1, 0, 0, 7, 1, 1, 0, 0, 0]).unwrap();
        let mut sample = |r: &mut Rig, id| {
            assert!(r.s.can_hold(&r.b, id));
            std::mem::swap(&mut work.voice, &mut r.s);
            let visible = work.hold_available(&r.b, id);
            std::mem::swap(&mut work.voice, &mut r.s);
            visible
        };
        let single = sample(&mut r, a);
        let _ = r.frame(2, &[2, 6, 2, 1, 0, 0, 7, 1, 2, 0, 0, 0]).unwrap();
        let held = sample(&mut r, a);
        let _ = r.frame(3, &[2, 6, 2, 1, 0, 0, 7, 1, 1, 0, 0, 0]).unwrap();
        let _ = r.frame(4, &[2, 2, 3]).unwrap();
        let b = r
            .frame(
                5,
                &[2, 6, 2, 2, 0, 0, 7, 1, 1, 0, 0, 0, 0, 0, 8, 0, 6, 0, 0, 0],
            )
            .unwrap()
            .announce[0]
            .unwrap();
        let _ = r
            .frame(
                6,
                &[2, 6, 2, 2, 0, 0, 7, 1, 2, 0, 0, 0, 0, 0, 8, 0, 1, 0, 0, 0],
            )
            .unwrap();
        actual.push([single, held, sample(&mut r, a), sample(&mut r, b)]);
    }
    drop(work);
    drop(peer);
    fs::remove_dir_all(&root).unwrap();
    assert_eq!(actual, [[true, false, false, false]; 2]);
}

#[test]
fn a_second_dial_is_settled_by_its_own_leg_or_refusal() {
    for slot in Slot::ALL {
        let owner = Binding {
            slot,
            generation: 2,
        };
        let primary = object(owner, 1);
        let added = object(owner, 2);
        let marker = Attempt::fixture(8, owner, SERIAL, 0);
        let refused = |serial| {
            let kind = NoticeKind::Voice(EventKind::MultiRefused("busy".into()));
            notice(owner, kind, serial)
        };
        for answer in [
            leg(owner, KEY, LegState::Dialing, Some(SERIAL)),
            refused(Some(SERIAL)),
        ] {
            let mut j = GroupJournal::default();
            assert!(j.receipt(&answer, Some(added)).is_err());
            let plan = command(
                owner,
                calls::Operation::Add { id: added },
                Some((primary, added)),
            );
            j.record(plan, marker).unwrap();
            // The first call may change meanwhile without settling the dial.
            for state in [LegState::Held, LegState::Ended] {
                let other = leg(owner, KEY, state, None);
                assert!(j.receipt(&other, Some(primary)).unwrap().is_none());
            }
            assert!(j.receipt(&answer, Some(primary)).is_err());
            assert!(j.receipt(&refused(None), Some(added)).is_err());
            assert!(j.receipt(&answer, Some(added)).unwrap() == Some(marker));
        }
    }
}
