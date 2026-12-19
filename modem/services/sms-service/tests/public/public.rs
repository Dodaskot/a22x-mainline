//! Test only. Construct messages in memory and decode without opening a connection.
#![forbid(unsafe_code)]
use a22x_telephony::{
    backend::Backend,
    subscription::{Binding, Line, LineState, Selection, Slot},
    Error,
};
use dbus::{
    arg::{Dict, Variant},
    Message,
};
use std::io::{self, BufRead};
use std::num::NonZeroU32;

#[allow(dead_code)]
#[path = "../../../native/mm-daemon/src/api.rs"]
mod api;
#[allow(dead_code)]
#[path = "../../../native/src/bin/shared/contract.rs"]
mod contract;
#[allow(dead_code)]
#[path = "../../../native/mm-core/src/events.rs"]
mod events;
#[cfg(test)]
#[path = "../../../native/mm-daemon/src/sha.rs"]
mod sha;
#[allow(dead_code)]
#[path = "../../../voice-core/src/wire.rs"]
mod wire;

// Share the actual signatures, child paths and reply mapping with MM.
#[allow(dead_code, unused_imports)]
#[path = "../../../native/mm-daemon/src/bus_schema.rs"]
mod bus;
#[allow(dead_code)]
#[path = "../../../native/src/bin/private_bus/mm_signatures.rs"]
mod mm_signatures;
#[cfg(test)]
use api::sms_reply;
use bus as child;
use bus::*;

#[path = "../../../native/mm-daemon/src/sms_publication.rs"]
mod sms_publication;

// The synthetic publisher exposes each line's generation as its epoch.
// Keep the real envelope decoder, with the extra voice selector disabled.
fn decode_public(
    b: &Backend,
    path: &str,
    iface: &str,
    member: &str,
    message: &Message,
) -> Result<api::Command, Error> {
    api::decode_with_generation(b, path, iface, member, message, false, |owner, epoch| {
        b.line(owner.slot).owner == owner && owner.generation == epoch
    })
}

fn core() -> Backend {
    let mut b = Backend::new(NonZeroU32::MIN);
    for slot in Slot::ALL {
        let owner = Binding {
            slot,
            generation: 1,
        };
        b.update_line(Line {
            owner,
            state: LineState::Home,
        })
        .unwrap();
    }
    b
}
fn unhex(data: &str) -> Vec<u8> {
    (0..data.len())
        .step_by(2)
        .map(|p| u8::from_str_radix(&data[p..p + 2], 16).unwrap())
        .collect()
}
fn field(token: &str) -> (String, Value) {
    let mut parts = token.split(':');
    let key = parts.next().unwrap();
    let kind = parts.next().unwrap();
    let v = parts.next().unwrap();
    let data = match kind {
        "s" => value(String::from_utf8(unhex(v)).unwrap()),
        "ay" => value(unhex(v)),
        "b" => value(v == "1"),
        "i" => value(v.parse::<i32>().unwrap()),
        "u" => value(v.parse::<u32>().unwrap()),
        "vu" => value((
            v.parse::<u32>().unwrap(),
            Variant(parts.next().unwrap().parse::<u32>().unwrap()),
        )),
        "vi" => value((
            v.parse::<u32>().unwrap(),
            Variant(parts.next().unwrap().parse::<i32>().unwrap()),
        )),
        _ => panic!(),
    };
    (key.into(), data)
}

fn props(fields: Props) -> String {
    let mut values = Vec::new();
    for (name, v) in fields {
        let signature = v.0.signature().to_string();
        let data = match signature.as_str() {
            "s" => {
                v.0.as_str()
                    .unwrap()
                    .as_bytes()
                    .iter()
                    .map(|v| format!("{v:02x}"))
                    .collect::<String>()
            }
            "ay" => {
                v.0.as_iter()
                    .unwrap()
                    .map(|v| format!("{:02x}", v.as_u64().unwrap()))
                    .collect()
            }
            "(uv)" => {
                let mut it = v.0.as_iter().unwrap();
                let kind = it.next().unwrap().as_u64().unwrap();
                let minutes = it
                    .next()
                    .unwrap()
                    .as_iter()
                    .unwrap()
                    .next()
                    .unwrap()
                    .as_u64()
                    .unwrap();
                format!("{kind},{minutes}")
            }
            "b" => u8::from(*v.0.as_any().downcast_ref::<bool>().unwrap()).to_string(),
            _ => v.0.as_i64().unwrap().to_string(),
        };
        values.push(format!("{name}/{signature}/{data}"));
    }
    values.sort();
    values.join(",")
}
fn create(voice: bool, entries: &[&str]) -> Result<String, Error> {
    let mut b = core();
    let (iface, member) = if voice {
        (VOICE, "CreateCall")
    } else {
        (MESSAGING, "Create")
    };
    let fields = entries.iter().map(|s| field(s)).collect::<Vec<_>>();
    // Preserve duplicate keys until production fields() has validated them.
    let map = Dict::new(fields.iter().map(|(name, value)| (name.as_str(), value)));
    let path = modem(Slot::Two);
    let request = Message::new_method_call(MM, &path, iface, member)
        .unwrap()
        .append1(map);
    // SMS fixtures must use the normal API with synthetic voice operations disabled.
    let command = decode_public(&b, &path, iface, member, &request)?;
    let selection = Selection::Explicit(command.owner.slot);
    match command.action {
        api::Action::CreateCall(number) => wire::normalize(&number),
        api::Action::Create(number, text, opts) => {
            let id = b.create_sms_with(selection, number, text, opts)?;
            Ok(props(child::mm_child(b.object(id)?).1))
        }
        _ => panic!(),
    }
}
fn secondary() {
    let mut b = core();
    let owner = b.line(Slot::Two).owner;
    let id = b
        .incoming(owner, 1, "00".into(), Some("AB".into()))
        .unwrap();
    let o = b.object(id).unwrap();
    println!("{}", props(child::mm_child(o).1));
    let s = a22x_sms_service::Service::default();
    println!("{}", s.list(&b, Slot::Two).len());
    let path = modem(Slot::Two);
    let target = api::child(id, o.state);
    let request = Message::new_method_call(MM, &path, MESSAGING, "Delete")
        .unwrap()
        .append1(target);
    let decode = |b: &Backend| decode_public(b, &path, MESSAGING, "Delete", &request);
    assert!(matches!(decode(&b).unwrap().action,api::Action::Delete(k) if k==id));
    // Model removal after a completed external archive. No actual archive operation here.
    b.delete(owner, id).unwrap();
    println!("{}", s.list(&b, Slot::Two).len());
    println!("{}", decode(&b).err().unwrap().mm());
}
mod cold_start;
mod records;
mod signals;

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--cold-start") {
        return cold_start::run();
    }
    if std::env::args().nth(1).as_deref() == Some("--signals") {
        return signals::run();
    }
    if std::env::args().nth(1).as_deref() == Some("--records") {
        return records::run();
    }
    for line in io::stdin().lock().lines() {
        let line = line.unwrap();
        let row: Vec<_> = line.split_ascii_whitespace().collect();
        match row.as_slice() {
            ["lane", name] => println!(
                "{}",
                a22x_inbox_core::file_slot(name).map_or(0, Slot::number)
            ),
            ["D17"] => secondary(),
            ["voice" | "sms", entries @ ..] => println!(
                "{}",
                create(row[0] == "voice", entries).unwrap_or_else(|e| e.mm().into())
            ),
            ["ring", body] => {
                let mut out = [events::Row::default(); events::MAX_ROWS];
                let data = unhex(body);
                let result = a22x_sms_core::sms_floor(Some(0), |seen| {
                    assert_eq!(seen, 0);
                    let n = events::select(&data, 0, events::Kind::Calls, true, &mut out)
                        .map_err(|_| Error::Protocol)?;
                    Ok(out[..n].last().map_or(0, |r| r.sequence))
                });
                match result {
                    Ok(floor) => println!("{floor}"),
                    Err(_) => println!("Boundary"),
                }
            }
            _ => panic!(),
        }
    }
}
