use super::super::ims_pump::Journal as _;
use super::*;
use a22x_ims_runtime::{Key, Space};

fn request(slot: Slot, generation: u64, serial: u64, kind: Kind) -> Attempt {
    Attempt {
        binding: Binding { slot, generation },
        serial,
        kind,
    }
}
fn marker(a: Attempt) -> Marker {
    Marker::fixture(0x1_0000_0000 + a.serial, a.binding, a.serial, 0)
}
fn receipt(a: Attempt, delivery: Delivery) -> Receipt {
    Receipt {
        key: Key {
            binding: a.binding,
            serial: 3,
        },
        serial: Some(a.serial),
        delivery,
    }
}
fn attached(slot: Slot) -> Journal {
    let a = request(slot, 3, 10, Kind::Attach);
    let mut j = Journal::default();
    j.expect(a, marker(a)).unwrap();
    j.admit(a).unwrap();
    j.finish(a, Ok(None));
    assert!(j.idle());
    j
}
fn complete(r: Receipt) -> Completion {
    Completion {
        worker_epoch: 10,
        operation: Operation::Pipe(r.key),
        serial: r.serial,
        result: ResultOf::Pipe(r.delivery),
    }
}
#[test]
fn reservations_precede_writes_and_outlive_a_local_rejection() {
    for slot in Slot::ALL {
        let a = request(slot, 3, 11, Kind::Ussi);
        let mut j = attached(slot);
        let m = marker(a);
        assert!(j.admit(a).is_err());
        assert!(j.bind(12, m).is_err());
        assert!(j
            .bind(a.serial, Marker::fixture(m.tag, a.binding, a.serial, 2))
            .is_err());
        assert!(j
            .bind(a.serial, marker(request(slot, 2, 11, Kind::Ussi)))
            .is_err());
        assert!(j.idle());
        j.bind(a.serial, m).unwrap();
        assert!(!j.idle());
        assert!(j
            .admit(Attempt {
                kind: Kind::Dial,
                ..a
            })
            .is_err());
        assert!(j.admit(Attempt { serial: 12, ..a }).is_err());
        assert!(j.admit(request(slot, 4, 11, Kind::Ussi)).is_err());
        assert!(j.cancel_unissued(12, m).is_err());
        j.admit(a).unwrap();
        assert!(j.admit(a).is_err());
        assert!(j.cancel_unissued(a.serial, m).is_err());
        j.finish(a, Err(Error::WrongState));
        j.cancel_unissued(a.serial, m).unwrap();
        assert!(j.idle());
        assert!(j.cancel_unissued(a.serial, m).is_err());
        assert!(j.bind(a.serial, m).is_err());
        let next = request(slot, 3, 12, Kind::Ussi);
        j.bind(12, marker(next)).unwrap();
        j.cancel_unissued(12, marker(next)).unwrap();
        assert!(j.idle());
        assert!(j.bind(12, marker(next)).is_err());
    }
}

#[test]
fn every_completion_has_one_owner_one_worker_and_one_receipt() {
    for slot in Slot::ALL {
        for delivery in [Delivery::Written, Delivery::Unknown] {
            for change in 0..=7 {
                let mut j = attached(slot);
                let a = request(slot, 3, 11, Kind::Ussi);
                let r = receipt(a, delivery);
                j.bind(a.serial, marker(a)).unwrap();
                j.admit(a).unwrap();
                j.finish(a, Ok(Some(r)));
                assert!(j.holds(a.binding));
                let mut c = complete(r);
                match change {
                    0 => (),
                    1 => c.worker_epoch = 9,
                    2 => c.serial = None,
                    3 => c.serial = Some(3),
                    4 => c.operation = Operation::Dispatch(r.key),
                    5 => c.operation = Operation::Pipe(Key { serial: 4, ..r.key }),
                    6 => {
                        c.operation = Operation::Pipe(Key {
                            binding: Binding {
                                generation: 4,
                                ..a.binding
                            },
                            ..r.key
                        })
                    }
                    7 => c.result = ResultOf::Unknown,
                    _ => unreachable!(),
                }
                j.complete(c);
                j.doubts(&[]);
                j.complete(complete(r));
                let success = change == 0 && delivery == Delivery::Written;
                assert_eq!(j.idle(), success);
                assert!(j.cancel_unissued(a.serial, marker(a)).is_err());
                assert!(j.bind(a.serial, marker(a)).is_err());
                let b = request(slot, 3, 12, Kind::Ussi);
                assert_eq!(j.bind(b.serial, marker(b)).is_ok(), success);
            }
        }
    }
}

#[test]
fn missing_or_foreign_receipt_cannot_be_cancelled_as_unwritten() {
    let a = request(Slot::One, 3, 11, Kind::Ussi);
    for change in 0..=5 {
        let mut j = attached(a.binding.slot);
        j.bind(11, marker(a)).unwrap();
        j.admit(a).unwrap();
        let mut r = receipt(a, Delivery::Written);
        match change {
            0 => r.key.binding.slot = Slot::Two,
            1 => r.key.binding.generation += 1,
            2 => r.key.serial = 0,
            3 => r.serial = None,
            4 => r.serial = Some(12),
            5 => (),
            _ => unreachable!(),
        }
        j.finish(a, Ok((change != 5).then_some(r)));
        assert!(j.holds(a.binding));
        assert!(j.cancel_unissued(11, marker(a)).is_err());
        assert!(!j.idle());
    }
}

#[test]
fn holes_in_the_other_slot_never_authorize_an_old_generation() {
    let mut j = attached(Slot::One);
    let a = request(Slot::One, 3, 11, Kind::Ussi);
    let b = request(Slot::Two, 1, 12, Kind::Attach);
    let key = receipt(a, Delivery::Written).key;
    j.doubts(&[Doubt {
        key,
        space: Space::Dispatch,
        serial: None,
    }]);
    assert!(j.holds(a.binding));
    assert!(!j.holds(b.binding));
    assert!(j.bind(11, marker(a)).is_err());
    j.expect(b, marker(b)).unwrap();
    j.admit(b).unwrap();
    j.finish(b, Ok(None));
    assert!(!j.idle());
    j.doubts(&[]);
    assert!(j.idle());
    let replaced = request(Slot::One, 4, 13, Kind::Attach);
    j.expect(replaced, marker(replaced)).unwrap();
    j.admit(replaced).unwrap();
    j.finish(replaced, Ok(None));
    let stale = request(Slot::One, 3, 14, Kind::Ussi);
    assert_eq!(j.bind(14, marker(stale)), Err(Error::Stale));
}
