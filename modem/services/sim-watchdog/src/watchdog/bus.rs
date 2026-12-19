// SPDX-License-Identifier: GPL-2.0-or-later
use super::{Result, Stop, Tools};
use dbus::arg::{AppendAll, ArgType, Get, Iter, Variant};
use dbus::blocking::{BlockingSender, Connection};
use dbus::{Message, Path};
use std::time::{Duration, Instant};

const DAEMON: &str = "org.freedesktop.DBus";
const DAEMON_PATH: &str = "/org/freedesktop/DBus";
const MM: &str = "org.freedesktop.ModemManager1";
const MODEM: &str = "org.freedesktop.ModemManager1.Modem";
const USSD: &str = "org.freedesktop.ModemManager1.Modem.Modem3gpp.Ussd";
const MESSAGING: &str = "org.freedesktop.ModemManager1.Modem.Messaging";
const SMS: &str = "org.freedesktop.ModemManager1.Sms";
const VOICE: &str = "org.freedesktop.ModemManager1.Modem.Voice";
const LINES: [&str; 2] = [
    "/org/freedesktop/ModemManager1/Modem/0",
    "/org/freedesktop/ModemManager1/Modem/1",
];
const LTE: u32 = 1 << 14;
const MAX_MESSAGES: usize = 32;
const BUS_ERROR: Stop = Stop("Error");

fn single<'a, T: Get<'a>>(reply: &'a Message) -> Result<T> {
    let mut args = reply.iter_init();
    let value = args.get().ok_or(BUS_ERROR)?;
    if args.next() {
        return Err(BUS_ERROR);
    }
    Ok(value)
}

fn paths(reply: &Message) -> Result<Iter<'_>> {
    let Variant(mut value): Variant<Iter<'_>> = single(reply)?;
    // An empty array of another type is not evidence that the line is idle.
    if &*value.signature() != "ao" {
        return Err(BUS_ERROR);
    }
    value.recurse(ArgType::Array).ok_or(BUS_ERROR)
}

// Count before following any path. Iter is a cursor over the original reply,
// so even an oversized array needs no auxiliary vector or path copies.
fn too_many(mut messages: Iter<'_>) -> bool {
    for _ in 0..MAX_MESSAGES {
        if messages.arg_type() == ArgType::Invalid {
            return false;
        }
        messages.next();
    }
    messages.arg_type() != ArgType::Invalid
}

struct Probe {
    bus: Connection,
    deadline: Instant,
}

impl Probe {
    fn call(
        &self,
        peer: &str,
        path: &str,
        interface: &str,
        method: &str,
        args: impl AppendAll,
    ) -> Result<Message> {
        if Instant::now() > self.deadline {
            return Err(Stop("TimeoutError"));
        }
        let mut call =
            Message::new_method_call(peer, path, interface, method).map_err(|_| BUS_ERROR)?;
        call.set_auto_start(false);
        call.append_all(args);
        let reply = self
            .bus
            .send_with_reply_and_block(call, Duration::from_millis(800))?;
        if reply.sender().as_deref() != Some(peer) {
            return Err(BUS_ERROR);
        }
        Ok(reply)
    }

    fn owner(&self) -> Result<String> {
        let reply = self.call(DAEMON, DAEMON_PATH, DAEMON, "GetNameOwner", (MM,))?;
        let owner: String = single(&reply)?;
        if !owner.starts_with(':') {
            return Err(BUS_ERROR);
        }
        Ok(owner)
    }

    fn idle(&self, owner: &str) -> Result<bool> {
        let get = |path: &str, interface: &str, property: &str| {
            self.call(
                owner,
                path,
                "org.freedesktop.DBus.Properties",
                "Get",
                (interface, property),
            )
        };
        let number = |path: &str, interface: &str, property: &str| {
            let Variant(value): Variant<u32> = single(&get(path, interface, property)?)?;
            Ok::<_, Stop>(value)
        };

        if number(LINES[1], MODEM, "AccessTechnologies")? & LTE != 0 {
            return Ok(false);
        }
        for line in LINES {
            if number(line, USSD, "State")? != 1 {
                return Ok(false);
            }
            let reply = get(line, MESSAGING, "Messages")?;
            let mut messages = paths(&reply)?;
            if too_many(messages) {
                return Ok(false);
            }
            while messages.arg_type() != ArgType::Invalid {
                let message: Path<'_> = messages.read().map_err(|_| BUS_ERROR)?;
                if !matches!(number(&message, SMS, "State")?, 1 | 3 | 5) {
                    return Ok(false);
                }
            }
        }
        for line in LINES {
            let reply = get(line, VOICE, "Calls")?;
            if paths(&reply)?.arg_type() != ArgType::Invalid {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

pub(super) fn eligible(bus: Connection, tools: &Tools<'_>) -> Result<bool> {
    let probe = Probe {
        bus,
        deadline: Instant::now() + Duration::from_secs(5),
    };
    let owner = probe.owner()?;
    let pid: u32 = single(&probe.call(
        DAEMON,
        DAEMON_PATH,
        DAEMON,
        "GetConnectionUnixProcessID",
        (owner.as_str(),),
    )?)?;
    let ready = || -> Result<bool> {
        Ok(tools.main_pid()? == pid && pid > 0 && probe.owner()? == owner && probe.idle(&owner)?)
    };

    // Journal lookup can race a service change or an incoming operation.
    // Recheck the same process, unique bus name and both lines after it.
    Ok(ready()? && tools.no_submission(pid)? && ready()?)
}

#[cfg(test)]
mod tests {
    #[test]
    fn malformed_replies_are_not_idle() {
        use super::{paths, single, Message, Variant};
        let reply = || Message::new_signal("/", "test.sim", "Synthetic").unwrap();
        assert!(paths(&reply().append1(Variant(Vec::<String>::new()))).is_err());
        assert!(paths(&reply().append1(Variant(0u32))).is_err());
        assert!(single::<Variant<u32>>(&reply().append1(Variant(1i32))).is_err());
        assert!(single::<String>(&reply().append2(":1.0", "extra")).is_err());
    }
}
