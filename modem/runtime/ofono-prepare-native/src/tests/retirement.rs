// SPDX-License-Identifier: GPL-2.0-or-later
//! In-memory method replies only. A request to any bus, unit or method
//! outside the strict fixture contract causes the test to fail.
use super::*;

pub(super) const ADAPTER: &str = "/org/freedesktop/systemd1/unit/a22x_2dofono_2eservice";
const UNIT: &str = "org.freedesktop.systemd1.Unit";
const SVC: &str = "org.freedesktop.systemd1.Service";
const R1: &str = "/run/a22x-selected/libexec/a22x-ofono/a22x-ofono-owner";
const READY: &str = "/run/a22x/libexec/a22x-ofono-ready";

impl Fixture {
    fn mutation(&self) -> &'static str {
        self.mutations
            .filter(|(_, n)| self.adapter_reads.get() == *n)
            .map_or("", |(name, _)| name)
    }
    pub(super) fn adapter(&self, m: &Message, method: &str, r: Message) -> Message {
        // Preparation must not enter this path. Retirement must not select
        // a client or ask about a global job queue or MM stop jobs.
        assert_eq!(self.socket_reads.get(), 1);
        assert_eq!(self.reads.get(), 0);
        if method == "GetUnit" {
            assert_eq!(m.path().as_deref(), Some("/org/freedesktop/systemd1"));
            assert_eq!(
                m.interface().as_deref(),
                Some("org.freedesktop.systemd1.Manager")
            );
            self.adapter_reads.set(self.adapter_reads.get() + 1);
            return match self.mutation() {
                "other-path" => r.append1(Obj::from(SERVICE)),
                "wrong-path-type" => r.append1(ADAPTER),
                "missing" => m.error(&"org.freedesktop.systemd1.NoSuchUnit".into(), c"missing"),
                _ => r.append1(Obj::from(ADAPTER)),
            };
        }
        assert_eq!(method, "Get");
        assert_eq!(m.path().as_deref(), Some(ADAPTER));
        assert_eq!(
            m.interface().as_deref(),
            Some("org.freedesktop.DBus.Properties")
        );
        let (iface, key) = m.read2::<&str, &str>().unwrap();
        let change = self.mutation();
        let bad = change == key;
        let signal = self.fault == "normal-stop"
            || matches!(
                change,
                "different-exit"
                    | "late-stop"
                    | "simultaneous"
                    | "unclean-sigkill"
                    | "bad-signal-code"
                    | "sig-zero"
            );
        let pid = match change {
            "ExecMainPID" => 0u32,
            "pid-1" => 1,
            "pid-mm" => 455,
            "pid-max" => u32::MAX,
            "different-pid" => 503,
            _ => 501,
        };
        let code = match change {
            "ExecMainCode" => 0i32,
            "bad-signal-code" => 3,
            _ if signal => 2,
            _ => 1,
        };
        let status = match change {
            "ExecMainStatus" => 1i32,
            "exit-term" => 15,
            "unclean-sigkill" => 9,
            "sig-zero" => 0,
            _ if signal => 15,
            _ => 0,
        };
        match (iface, key) {
            (UNIT, "Id" | "LoadState" | "FragmentPath" | "ActiveState" | "SubState")
            | (SVC, "Type" | "User" | "Group" | "BusName" | "Restart" | "Result") => {
                let s = match key {
                    "Id" => "a22x-ofono.service",
                    "LoadState" => "loaded",
                    "FragmentPath" => "/run/systemd/system/a22x-ofono.service",
                    "ActiveState" => "inactive",
                    "SubState" => "dead",
                    "Type" => "exec",
                    "User" | "Group" => "root",
                    "BusName" => "",
                    "Restart" => "no",
                    "Result" => "success",
                    _ => unreachable!(),
                };
                r.append1(Variant(if bad { "other" } else { s }))
            }
            (UNIT, "Names") => r.append1(Variant(if bad {
                vec!["a22x-ofono.service", "org.ofono.service"]
            } else {
                vec!["a22x-ofono.service"]
            })),
            (UNIT, "DropInPaths") => r.append1(Variant(match (bad, self.fault) {
                (true, _) => vec!["/other"],
                (false, "fedora" | "fedora-unverified") => vec![FEDORA],
                (false, "fedora-prefix") => {
                    vec!["/usr/lib/systemd/system/a22x-.service.d/10-timeout-abort.conf"]
                }
                _ => vec![],
            })),
            (UNIT, "Transient" | "NeedDaemonReload") => r.append1(Variant(bad)),
            (SVC, "ControlPID" | "MainPID" | "NRestarts") => r.append1(Variant(u32::from(bad))),
            (SVC, "RestartPreventExitStatus" | "SuccessExitStatus") => {
                let codes = if bad { vec![73i32] } else { vec![] };
                let signals = if change == "signals" {
                    vec![15i32]
                } else {
                    vec![]
                };
                r.append1(Variant((codes, signals)))
            }
            (SVC, "KillSignal") => r.append1(Variant(if bad { 9i32 } else { 15 })),
            (SVC, "ExecMainPID") if change == "signed-pid" => r.append1(Variant(501i32)),
            (SVC, "ExecMainPID") => r.append1(Variant(pid)),
            (SVC, "ExecMainCode") => r.append1(Variant(code)),
            (SVC, "ExecMainStatus") if change == "unsigned-status" => r.append1(Variant(0u32)),
            (SVC, "ExecMainStatus") => r.append1(Variant(status)),
            (
                UNIT,
                "ActiveEnterTimestampMonotonic"
                | "ActiveExitTimestampMonotonic"
                | "InactiveEnterTimestampMonotonic",
            )
            | (SVC, "ExecMainStartTimestampMonotonic" | "ExecMainExitTimestampMonotonic") => {
                let time = match key {
                    "ExecMainStartTimestampMonotonic" => 10u64,
                    "ActiveEnterTimestampMonotonic" => 20,
                    "ActiveExitTimestampMonotonic"
                        if change == "late-stop" || self.fault == "clean-exit" =>
                    {
                        44
                    }
                    "ActiveExitTimestampMonotonic" if change == "simultaneous" => 40,
                    "ActiveExitTimestampMonotonic" => 30,
                    "ExecMainExitTimestampMonotonic" => 40,
                    "InactiveEnterTimestampMonotonic" if change == "different-time" => 51,
                    "InactiveEnterTimestampMonotonic" => 50,
                    _ => unreachable!(),
                };
                r.append1(Variant(if bad { 0 } else { time }))
            }
            (UNIT, "Job") => {
                self.jobs.set(self.jobs.get() + 1);
                match change {
                    "Job" => r.append1(Variant((
                        84u32,
                        Obj::from("/org/freedesktop/systemd1/job/84"),
                    ))),
                    "wrong-job-path" => r.append1(Variant((0u32, Obj::from("/other")))),
                    "wrong-job-kind" => r.append1(Variant((0u32, "/"))),
                    "wrong-job-id" => r.append1(Variant((1u32, Obj::from("/")))),
                    "job-error" => {
                        m.error(&"org.freedesktop.DBus.Error.AccessDenied".into(), c"denied")
                    }
                    "job-tail" => r.append2(Variant((0u32, Obj::from("/"))), false),
                    "job-timeout" => {
                        self.elapsed
                            .set(self.elapsed.get() + Duration::from_secs(2));
                        r.append1(Variant((0u32, Obj::from("/"))))
                    }
                    "job-lost" => {
                        self.signal("NameOwnerChanged", "org.ofono");
                        r.append1(Variant((0u32, Obj::from("/"))))
                    }
                    _ => r.append1(Variant((0u32, Obj::from("/")))),
                }
            }
            (SVC, name) if name.starts_with("Exec") => {
                let cmd = name.strip_suffix("Ex").unwrap_or(name);
                let mut argv = match cmd {
                    "ExecStart" => vec![
                        R1,
                        "--service",
                        "--bus-socket",
                        "/run/dbus/system_bus_socket",
                    ],
                    "ExecStartPost" => vec![READY, "${MAINPID}"],
                    "ExecStartPre" | "ExecCondition" | "ExecStop" | "ExecStopPost"
                    | "ExecReload" => vec![],
                    _ => panic!("unexpected command {cmd}"),
                };
                if bad {
                    argv.push("/unexpected")
                }
                let mut records: Vec<Exec> = vec![];
                if !argv.is_empty() && change != "missing-command" {
                    let mut row: Exec = (
                        argv[0].into(),
                        argv.into_iter().map(String::from).collect(),
                        change == "ignored",
                        100,
                        10,
                        140,
                        40,
                        pid,
                        code,
                        status,
                    );
                    if cmd == "ExecStartPost" {
                        row.5 = 118;
                        row.6 = 18;
                        row.7 = if change == "new-ready" { 506 } else { 502 };
                        row.8 = 1;
                        row.9 = 0;
                    }
                    match (cmd, change) {
                        ("ExecStart", "owner-pid") => row.7 = 505,
                        ("ExecStart", "owner-result") => row.9 = 1,
                        ("ExecStartPost", "post-reused-pid") => row.7 = pid,
                        ("ExecStartPost", "post-failed") => row.9 = 1,
                        ("ExecStartPost", "post-killed") => row.8 = 2,
                        _ => (),
                    }
                    if self.fault == "only-main-record" {
                        (row.3, row.4, row.5, row.6, row.7, row.8, row.9) = (0, 0, 0, 0, 0, 0, 0);
                    }
                    if change == "different-path" {
                        row.0 = "/unexpected".into()
                    }
                    if change == "duplicate-command" {
                        records.push(row.clone())
                    }
                    records.push(row);
                }
                if cmd == name {
                    return r.append1(Variant(records));
                }
                let ex = records
                    .into_iter()
                    .map(|a| {
                        (
                            a.0,
                            a.1,
                            if change == "prefix" {
                                vec!["ignore-failure"]
                            } else {
                                vec![]
                            },
                            a.3,
                            a.4,
                            a.5,
                            a.6,
                            a.7 + u32::from(change == "exec-desync"),
                            a.8,
                            a.9,
                        )
                    })
                    .collect::<Vec<_>>();
                r.append1(Variant(ex))
            }
            _ => panic!("unexpected {iface} {key}"),
        }
    }
}

fn run(fault: &'static str, mutations: Option<(&'static str, u32)>) -> (Rc<Fixture>, Result<()>) {
    let fixture = Rc::new(Fixture {
        fault,
        mutations,
        ..Fixture::default()
    });
    let result = verify_retirement(&fixture);
    assert_eq!(fixture.waits.get(), 0, "no startup polling");
    assert_eq!(fixture.reads.get(), 0, "no client rediscovery");
    let (case, pass) = mutations.unwrap_or((fault, 0));
    println!(
        "RETIRE\t{case}\t{pass}\t{}\t{}\t{}\t{}\t{}",
        result.err().unwrap_or("ok"),
        fixture.snapshots.get(),
        fixture.adapter_reads.get(),
        fixture.jobs.get(),
        fixture.sends.get()
    );
    (fixture, result)
}

#[test]
fn two_complete_samples_without_account_or_global_jobs() {
    let _: fn() -> Result<()> = retirement;
    for case in [
        "clean-exit",
        "normal-stop",
        "ended",
        "policy-denied",
        "only-main-record",
    ] {
        let (f, result) = run(case, None);
        assert_eq!(result, Ok(()), "{case}");
        assert_eq!(f.matches.get(), 3);
        assert_eq!(f.ids.get(), 3);
        assert_eq!(f.units.get(), 2);
        assert_eq!(f.snapshots.get(), 2);
        assert_eq!(f.status_reads.get(), 4);
        assert_eq!(f.adapter_reads.get(), 2);
        assert_eq!(f.jobs.get(), 2);
        assert_eq!(f.socket_reads.get(), 2);
        assert!(f.out.borrow().is_empty());
    }
}

#[test]
fn adapter_must_be_original_dead_and_clean_in_both_passes() {
    for case in [
        "other-path",
        "wrong-path-type",
        "missing",
        "Id",
        "LoadState",
        "FragmentPath",
        "ActiveState",
        "SubState",
        "Type",
        "User",
        "Group",
        "BusName",
        "Restart",
        "Result",
        "Names",
        "DropInPaths",
        "Transient",
        "NeedDaemonReload",
        "ControlPID",
        "MainPID",
        "NRestarts",
        "RestartPreventExitStatus",
        "SuccessExitStatus",
        "signals",
        "KillSignal",
        "ExecMainPID",
        "signed-pid",
        "pid-1",
        "pid-mm",
        "pid-max",
        "ExecMainCode",
        "ExecMainStatus",
        "unsigned-status",
        "exit-term",
        "bad-signal-code",
        "unclean-sigkill",
        "sig-zero",
        "ExecMainStartTimestampMonotonic",
        "ExecMainExitTimestampMonotonic",
        "ActiveEnterTimestampMonotonic",
        "ActiveExitTimestampMonotonic",
        "InactiveEnterTimestampMonotonic",
        "late-stop",
        "simultaneous",
        "owner-pid",
        "owner-result",
        "post-reused-pid",
        "post-failed",
        "post-killed",
        "Job",
        "wrong-job-path",
        "wrong-job-kind",
        "wrong-job-id",
        "job-error",
        "job-tail",
        "job-timeout",
        "job-lost",
        "ExecCondition",
        "ExecStart",
        "ExecStartPre",
        "ExecStartPost",
        "ExecStop",
        "ExecStopPost",
        "ExecReload",
        "ExecConditionEx",
        "ExecStartEx",
        "ExecStartPreEx",
        "ExecStartPostEx",
        "ExecStopEx",
        "ExecStopPostEx",
        "ExecReloadEx",
        "different-path",
        "ignored",
        "duplicate-command",
        "missing-command",
        "prefix",
        "exec-desync",
    ] {
        for pass in 1..=2 {
            let (f, result) = run("ready", Some((case, pass)));
            assert!(result.is_err(), "{case} pass {pass}");
            assert_eq!(f.adapter_reads.get(), pass, "{case} pass {pass}");
            assert_eq!(f.snapshots.get(), pass);
        }
    }
}

#[test]
fn independently_admissible_but_different_stops_do_not_compose() {
    for case in [
        "different-pid",
        "new-ready",
        "different-exit",
        "different-time",
    ] {
        for pass in 1..=2 {
            let (f, result) = run("ready", Some((case, pass)));
            assert_eq!(result, Err(CHANGED), "{case} pass {pass}");
            assert_eq!(f.jobs.get(), 2);
        }
    }
}

#[test]
fn refuse_unstable_owners_transport_or_service() {
    for case in [
        "bad-socket",
        "changed-socket",
        "missing-socket",
        "unavailable",
        "serial",
        "sender",
        "dest",
        "bad-owner",
        "bad-unique",
        "manager-pid",
        "manager-user",
        "client-user",
        "mm-pid",
        "mm-user",
        "bus-change",
        "occupied",
        "activatable",
        "claim",
        "activatable-late",
        "manager-changed",
        "owner-changed",
        "pid-changed",
        "loss",
        "end-mm",
        "end-pid1",
        "end-adapter",
        "unit-path",
        "Id",
        "LoadState",
        "ActiveState",
        "FragmentPath",
        "Type",
        "BusName",
        "Restart",
        "DropInPaths",
        "MainPID",
        "ControlPID",
        "ExecStart",
        "ExecStartPost",
        "ignore-errors",
        "bad-type",
        "later-main",
        "mm-reload",
        "mm-reload-late",
    ] {
        let (_, result) = run(case, None);
        assert!(result.is_err(), "{case}");
    }
}

#[test]
fn both_idle_readings_are_required_without_waiting() {
    for case in [
        "wrong-state",
        "no-voice",
        "without-release",
        "remote-error",
        "forged-wait",
        "timeout",
        "transport",
        "single",
        "unknown-flags",
        "uncertain",
        "bound-ussd",
        "sms-busy",
        "mixed",
        "disabled",
        "version",
        "sim-path",
        "modem-path",
        "wrong-slot",
        "zero",
        "duplicate-slot",
        "duplicate-child",
        "unbound-child",
        "bad-child",
        "pending",
        "trailing",
        "inactive",
        "ussd-state",
        "live",
        "missing-call",
        "extra-call",
        "changed-child",
        "generation",
        "torn",
        "late-error",
        "late-no-voice",
        "late-pending",
        "late-call",
        "late-inactive",
        "late-ussd",
    ] {
        let (f, result) = run(case, None);
        assert!(result.is_err(), "{case}");
        if case.starts_with("late-") || matches!(case, "generation" | "torn" | "changed-child") {
            assert_eq!(f.snapshots.get(), 2, "{case}");
        } else {
            assert_eq!(f.snapshots.get(), 1, "{case}");
        }
    }
}

#[test]
fn the_stopped_adapter_may_carry_only_a_verified_type_wide_drop_in() {
    let (f, result) = run("fedora", None);
    assert_eq!(result, Ok(()));
    // Two samples, each: the manager's unit and the adapter's.
    assert_eq!(f.shared.borrow().len(), 4);
    for case in ["fedora-unverified", "fedora-prefix"] {
        let (_, result) = run(case, None);
        assert_eq!(result, Err(BAD), "{case}");
    }
}
