// SPDX-License-Identifier: GPL-2.0-or-later
use super::*;

const CHILD: Child = Child {
    kind: Kind::Sms,
    number: 8,
    slot: 2,
    generation: 102,
    pending: false,
};
const GUARD: Record<'static> = Record {
    bus_id: BUS,
    manager: MM,
    client: 1000,
    generations: [101, 102],
    daemon: None,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Prepare,
    Start,
    Claiming,
    Live,
}
use Stage::*;

fn observation(stage: Stage, ordinal: u64) -> Observation<'static> {
    let mut boot = cold(ordinal);
    let h = &mut boot.host;
    h.manager.unit.active = "active";
    h.mm_owner = Name::Taken(MM);
    if stage != Prepare {
        h.adapter.unit.active = "activating";
        h.adapter.unit.main_pid = OFONO.pid;
        if stage == Start {
            h.guards.prepared = Mark::Present;
        } else {
            h.guards.active = Mark::Present;
        }
    }
    if stage == Live {
        h.adapter.unit.active = "active";
        h.ofono_owner = Name::Taken(OFONO);
    }
    let line = |slot: u8, generation| Line {
        slot,
        modem: u64::from(slot),
        sim: u64::from(slot),
        generation,
        flags: 71,
        active: true,
        ussd_state: 1,
    };
    Observation {
        boot,
        client: 1000,
        local_policy: seal(13),
        sender: MM.name,
        mm_after: Name::Taken(MM),
        ofono_after: boot.host.ofono_owner,
        stable_names: true,
        snapshot_version: 1,
        lines: [line(1, 101), line(2, 102)],
        children: &[CHILD],
        work: Some(Work::QUIET),
        record: (stage != Prepare).then_some(GUARD),
        adapter: (stage != Prepare).then_some(OFONO),
    }
}

fn samples(stage: Stage, n: u64) -> [Observation<'static>; 2] {
    [observation(stage, n), observation(stage, n + 1)]
}
fn readonly() -> ReadOnly {
    check_start([&cold(1), &cold(2)]).unwrap()
}
fn prepared() -> Prepared {
    readonly().prepare(samples(Prepare, 3).each_ref()).unwrap()
}
fn starting() -> Starting {
    prepared().starting(samples(Start, 5).each_ref()).unwrap()
}
fn claim() -> Claim {
    starting()
        .before_claim(samples(Claiming, 7).each_ref())
        .unwrap()
}
fn published() -> Published {
    claim().published(samples(Live, 9).each_ref()).unwrap()
}

#[test]
fn start_requires_two_fresh_reads_and_exact_pid_one_skip() {
    let a = cold(1);
    let b = cold(2);
    assert!(check_start([&a, &b]).is_ok());
    let mut c = b;
    c.host.store.condition_result = Some(true);
    assert_eq!(check_start([&a, &c]).err(), Some("store-not-skipped"));
    for condition in [
        Condition {
            kind: "ConditionPathIsDirectory",
            ..SKIPPED
        },
        Condition {
            trigger: true,
            ..SKIPPED
        },
        Condition {
            negate: false,
            ..SKIPPED
        },
        Condition {
            parameter: "/other",
            ..SKIPPED
        },
        Condition {
            result: 0,
            ..SKIPPED
        },
    ] {
        let mut v = b;
        v.host.store.conditions = std::slice::from_ref(&condition);
        assert_eq!(check_start([&a, &v]).err(), Some("store-not-skipped"));
    }
    let changes: &[fn(&mut Cold<'static>)] = &[
        |c| c.ordinal = 1,
        |c| c.host.store.condition_result = None,
        |c| c.host.store.conditions = &[],
        |c| c.host.store.conditions = &[SKIPPED, SKIPPED],
        |c| c.host.store.job = (1, "/"),
        |c| c.host.store.unit.main_pid = 10,
        |c| c.host.manager.unit.active = "active",
        |c| c.host.manager.unit.main_pid = 41,
        |c| c.host.manager.unit_hash = MM_UNIT,
        |c| c.host.adapter.unit.active = "activating",
        |c| c.host.mm_owner = Name::Taken(MM),
        |c| c.host.ofono_owner = Name::Unknown,
        |c| c.host.guards.prepared = Mark::Present,
        |c| c.host.guards.active = Mark::Present,
        |c| c.host.guards.mm_pending = Mark::Unknown,
        |c| c.selected = seal(0),
        |c| c.selected = seal(12),
        |c| c.manifest = OTHER,
        |c| c.manager = OTHER,
        |c| c.adapter = OTHER,
        |c| c.run_ns[0] += 1,
        |c| c.run_ns = [456; 2],
        |c| c.host.bus.exe_stamp += 1,
        |c| {
            c.host.bus.systemd = [Owner {
                name: ":1.1",
                uid: 0,
                pid: 1,
            }; 2]
        },
    ];
    for (i, f) in changes.iter().enumerate() {
        let mut v = b;
        f(&mut v);
        assert!(check_start([&a, &v]).is_err(), "unexpected cold grant {i}");
    }
    println!("rejected all {} cold-start mutations", changes.len() + 6);
}

#[test]
fn publication_is_ordered_and_durable_before_the_claim() {
    assert!(readonly().prepare(samples(Start, 3).each_ref()).is_err());
    assert!(prepared().starting(samples(Prepare, 5).each_ref()).is_err());
    assert!(
        starting()
            .before_claim(samples(Start, 7).each_ref())
            .is_err()
    );
    assert!(
        starting()
            .before_claim(samples(Live, 7).each_ref())
            .is_err()
    );
    assert!(claim().published(samples(Claiming, 9).each_ref()).is_err());
    for stage in [Start, Claiming, Live] {
        let mut rows = samples(stage, 9);
        rows[1].record = None;
        let err = match stage {
            Start => prepared().starting(rows.each_ref()).err(),
            Claiming => starting().before_claim(rows.each_ref()).err(),
            Live => claim().published(rows.each_ref()).err(),
            Prepare => unreachable!(),
        };
        assert_eq!(err, Some("wrong-guard-record"));
    }
    let mut running = published();
    running.revalidate(samples(Live, 11).each_ref()).unwrap();
    running.revalidate(samples(Live, 13).each_ref()).unwrap();
    running.revoke();
    assert_eq!(
        running.revalidate(samples(Live, 15).each_ref()),
        Err("revoked")
    );
}

#[test]
fn report_shape_and_idle_capabilities() {
    let bad: &[fn(&mut Observation<'static>)] = &[
        |x| x.lines[0].active = false,
        |x| x.lines[0].slot = 2,
        |x| x.lines[0].generation = 0,
        |x| x.lines[1].modem = x.lines[0].modem,
        |x| x.lines[1].sim = x.lines[0].sim,
        |x| x.lines[1].ussd_state = 2,
        |x| x.stable_names = false,
        |x| x.snapshot_version = 0,
        |x| x.sender = ":1.999",
        |x| x.mm_after = Name::Free,
        |x| x.adapter = Some(OFONO),
        |x| x.client = 0,
        |x| x.client = u32::MAX,
        |x| x.local_policy.measured = [9; 32],
        |x| x.children = &[Child { slot: 0, ..CHILD }],
        |x| {
            x.children = &[Child {
                generation: 10,
                ..CHILD
            }]
        },
        |x| {
            x.children = &[Child {
                pending: true,
                ..CHILD
            }]
        },
        |x| x.children = &[CHILD, CHILD],
        |x| x.work = None,
        |x| x.work.as_mut().unwrap().pending = 1,
        |x| x.work.as_mut().unwrap().unbound_calls = 1,
        |x| x.work.as_mut().unwrap().voice = 1,
        |x| x.work.as_mut().unwrap().sms = 1,
        |x| x.work.as_mut().unwrap().ussd = 1,
        |x| x.work.as_mut().unwrap().uncertain = 1,
    ];
    for (i, change) in bad.iter().enumerate() {
        let mut r = samples(Prepare, 3);
        for x in &mut r {
            change(x)
        }
        assert!(
            readonly().prepare(r.each_ref()).is_err(),
            "invalid shape {i}"
        );
    }
    for flags in 0..=255 {
        let mut rows = samples(Prepare, 3);
        for x in &mut rows {
            x.lines[0].flags = flags;
        }
        assert_eq!(readonly().prepare(rows.each_ref()).is_ok(), flags == 71);
    }
    let mut rows = samples(Prepare, 3);
    rows[1].children = &[];
    assert_eq!(
        readonly().prepare(rows.each_ref()).err(),
        Some("changed-snapshot")
    );
    println!(
        "rejected {} evidence mutations plus 255 invalid flag patterns",
        bad.len() + 1
    );
}

fn adapter_change(x: &mut Observation<'static>, new: Owner<'static>) {
    x.adapter = Some(new);
    x.boot.host.adapter.unit.main_pid = new.pid;
    x.boot.host.ofono_owner = Name::Taken(new);
    x.ofono_after = Name::Taken(new);
}

fn manager_change(x: &mut Observation<'static>, new: Owner<'static>) {
    x.boot.mm_pid = new.pid;
    x.boot.host.manager.unit.main_pid = new.pid;
    x.boot.host.mm_owner = Name::Taken(new);
    x.mm_after = Name::Taken(new);
    x.sender = new.name;
    x.record.as_mut().unwrap().manager = new;
}

#[test]
fn even_two_equally_changed_samples_do_not_inherit_the_old_admission() {
    let changes: &[fn(&mut Observation<'static>)] = &[
        |x| {
            manager_change(
                x,
                Owner {
                    name: ":1.55",
                    ..MM
                },
            )
        },
        |x| manager_change(x, Owner { pid: 66, ..MM }),
        |x| manager_change(x, Owner { uid: 1, ..MM }),
        |x| {
            adapter_change(
                x,
                Owner {
                    name: ":1.56",
                    ..OFONO
                },
            )
        },
        |x| adapter_change(x, Owner { pid: 67, ..OFONO }),
        |x| adapter_change(x, Owner { uid: 1, ..OFONO }),
        |x| adapter_change(x, MM),
        |x| {
            adapter_change(
                x,
                Owner {
                    pid: x.boot.host.bus.daemon_pid,
                    ..OFONO
                },
            )
        },
        |x| x.boot.host.ofono_owner = Name::Free,
        |x| x.mm_after = Name::Unknown,
        |x| x.ofono_after = Name::Unknown,
        |x| x.stable_names = false,
        |x| {
            x.client = 2000;
            x.record.as_mut().unwrap().client = 2000;
        },
        |x| {
            x.lines[0].generation += 1;
            x.record.as_mut().unwrap().generations[0] += 1;
        },
        |x| {
            x.lines[1].generation += 1;
            x.record.as_mut().unwrap().generations[1] += 1;
            x.children = &[];
        },
        |x| x.lines[0].sim = 3,
        |x| x.local_policy = seal(66),
        |x| x.boot.host.inventory.policy = seal(66),
        |x| x.boot.host.bus.id = "99999999999999999999999999999999",
        |x| x.boot.host.bus.exe_stamp += 1,
        |x| x.boot.host.guards.prepared = Mark::Present,
        |x| x.boot.host.guards.active = Mark::Absent,
        |x| x.boot.host.guards.archive_pending = Mark::Present,
        |x| x.boot.host.stock.adapter_activatable = Some(true),
        |x| x.boot.host.adapter.unit.restarts = 1,
        |x| x.boot.host.adapter.unit.control_pid = 2,
        |x| x.boot.host.manager.unit.active = "failed",
        |x| x.work.as_mut().unwrap().uncertain = 1,
        |x| x.record.as_mut().unwrap().bus_id = "changed",
        |x| x.record.as_mut().unwrap().client += 1,
        |x| x.record.as_mut().unwrap().manager = OFONO,
        |x| x.record.as_mut().unwrap().generations.swap(0, 1),
    ];
    for (i, f) in changes.iter().enumerate() {
        let mut current = published();
        let mut replacement = samples(Live, 11);
        for x in &mut replacement {
            f(x)
        }
        assert!(
            current.revalidate(replacement.each_ref()).is_err(),
            "unexpected evidence transfer at {i}"
        );
        assert_eq!(
            current.revalidate(samples(Live, 13).each_ref()),
            Err("revoked")
        );
    }
    println!(
        "{} material changes permanently revoked admission",
        changes.len()
    );
}

#[test]
fn no_out_of_order_reads_or_partial_responses() {
    for pair in [[9, 11], [10, 11], [11, 11], [13, 12]] {
        let mut current = published();
        assert_eq!(
            current.revalidate(pair.map(|n| observation(Live, n)).each_ref()),
            Err("stale-observation")
        );
        assert_eq!(
            current.revalidate(samples(Live, 20).each_ref()),
            Err("revoked")
        );
    }
    let mut current = published();
    let mut broken = samples(Live, 11);
    broken[1].work = None;
    assert_eq!(
        current.revalidate(broken.each_ref()),
        Err("pending-or-unknown")
    );
    assert_eq!(
        current.revalidate(samples(Live, 13).each_ref()),
        Err("revoked")
    );
    let mut current = published();
    let mut repeated = samples(Live, 11);
    repeated[0].children = &[];
    assert_eq!(
        current.revalidate(repeated.each_ref()),
        Err("changed-snapshot")
    );
}

fn activated(stage: Stage, n: u64) -> [Observation<'static>; 2] {
    let mut rows = samples(stage, n);
    for o in &mut rows {
        debian(&mut o.boot.host);
        if let Some(record) = o.record.as_mut() {
            let b = o.boot.host.bus;
            record.daemon = Some(ActivationSeal {
                pid: b.daemon_pid,
                process: b.daemon[0].process,
                binary: b.trusted_exe,
                size: b.exe_size,
                stamp: b.exe_stamp,
            })
        }
    }
    rows
}

#[test]
fn supervised_debian_path_must_match_the_record_even_after_publication() {
    let mut a = cold(1);
    debian(&mut a.host);
    let b = Cold { ordinal: 2, ..a };
    let mut running = check_start([&a, &b])
        .unwrap()
        .prepare(activated(Prepare, 3).each_ref())
        .unwrap()
        .starting(activated(Start, 5).each_ref())
        .unwrap()
        .before_claim(activated(Claiming, 7).each_ref())
        .unwrap()
        .published(activated(Live, 9).each_ref())
        .unwrap();
    running.revalidate(activated(Live, 11).each_ref()).unwrap();
    let mut changed = activated(Live, 13);
    changed[1]
        .record
        .as_mut()
        .unwrap()
        .daemon
        .as_mut()
        .unwrap()
        .stamp += 1;
    assert_eq!(
        running.revalidate(changed.each_ref()),
        Err("wrong-guard-record")
    );
    assert_eq!(
        running.revalidate(activated(Live, 15).each_ref()),
        Err("revoked")
    );
}
