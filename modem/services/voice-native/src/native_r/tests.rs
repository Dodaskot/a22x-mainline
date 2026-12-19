// SPDX-License-Identifier: GPL-2.0-or-later
//! Synthetic wire values only. No connection, process, file or environment.
use super::*;
use std::cell::Cell;

fn path(prefix: &str, id: &str) -> Object {
    Object::new(format!("{prefix}{id}")).unwrap()
}

fn message(s: &Snapshot, version: u32) -> Message {
    Message::new_signal("/fixture", AUTHORITY, "Fixture")
        .unwrap()
        .append3(
            version,
            Dict::new(s.lines.clone()),
            Dict::new(s.children.clone()),
        )
}

#[test]
fn idle_sim_needs_exact_empty_object_path_array() {
    use dbus::arg::Variant;
    let msg = || Message::new_signal("/fixture", AUTHORITY, "Fixture").unwrap();
    let empty = msg().append1(Variant(Vec::<Object>::new()));
    assert!(read_calls(&empty).unwrap().is_empty());
    assert!(read_calls(&empty.append1(0_u32)).is_err());
    assert!(read_calls(&msg().append1(Variant(Vec::<u32>::new()))).is_err());
    assert!(read_calls(&msg().append1(Vec::<Object>::new())).is_err());
    assert_eq!(
        read_calls(&msg().append1(Variant(vec![path(CALL, "4294967297")]))).unwrap(),
        vec![path(CALL, "4294967297")]
    );
}

fn active(slot: usize) -> Snapshot {
    Snapshot {
        lines: (0..2)
            .map(|i| {
                (
                    MODEMS[i].into(),
                    (SIMS[i].into(), i as u32 + 1, 21 + i as u64, 0x47),
                )
            })
            .collect(),
        children: vec![(
            path(CALL, "18446744073709551615"),
            (slot as u32 + 1, 21 + slot as u64, false),
        )],
    }
}

struct Fake {
    before: Snapshot,
    after: Snapshot,
    calls: [Vec<Object>; 2],
    state: i32,
    output: &'static str,
    missing: &'static str,
    changed: Option<usize>,
    owners: Cell<usize>,
    reads: Cell<usize>,
    slots: Cell<u32>,
}
impl Fake {
    fn new(index: usize) -> Self {
        let before = active(index);
        let mut calls = [vec![], vec![]];
        calls[index].push(before.children[0].0.clone());
        Self {
            after: before.clone(),
            before,
            calls,
            state: 4,
            output: "",
            missing: "",
            changed: None,
            owners: Cell::new(0),
            reads: Cell::new(0),
            slots: Cell::new(0),
        }
    }
}
impl Probe for Fake {
    fn owned(&self) -> Result<()> {
        let i = self.owners.get();
        self.owners.set(i + 1);
        if self.changed == Some(i) {
            return Err(invalid("changed owner"));
        }
        Ok(())
    }
    fn snapshot(&self) -> Result<Snapshot> {
        let i = self.reads.get();
        self.reads.set(i + 1);
        Snapshot::read(&message(if i == 0 { &self.before } else { &self.after }, 1))
    }
    fn calls(&self, modem: &str) -> Result<Vec<Object>> {
        let index = MODEMS.iter().position(|m| *m == modem).unwrap();
        self.slots.set(self.slots.get() | 1 << index);
        Ok(self.calls[index].clone())
    }
    fn state(&self, call: &str) -> Result<i32> {
        assert_eq!(call, &*self.before.children[0].0);
        Ok(self.state)
    }
    fn audio(&self, key: &str) -> Result<bool> {
        if self.missing == key {
            return Err(invalid("missing property"));
        }
        Ok(self.output == key)
    }
    fn proximity(&self, key: &str) -> Result<bool> {
        Ok(self.missing != key)
    }
}

#[test]
fn either_sim_only_with_exact_voice_roster() {
    for index in 0..2 {
        let mut f = Fake::new(index);
        f.after.lines.reverse();
        assert!(requested(&f).unwrap());
        assert_eq!((f.slots.get(), f.owners.get(), f.reads.get()), (3, 2, 2));
        let mut f = Fake::new(index);
        f.before.lines.remove(1 - index);
        f.after = f.before.clone();
        assert!(requested(&f).unwrap());
        assert_eq!(f.slots.get(), 1 << index);
        let mut f = Fake::new(index);
        f.calls[1 - index] = f.calls[index].clone();
        assert!(!requested(&f).unwrap());
        let mut f = Fake::new(index);
        f.calls[index].clear();
        assert!(!requested(&f).unwrap());
    }
}

#[test]
fn owner_before_and_after_snapshot_is_required() {
    for check in [0, 1] {
        let mut f = Fake::new(1);
        f.changed = Some(check);
        assert!(requested(&f).is_err());
        assert_eq!(f.owners.get(), check + 1);
        assert_eq!(f.reads.get(), 2 * check);
    }
    let mut f = Fake::new(0);
    f.state = 7;
    f.changed = Some(1);
    assert!(requested(&f).is_err());
}

#[test]
fn generation_pending_and_second_call_revoke_permission() {
    for index in 0..2 {
        let mut f = Fake::new(index);
        f.after.lines[index].1 .2 += 1;
        f.after.children[0].1 .1 += 1;
        assert!(!requested(&f).unwrap());
        let mut f = Fake::new(index);
        f.before.children[0].1 .2 = true;
        assert!(!requested(&f).unwrap());
        let mut f = Fake::new(index);
        f.before.lines[index].1 .3 &= !(1 | 64);
        assert!(!requested(&f).unwrap());
        let mut f = Fake::new(index);
        f.after.children[0].1 .2 = true;
        assert!(!requested(&f).unwrap());
        let mut f = Fake::new(index);
        f.before
            .children
            .push((path(CALL, "4294967297"), (2, 22, false)));
        assert!(!requested(&f).unwrap());
        let mut f = Fake::new(index);
        f.before
            .children
            .push((path(SMS, "4294967297"), (2, 22, false)));
        f.after = f.before.clone();
        f.after.children.reverse();
        assert!(requested(&f).unwrap());
    }
}

#[test]
fn only_active_local_receiver_with_both_proximity_fields() {
    for state in [-1, 0, 1, 2, 3, 5, 6, 7, 8] {
        let mut f = Fake::new(1);
        f.state = state;
        assert!(!requested(&f).unwrap());
    }
    for key in [
        "Speaker",
        "BluetoothRequested",
        "BluetoothActive",
        "BluetoothBlocked",
    ] {
        let mut f = Fake::new(0);
        f.output = key;
        assert!(!requested(&f).unwrap());
        let mut f = Fake::new(0);
        f.missing = key;
        assert!(requested(&f).is_err());
    }
    for key in ["HasProximity", "ProximityNear"] {
        let mut f = Fake::new(1);
        f.missing = key;
        assert!(!requested(&f).unwrap());
    }
}

#[test]
fn authority_rejects_bad_types_counts_and_duplicate_keys() {
    let mut s = active(0);
    assert!(Snapshot::read(&message(&s, 2)).is_err());
    assert!(Snapshot::read(&message(&s, 1).append1(42u32)).is_err());
    let wrong = Message::new_signal("/fixture", AUTHORITY, "Fixture")
        .unwrap()
        .append3(1u32, Dict::new(s.lines.clone()), Vec::<u32>::new());
    assert!(Snapshot::read(&wrong).is_err());
    s.lines[1] = s.lines[0].clone();
    assert!(Snapshot::read(&message(&s, 1)).is_err());
    let mut s = active(1);
    s.children.push(s.children[0].clone());
    assert!(Snapshot::read(&message(&s, 1)).is_err());
    let mut s = active(0);
    s.children.extend((1..=MAX_OBJECTS).map(|i| {
        (
            path(SMS, &((1u64 << 32) + i as u64).to_string()),
            (1, 21, false),
        )
    }));
    assert!(Snapshot::read(&message(&s, 1)).is_err());
}

#[test]
fn authority_rejects_invalid_slot_generation_flags_and_paths() {
    for raw in [
        "0",
        "01",
        "4294967295",
        "4294967296",
        "0004294967297",
        "x",
        "18446744073709551616",
    ] {
        let mut s = active(0);
        s.children[0].0 = path(CALL, raw);
        assert!(Snapshot::read(&message(&s, 1)).is_err());
    }
    for flags in [128, 64, 8] {
        let mut s = active(0);
        s.lines[0].1 .3 = flags;
        assert!(Snapshot::read(&message(&s, 1)).is_err());
    }
    for edit in 0..7 {
        let mut s = active(1);
        match edit {
            0 => s.lines[0].1 .0 = SIMS[1].into(),
            1 => s.lines[0].1 .1 = 0,
            2 => s.lines[1].1 .2 = 0,
            3 => s.children[0].1 .0 = 1,
            4 => s.children[0].1 .1 += 1,
            5 => s.lines[0].0 = OTHER.into(),
            _ => s.lines.iter_mut().for_each(|l| l.1 .3 |= 8),
        }
        assert!(Snapshot::read(&message(&s, 1)).is_err());
    }
}
