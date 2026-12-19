// SPDX-License-Identifier: GPL-2.0-or-later
use crate::{invalid, Result};
use dbus::arg::{AppendAll, ArgType, Get, ReadAll, Variant};
use dbus::blocking::Connection;
use dbus::{Message, MessageType};
use std::time::Duration;

pub const DBUS: &str = "org.freedesktop.DBus";
pub const ROOT: &str = "/org/freedesktop/DBus";
pub const PROPS: &str = "org.freedesktop.DBus.Properties";

pub struct Bus(pub Connection);
impl Bus {
    pub fn system() -> Result<Self> {
        #[cfg(feature = "native-r")]
        return crate::native_r::system();
        #[cfg(not(feature = "native-r"))]
        Connection::new_system()
            .map(Self)
            .map_err(|_| invalid("system bus unavailable"))
    }
    pub fn call<A: AppendAll, R: ReadAll>(
        &self,
        dest: &str,
        path: &str,
        iface: &str,
        method: &str,
        args: A,
        ms: u64,
    ) -> Result<R> {
        exact(&self.request(dest, path, iface, method, args, ms)?)
    }
    pub fn request<A: AppendAll>(
        &self,
        dest: &str,
        path: &str,
        iface: &str,
        method: &str,
        args: A,
        ms: u64,
    ) -> Result<Message> {
        let mut msg = Message::new_method_call(dest, path, iface, method)
            .map_err(|_| invalid("bus endpoint"))?;
        msg.set_auto_start(false);
        msg.append_all(args);
        let reply = self
            .0
            .channel()
            .send_with_reply_and_block(msg, Duration::from_millis(ms))
            .map_err(|_| invalid("bus request refused"))?;
        if reply.msg_type() != MessageType::MethodReturn {
            return Err(invalid("bus method refused"));
        }
        #[cfg(feature = "native-r")]
        if (dest == DBUS || dest.starts_with(':')) && reply.sender().as_deref() != Some(dest) {
            return Err(invalid("unexpected reply owner"));
        }
        Ok(reply)
    }
    pub fn owner(&self, name: &str) -> Result<String> {
        let (owner,): (String,) = self.call(DBUS, ROOT, DBUS, "GetNameOwner", (name,), 220)?;
        if !owner.starts_with(':') {
            return Err(invalid("bus owner"));
        }
        Ok(owner)
    }
    pub fn property<T: for<'a> Get<'a> + 'static>(
        &self,
        dest: &str,
        path: &str,
        iface: &str,
        key: &str,
        ms: u64,
    ) -> Result<T> {
        let (Variant(value),): (Variant<T>,) =
            self.call(dest, path, PROPS, "Get", (iface, key), ms)?;
        Ok(value)
    }
}

pub fn exact<R: ReadAll>(msg: &Message) -> Result<R> {
    let mut args = msg.iter_init();
    let result = R::read(&mut args).map_err(|_| invalid("bus argument type"))?;
    if args.arg_type() != ArgType::Invalid {
        return Err(invalid("trailing bus arguments"));
    }
    Ok(result)
}
