//! Two explicit sockets. Neither ambient D-Bus addresses nor autolaunch.
//! The system bus authenticates the MM service, the session bus its clients.
use super::{ownership, pinned, Connection, Result, MM, PROPS};
use dbus::{
    arg::Variant, blocking::stdintf::org_freedesktop_dbus::RequestNameReply, channel::Channel,
    Path as Object,
};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::{path::Path, time::Duration};

const DAEMON: &str = "org.freedesktop.DBus";
const DAEMON_PATH: &str = "/org/freedesktop/DBus";
const SYSTEMD: &str = "org.freedesktop.systemd1";
const MANAGER: &str = "org.freedesktop.systemd1.Manager";
const SYSTEMD_PATH: &str = "/org/freedesktop/systemd1";
const TIMEOUT: Duration = Duration::from_secs(2);

fn daemon(bus: &Connection) -> dbus::blocking::Proxy<'_, &Connection> {
    bus.with_proxy(DAEMON, DAEMON_PATH, TIMEOUT)
}

pub fn uid(bus: &Connection, name: &str) -> Result<u32> {
    let (id,): (u32,) = daemon(bus).method_call(DAEMON, "GetConnectionUnixUser", (name,))?;
    Ok(id)
}

fn owner(bus: &Connection, name: &str) -> Result<(String, u32)> {
    let (unique,): (String,) = daemon(bus).method_call(DAEMON, "GetNameOwner", (name,))?;
    if !unique.starts_with(':') || uid(bus, &unique)? != 0 {
        return Err("unverified service user".into());
    }
    let (pid,): (u32,) =
        daemon(bus).method_call(DAEMON, "GetConnectionUnixProcessID", (&unique,))?;
    Ok((unique, pid))
}

/// Never start either service. Require the registered MM peer to be the
/// running A22x unit's MainPID. The systemd peer itself must be PID 1.
fn running_unit(bus: &Connection) -> Result<(String, u32)> {
    let (manager, pid) = owner(bus, SYSTEMD)?;
    if pid != 1 {
        return Err("unexpected manager".into());
    }
    let mm = owner(bus, MM)?;
    let proxy = pinned::proxy(bus, &manager, SYSTEMD_PATH);
    let (path,): (Object<'static>,) =
        proxy.method_call(MANAGER, "GetUnit", ("a22x-modemd.service",))?;
    let unit = pinned::proxy(bus, &manager, &path);
    let (Variant(actual),): (Variant<u32>,) = unit.method_call(
        PROPS,
        "Get",
        ("org.freedesktop.systemd1.Service", "MainPID"),
    )?;
    let (Variant(state),): (Variant<String>,) = unit.method_call(
        PROPS,
        "Get",
        ("org.freedesktop.systemd1.Unit", "ActiveState"),
    )?;
    if actual != mm.1 || state != "active" {
        return Err("inactive MM owner".into());
    }
    // A masked Debian stock package can still have an activation descriptor.
    // No method call here targets the well-known MM name.
    let (activatable,): (Vec<String>,) =
        daemon(bus).method_call(DAEMON, "ListActivatableNames", ())?;
    if activatable.iter().any(|name| name == MM) {
        let (state,): (String,) =
            proxy.method_call(MANAGER, "GetUnitFileState", ("ModemManager.service",))?;
        // The administrator's mask, else BOOT's runtime mask for this boot.
        let mask = [
            "/etc/systemd/system/ModemManager.service",
            "/run/systemd/system/ModemManager.service",
        ]
        .iter()
        .map(Path::new)
        .find(|m| m.symlink_metadata().is_ok())
        .unwrap_or(Path::new("/run/systemd/system/ModemManager.service"));
        if !matches!(state.as_str(), "masked" | "masked-runtime")
            || mask.symlink_metadata()?.uid() != 0
            || mask.read_link()? != Path::new("/dev/null")
        {
            return Err("stock MM not masked".into());
        }
    }
    Ok(mm)
}

fn open(path: &str, user: u32, private: bool) -> Result<Connection> {
    let node = Path::new(path);
    let socket = node.symlink_metadata()?;
    let dir = node
        .parent()
        .ok_or("missing socket directory")?
        .symlink_metadata()?;
    if !socket.file_type().is_socket()
        || socket.uid() != user
        || !dir.is_dir()
        || dir.uid() != user
        || dir.mode() & 0o022 != 0
        || (user != 0 && dir.mode() & 0o077 != 0)
    {
        return Err("invalid socket owner or permissions".into());
    }
    let address = if private {
        ownership::private_address(path)?
    } else {
        format!("unix:path={path}")
    };
    let mut channel = Channel::open_private(&address)?;
    channel.register()?;
    channel.set_watch_enabled(true);
    Ok(Connection::from(channel))
}

pub struct Pair {
    pub session: Connection,
    pub system: Connection,
    pub local: u32,
    pub owner: String,
    pub pid: String,
    /// The user's own session, where the bus starts this program on demand.
    activated: bool,
}

impl Pair {
    pub fn select(args: &[String]) -> Result<Self> {
        let local = std::fs::metadata("/proc/self")?.uid();
        let activated = args == ["--session"];
        let (session, system, owner, pid, expected) = match args {
            [mode] if mode == "--session" && local != 0 => {
                let session = open(&format!("/run/user/{local}/bus"), local, false)?;
                let system = open("/run/dbus/system_bus_socket", 0, false)?;
                let (owner, pid) = running_unit(&system)?;
                (session, system, owner, pid.to_string(), 0)
            }
            [a, s, b, t, c, mm, d, pid]
                if a == "--session-socket"
                    && b == "--system-socket"
                    && c == "--mm-owner"
                    && d == "--mm-pid"
                    && s != t =>
            {
                // Both paths must validate before opening either one.
                ownership::private_address(s)?;
                ownership::private_address(t)?;
                let session = open(s, local, true)?;
                let system = open(t, local, true)?;
                ownership::check(&system, &[], Some(&ownership::Peer::new(MM, mm, pid)?))?;
                (session, system, mm.clone(), pid.clone(), local)
            }
            _ => return Err("invalid launch profile".into()),
        };
        let id = |bus: &Connection| -> Result<String> {
            let (id,): (String,) = daemon(bus).method_call(DAEMON, "GetId", ())?;
            Ok(id)
        };
        if id(&session)? == id(&system)?
            || uid(&session, &session.unique_name())? != local
            || uid(&system, &system.unique_name())? != local
            || uid(&system, &owner)? != expected
        {
            return Err("incorrect bus or peer".into());
        }
        Ok(Self {
            session,
            system,
            local,
            owner,
            pid,
            activated,
        })
    }

    /// In the session this name can be started by the bus: that is how the
    /// program gets there. Another running owner keeps it, without a queue.
    pub fn claim(&self, name: &str) -> Result<()> {
        if !self.activated {
            return ownership::claim(&self.session, &[name], None);
        }
        let reply = self.session.request_name(name, false, false, true)?;
        if reply != RequestNameReply::PrimaryOwner {
            return Err("the session has another call audio service".into());
        }
        Ok(())
    }

    /// Wait for both channels without a periodic polling timer or worker thread.
    pub fn wait(&self) -> Result<()> {
        let mut fds = [&self.system, &self.session].map(|bus| {
            let watch = bus.channel().watch();
            libc::pollfd {
                fd: watch.fd,
                events: if watch.read { libc::POLLIN } else { 0 }
                    | if watch.write { libc::POLLOUT } else { 0 },
                revents: 0,
            }
        });
        // SAFETY: fds is exclusively held here, initialized, and contains
        // exactly two pollfd records. Both owning channels outlive this call.
        let result = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) };
        if result < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return Err("poll failed".into());
        }
        if fds
            .iter()
            .any(|f| f.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0)
        {
            return Err("bus disconnected".into());
        }
        Ok(())
    }
}
