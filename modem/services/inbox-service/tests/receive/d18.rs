//! Compare two Rust D18 consumers on disjoint backends. Only the native
//! inbox owns a spool. The reference receives the complete set of currently
//! attributed records after each change. No paired D17 source is installed.
use super::{
    hex, owner, wait, Admission, Backend, Binding, Call, Context, Delete, Line, LineState, Method,
    Routing, Slot, Trial,
};
use a22x_sms_service::records::{Batch, Record, D18};
use a22x_sms_service::Message;
use a22x_telephony::{sms_store::file_name, Error};
use std::num::NonZeroU32;
use std::time::Instant;

struct Part {
    owner: Binding,
    name: String,
    packet: Vec<u8>,
    mtime_ns: u64,
}

impl Part {
    fn new(owner: Binding, index: u8, symbol: u8, mtime_ns: u64) -> Self {
        // Alphanumeric origin Q. Both slots deliberately reuse the same
        // two-part reference, origin and timestamp.
        let packet = vec![
            2, 1, 0, 0, index, 23, 0, 0x40, 2, 0xd0, b'Q', 0, 8, 0x62, 0x21, 0x51, 0x21, 0x43,
            0x65, 0, 8, 5, 0, 3, 7, 2, index, 0, symbol,
        ];
        let name = file_name(Some(owner.slot), &hex(&packet)).unwrap();
        Self {
            owner,
            name,
            packet,
            mtime_ns,
        }
    }
    fn borrow(&self) -> Record<'_> {
        Record {
            owner: self.owner,
            name: &self.name,
            packet: &self.packet,
            mtime_ns: self.mtime_ns,
        }
    }
}

struct Pair {
    disk: Trial,
    records: D18,
    backend: Backend,
    pending: Vec<Part>,
    sequence: u32,
}

struct Archive {
    delete: Delete,
    names: Vec<String>,
    ids: Vec<u64>,
}

impl Pair {
    fn new(mode: &str) -> Self {
        let disk = Trial::new(mode);
        let mut backend = Backend::new(NonZeroU32::MIN);
        for slot in Slot::ALL {
            backend
                .update_line(Line {
                    owner: owner(slot),
                    state: LineState::Home,
                })
                .unwrap();
        }
        let records = D18::new(if disk.mirror {
            Routing::LegacyMirror
        } else {
            Routing::Explicit
        });
        let pair = Self {
            disk,
            records,
            backend,
            pending: Vec::new(),
            sequence: 0,
        };
        pair.compare();
        pair
    }

    fn compare(&self) {
        let t = &self.disk;
        for slot in Slot::ALL {
            let ids = self.records.list(&self.backend, slot);
            assert_eq!(t.service.list(&t.backend, slot), ids);
            let current = self.backend.line(slot).owner;
            let published = t.inbox.snapshot(&t.backend, current).unwrap();
            let physical: Vec<_> = ids
                .iter()
                .copied()
                .filter(|id| self.backend.object(*id).unwrap().owner == current)
                .collect();
            assert!(published.iter().map(|p| p.object.id).eq(physical));
            for id in ids {
                let left = t.service.view(&t.backend, Some(&t.inbox), id).unwrap();
                let right = self.records.view(&self.backend, id).unwrap();
                assert_eq!(left.message, right.message);
                assert!(left.message.received && left.message.targets.contains(slot));
                assert_eq!(left.state, right.state);
                assert_eq!(left.object.text, right.object.text);
                assert_eq!(left.object.number, "Q");
                assert_eq!(left.object.number, right.object.number);
                assert_eq!(left.timestamp, right.timestamp);
                assert_eq!(left.data, right.data);
                assert_eq!(left.pending_delete, right.pending_delete);
            }
        }
    }

    fn scan(&mut self) -> Vec<Message> {
        let entries = self.pending.iter().map(Part::borrow).collect::<Vec<_>>();
        let time = Trial::clock(self.disk.tick);
        let tick = self
            .records
            .sms_poll(
                &mut self.backend,
                Context {
                    now_ns: time.boottime_ns,
                    ..Context::default()
                },
                Batch {
                    realtime_ns: time.realtime_ns,
                    inbox: &entries,
                    read: &[],
                },
                &mut (),
            )
            .unwrap();
        assert_eq!(tick.result, Ok(()));
        assert!(tick.repeated.is_empty());
        assert_eq!(tick.unattributed, 0);
        tick.added
    }

    fn push(&mut self, slot: Slot, index: u8, symbol: u8) -> Vec<Message> {
        let time = Trial::clock(self.disk.tick);
        let binding = self.backend.line(slot).owner;
        let part = Part::new(binding, index, symbol, time.realtime_ns);
        self.sequence += 1;
        let t = &mut self.disk;
        t.queue_from(
            &format!("{} {} {};", self.sequence, slot as u8, hex(&part.packet)),
            |s| {
                assert_eq!(s, slot);
                binding
            },
        );
        let mut offered = 0;
        let update = t
            .inbox
            .poll_with(
                &mut t.backend,
                Trial::clock(t.tick),
                &mut || panic!("duplicate"),
                &mut |current, record| {
                    offered += 1;
                    assert_eq!(current, binding);
                    assert_eq!(record.name, part.name);
                    assert_eq!(record.raw, part.packet);
                    Ok(false)
                },
            )
            .unwrap();
        assert_eq!(offered, usize::from(slot == Slot::One));
        assert!(update.removed.is_empty() && update.completion.is_none());
        let added = update
            .added
            .iter()
            .map(|&id| t.service.received(&t.backend, &t.inbox, id).unwrap())
            .collect::<Vec<_>>();
        self.pending.push(part);
        assert_eq!(added, self.scan());
        self.compare();
        added
    }

    fn replace(&mut self, slot: Slot) {
        let old = self.backend.line(slot).owner;
        let fresh = Line {
            owner: Binding {
                slot,
                generation: old.generation + 1,
            },
            state: LineState::Home,
        };
        self.disk.inbox.interrupt(old).unwrap();
        self.disk.backend.update_line(fresh).unwrap();
        self.backend.update_line(fresh).unwrap();
        self.pending.retain(|p| p.owner != old);
        assert!(matches!(
            self.disk.inbox.snapshot(&self.disk.backend, old),
            Err(Error::Stale)
        ));
    }

    fn archive(&mut self, message: Message, caller: Slot) -> Archive {
        let call = Call {
            owner: self.backend.line(caller).owner,
            serial: 1,
        };
        let t = &mut self.disk;
        let request = t
            .service
            .prepare(
                &mut t.backend,
                Some(&t.inbox),
                call,
                Context::default(),
                Method::Delete(message.id),
            )
            .unwrap();
        let other = self
            .records
            .message_call(
                &mut self.backend,
                call,
                Context::default(),
                Method::Delete(message.id),
            )
            .unwrap();
        assert_eq!(request, other);
        let Admission::Archive(delete) = request else {
            panic!("missing archive")
        };
        assert_eq!(delete.message, message);
        let files = self.records.archive_files(&self.backend, delete).unwrap();
        assert_eq!(files.len(), 2);
        // Fragments were received in reverse order.
        assert!(files.iter().eq(self
            .pending
            .iter()
            .rev()
            .filter(|p| p.owner == message.owner)
            .map(|p| &p.name)));
        let archive = Archive {
            delete,
            names: files.to_vec(),
            ids: t
                .inbox
                .snapshot(&t.backend, message.owner)
                .unwrap()
                .into_iter()
                .find(|row| row.object.id == message.id)
                .unwrap()
                .files
                .to_vec(),
        };
        assert_eq!(archive.ids.len(), 2);
        assert_ne!(archive.ids[0], archive.ids[1]);
        t.inbox.delete(&mut t.backend, message.id, 9).unwrap();
        self.compare();
        archive
    }

    fn finish(&mut self, archive: Archive) {
        let Archive {
            delete,
            mut names,
            ids,
        } = archive;
        let current = |b: Binding| self.backend.line(b.slot).owner == b;
        let source_live = current(delete.message.owner);
        let caller_live = current(delete.call.owner);
        let t = &mut self.disk;
        let start = Instant::now();
        let done = loop {
            let update = t
                .inbox
                .poll(&mut t.backend, Trial::clock(t.tick), &mut || {
                    panic!("duplicate")
                })
                .unwrap();
            if let Some(done) = update.completion {
                break done;
            }
            wait(start);
        };
        assert_eq!(
            done.result,
            if source_live {
                Ok(())
            } else {
                Err(Error::Stale)
            }
        );
        assert_eq!(done.files, ids);
        // Establish the storage outcome from both exact source names before
        // giving the independent reader its archive result.
        names.sort();
        assert_eq!(t.names("read"), names.join(","));
        let unread = t.names("inbox");
        assert!(!unread
            .split(',')
            .any(|name| names.iter().any(|file| file == name)));
        let left = t.service.archived(&t.backend, delete, 9, &done).unwrap();
        // Both readers see the same successful file move. The reply to a
        // replaced caller or owner independently becomes stale.
        let right = self
            .records
            .archived(&mut self.backend, delete, Ok(()))
            .unwrap();
        assert_eq!(left, right);
        assert_eq!(
            left.result,
            if source_live && caller_live {
                Ok(())
            } else {
                Err(Error::Stale)
            }
        );
        assert_eq!(
            t.service.archived(&t.backend, delete, 9, &done),
            Err(Error::Stale)
        );
        assert_eq!(
            self.records.archived(&mut self.backend, delete, Ok(())),
            Err(Error::Stale)
        );
        if source_live && caller_live {
            // D18 has removed the child. A second Delete cannot archive it again.
            let again = Call {
                serial: 2,
                ..delete.call
            };
            let repeated = t.service.prepare(
                &mut t.backend,
                Some(&t.inbox),
                again,
                Context::default(),
                Method::Delete(delete.message.id),
            );
            assert_eq!(repeated, Err(Error::NotFound));
            assert_eq!(
                self.records.message_call(
                    &mut self.backend,
                    again,
                    Context::default(),
                    Method::Delete(delete.message.id)
                ),
                repeated
            );
            assert_eq!(t.names("read"), names.join(","));
        }
        self.pending.retain(|p| p.owner != delete.message.owner);
        self.compare();
    }
}

fn slots(first: Slot) -> [Slot; 2] {
    if first == Slot::One {
        Slot::ALL
    } else {
        [Slot::Two, Slot::One]
    }
}

#[test]
fn old_fragment_never_completes_the_replacement_while_the_other_lane_finishes() {
    for old in Slot::ALL {
        let [first, other] = slots(old);
        let mut pair = Pair::new("ordered");
        assert!(pair.push(first, 1, b'A').is_empty());
        assert!(pair.push(other, 2, b'B').is_empty());
        pair.replace(first);
        assert!(pair.push(first, 2, b'C').is_empty());
        let survivor = pair.push(other, 1, b'D');
        assert_eq!(survivor.len(), 1);
        assert_eq!(survivor[0].owner, owner(other));
        assert_eq!(
            pair.backend.object(survivor[0].id).unwrap().text.as_deref(),
            Some("DB")
        );
        let new = pair.push(first, 1, b'E');
        assert_eq!(new.len(), 1);
        assert_ne!(new[0].owner, owner(first));
        assert_eq!(
            pair.backend.object(new[0].id).unwrap().text.as_deref(),
            Some("EC")
        );
        assert_eq!(pair.disk.inbox.existing().len(), 5);
        assert_eq!(pair.pending.len(), 4);
    }
}

#[test]
fn archive_survives_owner_loss_without_claiming_another_lanes_message() {
    for old in Slot::ALL {
        let [first, other] = slots(old);
        let mut pair = Pair::new("ordered");
        assert!(pair.push(first, 2, b'B').is_empty());
        assert!(pair.push(other, 2, b'B').is_empty());
        let [removed]: [Message; 1] = pair.push(first, 1, b'A').try_into().unwrap();
        let [preserved]: [Message; 1] = pair.push(other, 1, b'A').try_into().unwrap();
        assert_eq!(removed.owner, owner(first));
        assert_eq!(preserved.owner, owner(other));
        let delete = pair.archive(removed, first);
        pair.replace(first);
        pair.finish(delete);
        assert_eq!(pair.records.list(&pair.backend, other), [preserved.id]);
        assert!(pair.records.list(&pair.backend, first).is_empty());
    }
}

#[test]
fn loss_of_mirrored_caller_preserves_physical_delete_but_refuses_a_stale_reply() {
    let mut pair = Pair::new("mirror");
    assert!(pair.push(Slot::Two, 2, b'X').is_empty());
    let [msg]: [Message; 1] = pair.push(Slot::Two, 1, b'Y').try_into().unwrap();
    assert_eq!(msg.owner, owner(Slot::Two));
    assert!(Slot::ALL.into_iter().all(|slot| msg.targets.contains(slot)));
    let delete = pair.archive(msg, Slot::One);
    pair.replace(Slot::One);
    pair.finish(delete);
    assert!(pair.disk.inbox.existing().is_empty());
}

#[test]
fn unrelated_line_change_allows_the_original_reply_and_rejects_a_second_delete() {
    for slot in Slot::ALL {
        let [first, other] = slots(slot);
        let mut pair = Pair::new("ordered");
        assert!(pair.push(first, 2, b'B').is_empty());
        let [msg]: [Message; 1] = pair.push(first, 1, b'A').try_into().unwrap();
        let delete = pair.archive(msg, first);
        pair.replace(other);
        pair.finish(delete);
        assert!(pair.disk.inbox.existing().is_empty());
    }
}

#[test]
fn history_at_attach_cannot_supply_a_missing_current_fragment() {
    for slot in Slot::ALL {
        let now = Trial::clock(1);
        let mut retired = owner(slot);
        retired.generation -= 1;
        let old = Part::new(retired, 1, b'Z', now.realtime_ns);
        let mut pair = Pair::new(&format!("history {} {}", slot.number(), hex(&old.packet)));
        assert_eq!(pair.disk.names("inbox"), old.name);
        // The spool proves no current owner at attach. Even an explicit
        // old binding cannot pass the independent record reader's gate.
        let old_records = [old.borrow()];
        let rejected = pair
            .records
            .sms_poll(
                &mut pair.backend,
                Context::default(),
                Batch {
                    realtime_ns: now.realtime_ns,
                    inbox: &old_records,
                    read: &[],
                },
                &mut (),
            )
            .unwrap();
        assert_eq!(rejected.result, Err(Error::Stale));
        assert!(rejected.added.is_empty());
        pair.compare();
        assert!(pair.push(slot, 2, b'B').is_empty());
        let [msg]: [Message; 1] = pair.push(slot, 1, b'A').try_into().unwrap();
        assert_eq!(
            pair.backend.object(msg.id).unwrap().text.as_deref(),
            Some("AB")
        );
        assert_eq!(pair.disk.inbox.existing().len(), 3);
        assert!(pair
            .disk
            .names("inbox")
            .split(',')
            .any(|name| name == old.name));
        assert!(pair.disk.names("read").is_empty());
    }
}
