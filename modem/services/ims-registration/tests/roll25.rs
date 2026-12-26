//! Direct public application, selection, registration and refresh traces.
#[path = "roll25/client.rs"]
mod client;
mod common;
#[path = "roll25/reader.rs"]
mod reader;
#[path = "roll25/renewal.rs"]
mod renewal;
use a22x_ims_registration::{
    dispatch::{
        adapters::sip,
        client::{Kind, SECOND},
        Binding, Error, Key, Outcome,
    },
    outgoing, read_timeout,
    timing::{Arrived, Pending},
    Attempt, Incoming, ReadSource, ReadStep, Reader, Request, RequestKind, RequestPort, Route,
    Target, Turn,
};
use common::{session, Sim, A, B};
use std::fmt::Write as _;

const MS: u64 = 1_000_000;
const DOMAIN: &str = "ims.mnc001.mcc001.3gppnetwork.org";
const CONTACT: &str = "<sip:local@[2001:db8::1]:5062>";
const INVITE:&str="INVITE sip:b@example.invalid SIP/2.0\r\nVia: SIP/2.0/UDP host;branch=key\r\nCall-ID: call\r\nCSeq: 1 INVITE\r\nContent-Length: 0\r\n\r\n";
fn flag(value: bool) -> &'static str {
    if value {
        "True"
    } else {
        "False"
    }
}
fn number(text: &str) -> u64 {
    text.parse().unwrap()
}
fn contact() -> String {
    sip::contact("local", session().local(), 5062).unwrap()
}
fn response(code: u16, seq: u32, expires: u32, branch: Option<&str>) -> String {
    let default = format!("z9hG4bK{:x}", 0xabc + seq);
    let branch = branch.unwrap_or(&default);
    format!("SIP/2.0 {code} Test\r\nVia: SIP/2.0/UDP host;branch={branch}\r\nCall-ID: reg@example.invalid\r\nCSeq: {seq} REGISTER\r\nContact: {CONTACT};expires={expires}\r\nContent-Length: 0\r\n\r\n")
}
fn metadata(sequence: u32, via_port: u16, expires: u32, value: &str) -> sip::RegisterMetadata<'_> {
    sip::RegisterMetadata {
        domain: DOMAIN,
        local: session().local(),
        via_port,
        contact: value,
        call_id: "reg@example.invalid",
        sequence,
        branch: 0xabd + u64::from(sequence),
        expires,
    }
}
fn hints(bits: u64) -> sip::DeclaredHeaders {
    sip::DeclaredHeaders {
        client: bits & 1 != 0,
        verified: bits & 2 != 0,
        access: bits & 4 != 0,
    }
}
fn build(sequence: &mut u32, port: u16, expires: u32, mask: u64) -> String {
    let value = contact();
    let mut m = metadata(*sequence, port, expires, &value);
    let text = m.next_declared(0x12, hints(mask), |_| {}).unwrap();
    *sequence = m.sequence;
    text
}
fn headers(symbol: &str, a: &[String]) -> Vec<String> {
    if symbol == "Ims._registered_device" {
        let selected = format!("2001:db8::{}", a[3]).parse().unwrap();
        let peers = [session().primary(), session().backup().unwrap()];
        let valid = sip::registered_network(&a[0], &a[1], &a[2], selected, &peers);
        return vec![valid.map_or("None", flag).to_string()];
    }
    let mut events = vec![];
    let value = contact();
    let mut m = metadata(
        0,
        a[0].parse().unwrap(),
        a[1].parse().unwrap(),
        if a[3].is_empty() { &value } else { &a[3] },
    );
    let result = m.next_declared(0x12, hints(number(&a[2])), |access| {
        if a[4] == "1" {
            let state = if access { "present" } else { "omitted" };
            events.push(format!("observe protected REGISTER PANI {state}"));
        }
    });
    events.push(match result {
        Ok(v) => format!("return {v}"),
        Err(sip::Error::InvalidContact) => "invalid".into(),
        Err(e) => panic!("{e:?}"),
    });
    events.push(format!("sequence {}", m.sequence));
    events
}
fn decoded(fields: &str) -> Vec<String> {
    fields
        .split(',')
        .map(|hex| {
            let (pairs, remainder) = hex.as_bytes().as_chunks::<2>();
            assert!(remainder.is_empty());
            let bytes = pairs
                .iter()
                .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
                .collect();
            String::from_utf8(bytes).unwrap()
        })
        .collect()
}
fn encode(rows: &[String]) -> String {
    rows.iter()
        .map(|event| {
            let mut s = String::new();
            for b in event.bytes() {
                write!(s, "{b:02x}").unwrap()
            }
            s
        })
        .collect::<Vec<_>>()
        .join(",")
}
fn records() -> String {
    if let Some(path) = std::env::var_os("A22X_ROLL25_CASES") {
        return std::fs::read_to_string(path).unwrap();
    }
    let data = std::process::Command::new("python3")
        .args(["-I", "-B", "tests/roll25.py"])
        .output()
        .unwrap();
    assert!(data.status.success());
    String::from_utf8(data.stdout).unwrap()
}
#[test]
fn public_workflows_and_all_observed_reads() {
    let mut raw = String::new();
    let mut mismatches = vec![];
    let mut count = 0;
    let mut headers_by_lane = [[0usize; 5]; 2];
    for line in records().lines() {
        let mut f = line.split('\t');
        let slot = f.next().unwrap();
        let owner = match slot {
            "1" => A,
            "2" => B,
            _ => unreachable!(),
        };
        let symbol = f.next().unwrap();
        let case = f.next().unwrap();
        let args = decoded(f.next().unwrap());
        let archived = f.next().unwrap();
        assert!(f.next().is_none());
        // Only the distribution suffix was dropped in db44b60. Pin the
        // number of original REGISTER headers for each method and slot.
        // Do not transform the Rust output or any other reference bytes.
        let mut reference = decoded(archived);
        for row in &mut reference {
            if let Some((before, after)) = row.split_once("\r\nUser-Agent: A22x Debian\r\n") {
                assert_eq!(row.matches("\r\nUser-Agent: ").count(), 1);
                let index = match symbol {
                    "Ims._register" => 0,
                    "Ims.register" => 1,
                    "Ims.refresh" => 2,
                    "Ims.deregister" => 3,
                    "RefreshExchange.__init__" => 4,
                    _ => panic!("unexpected user agent in {symbol}"),
                };
                headers_by_lane[usize::from(slot == "2")][index] += 1;
                *row = format!("{before}\r\nUser-Agent: A22x\r\n{after}");
            }
        }
        let expected = encode(&reference);
        let events = match symbol {
            "Ims._registered_device" | "Ims._register" => headers(symbol, &args),
            "Ims.request" => reader::request(owner, &args),
            "Ims._read_network" => reader::network(owner, &args),
            "Ims._remember" => reader::remember(owner, &args),
            "RefreshExchange.__init__" => renewal::run(owner, &args),
            "Ims.register" | "Ims.refresh" | "Ims.deregister" => client::run(owner, symbol, &args),
            _ => unreachable!(),
        };
        let actual = encode(&events);
        writeln!(raw, "{slot}\t{symbol}\t{case}\t{actual}").unwrap();
        if actual != expected {
            let py = reference;
            let mismatch = py
                .iter()
                .zip(&events)
                .position(|(a, b)| a != b)
                .unwrap_or(py.len().min(events.len()));
            mismatches.push(format!(
                "{slot} {symbol} {case} at {mismatch} expected {:?} got {:?}",
                py.get(mismatch),
                events.get(mismatch)
            ));
        }
        count += 1;
    }
    if let Some(path) = std::env::var_os("A22X_ROLL25_RESULTS") {
        std::fs::write(path, raw).unwrap();
    }
    assert_eq!(count, 268);
    assert_eq!(headers_by_lane, [[10, 23, 11, 26, 47]; 2]);
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
    println!("Compared {count} original Ims and RefreshExchange traces across both slots");
}
