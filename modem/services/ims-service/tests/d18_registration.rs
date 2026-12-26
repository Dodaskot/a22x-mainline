//! Pair archived public D18 traces with the asynchronous worker adapter and
//! the actual dual-line service. No test creates a transport. The opt-in
//! service test uses the pre-existing Rust test peer on private pipes only.
#![forbid(unsafe_code)]

use a22x_ims_service::{
    client::{Action, Kind, ResultOf, Session, Ticket, SECOND},
    dispatch::{
        adapters::{sip, Engines},
        ussi, Response,
    },
    Binding, Error, Slot,
};
use sip::Step;
use std::net::Ipv6Addr;

const CONTACT: &str = "<sip:local@[2001:db8::1]:5062>";

// Keep source row offsets and both public values in the evidence. Report
// the early-read discrepancy explicitly instead of normalising it away.
fn pair<T: std::fmt::Debug + PartialEq>(
    key: (Slot, &str, &str, usize),
    field: &str,
    reference: T,
    actual: T,
) {
    let (slot, method, case, index) = key;
    let status = if reference == actual {
        "MATCH"
    } else {
        "DELTA"
    };
    println!(
        "D18\t{}\t{method}\t{case}\t{index:02}\t{field}\t{reference:?}\t{actual:?}\t{status}",
        slot.number()
    );
    if reference != actual {
        assert_eq!(case, "late");
        assert!(matches!(field, "offer" | "remaining_ns"));
    }
}

fn session() -> Session {
    Session::new(
        "2001:db8::1".parse().unwrap(),
        "2001:db8::2".parse().unwrap(),
        Some("2001:db8::3".parse().unwrap()),
    )
    .unwrap()
}

fn owner(slot: Slot) -> Binding {
    Binding {
        slot,
        generation: 7,
    }
}

fn metadata(port: u16, contact: &str, branch: u64, expires: u32) -> sip::RegisterMetadata<'_> {
    sip::RegisterMetadata {
        domain: "ims.mnc001.mcc001.3gppnetwork.org",
        local: session().local(),
        via_port: port,
        contact,
        call_id: "reg@example.invalid",
        sequence: 0,
        branch,
        expires,
    }
}

fn unpack(field: &str) -> Vec<String> {
    field
        .split(',')
        .map(|s| {
            assert!(s.is_ascii() && s.len() % 2 == 0);
            let bytes = (0..s.len())
                .step_by(2)
                .map(|n| u8::from_str_radix(&s[n..n + 2], 16).unwrap())
                .collect();
            String::from_utf8(bytes).unwrap()
        })
        .collect()
}

// The archived D18 generator predates db44b60. Only this one complete
// header line changed. Keep asserting every byte and reject a different,
// absent or duplicated User-Agent, including a reversion to the old value.
fn current_public(reference: &str) -> String {
    const HEADER: &str = "\r\nUser-Agent: ";
    const D18: &str = "\r\nUser-Agent: A22x Debian\r\n";
    assert_eq!(reference.matches(HEADER).count(), 1);
    let (before, after) = reference.split_once(D18).expect("exact D18 User-Agent");
    format!("{before}{HEADER}A22x\r\n{after}")
}

// The two reference generators live in ims-registration/tests. Use their
// immutable public output on both CPUs. Select the matching row by all keys.
fn trace(slot: Slot, name: &str, case: &str) -> (Vec<String>, Vec<String>) {
    let source = if name == "Ims.register" {
        "A22X_ROLL25_CASES"
    } else {
        "A22X_ORDINARY_CASES"
    };
    let rows = std::fs::read_to_string(std::env::var_os(source).expect("D18 fixture")).unwrap();
    let lane = slot.number().to_string();
    let mut matched = rows.lines().filter_map(|row| {
        let mut f = row.split('\t');
        if f.next()? != lane || f.next()? != name || f.next()? != case {
            return None;
        }
        let pair = (unpack(f.next()?), unpack(f.next()?));
        assert!(f.next().is_none());
        Some(pair)
    });
    let row = matched.next().expect("missing D18 pair");
    assert!(matched.next().is_none());
    row
}

fn reply(path: u64, peer: Ipv6Addr, message: &str) -> Response<'_> {
    Response {
        path,
        message,
        peer,
        contact: CONTACT,
        desired: None,
    }
}

struct Quiet;
impl ussi::Transport for Quiet {
    fn event(&mut self, _: ussi::wire::Event) {
        panic!("no USSI dialog in this test")
    }
}

// D18's outer register() uses a synthetic 60-second request and an inert
// completion callback. The production worker asks for 7200 seconds, so use
// this exact 60-second trace at the Engines boundary only.
fn initial(slot: Slot, case: &str) {
    let (a, events) = trace(slot, "Ims.register", case);
    assert_eq!(a, [case, "60"]);
    let owner = owner(slot);
    let ticket = Ticket {
        owner,
        serial: 1,
        kind: Kind::Initial,
    };
    let action = Action::Exchange {
        ticket,
        session: session(),
        requested: 60,
        deadline_ns: 65 * SECOND,
    };
    let mut engines = Engines::new(owner).unwrap();
    let contact = sip::contact("local", session().local(), 5062).unwrap();
    let mut m = metadata(5060, &contact, 0xabd, 60);
    let public = m
        .next_declared(
            0x12,
            sip::DeclaredHeaders {
                client: true,
                ..Default::default()
            },
            |_| panic!(),
        )
        .unwrap();
    let mut step = engines
        .begin(&action, 0, &[1, 2], &m.render().unwrap())
        .unwrap();
    let mut now = 0u64;
    let mut attempts = [0u8; 2];
    let mut path = 0;
    let mut terminal = None;
    let mut handoff = None;
    let mut waits = 0;
    let mut early = false;
    for (index, event) in events.iter().enumerate() {
        let key = (slot, "Ims.register", case, index);
        if let Some(sent) = event.strip_prefix("send ") {
            let mut fields = sent.splitn(3, ' ');
            let id = fields.next().unwrap().parse::<u64>().unwrap();
            let at = fields.next().unwrap().parse::<u64>().unwrap();
            assert_eq!(at, now);
            let projected = current_public(fields.next().unwrap());
            let n = &mut attempts[usize::try_from(id - 1).unwrap()];
            let offered = Step::Send {
                path: id,
                attempt: *n + 1,
            };
            pair(key, "offer", (at, offered), (now, step));
            if case == "late" && now == 250_000_000 {
                // In the fixture an empty early read restarts the synchronous
                // loop. A nonblocking timer has no such terminal read signal.
                assert_eq!((id, step), (1, Step::Waiting));
                assert_eq!(engines.exchange_deadline_ns(), Some(4 * SECOND));
                early = true;
                continue;
            }
            if now == 0 {
                pair(key, "public", projected.as_str(), public.as_str());
            }
            assert_eq!(projected, public);
            *n += 1;
            assert_eq!(step, offered);
            path = id;
        } else if let Some(read) = event.strip_prefix("read initial ") {
            let mut fields = read.splitn(5, ' ');
            let [id, start, budget, end] =
                std::array::from_fn(|_| fields.next().unwrap().parse::<u64>().unwrap());
            let text = fields.next().unwrap();
            assert_eq!((id, start), (path, now));
            let left = engines.exchange_deadline_ns().unwrap() - now;
            pair(key, "remaining_ns", budget, left);
            if early {
                assert_eq!((left, budget), (3_750_000_000, 4 * SECOND));
            } else {
                assert_eq!(left, budget);
            }
            waits += 1;
            now = end;
            if text == "-" {
                // Only a completed synthetic send can advance its timer.
                step = engines.exchange_tick(ticket, now).unwrap();
            } else {
                let peer = if id == 1 {
                    session().primary()
                } else {
                    session().backup().unwrap()
                };
                let (seen, result) = engines.observe(ticket, now, reply(id, peer, text)).unwrap();
                let expected = if events
                    .iter()
                    .any(|e| e.strip_prefix("complete 60 - ") == Some(text))
                {
                    Step::Challenge
                } else {
                    Step::Ignored
                };
                pair(key, "incoming", expected, seen);
                assert!(result.is_none());
                match seen {
                    Step::Challenge => {
                        assert!(handoff.replace((peer, text)).is_none());
                        assert_eq!(engines.exchange_deadline_ns(), None);
                    }
                    Step::Ignored => assert_eq!(case, "unmatched"),
                    _ => panic!("unexpected initial result {seen:?}"),
                }
                step = seen;
            }
        } else if let Some(response) = event.strip_prefix("complete 60 - ") {
            assert_eq!(handoff.unwrap().1, response);
            assert_eq!(step, Step::Challenge);
            if case == "owner-error" {
                engines.cancel(ticket).unwrap();
                terminal = Some("cancelled");
            } else {
                m.via_port = 5062;
                m.branch += 1;
                m.next_public(0x12).unwrap();
                let next = engines
                    .protected(ticket, now, 8, &m.render().unwrap())
                    .unwrap();
                assert_eq!(
                    next,
                    Step::Send {
                        path: 8,
                        attempt: 1
                    }
                );
            }
        } else if let Some(response) = event.strip_prefix("return ") {
            let peer = handoff.unwrap().0;
            let (last, result) = engines
                .observe(ticket, now, reply(8, peer, response))
                .unwrap();
            assert_eq!(
                last,
                Step::Accepted {
                    lifetime: 60,
                    path: 8
                }
            );
            let Some(ResultOf::Granted(grant)) = result else {
                panic!("no grant")
            };
            let lease = response
                .split_once(";expires=")
                .unwrap()
                .1
                .split_once("\r\n")
                .unwrap()
                .0
                .parse::<u32>()
                .unwrap();
            pair(key, "grant_s", lease, grant.lifetime);
            assert_eq!(grant.peer, peer);
            terminal = Some("granted");
        } else if event == "runtime no matching answer from the P-CSCF" {
            assert_eq!(step, Step::Timeout);
            assert!(handoff.is_none());
            terminal = Some("timeout");
        } else if event == "runtime owner" {
            assert_eq!(terminal, Some("cancelled"));
        } else if let Some(last) = event.strip_prefix("current ") {
            let [pc, seq, active, selected] = last
                .split_ascii_whitespace()
                .map(|n| n.parse::<u64>().unwrap())
                .collect::<Vec<_>>()
                .try_into()
                .unwrap();
            assert_eq!(pc, 5061);
            if case != "owner-error" {
                pair(key, "sequence", seq, u64::from(m.sequence));
                assert_eq!(active, if handoff.is_some() { 8 } else { 0 });
            }
            pair(
                key,
                "selected_proxy",
                selected,
                if handoff.is_some() { path } else { 0 },
            );
        } else if let Some(value) = event.strip_prefix("now ") {
            assert_eq!(value.parse::<u64>().unwrap(), now);
        }
    }
    assert_eq!(early, case == "late");
    assert_eq!(engines.exchange_deadline_ns(), None);
    assert_eq!(engines.exchange_tick(ticket, now), Err(Error::Stale));
    engines.close(ticket.serial, &mut Quiet).unwrap();
    assert_eq!(
        engines.begin(&action, now, &[1, 2], &public),
        Err(Error::InvalidArgs)
    );
    println!("slot={} Ims.register case={case} attempts={attempts:?} waits={waits} end={now} result={} early_read_delta={early}",slot.number(),terminal.unwrap());
}

#[test]
#[ignore = "requires unmodified public roll25.py traces in A22X_ROLL25_CASES"]
fn adapter_matches_transaction_deadlines_and_proxy_choice() {
    for slot in Slot::ALL {
        for case in ["ok", "unmatched", "silent", "none", "late", "owner-error"] {
            initial(slot, case);
        }
    }
}

mod service {
    use super::*;
    use a22x_ims_service::{
        dispatch::{Source, Transmission},
        Config, Delivery, EventKind, Input, NoticeKind, Outcome, Output, Service,
    };
    use std::{
        collections::VecDeque,
        fs::File,
        time::{Duration, Instant},
    };

    fn config() -> Config {
        let open = |name| File::open(std::env::var_os(name).unwrap()).unwrap();
        Config {
            worker: open("A22X_RESPONSE_WORKER"),
            marker_dir: open("A22X_RESPONSE_MARKERS"),
            wake: false,
        }
    }

    // Pair both independent D18 _register() fixtures at their original first
    // CSeq. The same projection advances on the long-lived service below.
    fn projected(slot: Slot, requested: u32) -> String {
        let leave = requested == 0;
        let case = if leave { "1" } else { "0" };
        let (args, reference) = trace(slot, "Ims._register", case);
        assert_eq!(args[1].parse::<u32>().unwrap(), requested);
        let contact = sip::contact("local", session().local(), 5062).unwrap();
        let value = if leave { CONTACT } else { &contact };
        let mut m = metadata(if leave { 5062 } else { 5060 }, value, 0xabc, requested);
        assert_eq!(args[0], m.via_port.to_string());
        assert_eq!(args[2], if leave { CONTACT } else { "" });
        let public = m.next_public(0x12).unwrap();
        assert_eq!(reference.len(), 2);
        pair(
            (slot, "Ims._register", case, 0),
            "public",
            current_public(reference[0].strip_prefix("public ").unwrap()).as_str(),
            public.as_str(),
        );
        pair(
            (slot, "Ims._register", case, 1),
            "sequence",
            reference[1]
                .strip_prefix("sequence ")
                .unwrap()
                .parse::<u32>()
                .unwrap(),
            m.sequence,
        );
        println!(
            "slot={} Ims._register expires={requested} public_bytes={} sequence={} exact=true",
            slot.number(),
            public.len(),
            m.sequence
        );
        if leave {
            // This dialog already used two legs. The reference was a fresh
            // object. Preserve the active identity and use the next CSeq.
            m.sequence = 2;
            m.branch = 0xabf;
            m.next_public(0x12).unwrap();
        }
        m.render().unwrap()
    }

    fn response(seq: usize) -> String {
        let (code, branch, life) = if seq == 1 {
            (401, 0xabc, 60)
        } else {
            (200, 0xabf, 0)
        };
        format!("SIP/2.0 {code} Test\r\nVia: SIP/2.0/UDP host;branch=z9hG4bK{branch:x}\r\n\
            Call-ID: reg@example.invalid\r\nCSeq: {seq} REGISTER\r\nContact: {CONTACT};expires={life}\r\nContent-Length: 0\r\n\r\n")
    }

    #[test]
    #[ignore = "requires both public traces and native/mm-daemon/tests/ims_pump/response_worker.rs as a trusted local ELF"]
    fn public_headers_drive_two_owners_through_private_feedback_and_close() {
        let mut service = Service::new();
        for b in Slot::ALL.map(owner) {
            service.attach(b, config(), 0).unwrap();
        }
        let mut sends = [0; 2];
        let mut grants = [0; 2];
        let mut done = [false; 2];
        let mut ready = [false; 2];
        let mut pending = VecDeque::new();
        let limit = Instant::now() + Duration::from_secs(5);
        // No real clock feeds the service. The wall bound only guards the
        // private pipe test against a peer failing to acknowledge input.
        while !done.iter().all(|v| *v) || !pending.is_empty() {
            assert!(Instant::now() < limit);
            if pending.is_empty() {
                pending.extend(service.step(0, 0, &mut ()));
            }
            let Some(n) = pending.pop_front() else {
                std::thread::sleep(Duration::from_millis(1));
                continue;
            };
            let b = n.binding;
            let slot = b.slot;
            let i = slot as usize;
            assert_eq!(b, owner(slot));
            assert!(!service.registered(b) && !service.usable(b));
            let mut input =
                |value: Input<'_>| pending.extend(service.input(b, 0, 0, value, &mut ()).unwrap());
            match n.kind {
                NoticeKind::Publish(EventKind::Ready) => {
                    assert!(!ready[i]);
                    ready[i] = true;
                }
                NoticeKind::Action(Output::Prepare {
                    key,
                    ticket,
                    requested,
                    session: actual,
                    ..
                }) => {
                    assert!(ready[i]);
                    assert_eq!((ticket.owner, key.binding), (b, b));
                    assert_eq!(actual.local(), session().local());
                    assert_eq!(actual.primary(), session().primary());
                    let path = match ticket.kind {
                        Kind::Initial => {
                            assert_eq!((requested, grants[i]), (7200, 0));
                            1
                        }
                        Kind::Withdraw => {
                            assert_eq!((requested, grants[i]), (0, 1));
                            8
                        }
                        _ => panic!("unexpected ticket"),
                    };
                    input(Input::Begin {
                        key,
                        paths: &[path],
                        metadata: &projected(slot, requested),
                    });
                }
                NoticeKind::Action(Output::Protected { key, ticket, .. }) => {
                    assert_eq!((ticket.owner, ticket.kind, sends[i]), (b, Kind::Initial, 1));
                    let mut m = metadata(5062, CONTACT, 0xabe, 7200);
                    m.sequence = 2;
                    input(Input::Protected {
                        key,
                        path: 8,
                        metadata: &m.render().unwrap(),
                    });
                }
                NoticeKind::Action(Output::Send {
                    key,
                    source: Source::Registration,
                    transmission:
                        Transmission::Registration {
                            ticket,
                            path,
                            attempt,
                        },
                    ..
                }) => {
                    sends[i] += 1;
                    let seq = sends[i];
                    assert_eq!((ticket.owner, key.binding, attempt), (b, b, 1));
                    assert_eq!(path, if seq == 1 { 1 } else { 8 });
                    input(Input::Delivery {
                        key,
                        outcome: Outcome::Confirmed,
                    });
                    let message = match seq {
                        1 | 3 => response(seq),
                        2 => trace(slot, "Ims.register", "ok")
                            .1
                            .into_iter()
                            .find_map(|s| s.strip_prefix("return ").map(str::to_owned))
                            .unwrap(),
                        _ => panic!("duplicate submission"),
                    };
                    input(Input::Response {
                        ticket,
                        response: reply(path, session().primary(), &message),
                    });
                }
                NoticeKind::Receipt(r) => {
                    assert_eq!(r.delivery, Delivery::Written);
                    assert_eq!(r.key.binding, b);
                    grants[i] += 1;
                    assert_eq!(r.key.serial, grants[i]);
                    assert_eq!(
                        (grants[i], sends[i]),
                        if grants[i] == 1 { (1, 2) } else { (2, 3) }
                    );
                }
                // The synthetic peer issues this event only after it read
                // the grant for 60 and the exact withdrawal, in that order.
                NoticeKind::Publish(EventKind::AlarmUnavailable) => {
                    assert!(!done[i]);
                    assert_eq!(grants[i], 2);
                    done[i] = true;
                    service.stop(b, 0).unwrap();
                }
                NoticeKind::Withdraw(EventKind::Exited { planned: true, .. }) => {}
                NoticeKind::Failed { stage, error } => panic!("slot {i}: {stage:?} {error:?}"),
                _ => panic!("unexpected public transition"),
            }
        }
        while !Slot::ALL.map(owner).iter().all(|&b| service.drained(b)) {
            assert!(Instant::now() < limit);
            for n in service.step(0, 0, &mut ()) {
                assert!(matches!(
                    n.kind,
                    NoticeKind::Withdraw(EventKind::Exited { planned: true, .. })
                ));
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        for b in Slot::ALL.map(owner) {
            assert_eq!(sends[b.slot as usize], 3);
            assert!(service.uncertain(b.slot).is_none());
            assert!(!service.registered(b) && !service.usable(b));
            println!(
                "slot={} Service sends=3 receipts=2 published=0 drained=true",
                b.slot.number()
            );
        }
    }
}
