//! One subscription per MM connection, shared by data and recovery.
use super::{unique, Connection, Message, MessageType, BUS_PATH, DBUS, MATCH_RULES, NM};
use std::sync::Arc;

/// One verified property notification or directed WWAN read. Keep no owner name, and
/// never treat a later equal-valued notification as this same observation.
#[derive(Clone, Debug)]
pub struct WwanEvent(Arc<bool>);

impl WwanEvent {
    pub(super) fn new(enabled: bool) -> Self {
        Self(Arc::new(enabled))
    }

    pub fn enabled(&self) -> bool {
        *self.0
    }
}

impl PartialEq for WwanEvent {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for WwanEvent {}

trait Rules {
    fn add(&self, rule: &'static str) -> Result<(), dbus::Error>;
    fn remove(&self, rule: &'static str);
}

impl Rules for Connection {
    fn add(&self, rule: &'static str) -> Result<(), dbus::Error> {
        self.add_match_no_cb(rule)
    }

    fn remove(&self, rule: &'static str) {
        let _ = self.remove_match_no_cb(rule);
    }
}

/// Keep this guard for the lifetime of the data controller. Install it
/// before constructing clients or inspecting either owner. A replacement
/// transport needs fresh clients or an explicit reset, even if its unique
/// names happen to match. The owner continues to dispatch in arrival order.
#[must_use]
pub struct Watch<'a> {
    bus: &'a dyn Rules,
    count: usize,
}

impl<'a> Watch<'a> {
    pub fn install(bus: &'a Connection) -> Result<Self, dbus::Error> {
        Self::register(bus)
    }

    fn register(bus: &'a dyn Rules) -> Result<Self, dbus::Error> {
        let mut guard = Self { bus, count: 0 };
        for rule in MATCH_RULES {
            bus.add(rule)?;
            guard.count += 1;
        }
        Ok(guard)
    }
}

impl Drop for Watch<'_> {
    fn drop(&mut self) {
        // Includes partial installation. Keep observing NM name loss until
        // the final removal. Never remove rules we failed to acquire.
        for &rule in MATCH_RULES[..self.count].iter().rev() {
            self.bus.remove(rule);
        }
    }
}

/// Only the bus's exact (sss) NameOwnerChanged can retire an owner or
/// establish the unique sender for notifications before the first read.
pub(super) fn transition(message: &Message) -> Option<(&str, &str, &str)> {
    if message.msg_type() != MessageType::Signal
        || message.sender().as_deref() != Some(DBUS)
        || message.path().as_deref() != Some(BUS_PATH)
        || message.interface().as_deref() != Some(DBUS)
        || message.member().as_deref() != Some("NameOwnerChanged")
    {
        return None;
    }
    let mut args = message.iter_init();
    let name: &str = args.read().ok()?;
    let old: &str = args.read().ok()?;
    let new: &str = args.read().ok()?;
    (args.arg_type() == dbus::arg::ArgType::Invalid
        && old != new
        && (old.is_empty() || unique(old))
        && (new.is_empty() || unique(new)))
    .then_some((name, old, new))
}

/// A new acquisition may wake a delayed read. It grants no write authority.
pub fn network_appeared(message: &Message) -> bool {
    matches!(transition(message), Some((NM, "", _)))
}

#[cfg(test)]
mod tests;
