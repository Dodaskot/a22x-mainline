// SPDX-License-Identifier: GPL-2.0-or-later
//! No default bus, registration, name request or activation.
use super::{Provider, Result};
use dbus::{
    arg::{Arg, ArgType, Get},
    blocking::{BlockingSender, Connection},
    Message, MessageType,
};
use std::time::Duration;
pub const DBUS: &str = "org.freedesktop.DBus";
pub const SYSTEMD: &str = "org.freedesktop.systemd1";
const TIMEOUT: Duration = Duration::from_secs(3);

pub trait Bus {
    fn list_activatable_names(&mut self) -> Result<Vec<String>>;
    fn name_has_owner(&mut self, provider: Provider) -> Result<bool>;
    fn pid_of(&mut self, name: &'static str) -> Result<u32>;
}

fn query(method: &'static str, value: Option<&'static str>) -> Message {
    let mut m = Message::new_method_call(DBUS, "/org/freedesktop/DBus", DBUS, method)
        .expect("fixed bus method");
    m.set_auto_start(false);
    match value {
        Some(v) => m.append1(v),
        None => m,
    }
}
fn call<T: Arg + for<'a> Get<'a>>(
    conn: &Connection,
    method: &'static str,
    value: Option<&'static str>,
) -> Result<T> {
    let reply = conn
        .send_with_reply_and_block(query(method, value), TIMEOUT)
        .map_err(|_| "unavailable")?;
    let mut args = reply.iter_init();
    if reply.msg_type() != MessageType::MethodReturn
        || reply.sender().as_deref() != Some(DBUS)
        || args.arg_type() == ArgType::Invalid
        || args.signature() != T::signature()
        || args.next()
    {
        return Err("unavailable".into());
    }
    Ok(reply.read1::<T>().map_err(|_| "unavailable")?)
}
impl Bus for &Connection {
    fn list_activatable_names(&mut self) -> Result<Vec<String>> {
        call(self, "ListActivatableNames", None)
    }
    fn name_has_owner(&mut self, provider: Provider) -> Result<bool> {
        call(self, "NameHasOwner", Some(provider.name()))
    }
    fn pid_of(&mut self, name: &'static str) -> Result<u32> {
        if !matches!(name, DBUS | SYSTEMD) {
            return Err("unverified-system-bus".into());
        }
        call(self, "GetConnectionUnixProcessID", Some(name))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_query_the_driver_without_auto_start() {
        for (method, arg) in [
            ("ListActivatableNames", None),
            ("NameHasOwner", Some(Provider::Mm.name())),
            ("GetConnectionUnixProcessID", Some(SYSTEMD)),
        ] {
            let m = query(method, arg);
            assert!(!m.get_auto_start());
            assert_eq!(m.destination().as_deref(), Some(DBUS));
            assert_eq!(m.interface().as_deref(), Some(DBUS));
            assert_eq!(m.path().as_deref(), Some("/org/freedesktop/DBus"));
            assert_eq!(m.member().as_deref(), Some(method));
            assert_eq!(m.read1::<&str>().ok(), arg);
        }
        assert_eq!(TIMEOUT, Duration::from_secs(3));
    }
}
