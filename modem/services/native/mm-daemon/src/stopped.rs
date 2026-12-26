// SPDX-License-Identifier: GPL-2.0-or-later
//! What is left to say when the modem has stopped.
//!
//! Its processor ended with an exception, and nothing on this phone starts it
//! again before the phone itself starts. On 24.12.2026 the service left the
//! bus then and was started every five seconds, each time in vain, and the
//! desktop showed a phone without a modem. Now it stays, without its lines
//! and without any work, and says that both modems have failed.
use super::{device, modem, signal, value, Interfaces, Managed, Result, Slot};
use super::{mm_properties, INTROSPECT, MODEM, OM, PEER, PROPS, ROOT};
use crate::source::{Radio, Witness};
use a22x_profile_native::Status;
use a22x_telephony::subscription::LineState;
use dbus::{blocking::Connection, Message, MessageType, MethodErr};
use std::{io::Read, path::Path, time::Duration};

/// The kernel module writes this record once, with the exception.
const REPORT: &str = "sys/kernel/debug/a22x_ccci_runtime_probe/ee-report";
/// MM_MODEM_STATE_FAILED and MM_MODEM_STATE_FAILED_REASON_UNKNOWN.
const FAILED: (i32, u32) = (-1, 1);
const WHY: &str = "the modem has stopped, the phone has to be started again";

pub(crate) fn seen(root: &Path) -> bool {
    let mut start = [0; 5];
    std::fs::File::open(root.join(REPORT))
        .and_then(|mut f| f.read_exact(&mut start))
        .is_ok_and(|()| &start == b"when=")
}

fn failed(slot: Slot) -> Interfaces {
    let nothing = Radio {
        owner: Witness::Primary(0),
        card: Status::Absent,
        status: LineState::Absent,
        unlock: 0,
        registration: 0,
        access: 0,
        packet: 0,
        packet_code: None,
        packet_act: None,
        circuit: false,
        quality: (0, false),
        modem_state: None,
    };
    let mut out = device(slot, nothing);
    out.retain(|name, _| name == MODEM);
    if let Some(fields) = out.get_mut(MODEM) {
        fields.insert("State".into(), value(FAILED.0));
        fields.insert("StateFailedReason".into(), value(FAILED.1));
        // No card belongs to a modem in this state.
        fields.insert("Sim".into(), value(dbus::Path::from("/")));
    }
    out
}

fn objects() -> Managed {
    Slot::ALL
        .into_iter()
        .map(|slot| (modem(slot), failed(slot)))
        .collect()
}

fn answer(m: &Message) -> Message {
    let refuse = |name: &str| {
        let name = format!("org.freedesktop.ModemManager1.Error.Core.{name}");
        MethodErr::from((name, WHY)).to_message(m)
    };
    let (Some(path), Some(member)) = (m.path(), m.member()) else {
        return refuse("Failed");
    };
    let slot = Slot::ALL.into_iter().find(|&slot| modem(slot) == path);
    let fields = match slot {
        Some(slot) => Some(failed(slot)),
        None if &*path == ROOT => Some(super::root()),
        None => None,
    };
    match (m.interface().as_deref(), &*member, fields) {
        (Some(PEER), "Ping", _) => m.method_return(),
        (Some(OM), "GetManagedObjects", Some(_)) if slot.is_none() => {
            m.method_return().append1(objects())
        }
        (Some(PROPS), "Get" | "GetAll", Some(fields)) => {
            mm_properties::property(m, &member, fields).unwrap_or_else(|e| e.to_message(m))
        }
        (Some(INTROSPECT), "Introspect", Some(_)) => {
            m.method_return().append1("<node></node>".to_owned())
        }
        _ => refuse("Failed"),
    }
}

/// `before`: the objects which clients still know. The name stays with this
/// connection all the time, so systemd sees a running service.
pub(crate) fn remain(
    connection: &Connection,
    before: Managed,
    stop: impl Fn() -> bool,
) -> Result<()> {
    let send = |m: Message| {
        let sent = connection.channel().send(m);
        sent.map(|_| ()).map_err(|_| "bus disconnected")
    };
    for (path, fields) in before {
        let names: Vec<_> = fields.into_keys().collect();
        send(signal(ROOT, OM, "InterfacesRemoved").append2(path, names))?;
    }
    for (path, fields) in objects() {
        send(signal(ROOT, OM, "InterfacesAdded").append2(path, fields))?;
    }
    connection.channel().flush();
    while !stop() {
        let until = crate::mm_wait::Deadline::after(|| Duration::from_secs(3600))?;
        let (request, _) = crate::mm_wait::wait_or_stop(connection.channel(), until, &[], &stop)?;
        if !connection.channel().is_connected() {
            return Err("bus disconnected".into());
        }
        if let Some(m) = request {
            if m.msg_type() == MessageType::MethodCall && !m.get_no_reply() {
                send(answer(&m))?;
                connection.channel().flush();
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{mm_interface, EXT, MM};
    use super::*;
    use crate::{ownership, startup_tests::Fixture};
    use std::cell::RefCell;

    #[test]
    fn only_the_record_of_an_exception_is_one() {
        let root = std::env::temp_dir().join(format!("dead{}", std::process::id()));
        let file = root.join(REPORT);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        assert!(!seen(&root));
        for (text, dead) in [
            ("", false),
            ("\n", false),
            ("when", false),
            ("when=ready error=-5 odd=0x0\nno valid overview\n", true),
        ] {
            std::fs::write(&file, text).unwrap();
            assert_eq!(seen(&root), dead, "{text:?}");
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn both_modems_have_failed_and_every_request_gets_an_answer() -> Result<()> {
        let bus = Fixture::new()?;
        ownership::claim(&bus.owner, &[MM], None)?;
        bus.observer
            .add_match_no_cb("type='signal',interface='org.freedesktop.DBus.ObjectManager'")?;
        let ask = |path: &str, interface: &str, member: &str| {
            Message::new_method_call(MM, path.to_owned(), interface, member).unwrap()
        };
        let one = modem(Slot::One).to_string();
        let calls = [
            ask(ROOT, OM, "GetManagedObjects"),
            ask(&one, PROPS, "GetAll").append1(MODEM),
            ask(
                &one,
                "org.freedesktop.ModemManager1.Modem.Voice",
                "CreateCall",
            ),
            ask(ROOT, EXT, "GetMobileLines"),
        ];
        let serials: Vec<_> = calls
            .into_iter()
            .map(|m| bus.observer.channel().send(m).unwrap())
            .collect();
        bus.observer.channel().flush();
        let mut before = Managed::new();
        let mut old = Interfaces::new();
        old.insert(
            "org.freedesktop.ModemManager1.Modem.Voice".into(),
            Default::default(),
        );
        before.insert(modem(Slot::One), old);
        // It serves until it is told to end. Here that is the last answer.
        let got = RefCell::new((Vec::new(), Vec::new()));
        remain(&bus.owner, before, || {
            let channel = bus.observer.channel();
            channel.read_write(Some(Duration::from_millis(50))).unwrap();
            let (signals, answers) = &mut *got.borrow_mut();
            while let Some(m) = channel.pop_message() {
                if m.msg_type() == MessageType::Signal {
                    signals.push(m.member().unwrap().to_string());
                } else {
                    answers.push(m);
                }
            }
            answers.len() >= serials.len()
        })?;
        let (mut signals, answers) = got.into_inner();
        for mut m in answers {
            let i = serials
                .iter()
                .position(|s| m.get_reply_serial() == Some(*s));
            assert_eq!(m.as_result().is_err(), i.unwrap() >= 2);
            if i == Some(0) {
                let all: Managed = m.read1()?;
                assert_eq!(all.len(), 2);
                for fields in all.values() {
                    assert_eq!(fields.len(), 1, "no voice, messages or cards");
                    assert!(fields.keys().all(|name| mm_interface(name)));
                    assert_eq!(fields[MODEM]["State"].0.as_i64(), Some(-1));
                    assert_eq!(fields[MODEM]["StateFailedReason"].0.as_u64(), Some(1));
                }
            }
        }
        signals.retain(|s| s.starts_with("Interfaces"));
        assert_eq!(
            signals,
            ["InterfacesRemoved", "InterfacesAdded", "InterfacesAdded"]
        );
        Ok(())
    }
}
