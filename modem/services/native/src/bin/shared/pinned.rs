//! Calls to a verified unique name must never cause D-Bus activation.
use dbus::arg::{AppendAll, ReadAll};
use dbus::blocking::{BlockingSender, Connection};
use dbus::{Error, Message};
use std::time::Duration;

pub(crate) struct Reader<'a> {
    bus: &'a Connection,
    owner: &'a str,
    path: &'a str,
}

pub(crate) fn proxy<'a>(bus: &'a Connection, owner: &'a str, path: &'a str) -> Reader<'a> {
    Reader { bus, owner, path }
}

impl Reader<'_> {
    pub(crate) fn method_call<R: ReadAll, A: AppendAll>(
        &self,
        interface: &str,
        member: &str,
        args: A,
    ) -> Result<R, Error> {
        if !self.owner.starts_with(':') {
            return Err(Error::new_failed("unique destination required"));
        }
        let mut call = Message::new_method_call(self.owner, self.path, interface, member)
            .map_err(|_| Error::new_failed("invalid destination"))?;
        call.set_auto_start(false);
        call.append_all(args);
        let reply = self
            .bus
            .send_with_reply_and_block(call, Duration::from_secs(2))?;
        if reply.sender().as_deref() != Some(self.owner) {
            return Err(Error::new_failed("unexpected responder"));
        }
        Ok(R::read(&mut reply.iter_init())?)
    }
}
