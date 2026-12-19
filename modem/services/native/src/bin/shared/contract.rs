//! Common MM and oFono discovery types, signatures, and introspection.
use dbus::arg::{ArgType, PropMap, RefArg, Variant};
use dbus::{Message, MethodErr, Path};
use std::collections::HashMap;
use std::fmt::Write;

pub const MM: &str = "org.freedesktop.ModemManager1";
pub const OFONO: &str = "org.ofono";
pub const ROOT: &str = "/org/freedesktop/ModemManager1";
pub const OM: &str = "org.freedesktop.DBus.ObjectManager";
pub const PROPS: &str = "org.freedesktop.DBus.Properties";
pub const INTROSPECT: &str = "org.freedesktop.DBus.Introspectable";
pub const PEER: &str = "org.freedesktop.DBus.Peer";
pub const MODEM: &str = "org.freedesktop.ModemManager1.Modem";
pub const REG: &str = "org.freedesktop.ModemManager1.Modem.Modem3gpp";
pub const SIM: &str = "org.freedesktop.ModemManager1.Sim";
pub const MANAGER: &str = "org.ofono.Manager";
pub const OF_MODEM: &str = "org.ofono.Modem";
pub const OF_SIM: &str = "org.ofono.SimManager";
pub const OF_NETWORK: &str = "org.ofono.NetworkRegistration";
pub type ObjectPath = Path<'static>;
pub type Interfaces = HashMap<String, PropMap>;
pub type Managed = HashMap<ObjectPath, Interfaces>;
pub type Props = PropMap;
pub type Value = Variant<Box<dyn RefArg>>;
pub type Reply = Result<Message, MethodErr>;
pub type Method = (&'static str, &'static str, &'static str);
pub type Signal = (&'static str, &'static str);
pub fn value<T: RefArg + 'static>(item: T) -> Value {
    Variant(Box::new(item))
}
pub fn signal(path: &str, iface: &str, name: &str) -> Message {
    // All paths here are library constants or constructed from typed integer IDs.
    Message::new_signal(path, iface, name).expect("internal D-Bus signal definition")
}
pub fn invalid() -> MethodErr {
    (
        "org.freedesktop.DBus.Error.InvalidArgs",
        "arguments do not match method signature",
    )
        .into()
}
pub fn base_methods(interface: &str) -> &'static [Method] {
    match interface {
        INTROSPECT => &[("Introspect", "", "s")],
        PEER => &[("Ping", "", "")],

        MANAGER => &[("GetModems", "", "a(oa{sv})")],
        OF_MODEM => &[("GetProperties", "", "a{sv}"), ("SetProperty", "s v", "")],
        OF_SIM => &[
            ("GetProperties", "", "a{sv}"),
            ("SetProperty", "s v", ""),
            ("EnterPin", "s s", ""),
            ("ResetPin", "s s s", ""),
            ("ChangePin", "s s s", ""),
            ("LockPin", "s s", ""),
            ("UnlockPin", "s s", ""),
        ],
        OF_NETWORK => &[
            ("GetProperties", "", "a{sv}"),
            ("GetOperators", "", "a(oa{sv})"),
            ("Register", "", ""),
            ("Scan", "", "a(oa{sv})"),
        ],

        _ => &[],
    }
}
pub fn base_signals(interface: &str) -> &'static [Signal] {
    match interface {
        MANAGER => &[("ModemAdded", "o a{sv}"), ("ModemRemoved", "o")],
        OF_MODEM | OF_SIM | OF_NETWORK => &[("PropertyChanged", "s v")],

        _ => &[],
    }
}
pub fn validate_with(
    request: &Message,
    iface: &str,
    name: &str,
    methods: fn(&str) -> &'static [Method],
) -> Result<(), MethodErr> {
    let (_, args, _) = methods(iface)
        .iter()
        .find(|m| m.0 == name)
        .ok_or_else(|| MethodErr::no_method(name))?;
    let mut it = request.iter_init();
    for ty in args.split_whitespace() {
        if it.arg_type() == ArgType::Invalid || &*it.signature() != ty {
            return Err(invalid());
        }
        it.next();
    }
    if it.arg_type() != ArgType::Invalid {
        return Err(invalid());
    }
    Ok(())
}

pub fn describe(
    interfaces: &Interfaces,
    children: &[String],
    methods: fn(&str) -> &'static [Method],
    signals: fn(&str) -> &'static [Signal],
) -> String {
    let mut doc = String::from("<node>");
    let mut names: Vec<_> = interfaces.keys().collect();
    names.sort();
    for name in names {
        write!(doc, "<interface name=\"{name}\">").unwrap();
        for (method, input, output) in methods(name) {
            write!(doc, "<method name=\"{method}\">").unwrap();
            for (direction, sign) in [("in", input), ("out", output)] {
                for arg in sign.split_whitespace() {
                    write!(doc, "<arg direction=\"{direction}\" type=\"{arg}\"/>").unwrap();
                }
            }
            doc.push_str("</method>");
        }
        for (signal, args) in signals(name) {
            write!(doc, "<signal name=\"{signal}\">").unwrap();
            for arg in args.split_whitespace() {
                write!(doc, "<arg type=\"{arg}\"/>").unwrap();
            }
            doc.push_str("</signal>");
        }
        let mut props: Vec<_> = interfaces[name]
            .keys()
            .filter(|_| !name.starts_with("org.ofono."))
            .collect();
        props.sort();
        for key in props {
            let signature = interfaces[name][key].0.signature();
            write!(
                doc,
                "<property name=\"{key}\" type=\"{signature}\" access=\"read\"/>"
            )
            .unwrap();
        }
        doc.push_str("</interface>");
    }
    for child in children {
        write!(doc, "<node name=\"{child}\"/>").unwrap();
    }
    doc.push_str("</node>");
    doc
}
