#![cfg(feature = "d18-records")]
use a22x_inbox_core::{Decoded, PART_WAIT_NS};
use a22x_sms_service::{records::*, *};
use a22x_telephony::{
    backend::{Backend, MAX_OBJECTS},
    subscription::{Binding, Line, LineState, Slot},
    Error,
};
use std::num::NonZeroU32;

const A: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};
const B: Binding = Binding {
    slot: Slot::Two,
    generation: 3,
};
const OPEN: Context = Context {
    now_ns: 1,
    gate: Gate {
        owns_bus_name: true,
        present: true,
        blocked: false,
    },
};
const FIRST: Record<'_> = Record {
    owner: A,
    name: "f.sim1.hex",
    mtime_ns: 1,
    packet: &[
        2, 1, 0, 0, 0, 17, 0, 0, 2, 129, 0, 0, 8, 98, 33, 81, 33, 67, 101, 0, 2, 0, 65,
    ],
};
const SECOND: Record<'_> = Record {
    owner: B,
    name: "f.sim2.hex",
    ..FIRST
};

fn batch<'a>(rows: &'a [Record<'a>]) -> Batch<'a> {
    Batch {
        inbox: rows,
        read: &[],
        realtime_ns: 1,
    }
}
fn start() -> (Backend, D18) {
    let mut b = Backend::new(NonZeroU32::MIN);
    for owner in [A, B] {
        b.update_line(Line {
            owner,
            state: LineState::Home,
        })
        .unwrap();
    }
    (b, D18::new(Routing::LegacyMirror))
}
fn replace(b: &mut Backend, owner: Binding) -> Binding {
    let owner = Binding {
        generation: owner.generation + 1,
        ..owner
    };
    b.update_line(Line {
        owner,
        state: LineState::Home,
    })
    .unwrap();
    owner
}
fn pending(b: &mut Backend, s: &mut D18) -> Delete {
    let tick = s.sms_poll(b, OPEN, batch(&[SECOND]), &mut ()).unwrap();
    assert_eq!(tick.result, Ok(()));
    let msg = tick.added[0];
    assert_eq!(msg.targets, Targets::Both);
    assert_eq!(s.view(b, msg.id).unwrap().storage(), 2);
    let Admission::Archive(delete) = s
        .message_call(
            b,
            Call {
                owner: A,
                serial: 1,
            },
            OPEN,
            Method::Delete(msg.id),
        )
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(s.archive_files(b, delete).unwrap(), &["f.sim2.hex"]);
    assert!(s.view(b, msg.id).unwrap().pending_delete);
    delete
}
#[test]
fn generation_and_suffix_are_checked_before_publication() {
    for invalid in [
        Record { owner: B, ..FIRST },
        Record { owner: A, ..SECOND },
        Record {
            owner: B,
            name: "legacy.hex",
            ..SECOND
        },
        Record {
            owner: Binding { generation: 0, ..A },
            ..FIRST
        },
    ] {
        let (mut b, mut s) = start();
        let rows = [
            Record {
                name: "prior.sim1.hex",
                ..FIRST
            },
            invalid,
        ];
        let tick = s.sms_poll(&mut b, OPEN, batch(&rows), &mut ()).unwrap();
        assert_eq!(tick.result, Err(Error::Stale));
        assert!(tick.added.is_empty() && tick.repeated.is_empty());
        assert_eq!(b.objects().count(), 0);
    }
}
#[test]
fn an_existing_name_does_not_authorize_another_owner_or_generation() {
    let (mut b, mut s) = start();
    let legacy = Record {
        name: "sim2.hex",
        ..FIRST
    };
    let rows = [legacy, SECOND];
    let tick = s.sms_poll(&mut b, OPEN, batch(&rows), &mut ()).unwrap();
    assert_eq!(tick.result, Ok(()));
    assert_eq!((tick.unattributed, tick.note_unattributed), (1, true));
    assert_eq!(tick.added[0].owner, A);
    assert_eq!(tick.added[1].owner, B);
    for bad in [
        Record { owner: B, ..legacy },
        Record { owner: A, ..SECOND },
        Record {
            owner: Binding { generation: 9, ..B },
            ..SECOND
        },
    ] {
        let rows = [bad];
        let tick = s.sms_poll(&mut b, OPEN, batch(&rows), &mut ()).unwrap();
        assert_eq!(tick.result, Err(Error::Stale));
        assert!(tick.added.is_empty() && tick.repeated.is_empty());
        assert_eq!((tick.unattributed, tick.note_unattributed), (0, false));
        assert_eq!(b.objects().count(), 2);
    }
}

#[test]
fn primary_traffic_does_not_discard_the_read_index_of_a_searching_sim() {
    let (mut b, mut s) = start();
    b.update_line(Line {
        owner: B,
        state: LineState::Searching,
    })
    .unwrap();
    let prior = [Record {
        name: "old.sim2.hex",
        ..SECOND
    }];
    let tick = s
        .sms_poll(
            &mut b,
            OPEN,
            Batch {
                inbox: &[FIRST],
                read: &prior,
                realtime_ns: 1,
            },
            &mut (),
        )
        .unwrap();
    assert_eq!(tick.result, Ok(()));
    assert_eq!(tick.added.len(), 1);
    b.update_line(Line {
        owner: B,
        state: LineState::Home,
    })
    .unwrap();
    let tick = s
        .sms_poll(
            &mut b,
            OPEN,
            Batch {
                inbox: &[SECOND],
                read: &prior,
                realtime_ns: 1,
            },
            &mut (),
        )
        .unwrap();
    assert_eq!(tick.result, Ok(()));
    assert!(tick.added.is_empty());
    assert_eq!(tick.repeated.len(), 1);
    assert_eq!(tick.repeated[0].owner, B);
    assert_eq!(b.objects().count(), 1);
}

#[test]
fn previous_generations_cannot_seed_or_reclaim_a_replacement() {
    let (mut b, mut s) = start();
    let delete = pending(&mut b, &mut s);
    let new_owner = replace(&mut b, B);
    assert_eq!(s.archive_files(&b, delete), Err(Error::Stale));
    let tick = s.sms_poll(&mut b, OPEN, batch(&[SECOND]), &mut ()).unwrap();
    assert_eq!(tick.result, Err(Error::Stale));
    let rows = [Record {
        owner: new_owner,
        name: "new.sim2.hex",
        ..SECOND
    }];
    let tick = s
        .sms_poll(
            &mut b,
            OPEN,
            Batch {
                inbox: &rows,
                read: &[SECOND],
                realtime_ns: 1,
            },
            &mut (),
        )
        .unwrap();
    assert_eq!(tick.result, Ok(()));
    assert_eq!(tick.added.len(), 1);
    assert_eq!(
        s.archived(&mut b, delete, Ok(())).unwrap().result,
        Err(Error::Stale)
    );
    assert_eq!(s.list(&b, Slot::Two), [tick.added[0].id]);
}
#[test]
fn archived_original_is_retired_if_only_the_mirror_changed() {
    let (mut b, mut s) = start();
    let delete = pending(&mut b, &mut s);
    replace(&mut b, A);
    assert_eq!(s.archive_files(&b, delete), Err(Error::Stale));
    assert_eq!(
        s.archived(&mut b, delete, Ok(())).unwrap().result,
        Err(Error::Stale)
    );
    assert_eq!(s.archived(&mut b, delete, Ok(())), Err(Error::Stale));
    assert_eq!(b.objects().count(), 0);
}
#[test]
fn failed_archive_does_not_destroy_the_message() {
    let (mut b, mut s) = start();
    let delete = pending(&mut b, &mut s);
    let mut wrong = delete;
    wrong.call.serial += 1;
    assert_eq!(s.archived(&mut b, wrong, Ok(())), Err(Error::Stale));
    assert_eq!(
        s.message_call(&mut b, wrong.call, OPEN, Method::Delete(delete.message.id)),
        Err(Error::InProgress)
    );
    assert_eq!(
        s.archived(&mut b, delete, Err(Error::Aborted))
            .unwrap()
            .result,
        Err(Error::Aborted)
    );
    assert!(!s.view(&b, delete.message.id).unwrap().pending_delete);
    assert_eq!(s.archived(&mut b, delete, Ok(())), Err(Error::Stale));
    assert_eq!(s.list(&b, Slot::Two), [delete.message.id]);
}
#[test]
fn committed_archive_cannot_be_issued_twice_if_backend_is_full() {
    let (mut b, mut s) = start();
    let delete = pending(&mut b, &mut s);
    for i in 0..2 * MAX_OBJECTS + 20 {
        let state = if i % 2 == 0 {
            LineState::Roaming
        } else {
            LineState::Home
        };
        if b.update_line(Line { owner: A, state }) == Err(Error::TooMany) {
            break;
        }
    }
    assert_eq!(s.archived(&mut b, delete, Ok(())), Err(Error::TooMany));
    assert_eq!(s.archive_files(&b, delete), Err(Error::Stale));
    assert_eq!(
        s.archived(&mut b, delete, Err(Error::Aborted)),
        Err(Error::Stale)
    );
    assert!(s.view(&b, delete.message.id).unwrap().pending_delete);
    b.drain().for_each(drop);
    assert_eq!(s.archived(&mut b, delete, Ok(())).unwrap().result, Ok(()));
    assert_eq!(s.archived(&mut b, delete, Ok(())), Err(Error::Stale));
}
#[test]
fn deadline_is_strict_and_tracks_full_pending_snapshots() {
    let (mut b, mut s) = start();
    let part = Record {
        packet: &[
            2, 1, 0, 0, 0, 23, 0, 64, 2, 129, 0, 0, 8, 98, 33, 81, 33, 67, 101, 0, 8, 5, 0, 3, 8,
            2, 2, 0, 66,
        ],
        ..FIRST
    };
    let rows = [part];
    let mut input = batch(&rows);
    input.realtime_ns += PART_WAIT_NS;
    let tick = s.sms_poll(&mut b, OPEN, input, &mut ()).unwrap();
    assert_eq!(tick.result, Ok(()));
    assert!(tick.added.is_empty());
    assert_eq!(s.deadline_ns(), Some(2));
    let tick = s
        .sms_poll(
            &mut b,
            Context { now_ns: 2, ..OPEN },
            Batch {
                realtime_ns: PART_WAIT_NS + 2,
                ..batch(&rows)
            },
            &mut (),
        )
        .unwrap();
    assert_eq!(tick.result, Ok(()));
    assert_eq!(s.deadline_ns(), None);
    assert_eq!(
        s.view(&b, tick.added[0].id).unwrap().object.text.as_deref(),
        Some(" […] B")
    );
}
#[test]
fn malformed_push_cannot_borrow_one_file_twice() {
    struct Bad;
    impl Collector for Bad {
        fn collect(&mut self, _: Record<'_>, _: &Decoded) -> Result<bool, Error> {
            Ok(true)
        }
        fn deliver(&mut self, _: &[Held<'_>]) -> Vec<Push> {
            vec![Push {
                parts: vec![0, 0],
                data: vec![1],
            }]
        }
    }
    let (mut b, mut s) = start();
    let tick = s.sms_poll(&mut b, OPEN, batch(&[FIRST]), &mut Bad).unwrap();
    assert_eq!(tick.result, Err(Error::InvalidArgs));
    assert!(tick.added.is_empty());
    assert_eq!(b.objects().count(), 0);
}
#[test]
fn an_unbound_object_can_never_claim_storage() {
    let (mut b, mut s) = start();
    let id = b.incoming(A, 1, String::new(), Some("A".into())).unwrap();
    assert_eq!(s.service().view(&b, None, id).unwrap().storage(), 0);
    assert!(matches!(s.view(&b, id), Err(Error::Stale)));
    assert_eq!(
        s.message_call(
            &mut b,
            Call {
                owner: A,
                serial: 1
            },
            OPEN,
            Method::Delete(id)
        ),
        Err(Error::Unsupported)
    );
}
#[test]
fn old_record_does_not_swallow_an_outgoing_timeout() {
    let (mut b, mut s) = start();
    let call = Call {
        owner: A,
        serial: 1,
    };
    let create = Method::Create {
        number: "00".into(),
        text: "A".into(),
        options: Default::default(),
    };
    let Admission::Created(msg) = s.message_call(&mut b, call, OPEN, create).unwrap() else {
        panic!()
    };
    let Admission::Sending(job) = s
        .message_call(&mut b, call, OPEN, Method::Send(msg.id))
        .unwrap()
    else {
        panic!()
    };
    let mut stale = SECOND;
    stale.owner.generation -= 1;
    let files = [stale];
    let tick = s
        .sms_poll(
            &mut b,
            Context {
                now_ns: job.deadline_ns,
                ..OPEN
            },
            batch(&files),
            &mut (),
        )
        .unwrap();
    assert_eq!(tick.result, Err(Error::Stale));
    assert_eq!(tick.outgoing.replies.len(), 1);
    assert_eq!(tick.outgoing.replies[0].result, Err(Error::Timeout));
    assert!(!tick.outgoing.replies[0].uncertain);
}

#[test]
fn the_single_spool_owner_keeps_the_exact_versions_for_archive() {
    use a22x_inbox_io::{Folder, Receipt, Spool};
    use a22x_telephony::sms_store::file_name;
    use std::{
        fs,
        io::Write,
        os::unix::fs::{DirBuilderExt, OpenOptionsExt},
        path::PathBuf,
    };
    struct Private(PathBuf);
    impl Drop for Private {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
    for (index, (owner, suffix)) in [(A, None), (A, Some(Slot::One)), (B, Some(Slot::Two))]
        .into_iter()
        .enumerate()
    {
        let root = std::env::temp_dir().join(format!(
            "synthetic-d18-records-{}-{index}",
            std::process::id()
        ));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        let private = Private(root);
        let folder = private.0.join("inbox");
        fs::DirBuilder::new().mode(0o700).create(&folder).unwrap();
        let write = |byte: u8| {
            let mut raw = FIRST.packet.to_vec();
            raw[12] = 4;
            raw[22] = byte;
            let hex = raw.iter().map(|b| format!("{b:02x}")).collect::<String>();
            let name = file_name(suffix, &hex).unwrap();
            let mut f = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(folder.join(&name))
                .unwrap();
            writeln!(f, "{hex}").unwrap();
            name
        };
        let name = write(65);
        let mut spool = Spool::open(&private.0).unwrap();
        let original = spool.scan(Folder::Inbox).unwrap();
        let file = &original[0];
        let wrong = if owner == A { B } else { A };
        assert!(matches!(
            Record::from_confirmed(wrong, file),
            Err(Error::Stale)
        ));
        let rows = [Record::from_confirmed(owner, file).unwrap()];
        let (mut b, mut s) = start();
        let tick = s
            .sms_poll(
                &mut b,
                OPEN,
                Batch {
                    inbox: &rows,
                    read: &[],
                    realtime_ns: file.mtime_ns,
                },
                &mut (),
            )
            .unwrap();
        assert_eq!(tick.result, Ok(()));
        assert_eq!(tick.added.len(), 1);
        assert_eq!(tick.unattributed, usize::from(suffix.is_none()));
        let msg = tick.added[0];
        let Admission::Archive(delete) = s
            .message_call(
                &mut b,
                Call { owner, serial: 8 },
                OPEN,
                Method::Delete(msg.id),
            )
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(s.archive_files(&b, delete).unwrap(), &[name]);
        let Receipt::Archived {
            owner: actual,
            serial,
            ids,
            moved,
            duplicates,
        } = spool.archive(owner, 1, &[file]).unwrap()
        else {
            panic!()
        };
        assert_eq!(
            (actual, serial, ids, moved, duplicates),
            (owner, 1, vec![file.id], 1, 0)
        );
        assert_eq!(s.archived(&mut b, delete, Ok(())).unwrap().result, Ok(()));
        let next = write(66);
        let read = spool.scan(Folder::Read).unwrap();
        let incoming = spool.scan(Folder::Inbox).unwrap();
        assert_eq!((incoming.len(), read.len()), (1, 1));
        assert_ne!(incoming[0].raw, read[0].raw);
        let rows = [Record::from_confirmed(owner, &incoming[0]).unwrap()];
        let history = [Record::from_confirmed(owner, &read[0]).unwrap()];
        let (mut b, mut s) = start();
        let tick = s
            .sms_poll(
                &mut b,
                OPEN,
                Batch {
                    inbox: &rows,
                    read: &history,
                    realtime_ns: incoming[0].mtime_ns,
                },
                &mut (),
            )
            .unwrap();
        assert_eq!(tick.result, Ok(()));
        assert!(tick.added.is_empty());
        assert_eq!(tick.repeated.len(), 1);
        assert_eq!(tick.repeated[0].name, next);
        assert_eq!(tick.repeated[0].packet, incoming[0].raw);
        assert!(folder.join(&next).exists());
        assert!(matches!(
            spool.archive(owner, 2, &[&incoming[0]]),
            Ok(Receipt::Archived { moved: 1, .. })
        ));
        assert_eq!(fs::read_dir(private.0.join("read")).unwrap().count(), 2);
    }
}

/// A timeout after Submit fences the shared transport. Compare both fresh
/// drafts with the Python policy using the separately reported decisions.
#[test]
fn unknown_submit_fences_both_bindings() {
    for (owner, other) in [(A, B), (B, A)] {
        let (mut b, mut s) = start();
        let draft = |s: &mut D18, b: &mut Backend, owner, body: &str| {
            let method = Method::Create {
                number: "00".into(),
                text: body.into(),
                options: Default::default(),
            };
            let Admission::Created(msg) = s
                .message_call(b, Call { owner, serial: 0 }, OPEN, method)
                .unwrap()
            else {
                panic!()
            };
            msg
        };
        let first = draft(&mut s, &mut b, owner, "A");
        let later = draft(&mut s, &mut b, owner, "B");
        let opposite = draft(&mut s, &mut b, other, "C");
        let Admission::Sending(job) = s
            .message_call(
                &mut b,
                Call { owner, serial: 1 },
                OPEN,
                Method::Send(first.id),
            )
            .unwrap()
        else {
            panic!()
        };
        let svc = s.service();
        let lookup = svc.send_next(&mut b, OPEN).unwrap().next.unwrap();
        let start = Marker { owner, tag: 1 };
        assert_eq!(svc.reserve(lookup, start).unwrap(), None);
        assert!(matches!(
            svc.request(&mut b, OPEN, start, Some(100)).unwrap(),
            Dispatch::Issue(Request::Lookup { .. })
        ));
        let reply = Event {
            slot: owner.slot,
            sequence: Some(101),
            command: 0x040a,
            kind: 2,
            data: &[1; 12],
        };
        assert_eq!(
            svc.observe(&mut b, OPEN, start, reply).unwrap().step,
            Step::Ready
        );
        let part = svc.send_next(&mut b, OPEN).unwrap().next.unwrap();
        let issued = Marker { owner, tag: 2 };
        assert_eq!(
            svc.reserve(part, issued).unwrap(),
            Some(Journal::Settle(start))
        );
        assert!(matches!(
            svc.request(&mut b, OPEN, issued, Some(101)).unwrap(),
            Dispatch::Issue(Request::Submit { .. })
        ));
        let now = Context {
            now_ns: job.deadline_ns,
            ..OPEN
        };
        let expired = s.sms_poll(&mut b, now, batch(&[]), &mut ()).unwrap();
        assert_eq!(expired.result, Ok(()));
        assert_eq!(expired.outgoing.journal, Some(Journal::Fence(issued)));
        assert_eq!(expired.outgoing.replies.len(), 1);
        let reply = expired.outgoing.replies[0];
        assert!(reply.uncertain);
        let err = reply.result.unwrap_err();
        assert_eq!(err, Error::Timeout);
        let decisions = [later, opposite].map(|msg| {
            // The public per-SIM check and transport admission are separate.
            // D18 accepts the other draft. The shared write remains fenced.
            assert_eq!(
                s.service().check_send(&b, msg.owner, msg.id, now.gate),
                if msg.owner == owner {
                    Err(Error::WrongState)
                } else {
                    Ok(())
                }
            );
            let call = Call {
                owner: msg.owner,
                serial: if msg.owner == owner { 2 } else { 3 },
            };
            let result = s
                .message_call(&mut b, call, now, Method::Send(msg.id))
                .unwrap_err();
            assert_eq!(result, Error::WrongState);
            assert!(s.service().outbox().head().is_none());
            assert_eq!(
                s.service().outbox().uncertain_ticket(owner.slot),
                Some(part.ticket)
            );
            assert_eq!(b.unresolved(), Some(part.ticket));
            result.mm()
        });
        assert!(s.service().send_next(&mut b, now).unwrap().next.is_none());
        println!(
            "fence {} {} {} {}",
            owner.slot.number(),
            err.mm(),
            decisions[0],
            decisions[1]
        );
    }
}
