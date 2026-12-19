//! The same table drives introspection and input signature validation.
use super::{bus::*, mm_signatures};
use dbus::{Message, MethodErr};

pub fn methods(interface: &str) -> &'static [Method] {
    if !base_methods(interface).is_empty() {
        return base_methods(interface);
    }
    match interface {
        PROPS => &[
            ("Get", "s s", "v"),
            ("GetAll", "s", "a{sv}"),
            ("Set", "s s v", ""),
        ],
        TELEPHONY => &[("SetDefault", "s o t", "")],
        OM => &[("GetManagedObjects", "", "a{oa{sa{sv}}}")],
        OF_VOICE => &[
            ("GetProperties", "", "a{sv}"),
            ("GetCalls", "", "a(oa{sv})"),
            ("Dial", "s s", "o"),
            ("HangupAll", "", ""),
            ("SendTones", "s", ""),
            ("HoldAndAnswer", "", ""),
            ("ReleaseAndAnswer", "", ""),
            ("SwapCalls", "", ""),
            ("Transfer", "", ""),
            ("PrivateChat", "o", "ao"),
            ("CreateMultiparty", "", "ao"),
            ("HangupMultiparty", "", ""),
        ],
        OF_CALL => &[
            ("GetProperties", "", "a{sv}"),
            ("Answer", "", ""),
            ("Hangup", "", ""),
            ("Deflect", "s", ""),
        ],
        OF_MSG => &[
            ("GetProperties", "", "a{sv}"),
            ("SetProperty", "s v", ""),
            ("GetMessages", "", "a(oa{sv})"),
            ("SendMessage", "s s", "o"),
        ],
        OF_SMS => &[("GetProperties", "", "a{sv}"), ("Cancel", "", "")],
        REPLAY => &[
            ("SetLine", "y t s", ""),
            ("SetDefault", "s y", ""),
            ("Expect", "y t s s", ""),
            ("IncomingCall", "y t t s", "o"),
            ("IncomingSms", "y t t s s", "o"),
            ("Progress", "o s", ""),
            ("Resolve", "t s", ""),
            ("ResolvePart", "t y s", ""),
            ("SmsProgress", "", "t t y y"),
            ("SmsPhase", "", "t y"),
            ("SmsEvidence", "t y t t s y", ""),
            ("SmsWriteFailed", "t", ""),
            ("Recovered", "", "t t y t s"),
            ("Recover", "t t y t s s", ""),
            ("SmsCounts", "", "u u u"),
            ("VoiceCounts", "", "u u u"),
            ("Stats", "", "t t"),
            #[cfg(feature = "sms-store")]
            ("StoreBatch", "", ""),
            #[cfg(feature = "sms-store")]
            ("StoreAdvance", "", "y u"),
            #[cfg(feature = "sms-store")]
            ("StoreCount", "", "u"),
        ],
        _ => mm_signatures::methods(interface),
    }
}

fn signals(interface: &str) -> &'static [Signal] {
    if !base_signals(interface).is_empty() {
        return base_signals(interface);
    }
    match interface {
        PROPS => &[("PropertiesChanged", "s a{sv} as")],
        OM => &[
            ("InterfacesAdded", "o a{sa{sv}}"),
            ("InterfacesRemoved", "o as"),
        ],
        OF_SMS => &[("PropertyChanged", "s v")],
        OF_VOICE => &[
            ("PropertyChanged", "s v"),
            ("CallAdded", "o a{sv}"),
            ("CallRemoved", "o"),
        ],
        OF_CALL => &[("PropertyChanged", "s v"), ("DisconnectReason", "s")],
        OF_MSG => &[
            ("PropertyChanged", "s v"),
            ("MessageAdded", "o a{sv}"),
            ("MessageRemoved", "o"),
            ("ImmediateMessage", "s a{sv}"),
            ("IncomingMessage", "s a{sv}"),
        ],
        _ => mm_signatures::signals(interface),
    }
}

pub fn validate(request: &Message, iface: &str, name: &str) -> Result<(), MethodErr> {
    validate_with(request, iface, name, methods)
}
pub fn xml(interfaces: &Interfaces, children: &[String]) -> String {
    describe(interfaces, children, methods, signals)
}
