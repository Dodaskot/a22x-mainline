// SPDX-License-Identifier: GPL-2.0-or-later
//! CPython is only used to produce the checked-in reference. This test runs
//! identically on x86_64 and on aarch64, without Python or any platform I/O.
#[path = "reference/cases.rs"]
mod cases;
#[path = "reference/faults.rs"]
mod faults;
#[path = "reference/lab.rs"]
mod lab;
use a22x_sim_settings::*;
use cases::{END, START, STEP};
use lab::*;
use std::cell::Cell;
use std::fmt::Write;

fn facility(v: Option<bool>) -> &'static str {
    match v {
        None => "None",
        Some(false) => "0",
        Some(true) => "1",
    }
}

fn receipts(rows: &mut String) {
    cases::replies(|name, op, now, raw| {
        let kind = [
            Kind::Facility,
            Kind::Circuit,
            Kind::Packet,
            Kind::Disabled,
            Kind::Enabled,
        ][usize::from(op - 1)];
        let value = match Receipt::parse(raw, KEY, START, kind, now) {
            Err(_) => "reject".into(),
            Ok(Receipt::Pending) => "pending".into(),
            Ok(Receipt::Domain {
                observed_ns,
                reg,
                act,
            }) => format!("domain:{observed_ns}:{reg}:{act}"),
            Ok(Receipt::Facility {
                observed_ns,
                enabled,
            }) => format!("facility:{observed_ns}:{}", enabled as u8),
            Ok(Receipt::Acknowledged { observed_ns }) => format!("ack:{observed_ns}"),
        };
        writeln!(rows, "{name}\t{value}").unwrap();
    });
    struct Guard<'a>(&'a Cell<u32>);
    impl Drop for Guard<'_> {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }
    cases::nodes(|name, request, mode, uid| {
        let endpoint = if request {
            Endpoint::Request
        } else {
            Endpoint::Response
        };
        let count = Cell::new(0);
        let handle = Opened {
            endpoint,
            handle: Guard(&count),
            mode,
            uid,
            no_follow: true,
            close_on_exec: true,
        }
        .checked(endpoint);
        writeln!(rows, "{name}\t{}:{}", handle.is_ok() as u8, count.get()).unwrap();
        drop(handle);
        assert_eq!(count.get(), 1);
    });
}

fn project(rows: &mut String) {
    let v = Lab::new().monitor.status();
    writeln!(
        rows,
        "init\t{}:{}:{}:{}:{}:{}:{}:{}",
        v.ready.is_some() as u8,
        v.inspected as u8,
        facility(v.facility),
        v.pending as u8,
        v.closed as u8,
        v.attempted as u8,
        v.lock_reference as u8,
        v.domains as u8
    )
    .unwrap();
    for iface in ["MM_SIM", "OTHER"] {
        writeln!(rows, "xml.{iface}\t[{}]", xml_extension(iface == "MM_SIM")).unwrap()
    }
    for (i, counters) in cases::NOTES.iter().enumerate() {
        let text = Note::Reply(Kind::Packet, Some((2, 33))).render(Some(counters.as_bytes()));
        writeln!(rows, "note.{i}\t{text}").unwrap()
    }
    for (i, status) in [
        "PIN_REQUIRED",
        "PUK_REQUIRED",
        "LOCKED",
        "CARD_BLOCKED",
        "READY",
    ]
    .iter()
    .enumerate()
    {
        for matching in [true, false] {
            let mut lab = Lab::new();
            lab.ctx.current = Some(sample(status, 1, 1));
            lab.port.fresh = lab.ctx.current;
            lab.poll();
            let key = if matching {
                KEY
            } else {
                CardKey { epoch: 2, ..KEY }
            };
            let decoration = lab
                .monitor
                .decorate(lab.ctx.current.map(Observation::sample), Some(key))
                .unwrap();
            let visible = decoration.enabled_facility_locks;
            let home = decoration.show_home;
            writeln!(
                rows,
                "decorate.{i}.{}\t{visible}:{}",
                matching as u8, home as u8
            )
            .unwrap()
        }
    }
    for confirmed in [false, true] {
        let mut lab = Lab::new();
        lab.ctx.current = Some(sample("PIN_REQUIRED", 1, 1));
        lab.poll();
        let before = lab.monitor.properties().enabled_facility_locks;
        lab.ctx.current = Some(sample("READY", 2, 2));
        lab.port.fresh = lab.ctx.current;
        lab.ctx.confirmed_transition = confirmed;
        lab.poll();
        let after = lab.monitor.properties().enabled_facility_locks;
        writeln!(
            rows,
            "transition.{}\t{before}:{after}:{}",
            confirmed as u8,
            lab.monitor.status().ready.is_some() as u8
        )
        .unwrap();
        if confirmed {
            for op in [3, 2, 1] {
                let raw = cases::line(op, lab.port.now, false, false)
                    .replace("epoch=1 card_event=1", "epoch=2 card_event=2");
                lab.port.raw = Some(raw.into_bytes());
                lab.advance();
            }
            assert_eq!(lab.monitor.facility(), Some(false));
            let zero = lab.monitor.properties().enabled_facility_locks;
            let reference = lab.monitor.status().lock_reference as u8;
            lab.ctx.owner_epoch += 1;
            lab.poll();
            let detached = lab.monitor.properties().enabled_facility_locks;
            writeln!(
                rows,
                "transition.zero\t{after}:{zero}:{reference}:{detached}"
            )
            .unwrap();
        }
    }
    for published in [true, false] {
        for previous in [true, false] {
            let next = Monitor::refresh_mode(published, previous.then_some(ready().sample()));
            writeln!(
                rows,
                "refresh.{}.{}\t{}",
                published as u8,
                previous as u8,
                next.is_some() as u8
            )
            .unwrap();
        }
    }
    for variant in cases::ALIVE {
        let mut lab = Lab::new();
        if variant != "contact" {
            lab.poll();
        }
        match variant {
            "closed" => {
                let _ = lab.monitor.withdraw().unwrap();
            }
            "owner" => lab.ctx.owner_epoch += 1,
            "last" => lab.ctx.current = None,
            "objects" => lab.ctx.published = false,
            "radio" => lab.ctx.radio_on = false,
            "fresh" => lab.port.fresh = None,
            "changed" => lab.port.fresh = Some(sample("READY", 2, 2)),
            "locked" => lab.port.fresh = Some(sample("PIN_REQUIRED", 1, 1)),
            "newer" => lab.port.fresh = Some(sample("READY", 1, 2)),
            _ => (),
        }
        let count = lab.port.checked;
        let ok = lab.monitor.alive(lab.ctx, &mut lab.port);
        writeln!(
            rows,
            "alive.{variant}\t{}:{}",
            ok as u8,
            lab.port.checked - count
        )
        .unwrap();
    }
    for variant in [
        "missing", "busy", "denied", "stale", "shape", "tried", "closed", "owner",
    ] {
        let mut lab = if matches!(variant, "busy" | "missing") {
            Lab::new()
        } else {
            Lab::inspected()
        };
        match variant {
            "busy" => {
                lab.poll();
            }
            "stale" => lab.port.fresh = None,
            "tried" => {
                lab.check();
                lab.ack(Outcome::Confirmed);
                lab.port.enabled = false;
                assert_eq!(lab.advance().unwrap().result, Ok(()))
            }
            "closed" => {
                let _ = lab.monitor.withdraw().unwrap();
            }
            "owner" => lab.ctx.owner_epoch += 1,
            _ => (),
        }
        let decision = if variant == "denied" {
            Verdict::Unauthorized
        } else {
            Verdict::InvalidArgs
        };
        let n = lab.port.output.borrow().len();
        let error = lab
            .monitor
            .confirm(lab.ctx, 3, decision, &mut lab.port)
            .err()
            .unwrap();
        assert_eq!(lab.port.output.borrow().len(), n);
        writeln!(rows, "refuse.{variant}\t{}", error.mm()).unwrap()
    }
}

fn flow(rows: &mut String, scenario: &str) {
    let mut lab = Lab::new();
    lab.port.enabled = scenario != "disabled";
    lab.poll();
    lab.poll();
    let mut pending = 0;
    for tick in 1..=4 {
        if !lab.monitor.status().pending {
            break;
        }
        if tick == 1 {
            match scenario {
                "lost" => lab.port.fresh = None,
                "stale" => lab.port.fresh = Some(sample("READY", 2, 2)),
                "owner" => lab.ctx.owner_epoch += 1,
                "radio" => lab.ctx.radio_on = false,
                _ => (),
            }
        }
        lab.port.pending = scenario == "pending" && tick == 1;
        if scenario == "bad" && tick == 2 {
            lab.port.raw = Some(b"invalid\n".to_vec())
        }
        if scenario == "moved" && tick == 3 {
            lab.port
                .checks
                .extend([Some(ready()), Some(sample("READY", 2, 2))]);
        }
        let due = lab.monitor.wake_ns().unwrap();
        assert_eq!(due, START + STEP * tick);
        lab.port.now = if scenario == "expired" { END } else { due };
        let writes = lab.port.output.borrow().len();
        assert!(lab.poll().is_none());
        if lab.monitor.status().pending && lab.port.output.borrow().len() == writes {
            pending += 1
        }
    }
    let withdrawn = matches!(scenario, "radio" | "owner");
    if !withdrawn {
        lab.poll();
    }
    let mut frames = String::new();
    for (i, data) in lab.port.output.borrow().iter().enumerate() {
        if i != 0 {
            frames.push(',')
        }
        for b in data {
            write!(frames, "{b:02x}").unwrap()
        }
    }
    let state = lab.monitor.status();
    let domain = lab.domains.visible(ready().sample(), lab.domain_ctx());
    let log = lab
        .port
        .notes
        .iter()
        .map(|note| {
            note.render(None)
                .strip_prefix("SIM2 control ")
                .unwrap()
                .strip_suffix(" -1")
                .unwrap()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join(",");
    writeln!(
        rows,
        "flow.{scenario}\t{frames}|{pending}:{}:{}:{}:{}:{}:{}|{log}",
        state.closed as u8,
        state.pending as u8,
        facility(state.facility),
        lab.monitor.properties().enabled_facility_locks,
        domain as u8,
        lab.refreshes
    )
    .unwrap();
    if !withdrawn {
        let update = lab.monitor.withdraw().unwrap();
        lab.accept(&update);
    }
    let ctx = lab.domain_ctx();
    let published = lab.monitor.status().ready.is_some();
    writeln!(
        rows,
        "withdraw.{scenario}\t{}:{}:{}",
        published as u8,
        lab.domains.visible(ready().sample(), ctx) as u8,
        lab.domains.current(ready().sample(), ctx) as u8
    )
    .unwrap()
}

#[test]
fn paired_d18() {
    let mut rows = String::new();
    receipts(&mut rows);
    project(&mut rows);
    for scenario in cases::STAGES {
        flow(&mut rows, scenario)
    }
    let expected = include_str!("reference/expected.tsv");
    let mut differences = 0;
    for (i, (a, b)) in rows.lines().zip(expected.lines()).enumerate() {
        if b.starts_with("flow.moved\t") {
            // Post-read card replacement. D18 still publishes the old mode.
            // Keep the new owner isolated even when the previous receipt was sound.
            let (requests, reference) = b.split_once('|').unwrap();
            let (sent, actual) = a.split_once('|').unwrap();
            assert_eq!(sent, requests);
            assert_eq!(reference.split_once('|').unwrap().0, "0:0:0:1:1:0:1");
            let trace = reference
                .strip_prefix("0:0:0:1:1:0:1|")
                .unwrap()
                .strip_suffix(",available 1 -1 -1")
                .unwrap();
            assert_eq!(
                actual,
                format!("0:1:0:None:0:0:0|{trace},unavailable 0 -1 -1")
            );
            differences += 1;
        } else {
            assert_eq!(a, b, "row {}", i + 1)
        }
    }
    assert_eq!(differences, 1);
    assert_eq!(rows.lines().count(), expected.lines().count());
    println!("\nBEGIN_D18\n{rows}END_D18");
}
