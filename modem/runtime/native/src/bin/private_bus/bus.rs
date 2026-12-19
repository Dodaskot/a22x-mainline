//! D-Bus types and discovery paths. Deliberately non-sequential fixture IDs.
pub use super::contract::*;
use a22x_telephony::backend::{Id, State};
use a22x_telephony::subscription::Slot;
use dbus::MethodErr;

pub const TELEPHONY: &str = "org.a22x.Telephony1";
pub const REPLAY: &str = "org.a22x.Replay1";
pub const CONTROL: &str = "/org/a22x/Replay";
pub const SIMPLE: &str = "org.freedesktop.ModemManager1.Modem.Simple";
pub const VOICE: &str = "org.freedesktop.ModemManager1.Modem.Voice";
pub const CALL: &str = "org.freedesktop.ModemManager1.Call";
pub const MESSAGING: &str = "org.freedesktop.ModemManager1.Modem.Messaging";
pub const SMS: &str = "org.freedesktop.ModemManager1.Sms";
pub const OF_VOICE: &str = "org.ofono.VoiceCallManager";
pub const OF_CALL: &str = "org.ofono.VoiceCall";
pub const OF_MSG: &str = "org.ofono.MessageManager";
pub const OF_SMS: &str = "org.ofono.Message";

macro_rules! properties {
    ($($name:expr => $value:expr),* $(,)?) => {
        Props::from([$(($name.to_owned(),value($value))),*])
    };
}
pub(crate) use properties;

pub fn modem(slot: Slot) -> ObjectPath {
    match slot {
        Slot::One => "/org/freedesktop/ModemManager1/Modem/42",
        Slot::Two => "/org/freedesktop/ModemManager1/Modem/17",
    }
    .into()
}

pub fn sim(slot: Slot) -> ObjectPath {
    match slot {
        Slot::One => "/org/freedesktop/ModemManager1/SIM/7",
        Slot::Two => "/org/freedesktop/ModemManager1/SIM/9",
    }
    .into()
}

pub fn of_modem(slot: Slot) -> ObjectPath {
    match slot {
        Slot::One => "/radio_blue",
        Slot::Two => "/radio_orange",
    }
    .into()
}

pub fn mm_object(id: Id, state: State) -> ObjectPath {
    let kind = match state {
        State::Call(_, _) => "Call",
        State::Sms(_) => "SMS",
    };
    format!("{ROOT}/{kind}/{}", id.raw()).into()
}

pub fn of_object(slot: Slot, id: Id, state: State) -> ObjectPath {
    let name = match state {
        State::Call(_, _) => "voicecall",
        State::Sms(_) => "message_",
    };
    format!("{}/{name}{}", of_modem(slot), id.raw()).into()
}

pub fn failure(interface: &str, error: a22x_telephony::Error) -> MethodErr {
    let name = if interface.starts_with("org.ofono.") {
        format!("org.ofono.Error.{}", error.ofono())
    } else if interface == TELEPHONY {
        format!("{TELEPHONY}.Error.{}", error.mm())
    } else if interface == REPLAY {
        format!("org.a22x.Replay1.Error.{}", error.mm())
    } else {
        format!("{MM}.Error.Core.{}", error.mm())
    };
    (name, "operation refused").into()
}
