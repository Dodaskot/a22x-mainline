// SPDX-License-Identifier: GPL-2.0-or-later
//! The PipeWire graph runs as the active local desktop account. No user
//! configuration is evaluated by the privileged voice process.
use crate::bus::{Bus, PROPS};
use crate::process::{command, ready, watch_parent, Stop};
use crate::{invalid, Result};
use dbus::arg::{prop_cast, PropMap};
use dbus::Path as ObjectPath;
use std::ffi::{CStr, OsString};
use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Stdio};

const LOGIN: &str = "org.freedesktop.login1";
const SEAT: &str = "org.freedesktop.login1.Seat";
const USER: &str = "org.freedesktop.login1.User";
const SESSION: &str = "org.freedesktop.login1.Session";

#[derive(PartialEq, Eq)]
struct Desktop {
    sid: String,
    uid: u32,
    runtime: PathBuf,
}
impl Desktop {
    fn discover(bus: &Bus) -> Result<Self> {
        let owner = bus.owner(LOGIN)?;
        let (seat,): (ObjectPath<'static>,) = bus.call(
            &owner,
            "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager",
            "GetSeat",
            ("seat0",),
            500,
        )?;
        let (sid, path): (String, ObjectPath<'static>) =
            bus.property(&owner, &seat, SEAT, "ActiveSession", 500)?;
        if sid.is_empty() || &*path == "/" {
            return Err(invalid("missing desktop"));
        }
        let (who,): (PropMap,) = bus.call(&owner, &path, PROPS, "GetAll", (SESSION,), 500)?;
        let (uid, user) = identity(&sid, &who)?;
        let runtime =
            PathBuf::from(bus.property::<String>(&owner, &user, USER, "RuntimePath", 500)?);
        if !runtime.is_absolute() || runtime.canonicalize()?.as_os_str() != runtime.as_os_str() {
            return Err(invalid("desktop runtime path"));
        }
        let parent = fs::symlink_metadata(&runtime)?;
        let socket = fs::symlink_metadata(runtime.join("pipewire-0"))?;
        if parent.uid() != uid
            || !parent.is_dir()
            || socket.uid() != uid
            || !socket.file_type().is_socket()
        {
            return Err(invalid("desktop endpoint"));
        }
        let active: (String, ObjectPath<'static>) =
            bus.property(&owner, &seat, SEAT, "ActiveSession", 500)?;
        if active.0 != sid || active.1 != path || bus.owner(LOGIN)? != owner {
            return Err(invalid("desktop changed"));
        }
        Ok(Self { sid, uid, runtime })
    }
}

fn identity(sid: &str, who: &PropMap) -> Result<(u32, String)> {
    let string = |key| prop_cast::<String>(who, key).map(String::as_str);
    if string("Id") != Some(sid)
        || prop_cast::<bool>(who, "Active") != Some(&true)
        || prop_cast::<bool>(who, "Remote") != Some(&false)
        || !matches!(
            string("Class"),
            Some("user" | "user-early" | "user-light" | "user-early-light")
        )
        || !matches!(string("Type"), Some("wayland" | "x11" | "mir"))
    {
        return Err(invalid("inactive desktop"));
    }
    let seat = who.get("Seat").ok_or_else(|| invalid("missing seat"))?;
    if &*seat.0.signature() != "(so)"
        || seat
            .0
            .as_iter()
            .and_then(|mut it| it.next())
            .and_then(|a| a.as_str())
            != Some("seat0")
    {
        return Err(invalid("foreign seat"));
    }
    let user = who
        .get("User")
        .ok_or_else(|| invalid("missing desktop account"))?;
    if &*user.0.signature() != "(uo)" {
        return Err(invalid("desktop account type"));
    }
    let mut fields = user
        .0
        .as_iter()
        .ok_or_else(|| invalid("desktop account fields"))?;
    let uid = fields
        .next()
        .and_then(|a| a.as_u64())
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&n| n > 0 && n != u32::MAX)
        .ok_or_else(|| invalid("desktop uid"))?;
    let path = fields
        .next()
        .and_then(|a| a.as_str())
        .filter(|p| p.starts_with("/org/freedesktop/login1/user/"))
        .ok_or_else(|| invalid("desktop user path"))?;
    Ok((uid, path.to_owned()))
}

fn account(uid: u32) -> Result<(u32, OsString)> {
    let mut buf = vec![0u8; 65536];
    let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut result = std::ptr::null_mut();
    // SAFETY: the C library fills entry and pointers into our live buffer.
    // Copy the path before releasing the buffer.
    unsafe {
        let rc = libc::getpwuid_r(
            uid,
            entry.as_mut_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
            &mut result,
        );
        if rc != 0 || result.is_null() {
            return Err(invalid("no desktop account"));
        }
        let user = entry.assume_init();
        if user.pw_uid != uid || user.pw_dir.is_null() {
            return Err(invalid("desktop account mismatch"));
        }
        let home = CStr::from_ptr(user.pw_dir).to_bytes();
        Ok((user.pw_gid, std::ffi::OsStr::from_bytes(home).to_owned()))
    }
}

pub struct Graph {
    child: Child,
    desktop: Desktop,
    bus: Bus,
    stopping: Stop,
}
impl Graph {
    /// Without a chosen headset the selector takes the one connected last.
    pub fn start(headset: Option<&str>) -> Result<Self> {
        let bus = Bus::system()?;
        let desktop = Desktop::discover(&bus)?;
        let uid = desktop.uid;
        let (gid, home) = account(uid)?;
        #[cfg(not(feature = "native-r"))]
        let program = {
            let root = std::env::var_os("A22X_RUNTIME")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/usr/local"));
            if !root.is_absolute() {
                return Err(invalid("runtime root"));
            }
            root.join("libexec/a22x-hfp/hfp-select")
        };
        #[cfg(feature = "native-r")]
        let program = crate::native_r::hfp_program()?;
        let mut c = command(program);
        c.env_remove("LANG")
            .env("HOME", home)
            .env("XDG_RUNTIME_DIR", &desktop.runtime)
            .env("PIPEWIRE_RUNTIME_DIR", &desktop.runtime)
            .env("PIPEWIRE_REMOTE", "pipewire-0")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        if let Some(address) = headset {
            c.env("A22X_HEADSET", address);
        }
        // SAFETY: only syscall wrappers between fork and exec. Set all
        // real/effective/saved credentials after clearing inherited groups.
        unsafe {
            c.pre_exec(move || {
                // The bridge moves sound every few milliseconds and shares
                // its processors with the screen. It works without this, too.
                let _ = libc::setpriority(libc::PRIO_PROCESS, 0, -15);
                if libc::setgroups(0, std::ptr::null()) != 0
                    || libc::setresgid(gid, gid, gid) != 0
                    || libc::setresuid(uid, uid, uid) != 0
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        watch_parent(&mut c);
        let child = c.spawn()?;
        Ok(Self {
            child,
            desktop,
            bus,
            stopping: Stop::default(),
        })
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }
    pub fn same_desktop(&self) -> Result<()> {
        if Desktop::discover(&self.bus)? != self.desktop {
            return Err(invalid("desktop changed"));
        }
        Ok(())
    }
    pub fn send(&mut self, byte: u8) -> Result<()> {
        Self::write_to(&mut self.child, byte)
    }
    fn write_to(child: &mut Child, byte: u8) -> Result<()> {
        match child
            .stdin
            .as_mut()
            .ok_or_else(|| invalid("worker input"))?
            .write(&[byte])?
        {
            1 => Ok(()),
            _ => Err(invalid("incomplete graph command")),
        }
    }
    pub fn receive(&mut self, ms: u64) -> Result<Option<u8>> {
        if self.child.try_wait()?.is_some() {
            return Err(invalid("graph exited"));
        }
        let out = self
            .child
            .stdout
            .as_mut()
            .ok_or_else(|| invalid("worker output"))?;
        let flags = ready(out.as_raw_fd(), ms)?;
        if flags == 0 {
            return Ok(None);
        }
        if flags != libc::POLLIN {
            return Err(invalid("graph closed"));
        }
        let mut b = [0];
        out.read_exact(&mut b)?;
        Ok(Some(b[0]))
    }
    pub fn alive(&mut self) -> Result<()> {
        if self.receive(0)?.is_some() {
            return Err(invalid("unexpected graph response"));
        }
        Ok(())
    }
    pub fn close(&mut self) -> Result<()> {
        self.stopping.close(
            &mut self.child,
            350,
            Some(|child| {
                let _ = Self::write_to(child, b'q');
            }),
        )
    }
}
impl Drop for Graph {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{private_bus, scenario};
    #[test]
    #[ignore = "requires tests/private_bus.py with a dedicated login1 fixture"]
    fn private_desktop() {
        let bus = private_bus();
        scenario(&bus, "home");
        let desktop = Desktop::discover(&bus).unwrap();
        assert_eq!(desktop.sid, "fixture");
        assert_eq!(
            desktop.runtime,
            PathBuf::from(std::env::var("A22X_VOICE_TEST_DIR").unwrap())
        );
        for case in [
            "remote",
            "inactive",
            "seat",
            "greeter",
            "tty",
            "root",
            "symlink",
            "race",
            "unknown-runtime",
            "invalid-user-type",
        ] {
            scenario(&bus, case);
            assert!(
                Desktop::discover(&bus).is_err(),
                "unexpected desktop {case}"
            );
        }
        scenario(&bus, "home");
        assert!(Desktop::discover(&bus).unwrap() == desktop);
    }

    #[test]
    #[ignore = "requires tests/private_bus.py with a dedicated login1 fixture"]
    fn private_graph_pipes() {
        let bus = private_bus();
        scenario(&bus, "home");
        let desktop = Desktop::discover(&bus).unwrap();
        assert_eq!(
            desktop.runtime,
            PathBuf::from(std::env::var("A22X_VOICE_TEST_DIR").unwrap())
        );
        let mut c = command(desktop.runtime.join("fixture-graph"));
        c.stdin(Stdio::piped()).stdout(Stdio::piped());
        watch_parent(&mut c);
        let mut graph = Graph {
            child: c.spawn().unwrap(),
            desktop,
            bus,
            stopping: Stop::default(),
        };
        assert_eq!(graph.receive(2000).unwrap(), Some(b'L'));
        graph.same_desktop().unwrap();
        for (command, ack) in [(b'o', b'P'), (b'm', b'M'), (b'u', b'U')] {
            graph.send(command).unwrap();
            assert_eq!(graph.receive(500).unwrap(), Some(ack));
            graph.alive().unwrap();
        }
        scenario(&graph.bus, "inactive");
        assert!(graph.same_desktop().is_err());
        graph.send(b'x').unwrap();
        assert_eq!(graph.receive(500).unwrap(), Some(b'X'));
        assert!(graph.alive().is_err());
        graph.close().unwrap();
        assert!(graph.child.wait().unwrap().success());
        graph.close().unwrap();
        scenario(&graph.bus, "home");
    }
}
