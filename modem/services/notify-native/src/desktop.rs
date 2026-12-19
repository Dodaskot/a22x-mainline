use crate::Notice;
use dbus::{
    arg::{AppendAll, Arg, ArgType, Dict, Get, Iter, Variant},
    blocking::{BlockingSender, Connection},
    Message, Path,
};
use std::{
    fmt::Write,
    fs,
    os::unix::{
        ffi::OsStrExt,
        fs::{FileTypeExt, MetadataExt},
    },
    path::Path as FsPath,
    time::Duration,
};

const LOGIN: &str = "org.freedesktop.login1";
const PROPS: &str = "org.freedesktop.DBus.Properties";
const NOTIFICATIONS: &str = "org.freedesktop.Notifications";

#[derive(PartialEq, Eq)]
pub(crate) struct Target {
    pub session: String,
    pub uid: u32,
    // Keep the exact logind string for the final recheck. Path equality
    // normalizes trailing separators and some components.
    runtime: String,
}

// dbus-rs permits trailing items in tuples and returns. Require the exact
// wire types before using any part of a login session or notification reply.
fn one<'a, T: Arg + Get<'a>>(mut iter: Iter<'a>) -> Option<T> {
    if iter.arg_type() != T::ARG_TYPE
        || (matches!(T::ARG_TYPE, ArgType::Array | ArgType::Struct)
            && iter.signature() != T::signature())
    {
        return None;
    }
    let value = iter.get()?;
    (!iter.next()).then_some(value)
}

fn query(
    bus: &Connection,
    path: &str,
    interface: &str,
    method: &str,
    args: impl AppendAll,
) -> Option<Message> {
    let mut call = Message::call_with_args(LOGIN, path, interface, method, args);
    call.set_auto_start(false);
    bus.send_with_reply_and_block(call, Duration::from_secs(1))
        .ok()
}

// Decode only the few properties needed for the decision, borrowing the
// strings in the reply. A session may contain many unrelated properties.
fn session_user(fields: &Message, session: &str) -> Option<(u32, Path<'static>)> {
    type Properties<'a> = Dict<'a, &'a str, Variant<Iter<'a>>, Iter<'a>>;
    let mut id = None;
    let mut seat = None;
    let mut active = None;
    let mut remote = None;
    let mut class = None;
    let mut kind = None;
    let mut user = None;
    for (name, Variant(value)) in one::<Properties>(fields.iter_init())? {
        let repeated = match name {
            "Id" => id.replace(one::<&str>(value)?).is_some(),
            "Seat" => seat.replace(one::<(&str, Path)>(value)?.0).is_some(),
            "Active" => active.replace(one::<bool>(value)?).is_some(),
            "Remote" => remote.replace(one::<bool>(value)?).is_some(),
            "Class" => class.replace(one::<&str>(value)?).is_some(),
            "Type" => kind.replace(one::<&str>(value)?).is_some(),
            "User" => user.replace(one::<(u32, Path)>(value)?).is_some(),
            _ => continue,
        };
        if repeated {
            return None;
        }
    }
    if id? != session
        || seat? != "seat0"
        || !active?
        || remote?
        || !matches!(
            class?,
            "user" | "user-early" | "user-light" | "user-early-light"
        )
        || !matches!(kind?, "wayland" | "x11" | "mir")
    {
        return None;
    }
    user.filter(|(uid, _)| *uid != 0 && *uid != u32::MAX)
}

pub(crate) fn active_target(bus: &Connection) -> Option<Target> {
    let response = query(
        bus,
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
        "GetSeat",
        ("seat0",),
    )?;
    let seat: Path = one(response.iter_init())?;
    let response = query(
        bus,
        &seat,
        PROPS,
        "Get",
        ("org.freedesktop.login1.Seat", "ActiveSession"),
    )?;
    let Variant(active): Variant<Iter> = one(response.iter_init())?;
    let (session, path): (&str, Path) = one(active)?;
    if session.is_empty() || &*path == "/" {
        return None;
    }
    let fields = query(
        bus,
        &path,
        PROPS,
        "GetAll",
        ("org.freedesktop.login1.Session",),
    )?;
    let (uid, user) = session_user(&fields, session)?;
    let response = query(
        bus,
        &user,
        PROPS,
        "Get",
        ("org.freedesktop.login1.User", "RuntimePath"),
    )?;
    let Variant(runtime): Variant<&str> = one(response.iter_init())?;
    FsPath::new(runtime).is_absolute().then(|| Target {
        session: session.into(),
        uid,
        runtime: runtime.into(),
    })
}

fn desktop_address(target: &Target) -> Option<String> {
    let path = FsPath::new(&target.runtime).join("bus");
    let directory = fs::symlink_metadata(path.parent()?).ok()?;
    if !directory.is_dir() || directory.uid() != target.uid {
        return None;
    }
    let endpoint = fs::symlink_metadata(&path).ok()?;
    if !endpoint.file_type().is_socket() || endpoint.uid() != target.uid {
        return None;
    }
    let mut address = String::from("unix:path=");
    for &byte in path.as_os_str().as_bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b'_' | b'-' | b'.' | b'\\' => {
                address.push(byte as char)
            }
            _ => write!(address, "%{byte:02X}").ok()?,
        }
    }
    Some(address)
}

pub(crate) fn deliver(
    bus: &Connection,
    expected: &str,
    uid: u32,
    notice: Notice<'_>,
) -> Option<()> {
    let target = active_target(bus)?;
    if target.uid != uid || target.session != expected {
        return None;
    }
    // A private connection is closed on drop, including after a seat change.
    let desktop = Connection::new_address(&desktop_address(&target)?).ok()?;
    if active_target(bus)? != target {
        return None;
    }
    let (icon, timeout) = notice.kind.style();
    let call = Message::call_with_args(
        NOTIFICATIONS,
        "/org/freedesktop/Notifications",
        NOTIFICATIONS,
        "Notify",
        (
            "A22x",
            0u32,
            icon,
            notice.title,
            notice.text,
            Vec::<&str>::new(),
            Dict::new([("urgency", Variant(2u8))]),
            timeout,
        ),
    );
    let response = desktop
        .send_with_reply_and_block(call, Duration::from_secs(5))
        .ok()?;
    one::<u32>(response.iter_init()).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbus::arg::RefArg;

    fn message() -> Message {
        Message::new_method_call("org.example.Test", "/", "org.example.Test", "Test").unwrap()
    }

    #[test]
    fn reject_empty_inexact_and_trailing_values() {
        assert!(one::<u32>(message().iter_init()).is_none());
        assert!(one::<u32>(message().append1(-1i32).iter_init()).is_none());
        assert!(one::<u32>(message().append2(1u32, 2u32).iter_init()).is_none());
        assert_eq!(one::<u32>(message().append1(0u32).iter_init()), Some(0));
        let extra = message().append1(("seat0", Path::from("/seat"), true));
        assert!(one::<(&str, Path)>(extra.iter_init()).is_none());
    }

    type Field = (&'static str, Variant<Box<dyn RefArg>>);

    fn fields() -> Vec<Field> {
        vec![
            ("Id", Variant(Box::new("active".to_owned()))),
            (
                "Seat",
                Variant(Box::new(("seat0".to_owned(), Path::from("/seat")))),
            ),
            ("Active", Variant(Box::new(true))),
            ("Remote", Variant(Box::new(false))),
            ("Class", Variant(Box::new("user".to_owned()))),
            ("Type", Variant(Box::new("wayland".to_owned()))),
            ("User", Variant(Box::new((42u32, Path::from("/user"))))),
        ]
    }

    fn selected(fields: &[Field]) -> Option<(u32, Path<'static>)> {
        let reply = message().append1(Dict::new(fields.iter().map(|(k, v)| (*k, v))));
        session_user(&reply, "active")
    }

    #[test]
    fn all_required_properties_must_be_present_once() {
        assert_eq!(selected(&fields()), Some((42, Path::from("/user"))));
        for index in 0..fields().len() {
            let mut list = fields();
            list.remove(index);
            assert!(selected(&list).is_none());
            let mut list = fields();
            list.push(fields().remove(index));
            assert!(selected(&list).is_none());
        }
    }

    #[test]
    fn reject_wrong_nested_types_and_invalid_user_ids() {
        for field in [
            ("Active", Variant(Box::new(1u32) as Box<dyn RefArg>)),
            (
                "Seat",
                Variant(Box::new(("seat0".to_owned(), "/seat".to_owned()))),
            ),
            ("User", Variant(Box::new((42i32, Path::from("/user"))))),
            ("User", Variant(Box::new((0u32, Path::from("/user"))))),
            ("User", Variant(Box::new((u32::MAX, Path::from("/user"))))),
        ] {
            let mut list = fields();
            let index = list.iter().position(|f| f.0 == field.0).unwrap();
            list[index] = field;
            assert!(selected(&list).is_none());
        }
    }
}
