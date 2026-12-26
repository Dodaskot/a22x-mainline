use super::*;
#[path = "../support/mod.rs"]
mod support;
use support::*;

const A: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};
const B: Binding = Binding {
    slot: Slot::Two,
    generation: 2,
};
const IO: Operation = Operation {
    binding: B,
    serial: 8,
};
const T: u64 = 500_000_000;

fn files(f: &Fixture) -> Files {
    bound_files(f, Some(f.dir("interface")))
}

fn bound_files(f: &Fixture, interface: Option<File>) -> Files {
    let mut files = Files::open(Config {
        sms: f.dir("sms"),
        interface,
        settings: f.dir("settings"),
        markers: f.dir("markers"),
    })
    .unwrap();
    files.bind(A).unwrap();
    files.bind(B).unwrap();
    files
}

fn switch(snapshot: &Snapshot, serial: u64) -> Effect<'static> {
    Effect::Switch {
        op: Operation { binding: B, serial },
        from: snapshot.lane.unwrap(),
        apn: Some(Apn::new(6, "fixture", "", "").unwrap()),
    }
}

fn store() -> Effect<'static> {
    Effect::Store(Store {
        op: Operation {
            binding: B,
            serial: 1,
        },
        selected: Slot::Two,
    })
}

#[test]
fn first_interface_requires_a_fresh_snapshot_and_keeps_both_bindings() {
    let f = Fixture::new();
    f.write("settings/data-sim", "1\n");
    let mut files = bound_files(&f, None);
    let before = files.snapshot(T, T).unwrap();
    assert_eq!(before.owner, Some(Slot::One));
    assert!(before.session.is_none());

    files.replace_interface(Some(f.dir("interface"))).unwrap();
    assert_eq!(files.current(A), Ok(()));
    assert_eq!(files.current(B), Ok(()));
    assert_eq!(
        files.apply_with(IO, (T, T), store(), &before, |_, _| panic!()),
        Err(Error::Stale)
    );
    assert!(files.uncertain().is_none());
    let mut after = files.snapshot(T, T).unwrap();
    assert!(after.session.take().unwrap().ipv4.is_some());
    assert!(after == before);
    assert_eq!(
        files.bind(Binding { generation: 1, ..B }),
        Err(Error::Stale)
    );
}

#[test]
fn short_or_failed_lane_write_blocks_both_lines_and_replay() {
    let f = Fixture::new();
    f.write("settings/data-sim", "2\n");
    let mut files = files(&f);
    let s = files.snapshot(T, T).unwrap();
    let mut writes = 0;
    let out = files
        .apply_with(IO, (T, T), switch(&s, 1), &s, |_, _| {
            writes += 1;
            Err(Error::Io)
        })
        .unwrap();
    assert_eq!((writes, out), (1, Outcome::Unknown));
    assert_eq!(files.uncertain(), Some(IO));
    assert_eq!(
        files.reconcile(IO, Outcome::Rejected, &s),
        Err(Error::Stale)
    );
    let now = files.snapshot(T, T).unwrap();
    let other = Effect::Store(Store {
        op: Operation {
            binding: A,
            serial: 2,
        },
        selected: Slot::One,
    });
    assert_eq!(files.apply(A, 9, T, T, other, &now), Err(Error::Uncertain));
    assert_eq!(
        files.reconcile(IO, Outcome::Unknown, &now),
        Err(Error::Stale)
    );
    assert_eq!(
        files.reconcile(IO, Outcome::Confirmed, &now),
        Err(Error::Changed)
    );
    files.reconcile(IO, Outcome::Rejected, &now).unwrap();
    let now = files.snapshot(T, T).unwrap();
    assert_eq!(
        files.apply(B, 9, T, T, switch(&now, 1), &now),
        Err(Error::Stale)
    );
    assert_eq!(
        files.apply(B, 8, T, T, switch(&now, 2), &now),
        Err(Error::Stale)
    );
}

#[test]
fn uncertain_switch_needs_fresh_settled_counter_and_exact_token() {
    let f = Fixture::new();
    f.write("settings/data-sim", "2\n");
    let mut files = files(&f);
    let s = files.snapshot(T, T).unwrap();
    files
        .apply_with(IO, (T, T), switch(&s, 1), &s, |_, _| Err(Error::Io))
        .unwrap();
    files.interrupt(B).unwrap();
    assert_eq!(files.uncertain(), Some(IO));
    let lane = LANE.replace("lane=0", "lane=1");
    f.write("sms/data_lane", &lane);
    let same = files.snapshot(T, T).unwrap();
    assert_eq!(
        files.reconcile(IO, Outcome::Confirmed, &same),
        Err(Error::Changed)
    );
    f.write("sms/data_lane", lane.replace("switches=7", "switches=8"));
    let now = files.snapshot(T, T).unwrap();
    assert_eq!(
        files.reconcile(Operation { binding: A, ..IO }, Outcome::Confirmed, &now),
        Err(Error::Stale)
    );
    files.reconcile(IO, Outcome::Confirmed, &now).unwrap();
    assert!(files.uncertain().is_none());
    assert_eq!(files.bind(B), Err(Error::Stale));
}

#[test]
fn interrupted_store_leaves_only_its_staged_file_and_holds_barrier() {
    let f = Fixture::new();
    let mut files = files(&f);
    let s = files.snapshot(T, T).unwrap();
    let out = files
        .apply_with(IO, (T, T), store(), &s, |file, bytes| {
            write_once(file, &bytes[..1])?;
            Err(Error::Io)
        })
        .unwrap();
    assert_eq!(out, Outcome::Unknown);
    assert_eq!(files.uncertain(), Some(IO));
    assert!(f.0.join("settings/data-sim.new").exists());
    assert!(!f.0.join("settings/data-sim").exists());
    let now = files.snapshot(T, T).unwrap();
    assert_eq!(
        files.reconcile(IO, Outcome::Rejected, &now),
        Err(Error::Changed)
    );
    std::fs::remove_file(f.0.join("settings/data-sim.new")).unwrap();
    let now = files.snapshot(T, T).unwrap();
    files.reconcile(IO, Outcome::Rejected, &now).unwrap();
    assert!(files.uncertain().is_none());
}

#[test]
fn another_choice_during_store_is_never_overwritten() {
    let f = Fixture::new();
    let mut files = files(&f);
    let s = files.snapshot(T, T).unwrap();
    let out = files
        .apply_with(IO, (T, T), store(), &s, |file, bytes| {
            write_once(file, bytes)?;
            f.write("settings/data-sim", "1\n");
            Ok(())
        })
        .unwrap();
    assert_eq!(out, Outcome::Unknown);
    assert!(std::fs::read(f.0.join("settings/data-sim")).unwrap() == b"1\n");
    std::fs::remove_file(f.0.join("settings/data-sim.new")).unwrap();
    let now = files.snapshot(T, T).unwrap();
    assert_eq!(
        files.reconcile(IO, Outcome::Rejected, &now),
        Err(Error::Changed)
    );
    files.owner_lost();
    assert_eq!(files.uncertain(), Some(IO));
    assert_eq!(
        files.reconcile(IO, Outcome::Rejected, &now),
        Err(Error::OwnerLost)
    );
}

#[test]
fn command_shapes_have_no_implicit_slot_or_extra_newline() {
    for (n, u, p, expected) in [
        (2, "", "", "1 ip fixture"),
        (5, "u", "", "1 ipv6 fixture u -"),
        (6, "", "p", "1 ipv4v6 fixture - p"),
        (2, "u", "p", "1 ip fixture u p"),
    ] {
        let apn = Apn::new(n, "fixture", u, p).unwrap();
        assert!(Command::new(Slot::Two, Some(apn)).unwrap().as_bytes() == expected.as_bytes());
    }
    assert!(Command::new(Slot::One, None).unwrap().as_bytes() == b"0");
    assert!(Command::new(Slot::Two, None).is_err());
    let max = "f".repeat(99);
    assert!(Command::new(Slot::Two, Some(Apn::new(6, &max, &max, &max).unwrap())).is_ok());
}

#[test]
fn epoch_change_between_state_reads_preserves_ipv6() {
    let f = Fixture::new();
    let files = files(&f);
    let unchanged = files.sources.sample(T, T).unwrap().view;
    assert!(unchanged.session.unwrap().ipv6.is_none());
    let changed = files
        .sources
        .sample_with(T, T, || {
            f.write("sms/state", STATE.replace("t_ra=8", "t_ra=9"))
        })
        .unwrap()
        .view;
    assert!(changed.session.unwrap().ipv6.is_some());
}

#[test]
fn mixed_observations_cannot_escape_during_a_read() {
    for case in 0..5 {
        let f = Fixture::new();
        let files = files(&f);
        let sample = files.sources.sample_with(T, T, || match case {
            0 => f.write("settings/data-sim", "2"),
            1 => f.write("markers/a22x-radio-off", ""),
            2 => f.write("sms/state", STATE.replace("pdn=5", "pdn=0")),
            3 => f.write("sms/data_lane", LANE.replace("want=0", "want=1")),
            _ => f.write("interface/ifalias", "changed ::\n"),
        });
        assert_eq!(sample.err(), Some(Error::Changed));
    }
}

#[test]
fn primary_profile_rejects_empty_labels_placeholders_and_authentication() {
    let long = "x".repeat(64);
    for bad in ["-", "a.", ".a", "a..b", "-a", "a-", "a+b", "a_b", &long] {
        if let Ok(apn) = Apn::new(6, bad, "", "") {
            assert!(ReturnProfile::from_selection(&apn).is_none());
        }
    }
    for (user, pass) in [("u", ""), ("", "p"), ("u", "p")] {
        let apn = Apn::new(6, "data.test", user, pass).unwrap();
        assert!(ReturnProfile::from_selection(&apn).is_none());
    }
}

#[test]
fn primary_session_profile_requires_a_stable_feature_and_writes_once() {
    for suffix in ["", " apn0=1/10/4/1/5/7/8"] {
        for (kind, protocol) in [(2, "ip"), (5, "ipv6"), (6, "ipv4v6")] {
            let f = Fixture::new();
            f.write("settings/data-sim", "1\n");
            let row = LANE.trim().replace("lane=0", "lane=1");
            f.write("sms/data_lane", format!("{row}{suffix}\n"));
            let mut files = files(&f);
            let io = Operation { binding: A, ..IO };
            let s = files.snapshot(T, T).unwrap();
            let name = "data-1.mobile";
            let apn = Apn::new(kind, name, "", "").unwrap();
            let effect = || Effect::Return {
                op: Operation {
                    binding: A,
                    serial: 1,
                },
                from: s.lane.unwrap(),
                profile: ReturnProfile::from_selection(&apn).unwrap(),
            };
            let expected = if suffix.is_empty() {
                "0".to_string()
            } else {
                format!("0 {protocol} {name} 10/4/1/5/7/8")
            };
            let mut writes = 0;
            let result = files.apply_with(io, (T, T), effect(), &s, |_, data| {
                assert_eq!(data, expected.as_bytes());
                writes += 1;
                Ok(())
            });
            assert_eq!(result, Ok(Outcome::Confirmed));
            assert_eq!(writes, 1);
            assert_eq!(
                files.apply_with(io, (T, T), effect(), &s, |_, _| panic!()),
                Err(Error::Stale)
            );
        }
    }
}

#[test]
fn incomplete_card_pair_cannot_fall_back_to_the_legacy_command() {
    let f = Fixture::new();
    f.write("settings/data-sim", "1\n");
    let row = LANE.trim().replace("lane=0", "lane=1");
    f.write("sms/data_lane", format!("{row} apn0=1\n"));
    let mut files = files(&f);
    let s = files.snapshot(T, T).unwrap();
    let effect = Effect::Return {
        op: Operation {
            binding: A,
            serial: 1,
        },
        from: s.lane.unwrap(),
        profile: ReturnProfile::from_selection(&Apn::new(6, "example", "", "").unwrap()).unwrap(),
    };
    let io = Operation { binding: A, ..IO };
    assert_eq!(
        files.apply_with(io, (T, T), effect, &s, |_, _| panic!()),
        Err(Error::Changed)
    );
}

#[test]
fn a_conflicting_or_changed_primary_profile_feature_prevents_handoff() {
    for invalid in [
        "apn0=0",
        "apn0=",
        "apn0=2",
        "apn0=1 apn0=1",
        "apn0=1/10/4/1/5/7",
        "apn0=1/10/4/1/5/7/8/1",
        "apn0=1/10/4/6/5/7/8",
        "apn0=1/10/4/1/5/7/6",
        "apn0=1/10/4/1/5/0/8",
        "apn0=1/10/4/1/5/7/08",
        "apn0=1/10/4/1/5/7/+8",
        "apn0=1/10/4294967296/1/5/7/8",
        "apn0=1/10/4/1/5/7/18446744073709551615",
    ] {
        let f = Fixture::new();
        f.write("sms/data_lane", format!("{} {invalid}\n", LANE.trim()));
        assert_eq!(files(&f).snapshot(T, T).err(), Some(Error::Protocol));
    }
    let f = Fixture::new();
    f.write("settings/data-sim", "1\n");
    let row = LANE.trim().replace("lane=0", "lane=1");
    f.write("sms/data_lane", format!("{row} apn0=1/10/4/1/5/7/8\n"));
    let mut files = files(&f);
    let s = files.snapshot(T, T).unwrap();
    f.write("sms/data_lane", format!("{row} apn0=1/10/4/1/5/7/9\n"));
    let effect = Effect::Return {
        op: Operation {
            binding: A,
            serial: 1,
        },
        from: s.lane.unwrap(),
        profile: ReturnProfile::from_selection(&Apn::new(6, "example", "", "").unwrap()).unwrap(),
    };
    let io = Operation { binding: A, ..IO };
    assert_eq!(
        files.apply_with(io, (T, T), effect, &s, |_, _| panic!()),
        Err(Error::Changed)
    );
}

#[test]
fn explicit_primary_return_cannot_carry_an_apn_even_from_a_stable_secondary_lane() {
    let f = Fixture::new();
    f.write("settings/data-sim", "1\n");
    f.write("sms/data_lane", LANE.replace("lane=0", "lane=1"));
    let mut files = files(&f);
    let io = Operation { binding: A, ..IO };
    let s = files.snapshot(T, T).unwrap();
    assert_eq!(s.explicit, Some(Slot::One));
    assert_eq!(s.lane.unwrap().slot, Slot::Two);
    // The old PDN is still on SIM2 but the choice has changed. Neither
    // slot is entitled to those addresses during handover.
    assert!(s.owner.is_none());
    let returning = |apn| Effect::Switch {
        op: Operation {
            binding: A,
            serial: 1,
        },
        from: s.lane.unwrap(),
        apn,
    };
    let named = Apn::new(6, "fixture", "", "").unwrap();
    assert_eq!(
        files.apply_with(io, (T, T), returning(Some(named)), &s, |_, _| panic!()),
        Err(Error::InvalidIntent),
    );
    assert!(files.uncertain().is_none());
    // Positive control with identical evidence. Accepting this one byte
    // cannot tell the driver which named HOME profile to install.
    let fresh = files.snapshot(T, T).unwrap();
    assert!(s == fresh);
    let mut writes = 0;
    let sent = files.apply_with(io, (T, T), returning(None), &fresh, |_, command| {
        assert_eq!(command, b"0");
        writes += 1;
        Ok(())
    });
    assert_eq!(sent, Ok(Outcome::Confirmed));
    assert_eq!(writes, 1);
    assert!(files.uncertain().is_none());
}

fn text(f: &Fixture) -> String {
    std::fs::read_to_string(f.0.join("settings/data-sim")).unwrap()
}

/// The chosen card is out of the phone. The one that is left carries the
/// data, and the file of the user is neither read as another choice nor
/// written.
#[test]
fn the_only_card_stands_in_without_touching_the_stored_choice() {
    for (stored, chosen, only) in [("1\n", Slot::One, Slot::Two), ("2\n", Slot::Two, Slot::One)] {
        let f = Fixture::new();
        f.write("settings/data-sim", stored);
        let mut files = files(&f);
        let before = files.snapshot(T, T).unwrap();
        assert_eq!((before.selected, before.stand_in), (Some(chosen), false));

        files.set_only(Some(only)).unwrap();
        let alone = files.snapshot(T + 1, T + 1).unwrap();
        assert!(alone.stand_in);
        assert_eq!(alone.selected, Some(only));
        assert_eq!(alone.explicit, Some(only));
        assert_eq!(alone.setting().explicit(), Some(chosen));
        // An observation from before the change authorizes nothing.
        assert_ne!(before.selected, alone.selected);

        // The chosen one is the only one: nothing stands in for it.
        files.set_only(Some(chosen)).unwrap();
        assert!(!files.snapshot(T + 2, T + 2).unwrap().stand_in);

        files.set_only(None).unwrap();
        let mut back = files.snapshot(T + 3, T + 3).unwrap();
        back.now_ns = before.now_ns;
        back.monotonic_ms = before.monotonic_ms;
        assert!(back == before);
        assert_eq!(text(&f), stored);
    }
}

#[test]
fn a_stand_in_can_take_the_lane_and_the_user_can_still_choose() {
    let f = Fixture::new();
    f.write("settings/data-sim", "1\n");
    let mut files = files(&f);
    files.set_only(Some(Slot::Two)).unwrap();
    let s = files.snapshot(T, T).unwrap();
    let mut sent = Vec::new();
    let out = files.apply_with(IO, (T, T), switch(&s, 1), &s, |_, text| {
        sent = text.to_vec();
        Ok(())
    });
    assert_eq!(out, Ok(Outcome::Confirmed));
    assert!(sent.starts_with(b"1 ipv4v6 fixture"));
    assert_eq!(text(&f), "1\n");

    // Choosing the card which stands in is a real choice and is stored.
    let s = files.snapshot(T + 1, T + 1).unwrap();
    let io = Operation { serial: 9, ..IO };
    let out = files.apply(B, io.serial, T + 1, T + 1, store(), &s);
    assert_eq!(out, Ok(Outcome::Confirmed));
    assert_eq!(text(&f), "2\n");
    let s = files.snapshot(T + 2, T + 2).unwrap();
    assert_eq!((s.selected, s.stand_in), (Some(Slot::Two), false));
}

#[test]
fn a_broken_choice_is_not_replaced_by_the_only_card() {
    let f = Fixture::new();
    f.write("settings/data-sim", "3\n");
    let mut files = files(&f);
    files.set_only(Some(Slot::Two)).unwrap();
    let s = files.snapshot(T, T).unwrap();
    assert_eq!((s.selected, s.stand_in), (None, false));
}
