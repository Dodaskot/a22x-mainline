//! Service build only. No bus, external process or real device is required.
use super::*;
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

pub(super) const OWNER: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};

pub(super) fn input(path: &Path, mode: u32, contents: &[u8]) -> File {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)
        .unwrap();
    file.write_all(contents).unwrap();
    file
}

pub(super) fn passive_fixture() -> (Controller, PathBuf) {
    passive_with_receipts(None)
}

pub(super) fn passive_with_receipts(receipts: Option<&[u8]>) -> (Controller, PathBuf) {
    let root = std::env::temp_dir().join(format!(
        "cb-passive-{}-{}",
        std::process::id(),
        now().unwrap()
    ));
    let journal = root.join("journal");
    let sources = root.join("sources");
    for path in [&root, &journal, &sources] {
        DirBuilder::new().mode(0o700).create(path).unwrap();
    }
    if let Some(bytes) = receipts {
        input(&journal.join("receipts"), 0o600, bytes);
    }
    // An inert ELF header is sufficient to open the watcher. These tests
    // never call apply() or launch a notification.
    let helper = root.join("inert");
    let mut header = [0; 64];
    header[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    header[16] = 3;
    header[18] = 183;
    input(&helper, 0o700, &header);
    let cb = Controller::new(
        Config {
            journal: File::open(journal).unwrap(),
            sources: File::open(&sources).unwrap(),
            notify: File::open(helper).unwrap(),
            null: OpenOptions::new()
                .read(true)
                .write(true)
                .open("/dev/null")
                .unwrap(),
        },
        1,
        7,
    )
    .unwrap();
    (cb, sources)
}

#[test]
fn passive_owner_seeds_once_and_releases_unsent_work_on_withdrawal() {
    let (mut cb, sources) = passive_fixture();
    let one = Witness::Primary(1);
    // The pair of optional inputs disappears before the binding cut.
    cb.bind(OWNER, one).unwrap();
    assert!(!cb.busy());
    let head = input(&sources.join("cb_heads"), 0o400, b"v1 1 0\n");
    let mut rows = input(&sources.join("cb0"), 0o400, b"1 100 ipc0 041a/3 00\n");
    assert!(cb.collect(OWNER, 1).unwrap().is_none());
    assert_eq!(cb.collect(OWNER, 2), Err(Error::Stale));
    for (seq, page, code) in [(2, "22", "0042"), (3, "12", "0041")] {
        // Two UCS-2 pages arrive in reverse order. The prior retained
        // row above is only a cursor and cannot confirm a channel change.
        writeln!(
            rows,
            "{seq} 101 ipc0 040d/3 0158002a111c48{page}{code}{}",
            "00".repeat(80)
        )
        .unwrap();
        head.write_all_at(&[b'0' + seq], 3).unwrap();
        let keys = cb.collect(OWNER, 1).unwrap().unwrap();
        cb.reconcile(OWNER).unwrap();
        assert_eq!(cb.messages.paths().len(), 1);
        assert!(cb.busy());
        if seq == 2 {
            assert!(keys.is_empty());
            assert_eq!(cb.outgoing.len(), 2);
            assert_eq!(cb.outgoing[1].member().as_deref(), Some("Added"));
            cb.outgoing.clear();
            assert!(!cb.busy());
        } else {
            assert!(cb.outgoing.is_empty());
            assert_eq!(keys.len(), 1);
            assert!(cb.deadline_ns().is_some());
            assert_eq!(
                cb.watcher.message(keys[0], now().unwrap()).unwrap().text,
                "AB"
            );
            assert!(cb.collect(OWNER, 1).unwrap().is_none());
        }
    }
    let old = cb.messages.paths().pop().unwrap();
    cb.interrupt(OWNER).unwrap();
    assert!(cb.messages.discover(&old).is_none());
    assert!(cb.busy());
    assert_eq!(cb.outgoing.len(), 2);
    assert_eq!(cb.outgoing[1].member().as_deref(), Some("Deleted"));
    assert_eq!(cb.outgoing[1].read1::<ObjectPath>().unwrap(), old);
    cb.outgoing.clear();
    assert!(!cb.busy());
    let next = Binding {
        generation: 2,
        ..OWNER
    };
    cb.bind(next, Witness::Primary(2)).unwrap();
    assert!(cb.collect(next, 1).unwrap().is_none());
    assert_eq!(cb.collect(OWNER, 1), Err(Error::Stale));
    assert!(cb.messages.paths().is_empty());
    cb.interrupt(next).unwrap();
    assert!(!cb.busy());
}

#[test]
fn service_methods_require_fresh_observations_and_only_delete_mutates_the_catalogue() {
    let node = modem(Slot::One);
    for (member, mutating) in [("List", false), ("Delete", true), ("SetChannels", true)] {
        let call = Message::new_method_call(MM, node.clone(), CELL, member).unwrap();
        assert!(Manager::sensitive(&call));
        assert_eq!(Manager::mutating(&call), mutating);
    }
    let get = Message::new_method_call(MM, node, PROPS, "GetAll")
        .unwrap()
        .append1(CELL);
    assert!(Manager::sensitive(&get));
    assert!(!Manager::mutating(&get));
    assert_eq!(signals(CELL), &[("Added", "o"), ("Deleted", "o")]);
    let mut catalogue = Catalogue::new(1);
    let mut signals = vec![];
    let id = (42, 4380);
    catalogue.publish(id, None, &mut signals).unwrap();
    let path = catalogue.paths().pop().unwrap();
    catalogue.delete(&path, &mut signals).unwrap();
    assert_eq!(catalogue.delete(&path, &mut signals), Err(Error::NotFound));
    catalogue
        .publish(id, Some("A".into()), &mut signals)
        .unwrap();
    assert_eq!(signals.len(), 4);
    assert!(catalogue.paths().is_empty());
}
