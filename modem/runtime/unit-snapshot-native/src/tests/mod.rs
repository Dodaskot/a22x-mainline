// SPDX-License-Identifier: GPL-2.0-or-later
mod cold;
mod pid1;
mod shared;
mod tree;

use super::*;
use a22x_admission_native::{
    GENERATION, MM_POLICY, R1_LAYOUT, R1_MM_PREVENT_EXIT, R1_OWNER, R1_READY, R1Host, SKIPPED,
};
use files::hash;
use pid1::Mock;
use tree::Tree;

#[test]
fn actual_views_for_both_phases_and_separate_writer_gate() {
    let t = Tree::populated();
    for launching in [false, true] {
        let mock = Mock {
            launching,
            ..Mock::default()
        };
        let bus = Bus::new(&mock);
        let snap = Snapshot::sample(&bus, t.files()).unwrap();
        assert_eq!((mock.hellos.get(), mock.passes.get()), (0, 2));
        assert_eq!(mock.calls.get(), 188);
        let m = snap.manager();
        assert_eq!(m.dispatch_hash, hash(tree::LAUNCH.to_vec()));
        assert_eq!(m.installed_policy_count, 1);
        assert_eq!((m.policy_hash, m.boot_policy_hash), (MM_POLICY, MM_POLICY));
        assert_eq!(m.generation_hash, GENERATION);
        assert_eq!(m.unit.main_pid, if launching { 40 } else { 0 });
        assert_eq!(snap.condition(), R1_LAYOUT);
        assert_eq!(snap.prevent_exit(), R1_MM_PREVENT_EXIT);
        let a = snap.adapter();
        assert_eq!(a.ready_hash, hash(tree::READY.to_vec()));
        assert_eq!((a.start, a.post), (R1_OWNER, R1_READY));
        let s = snap.store();
        assert_eq!(s.condition_result, Some(!launching));
        assert_eq!(s.conditions, [pid1_condition(launching)]);
        assert_eq!(s.writer_hash, hash(tree::WRITER.to_vec()));

        // The writer's bytes are not pinned (W07/W10): the synthetic writer
        // passes both the admission view and the snapshot itself.
        let host = R1Host {
            manager: m,
            adapter: a,
            store: s,
            condition: snap.condition(),
            prevent_exit: snap.prevent_exit(),
            ..reference::r1(launching)
        };
        let verify = |h: R1Host<'_>| {
            if launching {
                h.native_start(40, m.dispatch_hash, a.ready_hash)
            } else {
                h.before_selection(m.dispatch_hash, a.ready_hash)
            }
        };
        assert!(verify(host).is_ok());
        assert!(Snapshot::collect(&bus, t.files()).is_ok());
    }
}

fn pid1_condition(launch: bool) -> a22x_admission_native::Condition<'static> {
    a22x_admission_native::Condition {
        result: if launch { -1 } else { 0 },
        ..SKIPPED
    }
}

#[test]
fn dedicated_bus_hello_only_once() {
    let mock = Mock::starting();
    let bus = Bus::new(&mock);
    bus.hello().unwrap();
    bus.peer().unwrap();
    assert_eq!((mock.hellos.get(), mock.passes.get()), (1, 1));
}

use a22x_admission_native::LAUNCHER;
use dbus::{Message, Path};
use pid1::{DRIVER, Edit, OWNER, cmd, path, prop, response, test_row};

fn reject(id: &str, name: &str, replacement: impl Fn(&Message) -> Message, error: &str) {
    let mock = Edit(Mock::starting(), |m: &Message, r: Message| {
        if m.path().unwrap() == path(id) && m.read2::<&str, &str>().unwrap().1 == name {
            return Ok(replacement(m));
        }
        Ok(r)
    });
    let bus = Bus::new(&mock);
    let peer = bus.peer().unwrap();
    assert_eq!(
        Services::read(&bus, &peer).err(),
        Some(error),
        "{id} {name}"
    );
}

#[test]
fn no_extra_arguments_paths_commands_or_flags() {
    for (id, name, args) in [
        (MM, "ExecStart", &[LAUNCHER][..]),
        (MM, "ExecCondition", R1_LAYOUT[0]),
        (OFONO, "ExecStart", R1_OWNER[0]),
        (OFONO, "ExecStartPost", R1_READY[0]),
        (STORE, "ExecStart", &[WRITER_PATH][..]),
    ] {
        reject(id, name, |m| prop(m, vec![cmd(args, true)]), "unit-command");
        reject(
            id,
            name,
            |m| prop(m, vec![cmd(args, false); 2]),
            "unit-command-count",
        );
        reject(
            id,
            name,
            |m| {
                let mut c = cmd(args, false);
                c.0.push_str("-other");
                prop(m, vec![c])
            },
            "unit-command",
        );
        reject(
            id,
            name,
            |m| {
                let mut c = cmd(args, false);
                c.1.push("unwanted".into());
                prop(m, vec![c])
            },
            "unit-command",
        );
        reject(
            id,
            &format!("{name}Ex"),
            |m| prop(m, vec![cmd(args, vec!["no-env-expand".to_owned()])]),
            "unit-command",
        );
        reject(
            id,
            &format!("{name}Ex"),
            |m| {
                let mut c = cmd(args, Vec::<String>::new());
                c.7 = 23;
                prop(m, vec![c])
            },
            "unit-command-changed",
        );
    }
    reject(
        OFONO,
        "ExecStartPost",
        |m| prop(m, vec![cmd(&[R1_READY[0][0], "40"], false)]),
        "unit-command",
    );
    reject(
        MM,
        "ExecCondition",
        |m| prop(m, vec![cmd(&[R1_LAYOUT[0][0], "%n"], false)]),
        "unit-command",
    );
    for id in [MM, OFONO, STORE] {
        for name in ["ExecStartPre", "ExecReload", "ExecStop", "ExecStopPost"] {
            reject(
                id,
                name,
                |m| prop(m, vec![cmd(&[LAUNCHER], false)]),
                "unit-command-count",
            );
        }
    }
}

#[test]
fn exact_state_definition_and_restart_policy() {
    for id in [MM, OFONO, STORE] {
        reject(id, "Id", |m| prop(m, "alias.service"), "unit-definition");
        reject(id, "LoadState", |m| prop(m, "masked"), "unit-definition");
        reject(
            id,
            "FragmentPath",
            |m| prop(m, format!("/other/{id}")),
            "unit-definition",
        );
        reject(
            id,
            "DropInPaths",
            |m| prop(m, vec![DROP_IN, DROP_IN]),
            "unit-definition",
        );
        reject(id, "NeedDaemonReload", |m| prop(m, true), "unit-definition");
        reject(id, "ActiveState", |m| prop(m, "active"), "unit-running");
        reject(id, "ControlPID", |m| prop(m, 7u32), "unit-running");
        reject(id, "MainPID", |m| prop(m, 1u32), "unit-running");
        if id != MM {
            reject(id, "NRestarts", |m| prop(m, 1u32), "unit-running");
        }
        reject(id, "Type", |m| prop(m, "simple"), "unit-type");
        reject(id, "BusName", |m| prop(m, "org.other"), "unit-type");
        reject(id, "Restart", |m| prop(m, "on-abort"), "unit-type");
        // Only the manager keeps 78 from a restart, and only the manager may.
        let other = if id == MM { vec![] } else { vec![78] };
        for (codes, signals) in [
            (vec![73, 73], vec![]),
            (vec![73], vec![9]),
            (vec![], vec![73]),
            (vec![78, 73], vec![]),
            (other, vec![]),
        ] {
            reject(
                id,
                "RestartPreventExitStatus",
                |m| prop(m, (codes.clone(), signals.clone())),
                "unit-prevent-exit",
            );
        }
    }
}

#[test]
fn a_dead_store_is_not_a_skip_receipt() {
    reject(STORE, "SubState", |m| prop(m, "running"), "unit-store-busy");
    reject(
        STORE,
        "Job",
        |m| prop(m, (4u32, Path::new("/").unwrap())),
        "unit-store-busy",
    );
    reject(
        STORE,
        "Job",
        |m| prop(m, (0u32, path(STORE))),
        "unit-store-busy",
    );
    reject(
        STORE,
        "ConditionResult",
        |m| prop(m, true),
        "unit-store-not-skipped",
    );
    reject(
        STORE,
        "Conditions",
        |m| prop(m, vec![test_row(true); 2]),
        "unit-conditions",
    );
    reject(
        STORE,
        "Conditions",
        |m| prop(m, Vec::<units::TestRow>::new()),
        "unit-conditions",
    );
    for result in [-2, 0, 1, 2] {
        let mut row = test_row(true);
        row.4 = result;
        reject(
            STORE,
            "Conditions",
            |m| prop(m, vec![row.clone()]),
            if result.abs() == 2 {
                "unit-conditions"
            } else {
                "unit-store-not-skipped"
            },
        );
    }
    for field in 0..4 {
        let mut row = test_row(true);
        match field {
            0 => row.0 = "ConditionDirectoryNotEmpty".into(),
            1 => row.1 = true,
            2 => row.2 = false,
            _ => row.3.push('/'),
        }
        reject(
            STORE,
            "Conditions",
            |m| prop(m, vec![row.clone()]),
            "unit-conditions",
        );
    }
}

#[test]
fn rejects_missing_wrongly_typed_oversized_and_unexpected_replies() {
    reject(MM, "Id", |m| response(m, OWNER, MM), "unit-variant");
    reject(MM, "Id", |m| prop(m, 1u32), "unit-signature");
    reject(MM, "Id", |m| prop(m, MM).append1("extra"), "unit-arity");
    reject(MM, "Id", |m| prop(m, "a".repeat(16384)), "unit-reply-limit");
    reject(
        MM,
        "Id",
        |m| response(m, ":1.42", dbus::arg::Variant(MM)),
        "unit-envelope",
    );
    reject(
        MM,
        "ExecStartPre",
        |m| prop(m, Vec::<String>::new()),
        "unit-signature",
    );
    reject(STORE, "Job", |m| prop(m, (0u32, "/")), "unit-signature");
    let silent = Edit(Mock::default(), |_: &Message, _: Message| Err("no-reply"));
    assert_eq!(Bus::new(&silent).peer().err(), Some("no-reply"));
    assert_eq!(silent.0.calls.get(), 1);
}

#[test]
fn verifies_peer_pid_uid_name_and_both_free_names() {
    for (op, error) in [
        ("GetId", "unit-bus-id"),
        ("GetNameOwner", "unit-unique-name"),
        ("GetConnectionUnixUser", "unit-pid1"),
        ("GetConnectionUnixProcessID", "unit-pid1"),
        (a22x_admission_native::MM_NAME, "unit-busy"),
        ("org.ofono", "unit-busy"),
    ] {
        let mock = Edit(Mock::default(), |m: &Message, r: Message| {
            if m.member().as_deref() == Some(op) {
                return Ok(match op {
                    "GetId" => response(m, DRIVER, "0".repeat(32)),
                    "GetNameOwner" => response(m, DRIVER, ":1.012"),
                    _ => response(m, DRIVER, 99u32),
                });
            }
            if m.member().as_deref() == Some("NameHasOwner") && m.get1::<&str>() == Some(op) {
                return Ok(response(m, DRIVER, true));
            }
            Ok(r)
        });
        assert_eq!(Bus::new(&mock).peer().err(), Some(error));
    }
    let alias = Edit(Mock::default(), |m: &Message, r: Message| {
        if m.member().as_deref() == Some("GetUnit") {
            return Ok(response(m, OWNER, path(OFONO)));
        }
        Ok(r)
    });
    let bus = Bus::new(&alias);
    assert_eq!(
        bus.unit(&bus.peer().unwrap(), MM).err(),
        Some("unit-object")
    );
}

#[test]
fn detects_replaced_bus_owner_and_new_launch_pid() {
    use std::cell::Cell;
    let tree = Tree::populated();
    for op in ["GetId", "GetNameOwner", "MainPID"] {
        let seen = Cell::new(false);
        let mock = Edit(Mock::starting(), |m: &Message, r: Message| {
            if m.member().as_deref() == Some(op) && seen.replace(true) {
                return Ok(response(
                    m,
                    DRIVER,
                    if op == "GetId" {
                        "1123456789abcdef0123456789abcdef"
                    } else {
                        ":1.38"
                    },
                ));
            }
            if m.member().as_deref() == Some("GetConnectionUnixProcessID")
                && m.get1::<&str>() == Some(":1.38")
            {
                return Ok(response(m, DRIVER, 1u32));
            }
            if m.path().unwrap() == path(MM)
                && m.read2::<&str, &str>().unwrap().1 == op
                && seen.replace(true)
            {
                return Ok(prop(m, 41u32));
            }
            Ok(r)
        });
        assert_eq!(
            Snapshot::sample(&Bus::new(&mock), tree.files()).err(),
            Some("unit-sample-changed")
        );
    }
}

#[test]
fn file_change_inside_second_bus_sample_refuses_snapshot() {
    let t = Tree::populated();
    let n = std::cell::Cell::new(0);
    let mock = Edit(Mock::default(), |m: &Message, r: Message| {
        if m.member().as_deref() == Some("GetUnit") {
            n.set(n.get() + 1);
            if n.get() == 4 {
                t.put(DROP_IN, b"changed", 0o644);
            }
        }
        Ok(r)
    });
    assert_eq!(
        Snapshot::sample(&Bus::new(&mock), t.files()).err(),
        Some("unit-tree-changed")
    );
}

#[test]
fn post_start_helper_cannot_run_again_between_equal_argv_samples() {
    let second = std::cell::Cell::new(false);
    let tree = Tree::populated();
    let seen = std::cell::Cell::new(false);
    let mock = Edit(Mock::default(), |m: &Message, r: Message| {
        if m.path().unwrap() == path(OFONO) {
            let name = m.read2::<&str, &str>().unwrap().1;
            if name == "ExecStartPost" && seen.replace(true) {
                let mut row = cmd(R1_READY[0], false);
                row.3 += 10;
                return Ok(prop(m, vec![row]));
            }
            if name == "ExecStartPostEx" && seen.get() {
                let mut row = vec![cmd(R1_READY[0], Vec::<String>::new())];
                // The first pass has no edit to the plain command.
                if second.get() {
                    row[0].3 += 10;
                }
                second.set(true);
                return Ok(prop(m, row));
            }
        }
        Ok(r)
    });
    assert_eq!(
        Snapshot::sample(&Bus::new(&mock), tree.files()).err(),
        Some("unit-sample-changed")
    );
}
