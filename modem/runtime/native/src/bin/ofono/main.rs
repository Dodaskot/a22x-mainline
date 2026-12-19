//! Single-provider, read-only oFono discovery view for an explicit MM peer.
//! It owns no hardware, issues no control methods and never switches owner.
#![deny(unsafe_code)]
#[path = "../shared/contract.rs"]
mod contract;
mod model;
#[path = "../shared/ownership.rs"]
mod ownership;
#[path = "../shared/pinned.rs"]
mod pinned;

use a22x_telephony::subscription::Slot;
use contract::*;
use dbus::{blocking::Connection, channel::Sender, Message, MessageType, MethodErr};
use model::{path, Lines};
use ownership::Peer;
use std::process::ExitCode;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Fail {
    Usage,
    Bus,
    Conflict,
    Owner,
    Read,
    Shape,
    NoModem,
    Send,
}

type Result<T> = std::result::Result<T, Fail>;

struct Config<'a> {
    address: String,
    test: bool,
    peer: Peer<'a>,
    publish: Option<Duration>,
}

fn parse(args: &[String]) -> Result<Config<'_>> {
    let (address, test, rest) = match args {
        [kind, socket, rest @ ..] if kind == "--private-socket" => (
            ownership::private_address(socket).map_err(|_| Fail::Usage)?,
            true,
            rest,
        ),
        [kind, rest @ ..] if kind == "--n084-readonly" => (
            "unix:path=/run/dbus/system_bus_socket".to_string(),
            false,
            rest,
        ),
        _ => return Err(Fail::Usage),
    };
    let [key, owner, key2, pid, mode @ ..] = rest else {
        return Err(Fail::Usage);
    };
    if key != "--mm-owner" || key2 != "--mm-pid" {
        return Err(Fail::Usage);
    }
    let peer = Peer::new(MM, owner, pid).map_err(|_| Fail::Usage)?;
    let publish = match mode {
        [name] if name == "--observe" => None,
        [name, seconds] if name == "--publish-seconds" => {
            let value = seconds.parse::<u64>().map_err(|_| Fail::Usage)?;
            if !(1..=120).contains(&value) || seconds != &value.to_string() {
                return Err(Fail::Usage);
            }
            Some(Duration::from_secs(value))
        }
        _ => return Err(Fail::Usage),
    };
    Ok(Config {
        address,
        test,
        peer,
        publish,
    })
}

fn handle(lines: &Lines, request: &Message) -> Reply {
    let source = request.path().ok_or_else(invalid)?;
    let iface = request.interface().ok_or_else(invalid)?;
    let method = request.member().ok_or_else(invalid)?;
    let (iface, method) = (&*iface, &*method);
    let mut available = Interfaces::from([
        (PEER.to_owned(), Props::new()),
        (INTROSPECT.to_owned(), Props::new()),
    ]);
    let mut children = Vec::new();
    let line = if &*source == "/" {
        available.insert(MANAGER.into(), Props::new());
        children.extend(lines.keys().map(|slot| path(*slot)[1..].to_string()));
        None
    } else {
        let line = lines
            .iter()
            .find(|(slot, _)| path(**slot) == source)
            .map(|(_, line)| line)
            .ok_or_else(|| MethodErr::no_path(&source))?;
        for &name in line.properties.keys() {
            available.insert(name.to_owned(), Props::new());
        }
        Some(line)
    };
    if !available.contains_key(iface) {
        return Err(MethodErr::no_interface(iface));
    }
    validate_with(request, iface, method, base_methods)?;
    let reply = request.method_return();
    match (iface, method) {
        (INTROSPECT, "Introspect") => {
            Ok(reply.append1(describe(&available, &children, base_methods, base_signals)))
        }
        (PEER, "Ping") => Ok(reply),
        (MANAGER, "GetModems") => {
            let modems: Vec<_> = lines
                .iter()
                .map(|(slot, line)| (path(*slot), line.map(OF_MODEM).unwrap_or_default()))
                .collect();
            Ok(reply.append1(modems))
        }
        (_, "GetProperties") => {
            Ok(reply.append1(line.and_then(|l| l.map(iface)).ok_or_else(invalid)?))
        }
        _ => Err(("org.ofono.Error.NotImplemented", "read-only service").into()),
    }
}

fn send(connection: &Connection, event: Message) -> Result<()> {
    connection.send(event).map_err(|_| Fail::Send)?;
    Ok(())
}

fn changed(connection: &Connection, old: &Lines, new: &Lines) -> Result<()> {
    for slot in Slot::ALL {
        let before = old.get(&slot);
        let after = new.get(&slot);
        let replaced =
            matches!((before,after),(Some(a),Some(b)) if a.modem!=b.modem || a.sim!=b.sim);
        let radio = path(slot);
        if before.is_some() && (after.is_none() || replaced) {
            send(
                connection,
                signal("/", MANAGER, "ModemRemoved").append1(radio.clone()),
            )?;
        }
        let Some(now) = after else { continue };
        if before.is_none() || replaced {
            send(
                connection,
                signal("/", MANAGER, "ModemAdded")
                    .append2(radio, now.map(OF_MODEM).ok_or(Fail::Shape)?),
            )?;
        } else if let Some(prior) = before {
            for (&iface, props) in &now.properties {
                let Some(old) = prior.properties.get(iface) else {
                    continue;
                };
                for (&name, field) in props {
                    if old.get(name) != Some(field) {
                        send(
                            connection,
                            signal(&radio, iface, "PropertyChanged").append2(name, field.variant()),
                        )?;
                    }
                }
            }
        }
    }
    Ok(())
}

fn subscribe(connection: &Connection, peer: &Peer<'_>) -> Result<()> {
    // Limit signals to modems and SIMs. A registration view has no reason
    // to receive SMS contents, phone numbers or application data.
    for rule in [
        format!("interface='{OM}',path='{ROOT}'"),
        format!("interface='{PROPS}',member='PropertiesChanged',path_namespace='{ROOT}/Modem',arg0='{MODEM}'"),
        format!("interface='{PROPS}',member='PropertiesChanged',path_namespace='{ROOT}/Modem',arg0='{REG}'"),
        format!("interface='{PROPS}',member='PropertiesChanged',path_namespace='{ROOT}/SIM',arg0='{SIM}'"),
    ] {
        connection.add_match_no_cb(&format!("type='signal',sender='{}',{rule}",peer.owner)).map_err(|_|Fail::Bus)?;
    }
    Ok(())
}

fn notify(
    connection: &Connection,
    config: &Config<'_>,
    lines: &mut Lines,
    message: &Message,
) -> Result<()> {
    if message.sender().as_deref() != Some(config.peer.owner) {
        return Ok(());
    }
    let relevant = match (message.interface().as_deref(), message.member().as_deref()) {
        (Some(OM), Some("InterfacesAdded" | "InterfacesRemoved")) => {
            message.path().as_deref() == Some(ROOT)
        }
        (Some(PROPS), Some("PropertiesChanged")) => {
            let field = message.read1::<String>().map_err(|_| Fail::Shape)?;
            matches!(field.as_str(), MODEM | REG | SIM)
        }
        _ => false,
    };
    if !relevant {
        return Ok(());
    }
    // A remove/add pair may already have reused the same paths by the
    // time we can read the snapshot. Report the removal before re-query.
    if message.member().as_deref() == Some("InterfacesRemoved") {
        let (source, names) = message
            .read2::<ObjectPath, Vec<String>>()
            .map_err(|_| Fail::Shape)?;
        if names.iter().any(|name| name == MODEM || name == SIM) {
            let removed = lines
                .iter()
                .find(|(_, line)| line.modem == source || line.sim == source)
                .map(|(&slot, _)| slot);
            if let Some(slot) = removed {
                lines.remove(&slot);
                send(
                    connection,
                    signal("/", MANAGER, "ModemRemoved").append1(path(slot)),
                )?;
            }
        }
    }
    let fresh = model::read(connection, &config.peer, config.test)?;
    changed(connection, lines, &fresh)?;
    *lines = fresh;
    Ok(())
}

#[path = "../shared/clock.rs"]
mod clock;
use clock::process_cpu_ns;

fn report(lines: &Lines, start: Instant, published: bool) {
    // One bounded process observation. Missing procfs counters are null.
    let read = |file: &str| std::fs::read_to_string(file).unwrap_or_default();
    let memory = read("/proc/self/smaps_rollup");
    let number = |word: Option<&str>| {
        word.and_then(|s| s.parse::<u64>().ok())
            .map_or_else(|| "null".to_owned(), |value| value.to_string())
    };
    let metric = |key| {
        number(
            memory
                .lines()
                .find(|line| line.starts_with(key))
                .and_then(|line| line.split_ascii_whitespace().nth(1)),
        )
    };
    let cpu = process_cpu_ns().map_or_else(|| "null".to_owned(), |v| v.to_string());
    let slots = lines
        .keys()
        .fold(0u8, |mask, slot| mask | (1 << (slot.number() - 1)));
    println!(
        concat!(
            "{{\"contract\":1,\"result\":\"{}\",\"read_only\":true,\"published\":{},",
            "\"slot_mask\":{},\"lines\":{},\"registered\":{},\"roaming\":{},\"lte\":{},",
            "\"elapsed_us\":{},\"process_cpu_ns\":{},\"rss_kib\":{},\"pss_kib\":{}}}"
        ),
        if published { "RELEASED" } else { "OBSERVED" },
        published,
        slots,
        lines.len(),
        lines.values().filter(|l| l.registered).count(),
        lines.values().filter(|l| l.roaming).count(),
        lines.values().filter(|l| l.lte).count(),
        start.elapsed().as_micros(),
        cpu,
        metric("Rss:"),
        metric("Pss:")
    );
}

fn run(config: Config<'_>) -> Result<()> {
    let start = Instant::now();
    let connection = Connection::new_address(&config.address).map_err(|_| Fail::Bus)?;
    config.peer.watch(&connection).map_err(|_| Fail::Owner)?;
    if config.publish.is_some() {
        ownership::check(&connection, &[OFONO], Some(&config.peer)).map_err(|_| Fail::Conflict)?;
        subscribe(&connection, &config.peer)?;
    }
    let mut lines = model::read(&connection, &config.peer, config.test)?;
    if lines.is_empty() {
        return Err(Fail::NoModem);
    }
    let Some(duration) = config.publish else {
        report(&lines, start, false);
        return Ok(());
    };
    ownership::claim(&connection, &[OFONO], Some(&config.peer)).map_err(|_| Fail::Conflict)?;
    let end = Instant::now() + duration;
    changed(&connection, &Lines::new(), &lines)?;
    connection.channel().flush();
    println!("READY");
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        let message = connection
            .channel()
            .blocking_pop_message(left)
            .map_err(|_| Fail::Bus)?;
        let Some(request) = message else { continue };
        if config.peer.lost(&request) {
            return Err(Fail::Owner);
        }
        match request.msg_type() {
            MessageType::MethodCall if !request.get_no_reply() => {
                let reply = handle(&lines, &request).unwrap_or_else(|e| e.to_message(&request));
                send(&connection, reply)?;
            }
            MessageType::Signal => notify(&connection, &config, &mut lines, &request)?,
            _ => (),
        }
        connection.channel().flush();
    }
    changed(&connection, &lines, &Lines::new())?;
    connection.channel().flush();
    drop(connection);
    report(&lines, start, true);
    Ok(())
}

fn main() -> ExitCode {
    let args: Result<Vec<String>> = std::env::args_os()
        .skip(1)
        .take(9)
        .map(|s| s.into_string().map_err(|_| Fail::Usage))
        .collect();
    match args
        .as_ref()
        .map_err(|e| *e)
        .and_then(|a| parse(a))
        .and_then(run)
    {
        Ok(()) => ExitCode::SUCCESS,
        Err(reason) => {
            // Untrusted D-Bus errors may carry subscriber content.
            eprintln!("{{\"result\":\"REFUSED\",\"error\":\"{reason:?}\"}}");
            ExitCode::from(match reason {
                Fail::Usage => 64,
                Fail::Conflict => 73,
                Fail::Owner => 75,
                _ => 69,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn process_time_includes_the_current_slice() {
        let start = process_cpu_ns().unwrap();
        assert!(start > 0);
        assert!(process_cpu_ns().unwrap() >= start);
    }

    #[test]
    fn explicit_endpoint_and_owner_only() {
        let args = |line: &str| {
            line.split_ascii_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let valid = "--n084-readonly --mm-owner :1.424 --mm-pid 56 --publish-seconds 10";
        assert!(parse(&args(valid)).is_ok());
        for text in [
            "",
            "--observe",
            "--private-socket /run/dbus/system_bus_socket",
            &valid.replace(":1.424", "org.ofono"),
            &valid.replace("56", "0"),
            &valid.replace("10", "121"),
            &valid.replace("10", "0"),
            &format!("{valid} extra"),
        ] {
            assert!(parse(&args(text)).is_err());
        }
    }
}
