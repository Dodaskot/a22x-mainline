// SPDX-License-Identifier: GPL-2.0-or-later
//! All interactions are in-memory messages, even the bus driver.
use crate::bus::{SERVICE, Transport, UNIT};
use crate::units::{Command, TestRow};
use crate::{DROP_IN, MM, OFONO, STORE, WRITER_PATH};
use a22x_admission_native::{LAUNCHER, MM_NAME, R1_LAYOUT, R1_OWNER, R1_READY, Result, SKIPPED};
use dbus::arg::{Append, Arg, Variant};
use dbus::{Message, Path};
use std::cell::Cell;
use std::time::Duration;

pub const DRIVER: &str = "org.freedesktop.DBus";
pub const OWNER: &str = ":1.31";

pub fn response<T: Append>(m: &Message, sender: &str, value: T) -> Message {
    let mut r = m.method_return().append1(value);
    r.set_serial(99);
    r.set_sender(Some(sender.into()));
    r
}

pub fn prop<T: Append + Arg>(m: &Message, value: T) -> Message {
    response(m, OWNER, Variant(value))
}

pub fn cmd<F>(args: &[&str], flags: F) -> Command<F> {
    (
        args[0].into(),
        args.iter().map(|s| (*s).into()).collect(),
        flags,
        1,
        2,
        0,
        0,
        0,
        0,
        0,
    )
}

pub fn test_row(launch: bool) -> TestRow {
    (
        SKIPPED.kind.into(),
        false,
        true,
        SKIPPED.parameter.into(),
        if launch { -1 } else { 0 },
    )
}

pub fn path(id: &str) -> Path<'static> {
    let path = match id {
        MM => "/org/freedesktop/systemd1/unit/a22x_2dmodemd_2eservice",
        OFONO => "/org/freedesktop/systemd1/unit/a22x_2dofono_2eservice",
        STORE => "/org/freedesktop/systemd1/unit/a22x_2dsms_2dstore_2eservice",
        _ => panic!("unexpected unit"),
    };
    path.into()
}

#[derive(Default)]
pub struct Mock {
    pub launching: bool,
    pub passes: Cell<u32>,
    pub hellos: Cell<u32>,
    pub calls: Cell<u32>,
}

impl Mock {
    pub fn starting() -> Self {
        Self {
            launching: true,
            ..Self::default()
        }
    }

    fn driver(&self, m: &Message, op: &str) -> Message {
        assert_eq!(m.path().as_deref(), Some("/org/freedesktop/DBus"));
        assert_eq!(m.interface().as_deref(), Some(DRIVER));
        match op {
            "Hello" => {
                self.hellos.set(self.hellos.get() + 1);
                response(m, DRIVER, ":1.100")
            }
            "GetId" => {
                self.passes.set(self.passes.get() + 1);
                response(m, DRIVER, "0123456789abcdef0123456789abcdef")
            }
            "GetNameOwner" => {
                assert_eq!(m.get1::<&str>(), Some("org.freedesktop.systemd1"));
                response(m, DRIVER, OWNER)
            }
            "GetConnectionUnixProcessID" | "GetConnectionUnixUser" => {
                assert!(matches!(m.get1::<&str>(), Some(OWNER | ":1.38")));
                response(m, DRIVER, u32::from(op == "GetConnectionUnixProcessID"))
            }
            "NameHasOwner" => {
                assert!(matches!(m.get1::<&str>(), Some(MM_NAME | "org.ofono")));
                response(m, DRIVER, false)
            }
            _ => panic!("unexpected driver method {op}"),
        }
    }

    pub fn answer(&self, m: &Message) -> Message {
        let op = m.member().unwrap();
        if m.destination().as_deref() == Some(DRIVER) {
            return self.driver(m, &op);
        }
        assert_eq!(m.destination().as_deref(), Some(OWNER));
        if &*op == "GetUnit" {
            assert_eq!(
                m.interface().as_deref(),
                Some("org.freedesktop.systemd1.Manager")
            );
            assert_eq!(m.path().as_deref(), Some("/org/freedesktop/systemd1"));
            return response(m, OWNER, path(m.get1::<&str>().unwrap()));
        }
        assert_eq!(&*op, "Get");
        assert_eq!(
            m.interface().as_deref(),
            Some("org.freedesktop.DBus.Properties")
        );
        let id = [MM, OFONO, STORE]
            .into_iter()
            .find(|name| m.path().unwrap() == path(name))
            .unwrap();
        let (interface, name) = m.read2::<&str, &str>().unwrap();
        let launching = self.launching && id == MM;
        match (interface, name) {
            (UNIT, "Id") => prop(m, id),
            (UNIT, "LoadState") => prop(m, "loaded"),
            (UNIT, "ActiveState") => prop(m, if launching { "activating" } else { "inactive" }),
            (UNIT, "DropInPaths") => prop(m, if id == MM { vec![DROP_IN] } else { vec![] }),
            (UNIT, "FragmentPath") => prop(m, format!("/run/systemd/system/{id}")),
            (UNIT, "NeedDaemonReload") => prop(m, false),
            (UNIT, "SubState") if id == STORE => prop(m, "dead"),
            (UNIT, "Job") if id == STORE => prop(m, (0u32, Path::new("/").unwrap())),
            (UNIT, "ConditionResult") if id == STORE => prop(m, !self.launching),
            (UNIT, "Conditions") if id == STORE => prop(m, vec![test_row(self.launching)]),
            (SERVICE, "MainPID") => prop(m, if launching { 40u32 } else { 0u32 }),
            (SERVICE, "ControlPID" | "NRestarts") => prop(m, 0u32),
            (SERVICE, "Type") => prop(m, if id == MM { "dbus" } else { "exec" }),
            (SERVICE, "BusName") => prop(m, if id == MM { MM_NAME } else { "" }),
            (SERVICE, "Restart") => prop(
                m,
                match id {
                    STORE => "always",
                    MM => "on-failure",
                    _ => "no",
                },
            ),
            (SERVICE, "RestartPreventExitStatus") => {
                let codes = match id {
                    STORE => vec![73i32],
                    MM => vec![78],
                    _ => vec![],
                };
                prop(m, (codes, Vec::<i32>::new()))
            }
            (SERVICE, command) => {
                let base = command.strip_suffix("Ex").unwrap_or(command);
                let argv = match (id, base) {
                    (MM, "ExecStart") => Some(&[LAUNCHER][..]),
                    (MM, "ExecCondition") => Some(R1_LAYOUT[0]),
                    (OFONO, "ExecStart") => Some(R1_OWNER[0]),
                    (OFONO, "ExecStartPost") => Some(R1_READY[0]),
                    (STORE, "ExecStart") => Some(&[WRITER_PATH][..]),
                    (
                        _,
                        "ExecStartPost" | "ExecCondition" | "ExecStartPre" | "ExecReload"
                        | "ExecStop" | "ExecStopPost",
                    ) => None,
                    _ => panic!("unexpected command {command}"),
                };
                if base == command {
                    prop(
                        m,
                        argv.map(|a| cmd(a, false)).into_iter().collect::<Vec<_>>(),
                    )
                } else {
                    prop(
                        m,
                        argv.map(|a| cmd(a, Vec::<String>::new()))
                            .into_iter()
                            .collect::<Vec<_>>(),
                    )
                }
            }
            _ => panic!("unexpected property {interface} {name}"),
        }
    }
}

impl Transport for Mock {
    fn exchange(&self, mut m: Message, timeout: Duration) -> Result<Message> {
        assert!(!m.get_auto_start());
        assert!(!m.get_no_reply());
        assert!(timeout > Duration::ZERO && timeout <= Duration::from_secs(1));
        self.calls.set(self.calls.get() + 1);
        m.set_serial(42);
        Ok(self.answer(&m))
    }
}

pub struct Edit<F>(pub Mock, pub F);

impl<F: Fn(&Message, Message) -> Result<Message>> Transport for Edit<F> {
    fn exchange(&self, mut m: Message, timeout: Duration) -> Result<Message> {
        m.set_serial(42);
        let reply = self.0.exchange(m.duplicate().unwrap(), timeout)?;
        (self.1)(&m, reply)
    }
}
