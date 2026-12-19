//! External MM-style exercise of the producer, inbox IO and pure consumer.
//! No daemon, queue, bus, personal files or physical messaging.
use a22x_inbox_core::{Binding, Clock, Slot, State, Update};
use a22x_inbox_io::{Folder, Receipt, Spool};
use a22x_telephony::{
    backend::Backend,
    sms_store::{Layout, ReceiptSink},
};
use std::fs::{self, DirBuilder, File};
use std::io;
use std::num::NonZeroU32;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
#[derive(Default)]
struct Synthetic(usize);
impl ReceiptSink for Synthetic {
    fn confirm(&mut self, _: u32) -> io::Result<()> {
        self.0 += 1;
        Ok(())
    }
}

fn item(seq: u8, lane: u8, part: u8, more: bool) -> String {
    let code = b'A' + part - 1;
    let flags = if more { 0x44 } else { 0x40 };
    format!("{seq} {lane} 02010000{seq:02x}1700{flags:02x}028100000862215121436500080500030702{part:02x}00{code:02x}\n")
}

#[test]
fn producer_to_two_independent_inboxes_and_preserved_history() {
    let path = std::env::var_os("EVIDENCE")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(format!("synthetic-io-flow-{}", std::process::id()));
    DirBuilder::new().mode(0o700).create(&path).unwrap();
    let root = Temp(path);
    let mut backend = Backend::new(NonZeroU32::MIN);
    backend
        .attach_sms_store(&root.0, Layout::Inbox2, 0)
        .unwrap();
    let mut spool = Spool::from_file(File::open(&root.0).unwrap()).unwrap();
    let mut sink = Synthetic::default();
    let batch = [
        item(1, 0, 2, false),
        item(2, 1, 2, false),
        item(3, 1, 1, false),
        item(4, 0, 1, false),
        item(5, 0, 1, true),
        item(6, 0, 1, false),
    ]
    .concat();
    let result = backend
        .store_incoming_sms(batch.as_bytes(), 1, &mut sink)
        .unwrap();
    assert_eq!((result.created, result.existing, sink.0), (5, 1, 6));
    let owners = Slot::ALL.map(|slot| Binding {
        slot,
        generation: 1,
    });
    let mut core = State::default();
    for owner in owners {
        assert!(core.bind(owner).unwrap().ids.is_empty());
    }
    let mut records = spool.scan_batch(Folder::Inbox, 2).unwrap();
    assert!(spool.has_new(Folder::Inbox).unwrap());
    records.extend(spool.scan(Folder::Inbox).unwrap());
    assert_eq!(records.len(), 5);
    let clock = Clock {
        realtime_ns: records.iter().map(|r| r.mtime_ns).max().unwrap(),
        boottime_ns: 1_000_000,
    };
    let mut serial = 0;
    for r in &records {
        let owner = owners[r.slot().unwrap() as usize];
        match core
            .observe(owner, clock, r.entry().unwrap().unwrap())
            .unwrap()
        {
            Update::Pending => (),
            Update::Duplicate => {
                serial += 1;
                assert!(matches!(
                    spool.archive(owner, serial, &[r]),
                    Ok(Receipt::Archived { moved: 1, .. })
                ));
            }
            _ => panic!("only multipart and duplicate expected"),
        }
    }
    let deliveries = core.drain(clock.boottime_ns);
    assert_eq!(deliveries.len(), 2);
    assert_ne!(deliveries[0].owner.slot, deliveries[1].owner.slot);
    for m in deliveries {
        assert_eq!(m.text, "AB");
        let files: Vec<_> = core
            .files(m.owner, m.id)
            .unwrap()
            .iter()
            .map(|n| records.iter().find(|r| &r.name == n).unwrap())
            .collect();
        serial += 1;
        let Receipt::Archived {
            owner,
            serial: done,
            moved: 2,
            duplicates: 0,
            ..
        } = spool.archive(m.owner, serial, &files).unwrap()
        else {
            panic!("archive not proven")
        };
        assert_eq!((owner, done), (m.owner, serial));
        core.dismiss(owner, m.id).unwrap();
    }
    assert_eq!((serial, sink.0), (3, 6));
    assert!(!spool.has_new(Folder::Inbox).unwrap());
    let history = spool.scan(Folder::Read).unwrap();
    assert_eq!(history.len(), 5);
    let next = item(7, 0, 1, false);
    backend
        .store_incoming_sms(next.as_bytes(), 2, &mut sink)
        .unwrap();
    let redelivered = spool.scan(Folder::Inbox).unwrap();
    let [r] = redelivered.as_slice() else {
        panic!("redelivery missing")
    };
    let owner = owners[0];
    assert!(matches!(
        core.observe(owner, clock, r.entry().unwrap().unwrap()),
        Ok(Update::Duplicate)
    ));
    assert!(matches!(
        spool.archive(owner, serial + 1, &[r]),
        Ok(Receipt::Archived {
            duplicates: 1,
            moved: 0,
            ..
        })
    ));
    assert_eq!(sink.0, 7);
    drop(spool);
    let mut recovered = Spool::open(&root.0).unwrap();
    assert!(recovered.scan(Folder::Inbox).unwrap().is_empty());
    let files = recovered.scan(Folder::Read).unwrap();
    assert_eq!(files.len(), history.len());
    for r in files {
        assert!(history.iter().any(|f| f.name == r.name && f.raw == r.raw));
    }
}
