//! Explicit private socket selection and validation of a named peer.
use dbus::{
    blocking::{stdintf::org_freedesktop_dbus::RequestNameReply, Connection},
    Message, MessageType,
};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::Path;
use std::time::Duration;

const DBUS: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub fn private_address(socket: &str) -> std::result::Result<String, &'static str> {
    let path = Path::new(socket);
    let Some(suffix) = socket
        .strip_prefix("/tmp/a22x-v5-bus-")
        .and_then(|s| s.strip_suffix("/bus"))
    else {
        return Err("only a dedicated replay socket is accepted");
    };
    if suffix.len() < 6
        || !suffix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err("invalid replay socket path");
    }
    let dir = path
        .parent()
        .ok_or("missing replay socket directory")?
        .symlink_metadata()
        .map_err(|_| "missing replay socket directory")?;
    let node = path
        .symlink_metadata()
        .map_err(|_| "missing replay socket")?;
    if !dir.is_dir() || dir.permissions().mode() & 0o777 != 0o700 || !node.file_type().is_socket() {
        return Err("private replay socket and 0700 directory required");
    }
    Ok(format!("unix:path={socket}"))
}

pub struct Peer<'a> {
    pub name: &'static str,
    pub owner: &'a str,
    pid: u32,
}

impl<'a> Peer<'a> {
    pub fn new(name: &'static str, owner: &'a str, pid: &str) -> Result<Self> {
        if owner
            .strip_prefix(":1.")
            .and_then(|n| n.parse::<u32>().ok())
            .is_none()
            || !owner.as_bytes()[3..].iter().all(u8::is_ascii_digit)
        {
            return Err("invalid peer reference".into());
        }
        let pid = pid.parse::<u32>()?;
        if pid == 0 {
            return Err("invalid peer pid".into());
        }
        Ok(Self { name, owner, pid })
    }

    pub fn watch(&self, connection: &Connection) -> Result<()> {
        let rule=format!("type='signal',sender='{DBUS}',interface='{DBUS}',path='{DBUS_PATH}',member='NameOwnerChanged',arg0='{}'",self.name);
        connection.add_match_no_cb(&rule)?;
        self.verify(connection)
    }

    pub fn verify(&self, connection: &Connection) -> Result<()> {
        let proxy = connection.with_proxy(DBUS, DBUS_PATH, Duration::from_secs(2));
        let (actual,): (String,) = proxy.method_call(DBUS, "GetNameOwner", (self.name,))?;
        if self.owner != actual {
            return Err("bus conflict: unexpected peer owner".into());
        }
        let (pid,): (u32,) =
            proxy.method_call(DBUS, "GetConnectionUnixProcessID", (self.owner,))?;
        if self.pid != pid {
            return Err("bus conflict: unexpected peer process".into());
        }
        Ok(())
    }

    pub fn lost(&self, message: &Message) -> bool {
        if message.msg_type() != MessageType::Signal
            || message.sender().as_deref() != Some(DBUS)
            || message.path().as_deref() != Some(DBUS_PATH)
            || message.interface().as_deref() != Some(DBUS)
            || message.member().as_deref() != Some("NameOwnerChanged")
        {
            return false;
        }
        match message.read3::<String, String, String>() {
            Ok((name, _, new)) => name == self.name && new != self.owner,
            Err(_) => true,
        }
    }
}

/// A peer is accepted only in the explicitly paired mode. No name can be
/// replaced, queued or activated by this function.
pub fn check(connection: &Connection, names: &[&str], peer: Option<&Peer<'_>>) -> Result<()> {
    let proxy = connection.with_proxy(DBUS, DBUS_PATH, Duration::from_secs(2));
    for method in ["ListNames", "ListActivatableNames"] {
        let (existing,): (Vec<String>,) = proxy.method_call(DBUS, method, ())?;
        if existing.iter().any(|name| {
            names.contains(&name.as_str())
                || (method == "ListActivatableNames" && peer.is_some_and(|p| name == p.name))
        }) {
            return Err("bus conflict: active or activatable service".into());
        }
    }
    Ok(())
}

pub fn claim(connection: &Connection, names: &[&str], peer: Option<&Peer<'_>>) -> Result<()> {
    check(connection, names, peer)?;
    for &name in names {
        if connection.request_name(name, false, false, true)? != RequestNameReply::PrimaryOwner {
            return Err("bus conflict while claiming names".into());
        }
    }
    if let Some(peer) = peer {
        peer.verify(connection)?;
    }
    Ok(())
}
