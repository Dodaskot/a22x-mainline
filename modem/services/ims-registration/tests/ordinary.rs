//! Both checked-in Ims implementations, isolated pure fixtures, real Rust APIs.
mod common;
#[path = "common/paths.rs"]
mod paths;
use a22x_ims_registration::{
    dispatch::{
        adapters::sip,
        client::{Action, Kind, SECOND},
        Binding, Error, Key, Outcome, Ticket,
    },
    timing::{Arrived, Pending},
    wait_ns, ExchangeState, Incoming, Reader, RefreshEnd, RefreshWait, Request, RequestEvent,
    RequestKind, RequestState, Route,
};
use common::*;
use std::cell::RefCell;
use std::fmt::Write as _;

const DOMAIN: &str = "ims.mnc001.mcc001.3gppnetwork.org";
const FALLBACK: &str = "sip:local@ims.mnc001.mcc001.3gppnetwork.org";
fn truth(v: bool) -> &'static str {
    if v {
        "True"
    } else {
        "False"
    }
}
fn arrived(s: &str) -> Arrived {
    Arrived::new(s.to_owned(), None)
}
fn number(s: &str) -> u64 {
    s.parse().unwrap()
}
fn drain(pending: &mut Pending, events: &mut Vec<String>) {
    while let Some(p) = pending.pop() {
        events.push(format!("pending {}", p.message));
    }
}

fn projection(method: &str, a: &[String]) -> Vec<String> {
    let mut out = vec![];
    match method {
        "Ims._registered_device" => {
            let selected = format!("2001:db8::{}", a[3]).parse().unwrap();
            let peers = [session().primary(), session().backup().unwrap()];
            let result = sip::registered_device(&a[0], a[1] == "1", &a[2], selected, &peers);
            out.push(result.map_or("None", truth).to_owned());
        }
        "Ims._register" => {
            let contact = sip::contact("local", session().local(), 5062).unwrap();
            let mut meta = sip::RegisterMetadata {
                domain: DOMAIN,
                local: session().local(),
                via_port: a[0].parse().unwrap(),
                contact: if a[2].is_empty() { &contact } else { &a[2] },
                call_id: "reg@example.invalid",
                sequence: 0,
                branch: 0xabc,
                expires: a[1].parse().unwrap(),
            };
            match meta.next_public(0x12) {
                Ok(text) => out.push(format!("public {text}")),
                Err(sip::Error::InvalidContact) => out.push("invalid".to_owned()),
                Err(other) => panic!("{other:?}"),
            }
            out.push(format!("sequence {}", meta.sequence));
        }
        "Ims._accepted" => {
            let contact = sip::contact("local", session().local(), 5062).unwrap();
            let withdrawal = (a[1] == "0").then_some(if a[2].is_empty() {
                contact.as_str()
            } else {
                &a[2]
            });
            let mut fields = sip::ServiceRoute {
                identity: "old",
                routes: vec!["previous"],
            };
            let result = fields.accepted(&a[0], FALLBACK, withdrawal, |local, other| {
                out.push(format!(
                    "registration bindings: local={local} other={other}"
                ));
            });
            match result {
                Ok(text) => out.push(format!("return {text}")),
                Err(error) => {
                    out.push(
                        if error == sip::Error::InvalidContext {
                            "status-error"
                        } else {
                            "binding-error"
                        }
                        .into(),
                    );
                }
            }
            out.push(format!("identity {}", fields.identity));
            out.extend(fields.routes.iter().map(|r| format!("route {r}")));
        }
        "_withdrawal_head" => {
            out.push(match sip::withdrawal_head(&a[0]) {
                Ok(v) => format!("return {v}"),
                Err(sip::Error::Incomplete) => "incomplete".into(),
                Err(other) => panic!("{other:?}"),
            });
        }
        _ => unreachable!(),
    }
    out
}

fn mailbox(method: &str, a: &[String]) -> Vec<String> {
    let events = RefCell::new(Vec::new());
    let mut pending = Pending::default();
    if method == "Ims._defer_request" {
        for text in &a[1..] {
            pending.push(arrived(text)).unwrap();
        }
        let mut displaced = None;
        pending
            .defer_request_with(arrived(&a[0]), |prior| displaced = Some(prior))
            .unwrap();
        if let Some(prior) = displaced {
            assert_eq!(prior.message, a[1]);
        }
        events.borrow_mut().push("return".into());
        events
            .borrow_mut()
            .push(format!("budget {}", pending.scan_budget()));
        events
            .borrow_mut()
            .push(format!("pending? {}", truth(pending.has_pending())));
    } else {
        let n = number(&a[1]) as usize;
        for text in &a[2..2 + n] {
            pending.push(arrived(text)).unwrap();
        }
        let mut input = a[2 + n..].iter();
        let mut read = |budget: u64| {
            events.borrow_mut().push(format!("read 2 {budget}"));
            Ok(input.next().map(|s| arrived(s)))
        };
        let result = if method == "Ims.queued_cancel" {
            pending.queued_cancel_with(&a[0], || read(0))
        } else {
            pending.receive(2 * SECOND, read, |s| {
                if a[0] != "none" {
                    events.borrow_mut().push(format!("handler {s}"));
                }
                Ok(a[0] == "consume")
            })
        }
        .unwrap();
        events.borrow_mut().push(format!(
            "return {}",
            result.map_or_else(|| "-".into(), |m| m.message)
        ));
    }
    let mut out = events.into_inner();
    drain(&mut pending, &mut out);
    out
}

fn transaction(owner: Binding, initial: bool, a: &[String]) -> Vec<String> {
    let mut events = vec![];
    let key = Key {
        binding: owner,
        serial: 1,
    };
    let kind = if initial {
        RequestKind::Initial
    } else {
        RequestKind::Ordinary {
            timeout_ns: 4 * SECOND,
        }
    };
    let mut req = Request::start(key, 0, kind, &a[0]).unwrap();
    let mut pending = Pending::default();
    let mut now = 0;
    let mut input = a[if initial { 1 } else { 3 }..].iter();
    let path = if initial { 1 } else { 2 };
    let mut routes = sip::Routes::new(owner, path);
    loop {
        match req.state() {
            RequestState::Sending(attempt) => {
                if !initial && !matches!(a[1].as_str(), "standalone" | "register") {
                    assert_eq!(routes.outbound(owner, now, &a[0]).unwrap().path, path);
                }
                events.push(format!("send {path} {}", a[0]));
                req.delivery(attempt, now, Outcome::Confirmed).unwrap();
            }
            RequestState::Waiting { deadline_ns } => {
                if now >= deadline_ns {
                    let _ = req.tick(key, now).unwrap();
                    continue;
                }
                use a22x_ims_registration::ReadSource;
                let plan = req
                    .read_step(
                        key,
                        now,
                        initial || a[1] != "standalone",
                        !initial && a[1] == "refreshing",
                    )
                    .unwrap();
                if matches!(plan.source, ReadSource::Dialog { tick_refresh: true }) {
                    events.push("tick".into());
                }
                events.push(format!("read {path} {}", plan.timeout_ns));
                let Some(text) = input.next().filter(|v| !v.is_empty()) else {
                    now = deadline_ns;
                    continue;
                };
                if matches!(plan.source, ReadSource::Dialog { .. })
                    && !routes
                        .inbound(owner, now, Route::datagram(path), text)
                        .unwrap()
                {
                    now += SECOND / 4;
                    continue;
                }
                let event = req.receive(key, now, arrived(text), &mut pending).unwrap();
                now += SECOND / 4;
                match event {
                    RequestEvent::Final(p) => {
                        events.push(format!("return {}", p.message));
                        break;
                    }
                    RequestEvent::Subscription(p) if a[2] == "1" => {
                        events.push(format!("handler {}", p.message))
                    }
                    _ => {}
                }
            }
            RequestState::TimedOut => {
                events.push(if initial { "return -" } else { "timeout" }.into());
                break;
            }
            other => panic!("{other:?}"),
        }
    }
    drain(&mut pending, &mut events);
    events
}

fn decoded(fields: &str) -> Vec<String> {
    fields
        .split(',')
        .map(|hex| {
            let (pairs, remainder) = hex.as_bytes().as_chunks::<2>();
            assert!(remainder.is_empty());
            let bytes: Vec<_> = pairs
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
                write!(s, "{b:02x}").unwrap();
            }
            s
        })
        .collect::<Vec<_>>()
        .join(",")
}
fn records() -> String {
    if let Some(path) = std::env::var_os("A22X_ORDINARY_CASES") {
        return std::fs::read_to_string(path).unwrap();
    }
    let data = std::process::Command::new("python3")
        .args(["-I", "-B", "tests/ordinary.py"])
        .output()
        .unwrap();
    assert!(data.status.success());
    String::from_utf8(data.stdout).unwrap()
}
#[test]
fn direct_method_traces_both_lanes() {
    let mut raw = String::new();
    let mut failures = Vec::new();
    let mut count = 0;
    for line in records().lines() {
        let mut fields = line.split('\t');
        let slot = fields.next().unwrap();
        let owner = match slot {
            "1" => A,
            "2" => B,
            _ => unreachable!(),
        };
        let method = fields.next().unwrap();
        let case = fields.next().unwrap();
        let args = decoded(fields.next().unwrap());
        let archived = fields.next().unwrap();
        assert!(fields.next().is_none());
        // db44b60 shortened only the user agent. Pin the old header in
        // each successful fixture, then compare the entire current trace.
        let expected = if method == "Ims._register" && matches!(case, "0" | "1" | "2") {
            let mut rows = decoded(archived);
            let request = &mut rows[0];
            assert_eq!(request.matches("\r\nUser-Agent: ").count(), 1);
            let (before, after) = request
                .split_once("\r\nUser-Agent: A22x Debian\r\n")
                .expect("archived REGISTER user agent");
            *request = format!("{before}\r\nUser-Agent: A22x\r\n{after}");
            encode(&rows)
        } else {
            archived.to_owned()
        };
        let events = match method {
            "Ims._accepted" | "Ims._registered_device" | "Ims._register" | "_withdrawal_head" => {
                projection(method, &args)
            }
            "Ims.queued_cancel" | "Ims.receive" | "Ims._defer_request" => mailbox(method, &args),
            "Ims.request" | "Ims.initial_response" => {
                transaction(owner, method == "Ims.initial_response", &args)
            }
            _ => paths::run(owner, method, &args),
        };
        let actual = encode(&events);
        writeln!(raw, "{slot}\t{method}\t{case}\t{actual}").unwrap();
        if expected != actual {
            let py = decoded(&expected);
            let mismatch = py
                .iter()
                .zip(&events)
                .position(|(a, b)| a != b)
                .unwrap_or(py.len().min(events.len()));
            failures.push(format!(
                "{slot} {method} {case} at {mismatch} expected {:?} got {:?}",
                py.get(mismatch),
                events.get(mismatch)
            ));
        }
        count += 1;
    }
    if let Some(path) = std::env::var_os("A22X_ORDINARY_RESULTS") {
        std::fs::write(path, raw).unwrap();
    }
    assert_eq!(count, 332);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    println!("Compared {count} original Ims traces across both slots");
}

const OPTIONS: &str = "OPTIONS sip:b@example.invalid SIP/2.0\r\nVia: SIP/2.0/UDP host;branch=key\r\nCall-ID: call\r\nCSeq: 1 OPTIONS\r\nContent-Length: 0\r\n\r\n";

#[test]
fn ambiguous_or_refused_delivery_never_retries() {
    let key = Key {
        binding: A,
        serial: 4,
    };
    for (outcome, terminal) in [
        (Outcome::Unknown, RequestState::Unknown),
        (Outcome::Rejected, RequestState::Rejected),
    ] {
        let mut req =
            Request::start(key, 1, RequestKind::Ordinary { timeout_ns: 4 }, OPTIONS).unwrap();
        let RequestState::Sending(attempt) = req.state() else {
            unreachable!()
        };
        req.delivery(attempt, 2, outcome).unwrap();
        assert_eq!(req.tick(key, 100), Ok(None));
        assert_eq!(
            req.delivery(attempt, 101, Outcome::Confirmed),
            Err(Error::Stale)
        );
        assert_eq!(req.read_step(key, 101, true, false), Err(Error::WrongState));
        assert_eq!(req.state(), terminal);
    }
}

#[test]
fn late_or_foreign_receipts_cannot_advance_a_transaction() {
    let key = Key {
        binding: A,
        serial: 4,
    };
    let other = Key { binding: B, ..key };
    let mut req = Request::start(key, 0, RequestKind::Ordinary { timeout_ns: 8 }, OPTIONS).unwrap();
    let RequestState::Sending(first) = req.state() else {
        unreachable!()
    };
    assert_eq!(req.tick(other, 99), Err(Error::Stale));
    req.delivery(first, 1, Outcome::Confirmed).unwrap();
    assert_eq!(req.read_step(key, 2, true, true).unwrap().timeout_ns, 7);
    assert_eq!(req.tick(key, 1), Err(Error::Stale));
    let mut pending = Pending::default();
    assert!(matches!(
        req.receive(other, 5, arrived(OPTIONS), &mut pending),
        Err(Error::Stale)
    ));
    assert!(matches!(
        req.receive(key, 9, arrived(OPTIONS), &mut pending),
        Err(Error::Timeout)
    ));
    assert!(!pending.has_pending());
    let next = req.tick(key, 9).unwrap().unwrap();
    assert_eq!(next.number, 2);
    assert_eq!(
        req.delivery(first, 9, Outcome::Confirmed),
        Err(Error::Stale)
    );
    assert_eq!(req.tick(key, 15), Ok(None));
    req.delivery(next, 16, Outcome::Confirmed).unwrap();
    assert_eq!(req.state(), RequestState::Waiting { deadline_ns: 24 });
}

#[test]
fn invalid_public_fields_do_not_spend_a_sequence_number() {
    let local = session().local();
    let contact = sip::contact("local", local, 5062).unwrap();
    let mut meta = sip::RegisterMetadata {
        domain: DOMAIN,
        local,
        via_port: 5062,
        contact: &contact,
        call_id: "broken\r\nEscape: denied",
        sequence: 0,
        branch: 1,
        expires: 240,
    };
    assert_eq!(meta.next_public(3), Err(sip::Error::InvalidContext));
    assert_eq!(meta.sequence, 0);
    meta.call_id = "reg@example.invalid";
    assert!(meta
        .next_public(3)
        .unwrap()
        .contains("\r\nCSeq: 1 REGISTER\r\n"));
    meta.sequence = u32::MAX;
    assert_eq!(meta.next_public(3), Err(sip::Error::Overflow));
    assert_eq!(meta.sequence, u32::MAX);
}

#[test]
fn borrowed_dialog_message_keeps_the_same_buffer_and_arrival() {
    use a22x_ims_registration::timing::Arrival;
    fn inspect(message: &impl AsRef<str>) -> &str {
        message.as_ref()
    }
    let text = OPTIONS.replace("OPTIONS", "INVITE");
    let original = text.as_ptr();
    let timing = Some(Arrival {
        received_ns: 17,
        age_ns: 3,
    });
    let packet = Arrived::new(text, timing);
    assert_eq!(inspect(&packet).as_ptr(), original);
    let mut pending = Pending::default();
    pending.push(packet).unwrap();
    let deferred = pending.pop().unwrap();
    assert_eq!(inspect(&deferred).as_ptr(), original);
    assert!(deferred.timing == timing);
}
