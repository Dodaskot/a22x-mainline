use a22x_profile_policy::{CALL_NS, READ_NS};
use a22x_profile_settings::*;

fn operation(slot: Slot, serial: u64) -> Operation {
    Operation {
        binding: Binding {
            generation: 1,
            slot,
        },
        serial,
    }
}

fn modem(slot: Slot) -> Modem<'static> {
    Modem {
        device_id: DEVICE_IDS[slot as usize],
        sim_id: "",
        sim_operator: "00101",
        network: "",
    }
}

#[test]
fn start_checks_live_generation_and_real_device_name_before_any_io() {
    for slot in Slot::ALL {
        let mut settings = Settings::default();
        let op = operation(slot, 1);
        let m = modem(slot);
        assert_eq!(settings.start(op, 0, m, false), Err(Error::Stale));
        assert_eq!(
            settings.bind(Binding {
                slot,
                generation: 0
            }),
            Err(Error::Stale)
        );
        settings.bind(op.binding).unwrap();
        assert_eq!(
            settings.start(operation(slot, 0), 0, m, false),
            Err(Error::InvalidArgs)
        );
        assert_eq!(
            settings.start(op, u64::MAX - READ_NS + 1, m, false),
            Err(Error::Timeout)
        );
        for other in [
            Modem { device_id: "", ..m },
            Modem {
                sim_operator: "",
                ..m
            },
            Modem {
                sim_operator: "0010",
                ..m
            },
            Modem {
                sim_id: PORTS[slot as usize],
                ..m
            },
            Modem {
                sim_id: "nonempty",
                ..m
            },
            modem(Slot::ALL[1 - slot as usize]),
        ] {
            assert_eq!(settings.start(op, 0, other, false), Err(Error::InvalidArgs));
            assert!(settings.deadline_ns().is_none());
        }
        settings.start(op, 0, m, false).unwrap();
        assert_eq!(
            settings.start(operation(slot, 2), 1, m, false),
            Err(Error::InProgress)
        );
        settings.cancel(op);
        assert_eq!(settings.start(op, 1, m, false), Err(Error::Stale));
        settings.start(operation(slot, 2), 1, m, false).unwrap();
        settings.cancel(op);
        assert_eq!(settings.deadline_ns(), Some(CALL_NS + 1));
        settings.interrupt(op.binding);
        assert!(settings.expire(CALL_NS + 1).is_empty());
        assert_eq!(settings.bind(op.binding), Err(Error::Stale));
        assert_eq!(
            settings.start(operation(slot, 3), 2, m, false),
            Err(Error::Stale)
        );
    }
}

#[test]
fn timeout_and_clock_regression_are_independent_and_terminal() {
    let mut settings = Settings::default();
    let ops = Slot::ALL.map(|s| operation(s, 4));
    for (i, op) in ops.iter().copied().enumerate() {
        settings.bind(op.binding).unwrap();
        settings
            .start(op, 1 + i as u64, modem(op.binding.slot), false)
            .unwrap();
    }
    assert_eq!(settings.deadline_ns(), Some(CALL_NS + 1));
    assert!(settings.expire(CALL_NS).is_empty());
    let done = settings.expire(CALL_NS + 1);
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].op, ops[0]);
    assert_eq!(done[0].result.as_ref().err(), Some(&Error::Timeout));
    assert_eq!(settings.deadline_ns(), Some(CALL_NS + 2));
    let done = settings.expire(CALL_NS);
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].op, ops[1]);
    assert_eq!(done[0].result.as_ref().err(), Some(&Error::Stale));
    assert!(settings.expire(u64::MAX).is_empty());
    assert!(settings.deadline_ns().is_none());
}
