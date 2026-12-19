// SPDX-License-Identifier: GPL-2.0-or-later
//! Fake file and transport ports. Only inert libdbus messages in memory.
mod retirement;
use super::*;
use super::{bus::Port, local::Local};
use dbus::arg::{Dict, Variant};
use dbus::{Message, MessageType, Path};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::Duration;

const DRIVER: &str = "org.freedesktop.DBus";
const MM: &str = "org.freedesktop.ModemManager1";
const MANAGER: &str = "org.freedesktop.systemd1";
const PID1: &str = ":1.0";
const PEER: &str = ":1.78";
const SELF: &str = ":1.77";
const SERVICE: &str = "/org/freedesktop/systemd1/unit/a22x_2dmodemd_2eservice";
const PROGRAM: &str = "/run/a22x/libexec/a22x-mm-launch";
const CALL: &str = "/org/freedesktop/ModemManager1/Call/8";
const SMS: &str = "/org/freedesktop/ModemManager1/SMS/7";
type Obj = Path<'static>;
type Exec = (String, Vec<String>, bool, u64, u64, u64, u64, u32, i32, i32);
type Line = (Obj, (Obj, u32, u64, u32));
type Child = (Obj, (u32, u64, bool));
#[derive(Default)]
struct Fixture {
    fault: &'static str,
    elapsed: Cell<Duration>,
    out: RefCell<VecDeque<Message>>,
    sends: Cell<u32>,
    opened: Cell<bool>,
    reads: Cell<u32>,
    socket_reads: Cell<u32>,
    adapter_reads: Cell<u32>,
    jobs: Cell<u32>,
    status_reads: Cell<u32>,
    mutations: Option<(&'static str, u32)>,
    ids: Cell<u32>,
    snapshots: Cell<u32>,
    units: Cell<u32>,
    waits: Cell<u32>,
    matches: Cell<u32>,
    shared: RefCell<Vec<String>>,
}
/// Fedora's type-wide drop-in, which systemd lists on every service.
const FEDORA: &str = "/usr/lib/systemd/system/service.d/10-timeout-abort.conf";
const OWN_DROP: &str = "/run/systemd/system/a22x-modemd.service.d/00-a22x-boot-layout.conf";
/// systemd's DropInPaths of a22x-modemd.service for this fault.
fn mm_drop_ins(fault: &str) -> Vec<&'static str> {
    match fault {
        "fedora" | "fedora-unverified" => vec![OWN_DROP, FEDORA],
        "fedora-first" => vec![FEDORA, OWN_DROP],
        "fedora-prefix" => vec![
            OWN_DROP,
            "/usr/lib/systemd/system/a22x-.service.d/10-timeout-abort.conf",
        ],
        "fedora-elsewhere" => vec![OWN_DROP, "/opt/service.d/10-timeout-abort.conf"],
        "fedora-only" => vec![FEDORA],
        _ => vec![OWN_DROP],
    }
}
fn instance(fault: &'static str) -> Rc<Fixture> {
    Rc::new(Fixture {
        fault,
        ..Fixture::default()
    })
}

impl Platform for Rc<Fixture> {
    type Transport = Rc<Fixture>;
    fn socket(&self) -> Result<local::Stamp> {
        let n = self.socket_reads.get() + 1;
        self.socket_reads.set(n);
        if self.fault == "bad-socket" || n == 2 && self.fault == "missing-socket" {
            return Err(DENIED);
        }
        Ok(local::Stamp::test(if self.fault == "changed-socket" {
            n.into()
        } else {
            1
        }))
    }
    fn local(&self) -> Result<Local> {
        let second = self.reads.get() == 1;
        self.reads.set(self.reads.get() + 1);
        let group = if self.fault == "policy-denied" || second && self.fault == "removed" {
            "wheel:x:999:other\n"
        } else {
            "wheel:x:999:client\n"
        };
        let account = if second && self.fault == "different-user" {
            "client:x:83:4::/:/bin/sh\n"
        } else {
            "client:x:75001:4::/:/bin/sh\n"
        };
        let uid = account::select(account, group, None)?;
        Ok(Local::test(
            uid,
            if second && self.fault == "file-replaced" {
                3
            } else {
                1
            },
        ))
    }
    fn open(&self) -> Result<Self::Transport> {
        assert!(!self.opened.replace(true));
        if self.fault == "unavailable" {
            return Err(BAD);
        }
        Ok(self.clone())
    }
}
impl Fixture {
    fn signal(&self, member: &str, arg: &str) {
        let mut m = Message::new_signal("/org/freedesktop/DBus", DRIVER, member).unwrap();
        m.set_sender(Some(DRIVER.into()));
        m.set_destination(Some(SELF.into()));
        self.out
            .borrow_mut()
            .push_back(if member == "NameAcquired" {
                m.append1(arg)
            } else {
                m.append3(arg, PEER, ":1.79")
            });
    }
    fn driver(&self, m: &Message, k: &str, r: Message) -> Message {
        assert_eq!(m.interface().as_deref(), Some(DRIVER));
        assert_eq!(m.path().as_deref(), Some("/org/freedesktop/DBus"));
        let arg = m.read1::<&str>().ok();
        match k {
            "Hello" => {
                assert_eq!(self.sends.get(), 1);
                self.signal("NameAcquired", SELF);
                r.append1(SELF)
            }
            "AddMatch" => {
                let name = [MANAGER, MM, "org.ofono"][self.matches.get() as usize];
                assert!(arg
                    .unwrap()
                    .ends_with(&format!("member='NameOwnerChanged',arg0='{name}'")));
                self.matches.set(self.matches.get() + 1);
                r
            }
            "GetId" => {
                self.ids.set(self.ids.get() + 1);
                r.append1(if self.fault == "bus-change" && self.ids.get() >= 2 {
                    "ffffffffffffffffffffffffffffffff"
                } else {
                    "0123456789abcdef0123456789abcdef"
                })
            }
            "GetNameOwner" => match arg.unwrap() {
                MANAGER if self.fault == "manager-changed" && self.ids.get() == 2 => {
                    r.append1(":1.80")
                }
                MANAGER => r.append1(PID1),
                MM => r.append1(match self.fault {
                    "bad-owner" => MM,
                    "bad-unique" => ":1.078",
                    "owner-changed" if self.ids.get() == 2 => ":1.79",
                    _ => PEER,
                }),
                _ => panic!(),
            },
            "GetConnectionUnixUser" => r.append1(match arg.unwrap() {
                PID1 if self.fault == "manager-user" => 11u32,
                SELF if self.fault == "client-user" => 12,
                PEER if self.fault == "mm-user" => 13,
                SELF | PEER | PID1 | ":1.79" | ":1.80" => 0,
                _ => panic!(),
            }),
            "GetConnectionUnixProcessID" => r.append1(match arg.unwrap() {
                PID1 if self.fault == "manager-pid" => 12u32,
                PID1 | ":1.80" => 1,
                PEER if self.fault == "mm-pid" => 1,
                PEER if self.ids.get() == 2 && self.fault == "pid-changed" => 456,
                PEER | ":1.79" => 455,
                _ => panic!(),
            }),
            "ListActivatableNames" => r.append1(
                if self.fault == "activatable"
                    || self.ids.get() == 2 && self.fault == "activatable-late"
                {
                    vec!["org.ofono"]
                } else {
                    vec![MM]
                },
            ),
            "NameHasOwner" => {
                assert_eq!(arg, Some("org.ofono"));
                r.append1(self.fault == "occupied" || self.fault == "claim" && self.ids.get() == 2)
            }
            _ => panic!(),
        }
    }
    fn manager(&self, m: &Message, k: &str, r: Message) -> Message {
        if k == "GetUnit" && m.read1::<&str>().unwrap() == "a22x-ofono.service"
            || m.path().as_deref() == Some(retirement::ADAPTER)
        {
            return self.adapter(m, k, r);
        }
        if k == "GetUnit" {
            self.units.set(self.units.get() + 1);
            assert_eq!(m.path().as_deref(), Some("/org/freedesktop/systemd1"));
            assert_eq!(
                m.interface().as_deref(),
                Some("org.freedesktop.systemd1.Manager")
            );
            assert_eq!(m.read1::<&str>().unwrap(), "a22x-modemd.service");
            return r.append1(Obj::from(if self.fault == "unit-path" {
                "/other"
            } else {
                SERVICE
            }));
        }
        assert_eq!(k, "Get");
        assert_eq!(m.path().as_deref(), Some(SERVICE));
        assert_eq!(
            m.interface().as_deref(),
            Some("org.freedesktop.DBus.Properties")
        );
        let (iface, key) = m.read2::<&str, &str>().unwrap();
        assert_eq!(
            iface,
            if matches!(
                key,
                "Id" | "LoadState"
                    | "FragmentPath"
                    | "ActiveState"
                    | "DropInPaths"
                    | "NeedDaemonReload"
            ) {
                "org.freedesktop.systemd1.Unit"
            } else {
                "org.freedesktop.systemd1.Service"
            }
        );
        let bad = key == self.fault;
        let exec: Exec = (
            PROGRAM.into(),
            vec![PROGRAM.into()],
            false,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
        );
        match key {
            "Id" | "LoadState" | "FragmentPath" | "ActiveState" | "Type" | "BusName"
            | "Restart" => r.append1(Variant(if bad {
                "wrong"
            } else {
                match key {
                    "Id" => "a22x-modemd.service",
                    "LoadState" => "loaded",
                    "ActiveState" => "active",
                    "Type" => "dbus",
                    "Restart" => "on-failure",
                    "BusName" => MM,
                    _ => "/run/systemd/system/a22x-modemd.service",
                }
            })),
            "NeedDaemonReload" => r.append1(Variant(
                self.fault == "mm-reload"
                    || self.fault == "mm-reload-late" && self.units.get() == 2,
            )),
            "DropInPaths" => r.append1(Variant(if bad { vec![] } else { mm_drop_ins(self.fault) })),
            "MainPID" => {
                if self.fault == "bad-type" {
                    return r.append1(Variant("455"));
                }
                r.append1(Variant(
                    if bad || self.units.get() == 2 && self.fault == "later-main" {
                        456u32
                    } else {
                        455
                    },
                ))
            }
            "ControlPID" | "NRestarts" => r.append1(Variant(u32::from(bad))),
            "ExecStart" => {
                let mut cmd = exec;
                if bad {
                    cmd.1.push("unwanted".into())
                }
                if self.fault == "ignore-errors" {
                    cmd.2 = true
                }
                r.append1(Variant(vec![cmd]))
            }
            "ExecStartPost" => r.append1(Variant(if bad { vec![exec] } else { vec![] })),
            _ => panic!(),
        }
    }
    fn sample(&self, m: &Message, r: Message) -> Message {
        let n = self.snapshots.get() + 1;
        self.snapshots.set(n);
        assert_eq!(m.path().as_deref(), Some("/org/freedesktop/ModemManager1"));
        assert_eq!(m.interface().as_deref(), Some("org.a22x.ModemAuthority1"));
        let wrong = matches!(
            self.fault,
            "wrong-state" | "owner-during-wait" | "forged-wait"
        ) || self.fault == "warming" && n <= 2
            || self.fault == "late-error" && n == 2;
        if wrong || self.fault == "remote-error" {
            let code = if wrong {
                "org.freedesktop.ModemManager1.Error.Core.WrongState"
            } else {
                "org.freedesktop.DBus.Error.AccessDenied"
            };
            return m.error(&code.into(), c"synthetic");
        }
        let mut lines: Vec<Line> = vec![
            (
                "/org/freedesktop/ModemManager1/Modem/0".into(),
                ("/org/freedesktop/ModemManager1/SIM/0".into(), 1, 19, 71),
            ),
            (
                "/org/freedesktop/ModemManager1/Modem/1".into(),
                ("/org/freedesktop/ModemManager1/SIM/1".into(), 2, 21, 71),
            ),
        ];
        let mut children: Vec<Child> = vec![(SMS.into(), (1, 19, false))];
        match self.fault {
            "warming" if n == 3 => {
                for l in &mut lines {
                    l.1 .3 = 6
                }
            }
            "no-voice" => {
                for l in &mut lines {
                    l.1 .3 = 6
                }
            }
            "warm-swapped" if n == 1 => {
                for l in &mut lines {
                    l.1 .3 = 6
                }
            }
            "warm-swapped" | "generation" if n == 2 => lines[1].1 .2 += 1,
            "torn" if n == 2 => lines.truncate(1),
            "single" => lines.truncate(1),
            "changed-child" if n == 2 => children.clear(),
            "unknown-flags" => lines[1].1 .3 = 128,
            "uncertain" => lines[1].1 .3 |= 32,
            "bound-ussd" => lines[1].1 .3 |= 8,
            "sms-busy" => lines[0].1 .3 |= 16,
            "mixed" => lines[0].1 .3 = 6,
            "disabled" => {
                for l in &mut lines {
                    l.1 .3 = 0
                }
            }
            "version" => return r.append1(2u32),
            "sim-path" => lines[1].1 .0 = lines[0].1 .0.clone(),
            "modem-path" => lines[1].0 = lines[0].0.clone(),
            "wrong-slot" => lines[1].1 .1 = 1,
            "zero" => lines[0].1 .2 = 0,
            "duplicate-slot" => lines.push(lines[0].clone()),
            "duplicate-child" => children.push(children[0].clone()),
            "unbound-child" => children[0].1 .1 = 1,
            "bad-child" => children[0].0 = "/other".into(),
            "pending" => children[0].1 .2 = true,
            "late-pending" if n == 2 => children[0].1 .2 = true,
            "without-release" => lines[1].1 .3 = 7,
            "late-no-voice" if n == 2 => lines.iter_mut().for_each(|l| l.1 .3 = 6),
            "late-call" => children.push((CALL.into(), (1, 19, false))),
            "ended" | "live" | "missing-call" => children.push((CALL.into(), (1, 19, false))),
            _ => (),
        }
        if n.is_multiple_of(2) {
            lines.reverse()
        }
        r.append3(1u32, Dict::new(lines), Dict::new(children))
    }
    fn mm(&self, m: &Message, k: &str, r: Message) -> Message {
        let path = m.path().unwrap();
        match k {
            "GetSnapshot" => self.sample(m, r),
            "Get" => {
                let (iface, key) = m.read2::<&str, &str>().unwrap();
                assert_eq!(
                    m.interface().as_deref(),
                    Some("org.freedesktop.DBus.Properties")
                );
                match (iface, key) {
                    ("org.freedesktop.ModemManager1.Sim", "Active") => {
                        assert!(path.starts_with("/org/freedesktop/ModemManager1/SIM/"));
                        self.status_reads.set(self.status_reads.get() + 1);
                        r.append1(Variant(
                            self.fault != "inactive"
                                && !(self.fault == "late-inactive" && self.snapshots.get() == 2),
                        ))
                    }
                    ("org.freedesktop.ModemManager1.Modem.Modem3gpp.Ussd", "State") => {
                        assert!(path.starts_with("/org/freedesktop/ModemManager1/Modem/"));
                        r.append1(Variant(
                            if self.fault == "ussd-state"
                                || self.fault == "late-ussd" && self.snapshots.get() == 2
                            {
                                2u32
                            } else {
                                1
                            },
                        ))
                    }
                    ("org.freedesktop.ModemManager1.Call", "State") => {
                        assert_eq!(&*path, CALL);
                        r.append1(Variant(
                            if self.fault == "live"
                                || self.fault == "late-call" && self.snapshots.get() == 2
                            {
                                4i32
                            } else {
                                7
                            },
                        ))
                    }
                    _ => panic!(),
                }
            }
            "ListCalls" => {
                assert_eq!(
                    m.interface().as_deref(),
                    Some("org.freedesktop.ModemManager1.Modem.Voice")
                );
                let calls = if path.ends_with("/0")
                    && matches!(self.fault, "live" | "ended" | "extra-call" | "late-call")
                {
                    vec![Obj::from(CALL)]
                } else {
                    vec![]
                };
                r.append1(calls)
            }
            _ => panic!("only authority and status reads permitted"),
        }
    }
}
impl Port for Rc<Fixture> {
    fn elapsed(&self) -> Duration {
        self.elapsed.get()
    }
    fn wait(&self, pace: Duration) {
        assert_eq!(pace, super::bus::SAMPLE);
        self.elapsed.set(self.elapsed.get() + pace);
        self.waits.set(self.waits.get() + 1);
        if self.fault == "owner-during-wait" {
            self.signal("NameOwnerChanged", MM)
        }
    }
    fn shared_drop_in(&self, path: &str) -> Result<()> {
        assert!(drop_in::shared_service(path));
        self.shared.borrow_mut().push(path.into());
        if self.fault == "fedora-unverified" {
            return Err(BAD);
        }
        Ok(())
    }
    fn send(&self, mut m: Message) -> Result<u32> {
        assert!(!m.get_auto_start());
        assert!(!m.get_no_reply());
        assert_eq!(m.msg_type(), MessageType::MethodCall);
        assert!(self.out.borrow().is_empty());
        let serial = self.sends.get() + 1;
        self.sends.set(serial);
        m.set_serial(if self.fault == "serial" {
            serial + 1
        } else {
            serial
        });
        let dest = m.destination().unwrap().to_string();
        let method = m.member().unwrap().to_string();
        let r = m.method_return();
        let mut reply = match dest.as_str() {
            DRIVER => self.driver(&m, &method, r),
            PID1 => self.manager(&m, &method, r),
            PEER => self.mm(&m, &method, r),
            _ => panic!("only pinned recipients"),
        };
        if self.fault == "loss" && method == "GetSnapshot" {
            self.signal("NameOwnerChanged", MM)
        }
        if self.fault == "trailing" && method == "GetSnapshot" {
            reply = reply.append1(false)
        }
        if self.fault == "transport" && method == "GetSnapshot" {
            return Err(BAD);
        }
        if self.fault == "timeout" && method == "GetSnapshot" {
            self.elapsed
                .set(self.elapsed.get() + Duration::from_secs(2))
        }
        let wrong =
            self.fault == "sender" || self.fault == "forged-wait" && method == "GetSnapshot";
        reply.set_sender(Some(if wrong { ":1.66" } else { dest.as_str() }.into()));
        reply.set_destination(Some(
            if self.fault == "dest" { ":1.40" } else { SELF }.into(),
        ));
        self.out.borrow_mut().push_back(reply);
        if self.ids.get() == 3 && method == "GetId" {
            match self.fault {
                "end-mm" => self.signal("NameOwnerChanged", MM),
                "end-pid1" => self.signal("NameOwnerChanged", MANAGER),
                "end-adapter" => self.signal("NameOwnerChanged", "org.ofono"),
                _ => (),
            }
        }
        Ok(serial)
    }
    fn receive(&self, timeout: Duration) -> Result<Option<Message>> {
        assert!(timeout <= Duration::from_millis(1500));
        Ok(self.out.borrow_mut().pop_front())
    }
}
fn rejected(case: &'static str) -> (&'static str, Rc<Fixture>) {
    let m = instance(case);
    let reason = collect(&m)
        .err()
        .unwrap_or_else(|| panic!("unexpected plan for {case}"));
    println!(
        "PREPARE\t{case}\t{reason}\t{}\t{}\t{}",
        m.reads.get(),
        m.snapshots.get(),
        m.waits.get()
    );
    (reason, m)
}
#[test]
fn ready_and_warming_issue_only_the_canonical_plan() {
    for case in ["ready", "ended", "warming"] {
        let m = instance(case);
        let argv = collect(&m).unwrap().argv();
        assert_eq!(
            argv,
            [
                "/run/a22x-selected/libexec/a22x-ofono/a22x-ofono-owner",
                "--prepare",
                "--bus-socket",
                "/run/dbus/system_bus_socket",
                "--mm-owner",
                ":1.78",
                "--mm-pid",
                "455",
                "--client-uid",
                "75001"
            ]
        );
        assert_eq!(m.units.get(), 2);
        assert_eq!(m.reads.get(), 2);
        assert_eq!(m.ids.get(), 3);
        assert_eq!(m.matches.get(), 3);
        assert_eq!(m.snapshots.get(), if case == "warming" { 5 } else { 2 });
        assert_eq!(m.waits.get(), if case == "warming" { 3 } else { 0 });
        assert!(m.out.borrow().is_empty());
        println!(
            "PREPARE\t{case}\tok\t2\t{}\t{}",
            m.snapshots.get(),
            m.waits.get()
        );
    }
}
#[test]
fn only_bounded_readiness_before_the_first_complete_pair() {
    for case in ["wrong-state", "no-voice"] {
        let (reason, m) = rejected(case);
        assert_eq!(reason, TIMEOUT);
        assert_eq!(m.snapshots.get(), 48);
        assert_eq!(m.waits.get(), 47);
        assert!(m.elapsed.get() <= Duration::from_secs(12));
    }
    for case in ["owner-during-wait", "warm-swapped"] {
        let (reason, m) = rejected(case);
        assert_eq!(reason, CHANGED);
        assert_eq!(m.waits.get(), 1);
    }
    for case in [
        "late-error",
        "forged-wait",
        "timeout",
        "transport",
        "remote-error",
        "loss",
    ] {
        let (_, m) = rejected(case);
        assert_eq!(m.snapshots.get(), if case == "late-error" { 2 } else { 1 });
        assert_eq!(m.waits.get(), 0);
    }
}
#[test]
fn no_plan_on_occupied_wrong_or_changed_owners() {
    for case in [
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
        "occupied",
        "activatable",
    ] {
        let (_, m) = rejected(case);
        assert_eq!(m.units.get(), 0);
        assert_eq!(m.snapshots.get(), 0);
    }
    for case in ["bus-change", "claim", "owner-changed", "pid-changed"] {
        let (_, m) = rejected(case);
        assert_eq!(m.snapshots.get(), 2);
        assert_eq!(m.waits.get(), 0);
    }
}
#[test]
fn prove_the_exact_loaded_unit_before_reading_authority() {
    for case in [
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
    ] {
        let (_, m) = rejected(case);
        assert_eq!(m.units.get(), 1);
        assert_eq!(m.snapshots.get(), 0);
    }
    assert_eq!(rejected("later-main").1.units.get(), 2);
}
#[test]
fn require_two_quiet_matching_bindings_and_no_pending_work() {
    for case in [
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
    ] {
        let (_, m) = rejected(case);
        assert_eq!(m.snapshots.get(), 1);
        assert_eq!(m.waits.get(), 0);
    }
    for case in ["changed-child", "generation", "torn"] {
        let (_, m) = rejected(case);
        assert_eq!(m.snapshots.get(), 2);
        assert_eq!(m.waits.get(), 0);
    }
}
#[test]
fn local_access_must_still_hold() {
    let (reason, m) = rejected("policy-denied");
    assert_eq!(reason, DENIED);
    assert!(!m.opened.get());
    for case in ["removed", "different-user", "file-replaced"] {
        let (reason, m) = rejected(case);
        assert_eq!(reason, if case == "removed" { DENIED } else { CHANGED });
        assert_eq!(m.reads.get(), 2);
        assert_eq!(m.waits.get(), 0);
    }
}

#[test]
fn a_verified_type_wide_drop_in_is_checked_as_a_file_and_ignored() {
    for case in ["fedora", "fedora-first"] {
        let m = instance(case);
        assert!(collect(&m).is_ok(), "{case}");
        // Each of the two unit samples checks the file.
        assert_eq!(*m.shared.borrow(), [FEDORA, FEDORA]);
    }
    let m = instance("ready");
    assert!(collect(&m).is_ok());
    assert!(m.shared.borrow().is_empty());
    for case in [
        "fedora-unverified",
        "fedora-prefix",
        "fedora-elsewhere",
        "fedora-only",
    ] {
        let (reason, m) = rejected(case);
        assert_eq!(reason, BAD, "{case}");
        assert_eq!(m.snapshots.get(), 0);
        assert_eq!(
            m.shared.borrow().len(),
            usize::from(case == "fedora-unverified")
        );
    }
}
