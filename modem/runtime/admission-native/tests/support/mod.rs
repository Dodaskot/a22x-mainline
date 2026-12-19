// SPDX-License-Identifier: GPL-2.0-or-later
use a22x_admission_native::*;

pub const PIN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
pub const OTHER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
pub const MANIFEST: &str = "8fa71af68b9eafe4de3dfc35155584374307f6e357c1203ed4915b6d7fe938db";
pub const MANAGER: &str = "3d6a9b260b21bb72e55c52f2c4f9065d5e8742cd167db658930c54a4b857ade9";
pub const ADAPTER: &str = "ebb40524afba27c44cace4806656251f09d9d9405ef7577e7255075698b90bf5";
pub const MM: Owner<'static> = Owner {
    name: ":1.50",
    pid: 40,
    uid: 0,
};
pub const OFONO: Owner<'static> = Owner {
    name: ":1.51",
    pid: 41,
    uid: 0,
};
pub const BUS: &str = "0123456789abcdef0123456789abcdef";
pub const ARGS: &[u8] =
    b"/usr/bin/dbus-daemon\0--system\0--address=systemd:\0--systemd-activation\0--nofork\0";
pub const EXEC: &str = "{ path=/usr/bin/python3 ; argv[]=/usr/bin/python3 -IB /run/a22x/libexec/a22x-runtime.py mm-exec ; ignore_errors=no ; status=0/0 }";
pub const fn seal(b: u8) -> Seal {
    Seal {
        expected: [b; 32],
        measured: [b; 32],
    }
}

fn inactive(id: &'static str, fragment: &'static str, drop_ins: &'static str) -> Unit<'static> {
    Unit {
        id,
        fragment,
        drop_ins,
        load: "loaded",
        active: "inactive",
        main_pid: 0,
        control_pid: 0,
        restarts: 0,
    }
}

pub fn host() -> Host<'static> {
    let d = Daemon {
        load: "loaded",
        active: "active",
        main_pid: 20,
        kind: "notify",
        fragment: "/usr/lib/systemd/system/dbus.service",
        drop_ins: "",
        process: FileId { dev: 1, ino: 2 },
        exe: FileId { dev: 3, ino: 4 },
    };
    let absent = |id| StockUnit {
        file: FileState::Absent,
        id,
        load: "not-found",
        active: "inactive",
        fragment: "",
        drop_ins: "",
    };
    Host {
        inventory: Inventory {
            selector: seal(1),
            layout: seal(2),
            policy: seal(3),
            guard: seal(4),
        },
        bus: Bus {
            id: BUS,
            systemd: [Owner {
                name: ":1.0",
                uid: 0,
                pid: 1,
            }; 2],
            daemon_pid: 20,
            daemon: [d; 2],
            trusted_exe: d.exe,
            exe_size: 12345,
            exe_stamp: 456,
            trusted_metadata: true,
            argv: ARGS,
        },
        stock: Stock {
            manager: absent(STOCK_MM),
            alias: absent(MM_ALIAS),
            adapter: absent(STOCK_OFONO),
            manager_descriptor: Activation::Absent,
            adapter_descriptor: Activation::Absent,
            manager_activatable: Some(false),
            adapter_activatable: Some(false),
        },
        manager: Manager {
            unit: inactive(
                "a22x-modemd.service",
                "/run/systemd/system/a22x-modemd.service",
                "/run/systemd/system/a22x-modemd.service.d/00-a22x-boot-layout.conf",
            ),
            kind: "dbus",
            bus_name: MM_NAME,
            restart: "no",
            exec_start: EXEC,
            unit_hash: INBOX_UNIT,
            drop_in_hash: MM_DROP_IN,
            dispatch_hash: DISPATCH,
            generation_hash: GENERATION,
            policy_hash: MM_POLICY,
            boot_policy_hash: MM_POLICY,
            installed_policy_count: 1,
        },
        adapter: Adapter {
            unit: inactive(
                "a22x-ofono-native.service",
                "/run/systemd/system/a22x-ofono-native.service",
                "",
            ),
            kind: "exec",
            bus_name: "",
            restart: "no",
            unit_hash: OFONO_UNIT,
            ready_hash: OFONO_READY,
            python: inactive(
                "a22x-ofono.service",
                "/run/systemd/system/a22x-ofono.service",
                "/run/systemd/system/a22x-ofono.service.d/00-a22x-boot-layout.conf",
            ),
            python_hash: PYTHON_OFONO_UNIT,
        },
        store: Store {
            unit: inactive(
                "a22x-sms-store.service",
                "/run/systemd/system/a22x-sms-store.service",
                "",
            ),
            sub_state: "dead",
            unit_hash: STORE_UNIT,
            writer_hash: WRITER,
            job: (0, "/"),
            waiting_start: None,
            condition_result: Some(false),
            conditions: &[SKIPPED],
        },
        guards: Guards {
            mm_pending: Mark::Absent,
            inbox_entry: Mark::Absent,
            confirming: Mark::Absent,
            archive_pending: Mark::Absent,
            prepared: Mark::Absent,
            active: Mark::Absent,
        },
        mm_owner: Name::Free,
        ofono_owner: Name::Free,
    }
}

pub fn debian(h: &mut Host<'_>) {
    let s = &mut h.stock;
    s.manager_activatable = Some(true);
    s.manager_descriptor = Activation::Single {
        path: DEBIAN_FILE,
        sha256: DEBIAN_MM,
    };
    s.manager.load = "masked";
    s.manager.fragment = "/etc/systemd/system/ModemManager.service";
    s.manager.file = FileState::Masked(s.manager.fragment);
}

pub fn snapshot(running: Profile, target: Profile) -> Snapshot<'static> {
    let manager = matches!(target, Profile::Manager | Profile::Pair);
    let adapter = matches!(target, Profile::Adapter | Profile::Pair);
    let pair = target == Profile::Pair;
    let old_mm = matches!(running, Profile::Manager | Profile::Pair);
    let old_adapter = matches!(running, Profile::Adapter | Profile::Pair);
    let retired = |owner, ordinal| Retired {
        receipt: OTHER,
        bus_id: BUS,
        owner,
        ordinal,
        status: seal(21),
        pending: Some(0),
        uncertain: Some(0),
        clean_exit: true,
        restarts: 0,
    };
    Snapshot {
        observed: Intent {
            phase: Phase::Review,
            running,
            target,
            boot_pin: PIN,
            running_receipt: OTHER,
            target_manifest: if pair { MANIFEST } else { PIN },
            mm: manager.then_some(if pair { MANAGER } else { OTHER }),
            ofono: adapter.then_some(if pair { ADAPTER } else { PIN }),
        },
        versions: Versions {
            userspace: "0.2.1+rust.13",
            manager: manager.then_some(if pair { "0.1.9" } else { "0.1.8" }),
            adapter: adapter.then_some("0.1.6"),
        },
        host: host(),
        attempts: Some(1),
        retired: Retirement {
            manager: old_mm.then_some(retired(MM, 20)),
            adapter: old_adapter.then_some(retired(OFONO, 19)),
            run_ns: old_mm.then_some([12345678; 2]),
            generations: (old_mm || old_adapter).then_some([101, 102]),
        },
    }
}

pub fn cold(ordinal: u64) -> Cold<'static> {
    let mut h = host();
    h.manager.unit.active = "activating";
    h.manager.unit.main_pid = MM.pid;
    Cold {
        ordinal,
        host: h,
        manifest: MANIFEST,
        manager: MANAGER,
        adapter: ADAPTER,
        selected: seal(10),
        mm_pid: MM.pid,
        run_ns: [12345678; 2],
    }
}

/// Independent R1 example. No legacy Python unit or executable is present.
pub fn r1(launching: bool) -> R1Host<'static> {
    let h = host();
    let mut m = h.manager;
    m.unit_hash = R1_MM_UNIT;
    m.restart = "on-failure";
    m.drop_in_hash = R1_DROP_IN;
    m.dispatch_hash = PIN;
    m.exec_start = "{ path=/run/a22x/libexec/a22x-mm-launch ; argv[]=/run/a22x/libexec/a22x-mm-launch ; ignore_errors=no ; status=0/0 }";
    if launching {
        m.unit.active = "activating";
        m.unit.main_pid = MM.pid;
    }
    let absent = |id| StockUnit {
        id,
        ..h.stock.adapter
    };
    R1Host {
        inventory: h.inventory,
        bus: h.bus,
        stock: h.stock,
        legacy: absent(R1_LEGACY),
        adapter_alias: absent(R1_OFONO_ALIAS),
        extra_provider: Mark::Absent,
        direct_competitor: Mark::Absent,
        manager: m,
        condition: R1_LAYOUT,
        prevent_exit: R1_MM_PREVENT_EXIT,
        adapter: R1Adapter {
            unit: inactive(
                "a22x-ofono.service",
                "/run/systemd/system/a22x-ofono.service",
                "",
            ),
            kind: "exec",
            bus_name: "",
            restart: "no",
            unit_hash: R1_OFONO_UNIT,
            ready_hash: OTHER,
            start: R1_OWNER,
            post: R1_READY,
        },
        store: h.store,
        guards: h.guards,
        mm_owner: Name::Free,
        ofono_owner: Name::Free,
    }
}
