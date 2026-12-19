//! Opt-in private replay process. No session or system bus fallback, modem
//! files, credential material, external command execution or transport.
#![forbid(unsafe_code)]
mod bus;
#[path = "../shared/contract.rs"]
mod contract;
mod control;
mod events;
mod handlers;
#[cfg(feature = "sms-store")]
mod inbox;
#[path = "../shared/mm_properties.rs"]
mod mm_properties;
mod mm_signatures;
#[path = "../shared/ownership.rs"]
mod ownership;
mod receipt;
mod schema;
mod status;
mod telephony;
mod view;

use a22x_telephony::{
    backend::{Action, Backend, Outcome, Ticket},
    subscription::Binding,
};
use dbus::{blocking::Connection, channel::Sender, Message, MessageType};
use ownership::{claim, private_address, Peer};
use std::num::NonZeroU32;
use std::path::Path;
use std::time::{Duration, Instant};

use bus::{MM, OFONO, REPLAY};

struct Script {
    owner: Binding,
    action: Action,
    outcome: Option<Outcome>,
    events: bool,
}

struct Pending {
    ticket: Ticket,
    events: bool,
    // Only Sms.Send waits for network evidence. An oFono message returned
    // to the caller is still pending and must retain the same deadline.
    request: Option<Message>,
}

struct Adapter {
    engine: Backend,
    internal_ofono: bool,
    synthetic_subscriptions: bool,
    journal: receipt::Journal,
    script: Option<Script>,
    submissions: u64,
    sms_counts: [u32; 3],
    voice_counts: [u32; 3],
    sms_parts: u64,
    status: status::Evidence,
    #[cfg(feature = "sms-store")]
    inbox: Option<inbox::Fixture>,
    clock: Instant,
    pending: Option<Pending>,
    completion: Option<Message>,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let argv: Vec<_> = std::env::args().skip(1).collect();
    let [flag, socket, extra @ ..] = argv.as_slice() else {
        return Err("expected --private-socket PATH".into());
    };
    let (peer, synthetic_subscriptions) = match extra {
        [] => (None, false),
        [mode] if mode == "--synthetic-subscriptions" => (None, true),
        #[cfg(feature = "sms-store")]
        [mode] if mode == "--synthetic-inbox" => (None, false),
        [mode, owner, pid] if mode == "--mm-for-ofono" => {
            (Some(Peer::new(OFONO, owner, pid)?), false)
        }
        _ => return Err("invalid pairing arguments".into()),
    };
    if flag != "--private-socket" {
        return Err("expected --private-socket PATH".into());
    }
    let connection = Connection::new_address(&private_address(socket)?)?;
    if let Some(peer) = &peer {
        peer.watch(&connection)?;
        let proxy = connection.with_proxy(peer.owner, "/", Duration::from_secs(2));
        let (existing,): (Vec<(bus::ObjectPath, bus::Props)>,) =
            proxy.method_call(bus::MANAGER, "GetModems", ())?;
        if !existing.is_empty() {
            return Err("bus conflict: paired adapter already has a backend".into());
        }
        claim(&connection, &[MM, REPLAY], Some(peer))?;
    } else {
        claim(&connection, &[MM, OFONO, REPLAY], None)?;
    }
    let owner = connection.unique_name();
    let serial = owner
        .strip_prefix(":1.")
        .ok_or("unexpected private bus owner")?
        .parse::<u32>()?;
    let instance = serial
        .checked_add(1)
        .and_then(NonZeroU32::new)
        .ok_or("instance overflow")?;
    let mut adapter = Adapter {
        engine: Backend::new(instance),
        internal_ofono: peer.is_none(),
        synthetic_subscriptions,
        journal: receipt::Journal::open(
            Path::new(socket)
                .parent()
                .ok_or("missing replay directory")?,
        )
        .map_err(|_| "unreadable transaction record")?,
        script: None,
        submissions: 0,
        sms_counts: [0; 3],
        voice_counts: [0; 3],
        sms_parts: 0,
        status: status::Evidence::default(),
        #[cfg(feature = "sms-store")]
        inbox: None,
        clock: Instant::now(),
        pending: None,
        completion: None,
    };
    #[cfg(feature = "sms-store")]
    if matches!(extra,[mode] if mode=="--synthetic-inbox") {
        adapter.inbox = Some(inbox::Fixture::prepare(
            &mut adapter.engine,
            Path::new(socket)
                .parent()
                .ok_or("missing replay directory")?,
        )?);
    }
    println!("READY");
    loop {
        let message = connection.channel().blocking_pop_message(adapter.wait())?;
        if peer
            .as_ref()
            .is_some_and(|p| message.as_ref().is_some_and(|m| p.lost(m)))
        {
            return Err("paired oFono owner changed".into());
        }
        let mut responses = adapter.expire();
        if let Some(request) = message.filter(|m| m.msg_type() == MessageType::MethodCall) {
            responses.extend(adapter.handle(request));
        }
        for response in responses {
            connection
                .send(response)
                .map_err(|_| "private bus disconnected")?;
        }
        connection.channel().flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_non_fixture_buses() {
        for name in [
            "/run/dbus/system_bus_socket",
            "/tmp/bus",
            "unix:session",
            "/tmp/a22x-v5-bus-fixture/../bus",
            "/tmp/a22x-v5-bus-x;unix:path=bad/bus",
        ] {
            assert!(private_address(name).is_err());
        }
    }
}
