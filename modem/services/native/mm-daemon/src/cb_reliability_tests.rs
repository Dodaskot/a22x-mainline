//! No bus, helper execution or waiting. Exercise the passive service path.
use super::tests::{input, passive_fixture, OWNER};
use super::*;
use std::io::Write;
use std::os::unix::fs::FileExt;

#[test]
fn last_durable_serial_withdraws_only_cell_and_never_reuses_a_receipt() {
    // A valid empty v1 receipt file with one remaining serial. Exercise
    // the real decoder, durable reservation, and refusal of the next batch.
    let mut bytes = b"A22CB001".to_vec();
    for word in [1, 1, u64::MAX - 1, 1, 0, 0, 0, 0, 0] {
        bytes.extend(word.to_le_bytes());
    }
    let mut crc = u32::MAX;
    for &byte in &bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ if crc & 1 == 1 { 0xedb88320 } else { 0 };
        }
    }
    bytes.extend((!crc).to_le_bytes());
    let (mut cb, sources) = super::tests::passive_with_receipts(Some(&bytes));
    let receipts = sources.parent().unwrap().join("journal/receipts");
    let head = input(&sources.join("cb_heads"), 0o400, b"v1 0 0\n");
    let mut rows = input(&sources.join("cb0"), 0o400, b"");
    cb.bind(OWNER, Witness::Primary(1)).unwrap();
    writeln!(
        rows,
        "1 101 ipc0 040d/3 01580001003248000041{}",
        "00".repeat(80)
    )
    .unwrap();
    head.write_all_at(b"1", 3).unwrap();
    let keys = cb.collect(OWNER, 1).unwrap().unwrap();
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0].serial, u64::MAX);
    cb.publish_observation(OWNER).unwrap();
    let path = cb.messages.paths().pop().unwrap();
    let last = std::fs::read(&receipts).unwrap();
    assert_eq!(cb.take_events(AdmissionState::Live, Some(OWNER)).len(), 2);

    writeln!(
        rows,
        "2 101 ipc0 040d/3 01580002003248000042{}",
        "00".repeat(80)
    )
    .unwrap();
    head.write_all_at(b"2", 3).unwrap();
    assert!(cb.collect(OWNER, 1).unwrap().is_none());
    assert!(cb.exhausted);
    assert!(!cb.active(AdmissionState::Live, Some(OWNER)));
    assert!(cb.messages.paths().is_empty());
    assert!(matches!(
        cb.watcher.message(keys[0], now().unwrap()),
        Err(Error::Stale)
    ));
    let events = cb.take_events(AdmissionState::Live, Some(OWNER));
    assert_eq!(events.len(), 3);
    assert_eq!(events[0].member().as_deref(), Some("PropertiesChanged"));
    assert_eq!(events[1].member().as_deref(), Some("Deleted"));
    assert_eq!(events[1].read1::<ObjectPath>().unwrap(), path);
    assert_eq!(events[2].member().as_deref(), Some("InterfacesRemoved"));
    let (node, names) = events[2].read2::<ObjectPath, Vec<String>>().unwrap();
    assert_eq!(node, modem(Slot::One));
    assert_eq!(names, [CELL]);
    assert!(!cb.busy());
    assert_eq!(cb.deadline_ns(), None);
    assert!(cb.watcher.poll(now().unwrap()).unwrap().is_empty());
    cb.interrupt(OWNER).unwrap();
    let next = Binding {
        generation: 2,
        ..OWNER
    };
    cb.bind(next, Witness::Primary(2)).unwrap();
    assert!(!cb.active(AdmissionState::Live, Some(next)));
    assert!(cb.take_events(AdmissionState::Live, Some(next)).is_empty());
    assert_eq!(std::fs::read(&receipts).unwrap(), last);
}

#[test]
fn late_card_change_rejects_even_the_unissued_tail_and_allows_only_new_input() {
    let (mut cb, sources) = passive_fixture();
    let head = input(&sources.join("cb_heads"), 0o400, b"v1 0 0\n");
    let mut rows = input(&sources.join("cb0"), 0o400, b"");
    cb.bind(OWNER, Witness::Primary(1)).unwrap();
    for seq in 1..=6 {
        writeln!(
            rows,
            "{seq} 101 ipc0 040d/3 0158{seq:04x}003248000041{}",
            "00".repeat(80)
        )
        .unwrap();
    }
    head.write_all_at(b"6", 3).unwrap();
    let offered = cb.collect(OWNER, 1).unwrap().unwrap();
    assert_eq!(offered.len(), 4);
    assert!(cb.watcher.has_received());
    assert_eq!(
        cb.confirm(OWNER, Err(Error::Protocol)),
        Err(Error::Protocol)
    );
    assert!(!cb.confirm(OWNER, Err(Error::Stale)).unwrap());
    assert!(!cb.watcher.has_received());
    assert!(matches!(
        cb.watcher.message(offered[0], now().unwrap()),
        Err(Error::Stale)
    ));
    assert!(cb.messages.paths().is_empty() && cb.outgoing.is_empty());

    // The next poll retires four. The fresh body is independently visible
    // but no key may be offered out of order ahead of the other two.
    writeln!(
        rows,
        "7 101 ipc0 040d/3 01580007003248000042{}",
        "00".repeat(80)
    )
    .unwrap();
    head.write_all_at(b"7", 3).unwrap();
    assert!(cb.collect(OWNER, 1).unwrap().unwrap().is_empty());
    assert!(cb.confirm(OWNER, Ok(())).unwrap());
    cb.publish_observation(OWNER).unwrap();
    assert_eq!(cb.messages.entries.len(), 1);
    assert_eq!(cb.messages.entries[0].id, (7, 50));
    assert_eq!(cb.messages.entries[0].text.as_deref(), Some("B"));
    assert_eq!(cb.outgoing.len(), 2);
    cb.outgoing.clear();
    let next = cb.collect(OWNER, 1).unwrap().unwrap();
    assert_eq!(next.len(), 1);
    assert_eq!(
        cb.watcher.message(next[0], now().unwrap()).unwrap().text,
        "B"
    );
    cb.publish_observation(OWNER).unwrap();
    assert!(cb.outgoing.is_empty());
    // A later refusal at the handoff does not retract the committed CBM.
    assert!(!cb.confirm(OWNER, Err(Error::WrongState)).unwrap());
    let done = cb.watcher.poll(now().unwrap()).unwrap();
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].key, next[0]);
    assert_eq!(done[0].outcome, a22x_cb_watcher::Outcome::Rejected);
    assert!(cb.collect(OWNER, 1).unwrap().unwrap().is_empty());
    cb.publish_observation(OWNER).unwrap();
    assert!(cb.collect(OWNER, 1).unwrap().is_none());
    assert_eq!(cb.messages.entries.len(), 1);
    assert!(!cb.busy());
    cb.interrupt(OWNER).unwrap();
}

#[test]
fn refused_partial_is_reconciled_without_reissuing_a_withdrawn_generation() {
    let (mut cb, sources) = passive_fixture();
    let head = input(&sources.join("cb_heads"), 0o400, b"v1 0 0\n");
    cb.bind(OWNER, Witness::Primary(1)).unwrap();
    let line = format!(
        "1 101 ipc0 040d/3 01580007111c48220042{}\n",
        "00".repeat(80)
    );
    input(&sources.join("cb0"), 0o400, line.as_bytes());
    head.write_all_at(b"1", 3).unwrap();
    assert!(cb.collect(OWNER, 1).unwrap().unwrap().is_empty());
    assert!(!cb.confirm(OWNER, Err(Error::Stale)).unwrap());
    assert!(cb.outgoing.is_empty());
    assert!(cb.collect(OWNER, 1).unwrap().unwrap().is_empty());
    assert!(cb.confirm(OWNER, Ok(())).unwrap());
    cb.publish_observation(OWNER).unwrap();
    assert_eq!(cb.messages.paths().len(), 1);
    assert!(cb.collect(OWNER, 1).unwrap().is_none());
    cb.interrupt(OWNER).unwrap();
    let next = Binding {
        generation: 2,
        ..OWNER
    };
    cb.bind(next, Witness::Primary(2)).unwrap();
    assert!(!cb.confirm(OWNER, Ok(())).unwrap());
    assert!(!cb.confirm(OWNER, Err(Error::Stale)).unwrap());
    assert!(cb.confirm(next, Ok(())).unwrap());
    assert!(cb.collect(next, 1).unwrap().is_none());
    assert!(cb.messages.paths().is_empty());
    cb.interrupt(next).unwrap();
}

#[test]
fn last_path_preserves_completed_objects_and_in_place_completions() {
    let mut cat = Catalogue::new(u32::MAX);
    cat.next = u64::MAX - 2;
    let mut out = Vec::new();
    cat.publish((1, 50), Some("old".into()), &mut out).unwrap();
    cat.publish((2, 50), None, &mut out).unwrap();
    let paths = cat.paths();
    assert_eq!(cat.next, u64::MAX);
    out.clear();
    assert_eq!(
        cat.publish((1, 50), Some("new".into()), &mut out),
        Err(Error::TooMany)
    );
    cat.project((3, 50), Some("extra".into()), &mut out)
        .unwrap();
    cat.reconcile(&[(2, 50), (4, 50)], |_| false, &mut out)
        .unwrap();
    assert!(out.is_empty());
    assert_eq!(cat.paths(), paths);
    assert_eq!(cat.entries[0].text.as_deref(), Some("old"));
    cat.project((2, 50), Some("done".into()), &mut out).unwrap();
    assert_eq!(cat.paths(), paths);
    assert_eq!(cat.entries[1].text.as_deref(), Some("done"));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].path().as_deref(), Some(&*paths[1]));
    assert_eq!(out[0].member().as_deref(), Some("PropertiesChanged"));
}

#[test]
fn full_catalogue_never_evicts_a_receiving_path_to_make_room() {
    let mut cat = Catalogue::new(1);
    let mut out = Vec::new();
    for i in 1..=LIMIT {
        cat.publish((i as u16, 50), None, &mut out).unwrap();
        out.clear();
    }
    let paths = cat.paths();
    cat.project((0, 50), Some("extra".into()), &mut out)
        .unwrap();
    assert!(out.is_empty());
    assert_eq!(cat.paths(), paths);
    cat.project((3, 50), Some("done".into()), &mut out).unwrap();
    assert_eq!(cat.paths(), paths);
    out.clear();
    cat.project((0, 50), Some("extra".into()), &mut out)
        .unwrap();
    assert_eq!(cat.entries.len(), LIMIT);
    assert!(!cat.paths().contains(&paths[2]));
    assert_eq!(cat.entries.last().unwrap().id, (0, 50));
    assert_eq!(out.len(), 4);
    assert_eq!(out[1].member().as_deref(), Some("Deleted"));
    assert_eq!(out[3].member().as_deref(), Some("Added"));
}
