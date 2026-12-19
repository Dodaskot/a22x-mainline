//! One notification per process. Never send text through the system bus.
mod child;
mod desktop;

use dbus::blocking::Connection;
use std::process::ExitCode;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Modem,
    CellBroadcast,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Modem => "modem",
            Self::CellBroadcast => "cell-broadcast",
        }
    }

    fn style(self) -> (&'static str, i32) {
        match self {
            Self::Modem => ("network-cellular-offline-symbolic", 20_000),
            Self::CellBroadcast => ("dialog-warning-symbolic", 0),
        }
    }
}

struct Notice<'a> {
    kind: Kind,
    title: &'a str,
    text: &'a str,
}

fn parse(args: &[String], euid: u32) -> Option<(Option<&str>, Notice<'_>)> {
    let (session, kind, title, text) = match args {
        [kind, title, text] => (None, kind, title, text),
        [flag, session, kind, title, text]
            if flag == "--deliver" && euid != 0 && !session.is_empty() =>
        {
            (Some(session.as_str()), kind, title, text)
        }
        _ => return None,
    };
    let kind = [Kind::Modem, Kind::CellBroadcast]
        .into_iter()
        .find(|k| k.name() == kind)?;
    Some((session, Notice { kind, title, text }))
}

fn run() -> Option<()> {
    let args: Vec<_> = std::env::args_os()
        .skip(1)
        .take(6)
        .map(|s| s.into_string().ok())
        .collect::<Option<_>>()?;
    // SAFETY: geteuid has no arguments or preconditions.
    let uid = unsafe { libc::geteuid() };
    let (session, notice) = parse(&args, uid)?;
    let system = Connection::new_system().ok()?;
    if let Some(expected) = session {
        return desktop::deliver(&system, expected, uid, notice);
    }
    let target = desktop::active_target(&system)?;
    if uid == target.uid {
        return desktop::deliver(&system, &target.session, uid, notice);
    }
    if uid != 0 {
        return None;
    }
    drop(system);
    child::send(target.uid, &target.session, notice)
}

fn main() -> ExitCode {
    if run().is_some() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_nonroot_child_can_request_delivery() {
        let mut args = ["--deliver", "active", "modem", "title", "body"].map(String::from);
        assert!(parse(&args, 0).is_none());
        let (expected, notice) = parse(&args, 42).unwrap();
        assert_eq!(expected, Some("active"));
        assert_eq!(notice.kind, Kind::Modem);
        args[1].clear();
        assert!(parse(&args, 42).is_none());
    }

    #[test]
    fn strict_kind_and_arity() {
        let args = ["cell-broadcast", "--deliver", "", "unexpected"].map(String::from);
        assert!(parse(&args, 42).is_none());
        assert!(parse(&args[1..], 42).is_none());
        assert!(parse(&args[..2], 42).is_none());
        let (session, notice) = parse(&args[..3], 0).unwrap();
        assert_eq!(session, None);
        assert_eq!(notice.kind, Kind::CellBroadcast);
        assert_eq!((notice.title, notice.text), ("--deliver", ""));
    }
}
