//! Committed MM signals in memory. All desktop approvals are withheld.
use super::tests::{input, passive_fixture, OWNER};
use super::*;
use std::io::Write;
use std::os::unix::fs::FileExt;

const NEXT: Binding = Binding {
    generation: 2,
    ..OWNER
};

#[test]
fn complete_cbms_do_not_wait_for_a_desktop_slot() {
    let (mut cb, sources) = passive_fixture();
    let head = input(&sources.join("cb_heads"), 0o400, b"v1 0 0\n");
    let mut rows = input(&sources.join("cb0"), 0o400, b"");
    cb.bind(OWNER, Witness::Primary(1)).unwrap();
    // Six informational messages, with one NUL in the UCS-2 payload.
    for seq in 1..=6 {
        writeln!(
            rows,
            "{seq} 101 ipc0 040d/3 0158{seq:04x}0032480000410000003{seq}{}",
            "00".repeat(76)
        )
        .unwrap();
        if seq < 5 {
            continue;
        }
        head.write_all_at(&[b'0' + seq], 3).unwrap();
        let keys = cb.collect(OWNER, 1).unwrap().unwrap();
        assert_eq!(keys.len(), if seq == 5 { 4 } else { 0 });
        assert_eq!(cb.publish_observation(NEXT), Err(Error::Stale));
        cb.publish_observation(OWNER).unwrap();
        let count = usize::from(seq);
        assert_eq!(cb.messages.paths().len(), count);
        assert_eq!(cb.outgoing.len(), count * 2);
        assert!(cb.busy());
    }
    for (index, entry) in cb.messages.entries.iter().enumerate() {
        let n = index + 1;
        assert_eq!(entry.id, (n as u16, 50));
        assert_eq!(entry.text.as_ref().unwrap(), &format!("A�{n}"));
        let change = &cb.outgoing[index * 2];
        assert_eq!(change.member().as_deref(), Some("PropertiesChanged"));
        let (iface, fields, _) = change.read3::<String, Props, Vec<String>>().unwrap();
        assert_eq!(iface, CELL);
        assert_eq!(fields["CellBroadcasts"].0.as_iter().unwrap().count(), n);
        let added = &cb.outgoing[index * 2 + 1];
        assert_eq!(added.member().as_deref(), Some("Added"));
        assert_eq!(added.read1::<ObjectPath>().unwrap(), entry.path);
    }
    cb.outgoing.clear();
    cb.publish_observation(OWNER).unwrap();
    assert!(cb.outgoing.is_empty());
    assert!(cb.collect(OWNER, 1).unwrap().is_none());
    // Repeat the first message and begin a multipart test alert.
    writeln!(
        rows,
        "7 101 ipc0 040d/3 0158000100324800004100000031{}",
        "00".repeat(76)
    )
    .unwrap();
    writeln!(
        rows,
        "8 101 ipc0 040d/3 01580007111c48220042{}",
        "00".repeat(80)
    )
    .unwrap();
    head.write_all_at(b"8", 3).unwrap();
    assert!(cb.collect(OWNER, 1).unwrap().unwrap().is_empty());
    cb.publish_observation(OWNER).unwrap();
    let paths = cb.messages.paths();
    assert_eq!(paths.len(), 7);
    assert_eq!(cb.outgoing.len(), 2);
    cb.outgoing.clear();
    writeln!(
        rows,
        "9 101 ipc0 040d/3 01580007111c48120041{}",
        "00".repeat(80)
    )
    .unwrap();
    head.write_all_at(b"9", 3).unwrap();
    assert!(cb.collect(OWNER, 1).unwrap().unwrap().is_empty());
    cb.publish_observation(OWNER).unwrap();
    assert_eq!(cb.messages.paths(), paths);
    assert_eq!(cb.outgoing.len(), 1);
    let completed = &cb.outgoing[0];
    assert_eq!(completed.path().as_deref(), Some(&*paths[6]));
    let (iface, fields, _) = completed.read3::<String, Props, Vec<String>>().unwrap();
    assert_eq!(iface, CBM);
    assert_eq!(fields["State"].0.as_u64(), Some(2));
    assert_eq!(fields["Text"].0.as_str(), Some("AB"));
    // Withdrawal discards even a completed body still queued for D-Bus.
    cb.interrupt(OWNER).unwrap();
    assert_eq!(cb.outgoing.len(), paths.len() + 1);
    for (old, event) in paths.iter().zip(&cb.outgoing[1..]) {
        assert!(cb.messages.discover(old).is_none());
        assert_eq!(event.member().as_deref(), Some("Deleted"));
        assert_eq!(&event.read1::<ObjectPath>().unwrap(), old);
    }
    cb.outgoing.clear();
    assert!(!cb.busy());
    cb.bind(NEXT, Witness::Primary(2)).unwrap();
    assert!(cb.collect(NEXT, 1).unwrap().is_none());
    writeln!(
        rows,
        "10 102 ipc0 040d/3 0158000100324800004e{}",
        "00".repeat(80)
    )
    .unwrap();
    head.write_all_at(b"v1 10 0\n", 0).unwrap();
    assert_eq!(cb.collect(NEXT, 1).unwrap().unwrap().len(), 1);
    cb.publish_observation(NEXT).unwrap();
    assert_eq!(cb.messages.entries.len(), 1);
    assert_eq!(cb.messages.entries[0].text.as_deref(), Some("N"));
    assert!(!paths.contains(&cb.messages.entries[0].path));
    cb.interrupt(NEXT).unwrap();
}

#[test]
fn committed_bodies_cannot_cross_a_rebind_or_a_failed_publication() {
    let (mut cb, sources) = passive_fixture();
    let head = input(&sources.join("cb_heads"), 0o400, b"v1 0 0\n");
    let mut rows = input(&sources.join("cb0"), 0o400, b"");
    cb.bind(OWNER, Witness::Primary(1)).unwrap();
    for seq in 1..=2 {
        writeln!(
            rows,
            "{seq} 100 ipc0 040d/3 0158{seq:04x}003248000041{}",
            "00".repeat(80)
        )
        .unwrap();
        head.write_all_at(&[b'0' + seq], 3).unwrap();
        assert_eq!(cb.collect(OWNER, 1).unwrap().unwrap().len(), 1);
        assert!(cb.watcher.has_received());
        if seq == 1 {
            let result = cb.watcher.publish_received(OWNER, |_| Err(Error::Aborted));
            assert_eq!(result, Err(Error::Aborted));
            cb.publish_observation(OWNER).unwrap();
            assert!(cb.outgoing.is_empty());
        }
    }
    cb.interrupt(OWNER).unwrap();
    assert!(!cb.busy());
    cb.bind(NEXT, Witness::Primary(2)).unwrap();
    assert_eq!(cb.publish_observation(OWNER), Err(Error::Stale));
    cb.publish_observation(NEXT).unwrap();
    assert!(cb.messages.paths().is_empty());
    assert!(cb.outgoing.is_empty());
    cb.interrupt(NEXT).unwrap();
}

#[test]
fn expired_desktop_permission_leaves_the_received_object_alone() {
    let (mut cb, sources) = passive_fixture();
    let head = input(&sources.join("cb_heads"), 0o400, b"v1 0 0\n");
    cb.bind(OWNER, Witness::Primary(1)).unwrap();
    let line = format!(
        "1 101 ipc0 040d/3 01580001111c48000041{}\n",
        "00".repeat(80)
    );
    input(&sources.join("cb0"), 0o400, line.as_bytes());
    head.write_all_at(b"1", 3).unwrap();
    let keys = cb.collect(OWNER, 1).unwrap().unwrap();
    assert_eq!(keys.len(), 1);
    cb.publish_observation(OWNER).unwrap();
    let paths = cb.messages.paths();
    assert_eq!(paths.len(), 1);
    assert_eq!(cb.outgoing.len(), 2);
    cb.outgoing.clear();
    let expiry = cb.deadline_ns().unwrap();
    let completed = cb.watcher.poll(expiry).unwrap();
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0].key, keys[0]);
    assert_eq!(completed[0].outcome, a22x_cb_watcher::Outcome::Rejected);
    assert!(!cb.busy());
    cb.publish_observation(OWNER).unwrap();
    assert!(cb.outgoing.is_empty());
    assert_eq!(cb.messages.paths(), paths);
    assert_eq!(cb.messages.entries[0].text.as_deref(), Some("A"));
}
