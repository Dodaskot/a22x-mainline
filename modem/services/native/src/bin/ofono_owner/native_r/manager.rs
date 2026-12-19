//! Verify the configuration actually held by PID 1. GetUnit cannot load
//! anything, and each subsequent call is pinned to its unique owner.
use super::super::{
    authority, Connection, Variant, DBUS, DBUS_PATH, MANAGER_PATH, PROPS, SYSTEMD, WAIT,
};
use super::*;
use crate::pinned;
use dbus::Path as BusPath;

const UNIT: &str = "org.freedesktop.systemd1.Unit";
const SERVICE: &str = "org.freedesktop.systemd1.Service";
type Exec = (String, Vec<String>, bool, u64, u64, u64, u64, u32, i32, i32);

fn command(records: &[Exec], expected: &[&str]) -> Result<()> {
    if expected.is_empty() {
        return require(records.is_empty());
    }
    let [cmd] = records else {
        return Err(Fail::Policy);
    };
    require(!cmd.2 && cmd.0 == expected[0] && cmd.1 == expected)
}

pub(super) fn unit(bus: &Connection, manager: &str, pid: u32, adapter: bool) -> Result<()> {
    let (name, fragment, kind, provider) = if adapter {
        ("a22x-ofono.service", OWNER_UNIT, "exec", "")
    } else {
        (
            "a22x-modemd.service",
            MM_UNIT,
            "dbus",
            "org.freedesktop.ModemManager1",
        )
    };
    let (path,): (BusPath<'static>,) = pinned::proxy(bus, manager, MANAGER_PATH)
        .method_call("org.freedesktop.systemd1.Manager", "GetUnit", (name,))
        .map_err(|_| Fail::Owner)?;
    let proxy = pinned::proxy(bus, manager, &path);
    for (iface, key, expected) in [
        (UNIT, "LoadState", "loaded"),
        (UNIT, "FragmentPath", fragment),
        (SERVICE, "Type", kind),
        (SERVICE, "BusName", provider),
        (
            SERVICE,
            "Restart",
            if adapter { "no" } else { "on-failure" },
        ),
    ] {
        let (Variant(actual),): (Variant<String>,) = proxy
            .method_call(PROPS, "Get", (iface, key))
            .map_err(|_| Fail::Owner)?;
        require(actual == expected)?;
    }
    let (Variant(state),): (Variant<String>,) = proxy
        .method_call(PROPS, "Get", (UNIT, "ActiveState"))
        .map_err(|_| Fail::Owner)?;
    require(state == "active" || (adapter && state == "activating"))?;
    let (Variant(paths),): (Variant<Vec<String>>,) = proxy
        .method_call(PROPS, "Get", (UNIT, "DropInPaths"))
        .map_err(|_| Fail::Owner)?;
    // Our own drop-in exactly; a verified type-wide one (Fedora) besides.
    crate::ownership::own_drop_ins(
        &paths,
        if adapter { &[] } else { &[MM_DROP] },
        std::path::Path::new("/"),
        0,
    )?;
    let (Variant(actual),): (Variant<u32>,) = proxy
        .method_call(PROPS, "Get", (SERVICE, "MainPID"))
        .map_err(|_| Fail::Owner)?;
    require(actual == pid)?;
    for (key, expected) in [
        (
            "ExecStart",
            if adapter {
                &[
                    OWNER,
                    "--service",
                    "--bus-socket",
                    "/run/dbus/system_bus_socket",
                ][..]
            } else {
                &[pins::MANAGER_LAUNCH][..]
            },
        ),
        (
            "ExecStartPost",
            if adapter {
                &[pins::ADAPTER_READY, "${MAINPID}"][..]
            } else {
                &[][..]
            },
        ),
    ] {
        let (Variant(records),): (Variant<Vec<Exec>>,) = proxy
            .method_call(PROPS, "Get", (SERVICE, key))
            .map_err(|_| Fail::Owner)?;
        command(&records, expected)?;
    }
    Ok(())
}

fn pid_one(bus: &Connection) -> Result<String> {
    let daemon = bus.with_proxy(DBUS, DBUS_PATH, WAIT);
    let (name,): (String,) = daemon
        .method_call(DBUS, "GetNameOwner", (SYSTEMD,))
        .map_err(|_| Fail::Owner)?;
    require(name.starts_with(':') && authority::uid(bus, &name)? == 0)?;
    let (pid,): (u32,) = daemon
        .method_call(DBUS, "GetConnectionUnixProcessID", (name.as_str(),))
        .map_err(|_| Fail::Owner)?;
    require(pid == 1)?;
    Ok(name)
}

#[derive(PartialEq, Eq)]
pub(in super::super) struct Stop {
    manager: String,
    prepare: [u8; 16],
    mm: [u8; 16],
}

fn invocation(raw: Vec<u8>) -> Result<[u8; 16]> {
    let id: [u8; 16] = raw.try_into().map_err(|_| Fail::Owner)?;
    require(id != [0; 16])?;
    Ok(id)
}

fn stopping(state: &str, sub: &str, main: u32, control: u32, caller: u32) -> Result<()> {
    require(
        state == "deactivating" && sub == "stop" && main == 0 && control > 1 && control == caller,
    )
}

impl Proof {
    pub(in super::super) fn stop(&self, bus: &Connection, mm_pid: u32) -> Result<Stop> {
        let manager = pid_one(bus)?;
        unit(bus, &manager, mm_pid, false)?;
        let id = |name| -> Result<[u8; 16]> {
            let (path,): (BusPath<'static>,) = pinned::proxy(bus, &manager, MANAGER_PATH)
                .method_call("org.freedesktop.systemd1.Manager", "GetUnit", (name,))
                .map_err(|_| Fail::Owner)?;
            let p = pinned::proxy(bus, &manager, &path);
            if name == "a22x-ofono-prepare.service" {
                let state = |key| -> Result<String> {
                    let (Variant(value),): (Variant<String>,) = p
                        .method_call(PROPS, "Get", (UNIT, key))
                        .map_err(|_| Fail::Owner)?;
                    Ok(value)
                };
                let pid = |key| -> Result<u32> {
                    let (Variant(value),): (Variant<u32>,) = p
                        .method_call(PROPS, "Get", (SERVICE, key))
                        .map_err(|_| Fail::Owner)?;
                    Ok(value)
                };
                stopping(
                    &state("ActiveState")?,
                    &state("SubState")?,
                    pid("MainPID")?,
                    pid("ControlPID")?,
                    std::process::id(),
                )?;
            }
            let (Variant(value),): (Variant<Vec<u8>>,) = p
                .method_call(PROPS, "Get", (UNIT, "InvocationID"))
                .map_err(|_| Fail::Owner)?;
            invocation(value)
        };
        let prepare = id("a22x-ofono-prepare.service")?;
        let mm = id("a22x-modemd.service")?;
        require(prepare != mm && pid_one(bus)? == manager)?;
        self.current()?;
        Ok(Stop {
            manager,
            prepare,
            mm,
        })
    }

    pub(in super::super) fn manager(
        &self,
        bus: &Connection,
        mm_pid: u32,
        service: bool,
    ) -> Result<()> {
        let manager = pid_one(bus)?;
        unit(bus, &manager, mm_pid, false)?;
        if service {
            unit(bus, &manager, std::process::id(), true)?;
        }
        require(pid_one(bus)? == manager)?;
        self.current()
    }
}

#[cfg(test)]
mod retirement_tests {
    use super::*;
    #[test]
    fn retirement_requires_the_control_process_and_live_invocation() {
        let this = 76;
        assert!(stopping("deactivating", "stop", 0, this, this).is_ok());
        for (state, sub, main, control) in [
            ("active", "exited", 0, this),
            ("deactivating", "stop-sigterm", 0, this),
            ("deactivating", "stop", this, 0),
            ("deactivating", "stop", 0, this + 1),
        ] {
            assert!(stopping(state, sub, main, control, this).is_err());
        }
        assert_eq!(invocation(vec![5; 16]), Ok([5; 16]));
        for id in [vec![0; 16], vec![1; 15], vec![1; 17]] {
            assert!(invocation(id).is_err());
        }
    }
}
