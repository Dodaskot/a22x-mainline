//! Run tests/pair/reference.rs with rustc on the host to regenerate the
//! original code-object results. The actual Rust replay needs no interpreter.
#[path = "pair/cases.rs"]
mod cases;
mod common;

use a22x_ims_adapters::{
    sip,
    worker::{Clock, Slot},
};
use a22x_ims_mt_driver::{observation::*, Driver, Input, Outcome, Output, Report};
use a22x_ims_registration::timing::{Arrival, Arrived, Pending};
use cases::{packet, Case, Queue, Stamp, MS};
use std::fmt::Write as _;

fn checked(value: Stamp) -> Option<Timing> {
    let (rx, age) = value?;
    Some(Timing {
        received_ns: rx.try_into().ok()?,
        age_ns: age.and_then(|n| n.try_into().ok()),
    })
}

fn queued(slot: Slot, name: &str, q: &Queue) -> String {
    let arrived = |i: usize, s: &str| {
        let timing = Queue::stamp(i, s).map(|(received, age)| Arrival {
            received_ns: received as u64,
            age_ns: age.unwrap() as u64,
        });
        Arrived::new(s.to_owned(), timing)
    };
    let original = q
        .all()
        .enumerate()
        .map(|(i, s)| arrived(i, s))
        .collect::<Vec<_>>();
    let index = |a: &Arrived| {
        original
            .iter()
            .position(|o| o.message == a.message && o.timing == a.timing)
            .expect("unchanged packet and stamp")
    };
    let mut pending = Pending::default();
    let mut records = q.all().enumerate().map(|(i, s)| arrived(i, s));
    for _ in 0..q.pending.len() {
        pending.push(records.next().unwrap()).unwrap();
    }
    let mut reads = 0;
    let selected = pending
        .queued_cancel_with(&q.invite, || {
            reads += 1;
            Ok(records.next())
        })
        .unwrap();
    let order = std::iter::from_fn(|| pending.pop())
        .map(|a| index(&a))
        .collect();
    let rest = records.map(|a| index(&a)).collect::<Vec<_>>();
    assert_eq!(
        rest,
        (original.len() - rest.len()..original.len()).collect::<Vec<_>>()
    );
    let result = cases::queue_result(selected.as_ref().map(index), order, reads, rest.len());
    assert_eq!(result, q.expected(q.rust));

    // The queue deliberately admits ten decimal digits. The voice protocol
    // uses a narrower CSeq and independently validates the selected packet.
    let b = common::owner(slot);
    let start = Driver::new(b, 1, 0, common::config(b, q.invite.clone(), false));
    if matches!(
        name,
        "ten_digits"
            | "missing_id"
            | "malformed_cseq"
            | "multiple_call_id_invite"
            | "multiple_cseq_invite"
    ) {
        assert!(matches!(start, Err(a22x_ims_mt_driver::Error::Protocol)));
    } else {
        let (mut driver, trying) = start.unwrap();
        reply(&trying, 100, "INVITE");
        plan(&complete(&mut driver, slot, 1, Outcome::Confirmed, 10));
        if let Some(selected) = selected {
            assert!(driver
                .step(b, 1, 11 * MS, Input::Packet(&selected.message))
                .unwrap()
                .is_empty());
            reply(
                &complete(&mut driver, slot, 2, Outcome::Confirmed, 12),
                200,
                "CANCEL",
            );
            reply(
                &complete(&mut driver, slot, 3, Outcome::Confirmed, 13),
                487,
                "INVITE",
            );
        } else {
            reply(
                &complete(&mut driver, slot, 2, Outcome::Confirmed, 12),
                180,
                "INVITE",
            );
        }
    }
    result
}

fn replay(slot: Slot, method: &str, name: &str, case: &Case) -> String {
    let optional = |v: Option<u64>| v.map_or_else(|| "None".into(), |n| n.to_string());
    let publish = |observations: Observations| {
        let mut lines = vec![];
        observations.publish(|line| {
            lines.push(line.to_string());
            if name == "sink_failure" {
                Err(())
            } else {
                Ok(())
            }
        });
        assert_eq!(lines.len(), 1);
        lines.pop().unwrap()
    };
    match case {
        Case::Codes(s) => {
            let (sip, q) = cancel_codes(s);
            format!("{sip} {q}")
        }
        Case::Relation(a, b) => cancel_relation(a, b).to_owned(),
        Case::Clock { boot, mono, error } => {
            let mut reads = 0;
            let source = || {
                reads += 1;
                if let Some(error) = error {
                    Err(error)
                } else {
                    Ok(Clock {
                        boot_ns: *boot,
                        mono_ns: *mono,
                    })
                }
            };
            let value = if method == "elapsed" {
                match elapsed(source) {
                    Ok(secs) => format!("seconds={secs:.9}"),
                    Err(e) => format!("error={e}"),
                }
            } else {
                optional(mt_clock(source))
            };
            assert_eq!(reads, 1);
            value
        }
        Case::Age(s, wall) => offer_age(s, *wall).to_owned(),
        Case::Arrival(t) => optional(arrival(checked(*t))),
        Case::Timing(i, c, times) => publish(Observations {
            timing: Some(report_mt_timing(
                checked(*i),
                checked(*c),
                times[0],
                times[1],
                times[2],
                times[3],
            )),
            ..Default::default()
        }),
        Case::Offer {
            invite,
            stamp,
            wall,
            start,
            marks,
            reliable,
            qos,
        } => {
            let st = Milestones {
                trying_boot: marks[0],
                prepare_boot: marks[1],
                prepared_boot: marks[2],
                ring_boot: marks[3],
                cancel_arrival: marks[4],
                ..Default::default()
            };
            publish(Observations {
                offer: Some(report_offer(
                    invite,
                    checked(*stamp),
                    *wall,
                    *start,
                    &st,
                    *reliable,
                    *qos,
                )),
                ..Default::default()
            })
        }
        Case::Queue(q) => queued(slot, name, q),
    }
}

#[test]
fn original_bodies_and_rust_on_both_slots() {
    let mut reference = include_str!("pair/reference.tsv").lines();
    let mut log = String::new();
    for slot in Slot::ALL {
        let mut count = 0;
        cases::matrix(|method, name, input| {
            let prefix = format!("{}\t{method}\t{name}\t", slot.number());
            let expected = reference.next().unwrap().strip_prefix(&prefix).unwrap();
            let result = replay(slot, method, name, &input);
            if let Case::Queue(q) = &input {
                assert_eq!(expected, q.expected(q.python));
                assert_eq!(result, q.expected(q.rust));
                assert_eq!(expected == result, q.python == q.rust);
            } else {
                assert_eq!(result, expected, "{method} {name}");
            }
            writeln!(log, "{prefix}{expected}\t{result}\t{input:?}").unwrap();
            count += 1;
        });
        assert_eq!(count, 128);
    }
    assert!(reference.next().is_none());
    if let Some(path) = std::env::var_os("A22X_MT_RESULTS") {
        std::fs::write(path, log).unwrap();
    }
}

fn complete(
    driver: &mut Driver,
    slot: Slot,
    serial: u64,
    outcome: Outcome,
    ms: u64,
) -> Vec<Output> {
    driver
        .step(
            common::owner(slot),
            1,
            ms * MS,
            Input::Complete { serial, outcome },
        )
        .unwrap()
}

fn reply(out: &[Output], code: u16, method: &str) {
    assert!(
        matches!(out,[Output::Packet{answer:true,text,..}] if sip::status(text)==code && sip::header(text,"CSeq").ends_with(method))
    );
}

fn plan(out: &[Output]) {
    assert!(matches!(out, [Output::Plan { .. }]));
}

fn clock(boot_ms: u64, mono_ms: u64, received_ms: u64, age_ms: u64) -> Sample {
    Sample::from_clock(
        Ok::<_, ()>(Clock {
            boot_ns: boot_ms * MS,
            mono_ns: mono_ms * MS,
        }),
        Some(4.0),
        Some(Timing {
            received_ns: received_ms * MS,
            age_ns: Some(age_ms * MS),
        }),
    )
}

fn start(slot: Slot) -> Driver {
    let owner = common::owner(slot);
    let invite = packet("INVITE", "Date: Thu, 01 Jan 1970 00:00:00 GMT\r\n");
    let (mut driver, trying) = Driver::new_timed(
        owner,
        1,
        1100 * MS,
        common::config(owner, invite, false),
        clock(1100, 100, 1050, 10),
    )
    .unwrap();
    reply(&trying, 100, "INVITE");
    plan(&complete(&mut driver, slot, 1, Outcome::Confirmed, 1120));
    driver
}

fn ring(driver: &mut Driver, slot: Slot) {
    reply(
        &complete(driver, slot, 2, Outcome::Confirmed, 1250),
        180,
        "INVITE",
    );
    plan(&complete(driver, slot, 3, Outcome::Confirmed, 1450));
    assert!(matches!(
        complete(driver, slot, 4, Outcome::Confirmed, 1460).as_slice(),
        [Output::Report(Report::Incoming(_))]
    ));
}

#[test]
fn stamps_follow_the_selected_cancel_until_the_terminal_report() {
    for slot in Slot::ALL {
        let owner = common::owner(slot);
        let cancel = packet(
            "CANCEL",
            "Reason: SIP;cause=487; text=\"hidden, Q.850;cause=8\", Q.850;cause=16\r\n",
        );
        let foreign = cancel.replace("Call-ID: example", "Call-ID: unrelated");
        for queued in [false, true] {
            let mut d = start(slot);
            let serial = if queued {
                for (s, reading) in [
                    (&foreign, clock(2000, 310, 1800, 9)),
                    (&cancel, clock(2100, 330, 2070, 40)),
                    (&cancel, clock(2200, 360, 2190, 5)),
                ] {
                    assert!(d
                        .step_timed(
                            owner,
                            1,
                            reading.boot_ns.unwrap(),
                            Input::Packet(s),
                            reading
                        )
                        .unwrap()
                        .is_empty());
                }
                let done = Input::Complete {
                    serial: 2,
                    outcome: Outcome::Rejected,
                };
                reply(
                    &d.step_timed(owner, 1, 2300 * MS, done, clock(2300, 380, 0, 0))
                        .unwrap(),
                    200,
                    "CANCEL",
                );
                3
            } else {
                ring(&mut d, slot);
                reply(
                    &d.step_timed(
                        owner,
                        1,
                        2300 * MS,
                        Input::Packet(&cancel),
                        clock(2300, 380, 2070, 40),
                    )
                    .unwrap(),
                    200,
                    "CANCEL",
                );
                5
            };
            assert!(d.take_observations().is_none());
            reply(
                &complete(&mut d, slot, serial, Outcome::Confirmed, 2310),
                487,
                "INVITE",
            );
            assert!(matches!(
                complete(&mut d, slot, serial + 1, Outcome::Confirmed, 2320).as_slice(),
                [Output::Report(Report::Ended(_)), Output::Plan { .. }]
            ));
            plan(&complete(
                &mut d,
                slot,
                serial + 2,
                Outcome::Confirmed,
                2330,
            ));
            assert!(d.take_observations().is_none());
            let remaining = complete(&mut d, slot, serial + 3, Outcome::Confirmed, 2340);
            if queued {
                assert!(matches!(remaining.as_slice(),[Output::Idle(s)] if *s==foreign));
            } else {
                assert!(remaining.is_empty());
            }
            let mut lines = vec![];
            d.take_observations().unwrap().publish(|line| {
                lines.push(line.to_string());
                Err(())
            });
            assert!(d.take_observations().is_none());
            assert_eq!(lines.len(), 3);
            assert_eq!(
                lines[0],
                "MT CANCEL relation same sip 487 q850 16 elapsed_ms 280"
            );
            // Compare the entire emitted text to the two unmodified Python
            // report functions, even when the previous sink call failed.
            for (method, scenario, value) in [
                (
                    "report_mt_timing",
                    if queued { "no_ring" } else { "normal" },
                    &lines[1],
                ),
                (
                    "report_offer",
                    if queued { "early_cancel" } else { "normal" },
                    &lines[2],
                ),
            ] {
                let prefix = format!("{}\t{method}\t{scenario}\t", slot.number());
                let expected = include_str!("pair/reference.tsv")
                    .lines()
                    .find_map(|s| s.strip_prefix(&prefix))
                    .unwrap();
                assert_eq!(value, expected);
            }
        }
    }
}

#[test]
fn unknown_cancel_receipt_cannot_claim_a_confirmed_reply_or_repeat() {
    for slot in Slot::ALL {
        let mut d = start(slot);
        ring(&mut d, slot);
        let b = common::owner(slot);
        let cancel = packet("CANCEL", "Reason: SIP;cause=487\r\n");
        reply(
            &d.step(b, 1, 2300 * MS, Input::Packet(&cancel)).unwrap(),
            200,
            "CANCEL",
        );
        assert!(matches!(
            complete(&mut d, slot, 5, Outcome::Unknown, 2310).as_slice(),
            [Output::Failed {
                uncertain: true,
                ..
            }]
        ));
        let summary = d.take_observations().unwrap();
        assert!(
            summary.offer.is_some() && summary.cancellation.is_none() && summary.timing.is_none()
        );
        assert!(d.step(b, 1, 2400 * MS, Input::Tick).is_err());
    }
}

#[test]
fn late_cancel_does_not_replace_the_remote_bye() {
    use a22x_ims_adapters::worker::{service::Voice, wire::Control};
    for slot in Slot::ALL {
        let mut d = start(slot);
        ring(&mut d, slot);
        let b = common::owner(slot);
        let action = Voice::Control(Control::Answer);
        plan(
            &d.step(
                b,
                1,
                1500 * MS,
                Input::Control {
                    action: &action,
                    rejected: false,
                },
            )
            .unwrap(),
        );
        reply(
            &complete(&mut d, slot, 5, Outcome::Confirmed, 1510),
            200,
            "INVITE",
        );
        plan(&complete(&mut d, slot, 6, Outcome::Confirmed, 1520));
        plan(&complete(&mut d, slot, 7, Outcome::Confirmed, 1525));
        assert!(matches!(
            complete(&mut d, slot, 8, Outcome::Confirmed, 1530).as_slice(),
            [Output::Report(Report::Active)]
        ));
        let in_dialog = |method| {
            packet(method, "").replace(
                "To: <sip:local@example.invalid>",
                "To: <sip:local@example.invalid>;tag=a22x1",
            )
        };
        assert!(d
            .step(b, 1, 1600 * MS, Input::Packet(&in_dialog("ACK")))
            .unwrap()
            .is_empty());
        reply(
            &d.step(b, 1, 1700 * MS, Input::Packet(&packet("CANCEL", "")))
                .unwrap(),
            200,
            "CANCEL",
        );
        assert!(complete(&mut d, slot, 9, Outcome::Confirmed, 1710).is_empty());
        reply(
            &d.step(b, 1, 1800 * MS, Input::Packet(&in_dialog("BYE")))
                .unwrap(),
            200,
            "BYE",
        );
        assert!(matches!(
            complete(&mut d, slot, 10, Outcome::Confirmed, 1810).as_slice(),
            [Output::Report(Report::Ended(_)), Output::Plan { .. }]
        ));
        plan(&complete(&mut d, slot, 11, Outcome::Confirmed, 1820));
        assert!(complete(&mut d, slot, 12, Outcome::Confirmed, 1830).is_empty());
        let summary = d.take_observations().unwrap();
        assert!(summary.cancellation.is_some() && summary.timing.is_none());
        assert!(summary
            .offer
            .unwrap()
            .to_string()
            .contains("rx_to_cancel unknown"));
    }
}
