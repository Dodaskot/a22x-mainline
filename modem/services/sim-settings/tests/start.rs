// SPDX-License-Identifier: GPL-2.0-or-later
//! Pure synthetic n086 exchanges. No files, clock, device or service.
use a22x_profile_auto::Clocks;
use a22x_sim_settings::{
    start::{DisplayDomains, Start, Step, Witness},
    Binding, Error, Mode, Observation, Query, Slot,
};
#[path = "start/clock_window.rs"]
mod clock_window;
#[path = "start/response_wait.rs"]
mod response_wait;
const T: u64 = 30_000_000_000;
const WAIT: u64 = 60_000_000;
const LIMIT: u64 = 4_000_000_000;
const SERIAL: u64 = 17;
const LINE:&str="version=2 run_ns=8000000 channel=195 boundary=1 card_event=2 cs_event=0 ps_event=0 epoch=1 events=2 status=READY cs=-1 ps=-1 cs_act=-1 ps_act=-1\n";
const IDLE: (u8, u8) = (1, 255);
const LTE: (u8, u8) = (2, 33);
fn observed(s: &str) -> Observation {
    Observation::parse(s.as_bytes()).unwrap()
}
fn witness() -> Witness {
    Witness::new(
        Binding {
            slot: Slot::Two,
            generation: 7,
        },
        3,
        observed(LINE),
        Clocks {
            boottime_ns: T,
            monotonic_ns: T - 1_000_000_000,
        },
        true,
    )
}
fn clocks(w: Witness) -> Clocks {
    Clocks {
        boottime_ns: w.boot_ns,
        monotonic_ns: w.monotonic_ns,
    }
}
fn after(w: Witness, elapsed: u64) -> Witness {
    Witness {
        boot_ns: w.boot_ns + elapsed,
        monotonic_ns: w.monotonic_ns + elapsed,
        ..w
    }
}
fn raw(q: Query, pair: (u8, u8), enabled: bool) -> String {
    let key = q.key.unwrap();
    let op = q.op().unwrap();
    let (en, reg, act) = if op == 1 {
        (i16::from(enabled), -1, -1)
    } else {
        (-1, i16::from(pair.0), i16::from(pair.1))
    };
    format!("version=1 channel=195 run_ns={} epoch={} card_event={} issued={} op={op} phase=2 observed={} enabled={en} reg={reg} act={act} fenced=0\n",key.run_ns,key.epoch,key.card_event,q.issued_ns,q.issued_ns+1)
}
fn pending(q: Query) -> String {
    let row = raw(q, IDLE, false);
    format!(
        "{} phase=1 observed=0 enabled=-1 reg=-1 act=-1 fenced=0\n",
        row.split_once(" phase=").unwrap().0
    )
}
fn issue(s: &mut Start, w: Witness, op: u8) -> Query {
    let r = s.take(w).unwrap();
    let q = r.query;
    assert_eq!(
        (q.binding, q.owner_epoch, q.serial, q.key),
        (w.binding, w.owner_epoch, SERIAL, Some(w.event.key()))
    );
    assert_eq!(q.op(), Some(op));
    assert_eq!((q.issued_ns, q.deadline_ns), (w.boot_ns, w.boot_ns + LIMIT));
    let k = w.event.key();
    let expected = [
        1,
        k.run_ns,
        k.epoch,
        k.card_event,
        w.boot_ns,
        u64::from(op),
        0,
    ];
    assert_eq!(r.bytes.len(), 56);
    for (field, word) in r.bytes.as_chunks::<8>().0.iter().zip(expected) {
        assert_eq!(*field, word.to_le_bytes());
    }
    assert_eq!(s.wake_ns(), Some(q.deadline_ns));
    q
}
fn submit(s: &mut Start, w: Witness, op: u8) -> Query {
    let q = issue(s, w, op);
    assert_eq!(s.sent(w, q, true), Ok(w.boot_ns + WAIT));
    assert_eq!(s.wake_ns(), Some(w.boot_ns + WAIT));
    q
}
fn advance(w: Witness, stop: u8) -> (Start, Witness) {
    let mut s = Start::new(w, SERIAL).unwrap();
    let mut t = w;
    for op in [3, 2, 1] {
        if op == stop {
            break;
        }
        let q = submit(&mut s, t, op);
        t = after(t, WAIT);
        assert!(matches!(
            s.receive(t, q, raw(q, IDLE, false).as_bytes()),
            Ok(Step::Next)
        ));
    }
    (s, t)
}
fn dead(s: &mut Start, w: Witness) {
    assert!(s.take(w).is_err());
    assert_eq!(s.enabled(), None);
    assert!(s.proof(w).is_none());
    assert_eq!(s.wake_ns(), None);
}
fn finish(w: Witness, ps: (u8, u8), cs: (u8, u8), enabled: bool) -> (Start, Witness) {
    let mut s = Start::new(w, SERIAL).unwrap();
    let mut t = w;
    for (op, reading) in [(3, ps), (2, cs), (1, IDLE)] {
        let q = submit(&mut s, t, op);
        t = after(t, WAIT);
        let step = s
            .receive(t, q, raw(q, reading, enabled).as_bytes())
            .unwrap();
        if op == 1 {
            let Step::Complete(proof) = step else {
                panic!()
            };
            assert!(proof == s.proof(t));
            assert_eq!(s.enabled(), Some(enabled));
            assert_eq!(s.wake_ns(), None);
        } else {
            assert!(matches!(step, Step::Next));
            assert_eq!(s.enabled(), None);
            assert!(s.proof(t).is_none());
        }
    }
    (s, t)
}
// The independent D18-compatible UI projection is a development dependency.
// It receives the same timestamps and domain readings, never a service permit.
fn reference_display(w: Witness, ps: (u8, u8), cs: (u8, u8)) -> Option<DisplayDomains> {
    use a22x_sim_observation::{Context, DomainReply, Sample, Slot2Domains};
    let event = w.event.sample();
    let ctx = |t| Context {
        binding: w.binding,
        clocks: clocks(after(w, t)),
        radio_on: true,
    };
    let mut reference = Slot2Domains::default();
    assert!(reference.begin(event, ctx(0)));
    for (op, t, (reg, act)) in [(3, 0, ps), (2, WAIT, cs)] {
        let issued = w.boot_ns + t;
        let reply = DomainReply::validated(event, op, issued, issued + 1, reg, act);
        if !reference.receive(event, ctx(t + WAIT), reply) {
            return None;
        }
    }
    if !reference.confirm(event, ctx(3 * WAIT)) {
        return None;
    }
    let shown = Sample::after(event, event.key().card_event);
    let view = reference.decorate(event, ctx(3 * WAIT), shown)?;
    Some(DisplayDomains {
        modem_state: view.modem_state,
        access_technologies: view.access_technologies,
        registration: view.registration,
        active: view.active,
    })
}

#[test]
fn completed_reads_match_the_four_d18_display_fields_without_a_radio_grant() {
    let pairs = [0, 1, 2, 3, 4, 5, 6, 255]
        .into_iter()
        .flat_map(|reg| [0, 1, 2, 3, 7, 33, 255].map(|act| (reg, act)))
        .collect::<Vec<_>>();
    let mut count = 0;
    let mut displayed = 0;
    for &ps in &pairs {
        for &cs in &pairs {
            let expected = reference_display(witness(), ps, cs);
            for enabled in [false, true] {
                let (s, w) = finish(witness(), ps, cs, enabled);
                assert_eq!(s.proof(w).is_some(), ps == IDLE && cs == IDLE);
                let mut receipt = s.into_facility().unwrap();
                let current = receipt.observe_display(w.binding, w.owner_epoch, w.event, clocks(w));
                assert_eq!(current, expected, "{ps:?} {cs:?} {enabled}");
                assert_eq!(
                    receipt.mask(w.binding, w.owner_epoch, w.event),
                    Some(u32::from(enabled))
                );
                count += 1;
                displayed += usize::from(current.is_some());
            }
        }
    }
    assert_eq!((count, displayed), (6272, 544));
}

#[test]
fn an_eps_or_owner_change_retires_the_display_even_when_the_setting_is_unchanged() {
    for enabled in [false, true] {
        for change in [0, 1, 2, 4, 5, 6, 7, 8, 9] {
            let (s, w) = finish(witness(), LTE, (2, 2), enabled);
            let mut receipt = s.into_facility().unwrap();
            let replacement = alter(w, change);
            let now = clocks(w);
            let shown = receipt
                .display(w.binding, w.owner_epoch, w.event, now)
                .unwrap();
            assert_eq!(shown.access_technologies, (1 << 14) | (1 << 3));
            assert!(receipt
                .display(
                    replacement.binding,
                    replacement.owner_epoch,
                    replacement.event,
                    now
                )
                .is_none());
            // A getter cannot spend another owner's evidence.
            assert_eq!(
                receipt.display(w.binding, w.owner_epoch, w.event, now),
                Some(shown)
            );
            let bit = receipt.observe(
                replacement.binding,
                replacement.owner_epoch,
                replacement.event,
            );
            assert_eq!(bit, matches!(change, 8 | 9).then_some(u32::from(enabled)));
            assert!(receipt
                .display(w.binding, w.owner_epoch, w.event, now)
                .is_none());
            assert!(receipt
                .observe_display(
                    replacement.binding,
                    replacement.owner_epoch,
                    replacement.event,
                    now
                )
                .is_none());
        }
        let (s, w) = finish(witness(), IDLE, (6, 3), enabled);
        let mut receipt = s.into_facility().unwrap();
        assert_eq!(
            receipt
                .display(w.binding, w.owner_epoch, w.event, clocks(w))
                .unwrap()
                .registration,
            5
        );
        receipt.clear_display();
        assert!(receipt
            .display(w.binding, w.owner_epoch, w.event, clocks(w))
            .is_none());
        assert_eq!(
            receipt.mask(w.binding, w.owner_epoch, w.event),
            Some(u32::from(enabled))
        );
    }
}

#[test]
fn clock_boundaries_revoke_only_the_domain_supplement_and_never_rearm_it() {
    for i in 0..10 {
        let (s, w) = finish(witness(), LTE, IDLE, false);
        let mut receipt = s.into_facility().unwrap();
        let owner = w.binding;
        let epoch = w.owner_epoch;
        let event = w.event;
        let floor = clocks(after(w, 200_000_000));
        assert!(receipt
            .observe_display(owner, epoch, event, floor)
            .is_some());
        let mut bad = floor;
        match i {
            0 => bad.monotonic_ns -= 1,
            1 => bad.boottime_ns -= 1,
            2 => bad.monotonic_ns += 100_000_000,
            3 => bad.boottime_ns += 100_000_000,
            4 => bad.boottime_ns = u64::MAX,
            5 => bad.monotonic_ns = u64::MAX,
            6 => bad = Clocks::default(),
            7 | 8 => {
                if i == 7 {
                    bad.boottime_ns += 99_999_999;
                } else {
                    bad.monotonic_ns += 99_999_999;
                }
                assert!(receipt.observe_display(owner, epoch, event, bad).is_some());
                if i == 7 {
                    bad.boottime_ns += 1;
                } else {
                    bad.monotonic_ns += 1;
                }
            }
            9 => {
                let mut valid = floor;
                valid.monotonic_ns += 60_000_000;
                assert!(receipt
                    .observe_display(owner, epoch, event, valid)
                    .is_some());
                bad.monotonic_ns += 60_000_000;
                bad.boottime_ns += 120_000_000;
            }
            _ => unreachable!(),
        }
        assert!(
            receipt.observe_display(owner, epoch, event, bad).is_none(),
            "{i}"
        );
        assert!(receipt
            .observe_display(owner, epoch, event, clocks(after(w, 500_000_000)))
            .is_none());
        assert_eq!(receipt.mask(owner, epoch, event), Some(0));
    }
}

#[test]
fn an_existing_driver_domain_is_never_replaced_even_if_the_reply_agrees() {
    for domain in ["ps", "cs"] {
        let line = LINE
            .replace(&format!("{domain}_event=0"), &format!("{domain}_event=3"))
            .replace("events=2", "events=3")
            .replace(&format!("{domain}=-1"), &format!("{domain}=2"))
            .replace(&format!("{domain}_act=-1"), &format!("{domain}_act=33"));
        let initial = Witness {
            event: observed(&line),
            ..witness()
        };
        assert!(reference_display(initial, LTE, LTE).is_some());
        let (s, w) = finish(initial, LTE, LTE, true);
        let receipt = s.into_facility().unwrap();
        assert!(receipt
            .display(w.binding, w.owner_epoch, w.event, clocks(w))
            .is_none());
        assert_eq!(receipt.mask(w.binding, w.owner_epoch, w.event), Some(1));
    }
}

#[test]
fn both_exact_negative_readings_and_fresh_current_zero_event_card_are_required() {
    for enabled in [false, true] {
        let (mut s, w) = finish(witness(), IDLE, IDLE, enabled);
        let p = s.proof(w).unwrap();
        assert_eq!(
            (
                p.binding,
                p.owner_epoch,
                p.boot_ns,
                p.monotonic_ns,
                p.enabled
            ),
            (w.binding, w.owner_epoch, w.boot_ns, w.monotonic_ns, enabled)
        );
        assert!(p.event == w.event);
        assert!(s.proof(after(w, 7_999_999_999)).is_some());
        assert!(s.proof(after(w, 8_000_000_000)).is_none());
        assert!(s.take(w).is_err());
        assert_eq!(s.enabled(), Some(enabled));
        s.abort();
        dead(&mut s, w);
        for pair in [(1, 33), (3, 255), (4, 255), (6, 33), LTE] {
            for (p, c) in [(pair, IDLE), (IDLE, pair), (pair, pair)] {
                let (s, end) = finish(witness(), p, c, enabled);
                assert!(s.proof(end).is_none());
            }
        }
        for domain in ["ps", "cs"] {
            let row = LINE
                .replace(&format!("{domain}_event=0"), &format!("{domain}_event=3"))
                .replace("events=2", "events=3")
                .replace(&format!("{domain}=-1"), &format!("{domain}=1"))
                .replace(&format!("{domain}_act=-1"), &format!("{domain}_act=255"));
            let (s, end) = finish(
                Witness {
                    event: observed(&row),
                    ..witness()
                },
                IDLE,
                IDLE,
                enabled,
            );
            assert!(s.proof(end).is_none());
        }
    }
}
#[test]
fn pending_is_only_a_passive_wake_at_the_same_absolute_deadline() {
    for op in [3, 2, 1] {
        let (mut s, w) = advance(witness(), op);
        let q = issue(&mut s, w, op);
        let ack = after(w, 550_000_000);
        let mut wake = s.sent(ack, q, true).unwrap();
        assert_eq!(wake, ack.boot_ns + WAIT);
        let data = pending(q);
        let mut count = 0;
        while wake < q.deadline_ns {
            let t = after(w, wake - w.boot_ns);
            let Step::Wait(next) = s.receive(t, q, data.as_bytes()).unwrap() else {
                panic!()
            };
            assert_eq!(next, (wake + WAIT).min(q.deadline_ns));
            assert_eq!(s.wake_ns(), Some(next));
            wake = next;
            count += 1;
        }
        assert_eq!(count, 57);
        let end = after(w, LIMIT);
        assert!(matches!(
            s.receive(end, q, raw(q, IDLE, false).as_bytes()),
            Err(Error::Timeout)
        ));
        dead(&mut s, end);
        let (mut s, w) = advance(witness(), op);
        let q = submit(&mut s, w, op);
        let end = after(w, LIMIT - 1);
        assert!(s.receive(end, q, raw(q, IDLE, false).as_bytes()).is_ok());
    }
}
#[test]
fn wrong_phase_or_ambiguous_submission_is_terminal_even_when_busy() {
    for op in [3, 2, 1] {
        for fault in 0..10 {
            let (mut s, w) = advance(witness(), op);
            let q = issue(&mut s, w, op);
            let t = after(w, WAIT);
            let data = raw(q, IDLE, true);
            match fault {
                0 => assert_eq!(s.sent(w, q, false), Err(Error::Aborted)),
                1 => assert!(matches!(s.take(w), Err(Error::InProgress))),
                2 => assert!(s.receive(t, q, data.as_bytes()).is_err()),
                3 => assert_eq!(s.sent(after(w, LIMIT), q, true), Err(Error::Timeout)),
                4 => s.abort(),
                _ => {
                    s.sent(w, q, true).unwrap();
                    match fault {
                        5 => assert!(s.sent(w, q, true).is_err()),
                        6 => assert!(s.take(w).is_err()),
                        7 => assert!(s.receive(after(w, WAIT - 1), q, data.as_bytes()).is_err()),
                        8 => s.abort(),
                        9 => assert!(s.receive(t, q, &[]).is_err()),
                        _ => panic!(),
                    }
                }
            }
            dead(&mut s, t);
            assert!(s.sent(t, q, true).is_err());
            assert!(s.receive(t, q, data.as_bytes()).is_err());
        }
    }
}

#[test]
fn reading_consumes_one_scheduled_wake_and_checks_both_edges() {
    for op in [3, 2, 1] {
        for case in 0..10 {
            let (mut s, w) = advance(witness(), op);
            let q = submit(&mut s, w, op);
            let before = after(w, WAIT + 2);
            let mut other = q;
            other.owner_epoch += 1;
            match case {
                0 => assert_eq!(s.before_read(after(w, WAIT - 1), q), Err(Error::WrongState)),
                1 => assert_eq!(s.before_read(after(w, LIMIT), q), Err(Error::Timeout)),
                2 => assert_eq!(s.before_read(before, other), Err(Error::Stale)),
                3 => assert_eq!(s.before_read(alter(before, 1), q), Err(Error::Stale)),
                _ => {
                    s.before_read(before, q).unwrap();
                    assert_eq!(s.wake_ns(), Some(q.deadline_ns));
                    let frame = raw(q, IDLE, true);
                    match case {
                        4 => assert_eq!(s.before_read(before, q), Err(Error::WrongState)),
                        5 => assert!(matches!(
                            s.receive(before, other, frame.as_bytes()),
                            Err(Error::Stale)
                        )),
                        6 => assert!(matches!(
                            s.receive(after(w, LIMIT), q, frame.as_bytes()),
                            Err(Error::Timeout)
                        )),
                        7 => assert!(matches!(
                            s.receive(alter(before, 2), q, frame.as_bytes()),
                            Err(Error::Stale)
                        )),
                        8 => assert!(matches!(
                            s.receive(alter(before, 1), q, pending(q).as_bytes()),
                            Err(Error::Stale)
                        )),
                        _ => s.abort(),
                    }
                }
            }
            dead(&mut s, before);
        }
    }
}

#[test]
fn a_clock_rollback_during_a_pending_or_complete_read_cannot_rearm_the_sequence() {
    for op in [3, 2, 1] {
        for change in 0..3 {
            for waiting in [false, true] {
                let (mut s, w) = advance(witness(), op);
                let q = submit(&mut s, w, op);
                let before = after(w, WAIT + 2);
                s.before_read(before, q).unwrap();
                let mut end = before;
                end.boot_ns -= u64::from(change != 0);
                end.monotonic_ns -= u64::from(change != 1);
                let data = if waiting {
                    pending(q)
                } else {
                    raw(q, IDLE, true)
                };
                assert!(matches!(
                    s.receive(end, q, data.as_bytes()),
                    Err(Error::Stale)
                ));
                dead(&mut s, before);
            }
        }
    }
}

#[test]
fn partial_rows_are_terminal_at_every_byte_and_every_stage() {
    for op in [3, 2, 1] {
        for waiting in [false, true] {
            let (mut s, w) = advance(witness(), op);
            let q = submit(&mut s, w, op);
            let data = if waiting {
                pending(q)
            } else {
                raw(q, IDLE, true)
            };
            for size in 0..data.len() {
                let (mut s, w) = advance(witness(), op);
                let q = submit(&mut s, w, op);
                let before = after(w, WAIT);
                s.before_read(before, q).unwrap();
                let at = after(before, 1);
                assert!(matches!(
                    s.receive(at, q, &data.as_bytes()[..size]),
                    Err(Error::Protocol)
                ));
                assert!(s.receive(at, q, data.as_bytes()).is_err());
                dead(&mut s, at);
            }
        }
    }
}

#[test]
fn an_unfenced_pending_row_only_reschedules_the_read_of_that_query() {
    let mut w = witness();
    let mut s = Start::new(w, SERIAL).unwrap();
    for op in [3, 2, 1] {
        let q = submit(&mut s, w, op);
        let before = after(w, WAIT);
        s.before_read(before, q).unwrap();
        let done = after(before, 17);
        let next = done.boot_ns + WAIT;
        assert!(
            matches!(s.receive(done,q,pending(q).as_bytes()), Ok(Step::Wait(at)) if at == next)
        );
        assert_eq!(s.wake_ns(), Some(next));
        let before = after(done, WAIT);
        s.before_read(before, q).unwrap();
        w = after(before, 33);
        let result = s.receive(w, q, raw(q, IDLE, false).as_bytes()).unwrap();
        if op == 1 {
            assert!(matches!(result, Step::Complete(Some(p)) if !p.enabled));
            assert!(s.wake_ns().is_none());
            assert_eq!(s.enabled(), Some(false));
        } else {
            assert!(matches!(result, Step::Next));
            assert_eq!(s.wake_ns(), Some(w.boot_ns));
        }
    }
}
#[test]
fn exact_query_and_wire_fields_are_correlated_at_each_step() {
    for op in [3, 2, 1] {
        for fault in 0..7 {
            for sent in [true, false] {
                let (mut s, w) = advance(witness(), op);
                let q = issue(&mut s, w, op);
                let mut other = q;
                match fault {
                    0 => other.serial += 1,
                    1 => other.owner_epoch += 1,
                    2 => other.binding.generation += 1,
                    3 => other.mode = Mode::Check,
                    4 => other.key = None,
                    5 => other.issued_ns += 1,
                    6 => other.deadline_ns += 1,
                    _ => panic!(),
                }
                if sent {
                    assert_eq!(s.sent(w, other, true), Err(Error::Stale));
                } else {
                    s.sent(w, q, true).unwrap();
                    assert!(s
                        .receive(after(w, WAIT), other, raw(q, IDLE, false).as_bytes())
                        .is_err());
                }
                dead(&mut s, w);
            }
        }
        for fault in 0..15 {
            let (mut s, w) = advance(witness(), op);
            let q = submit(&mut s, w, op);
            let data = raw(q, IDLE, false);
            let bad = match fault {
                0 => data.replace("channel=195", "channel=193"),
                1 => data.replace("run_ns=8000000", "run_ns=9000000"),
                2 => data.replace("epoch=1", "epoch=2"),
                3 => data.replace("card_event=2", "card_event=3"),
                4 => data.replace(&format!("issued={}", q.issued_ns), "issued=1"),
                5 => data.replace(&format!("op={op}"), "op=4"),
                6 => data.replace("phase=2", "phase=3"),
                7 => data.replace("phase=2", "phase=4"),
                8 => data.replace("fenced=0", "fenced=1"),
                9 => pending(q).replace("fenced=0", "fenced=1"),
                10 => data.replace("enabled=", "enabled=3 enabled="),
                11 => data.replace(
                    if op == 1 { "enabled=0" } else { "enabled=-1" },
                    "enabled=2",
                ),
                12 => data.replace(&format!("observed={}", q.issued_ns + 1), "observed=0"),
                13 => format!("{data}{data}"),
                14 => "x".repeat(513),
                _ => panic!(),
            };
            assert!(
                s.receive(after(w, WAIT), q, bad.as_bytes()).is_err(),
                "{op}/{fault}"
            );
            dead(&mut s, w);
        }
    }
}
fn alter(mut w: Witness, i: u8) -> Witness {
    match i {
        0 => w.binding.slot = Slot::One,
        1 => w.binding.generation += 1,
        2 => w.owner_epoch += 1,
        3 => w.radio_on = false,
        4 => w.event = observed(&LINE.replace("run_ns=8000000", "run_ns=9000000")),
        5 => w.event = observed(&LINE.replace("boundary=1", "boundary=2")),
        6 => {
            w.event = observed(
                &LINE
                    .replace("boundary=1", "boundary=2")
                    .replace("epoch=1", "epoch=2"),
            )
        }
        7 => {
            w.event = observed(
                &LINE
                    .replace("card_event=2", "card_event=3")
                    .replace("events=2", "events=3"),
            )
        }
        8 => w.event = observed(&LINE.replace("events=2", "events=3")),
        9 => {
            w.event = observed(
                &LINE
                    .replace("events=2", "events=3")
                    .replace("ps_event=0", "ps_event=3")
                    .replace("ps=-1", "ps=2")
                    .replace("ps_act=-1", "ps_act=33"),
            )
        }
        10 => w.boot_ns += 100_000_000,
        11 => w.monotonic_ns += 100_000_000,
        12 => w.monotonic_ns -= WAIT + 1,
        13 => w.boot_ns -= WAIT + 1,
        14 => w.boot_ns = u64::MAX,
        15 => w.monotonic_ns = u64::MAX,
        _ => panic!(),
    }
    w
}
#[test]
fn owner_event_and_clock_changes_end_the_sequence() {
    let (done, last) = finish(witness(), IDLE, IDLE, true);
    for i in 0..16 {
        assert!(done.proof(alter(after(last, WAIT), i)).is_none(), "{i}");
        for op in [3, 2, 1] {
            for stage in 0..3 {
                let (mut s, w) = advance(witness(), op);
                let bad = alter(after(w, WAIT), i);
                match stage {
                    0 => assert!(s.take(bad).is_err()),
                    1 => {
                        let q = issue(&mut s, w, op);
                        assert!(s.sent(bad, q, true).is_err());
                    }
                    2 => {
                        let q = submit(&mut s, w, op);
                        assert!(s.receive(bad, q, raw(q, IDLE, true).as_bytes()).is_err());
                    }
                    _ => panic!(),
                }
                dead(&mut s, w);
            }
        }
    }
}
#[test]
fn a_small_negative_boot_offset_still_invalidates_the_exchange() {
    let mut origin = witness();
    origin.monotonic_ns = origin.boot_ns;
    let invert = |mut w: Witness| {
        w.monotonic_ns = w.boot_ns + 1;
        w
    };
    assert!(matches!(
        Start::new(invert(origin), SERIAL),
        Err(Error::InvalidArgs)
    ));
    for op in [3, 2, 1] {
        for stage in 0..4 {
            let (mut s, w) = advance(origin, op);
            let t = after(w, WAIT);
            match stage {
                0 => assert!(s.take(invert(w)).is_err()),
                1 => {
                    let q = issue(&mut s, w, op);
                    assert_eq!(s.sent(invert(w), q, true), Err(Error::Stale));
                }
                2 => {
                    let q = submit(&mut s, w, op);
                    assert_eq!(s.before_read(invert(t), q), Err(Error::Stale));
                }
                _ => {
                    let q = submit(&mut s, w, op);
                    s.before_read(t, q).unwrap();
                    assert!(matches!(
                        s.receive(invert(t), q, raw(q, IDLE, true).as_bytes()),
                        Err(Error::Stale)
                    ));
                }
            }
            dead(&mut s, t);
        }
    }
}

#[test]
fn a_late_write_completion_is_distinct_from_a_late_submission() {
    for op in [3, 2, 1] {
        let (mut s, w) = advance(witness(), op);
        let q = issue(&mut s, w, op);
        // The authorized write itself may take 550 ms. It happened once.
        let acknowledged = after(w, 550_000_000);
        assert_eq!(
            s.sent(acknowledged, q, true),
            Ok(acknowledged.boot_ns + WAIT)
        );
        let t = after(acknowledged, WAIT);
        let step = s.receive(t, q, raw(q, IDLE, false).as_bytes()).unwrap();
        if op == 1 {
            assert!(matches!(step, Step::Complete(Some(p)) if !p.enabled));
        } else {
            assert!(matches!(step, Step::Next));
        }
    }
}

#[test]
fn invalid_initial_selection_or_generation_is_rejected() {
    let w = witness();
    for serial in [0, u64::MAX] {
        assert!(Start::new(w, serial).is_err());
    }
    for fault in 0..10 {
        let mut bad = w;
        match fault {
            0 => bad.binding.generation = 0,
            1 => bad.binding.generation = u64::MAX,
            2 => bad.owner_epoch = 0,
            3 => bad.owner_epoch = u32::MAX,
            4 => bad.binding.slot = Slot::One,
            5 => bad.radio_on = false,
            6 => bad.boot_ns = 0,
            7 => bad.monotonic_ns = 0,
            8 => {
                bad.event = observed(
                    &LINE
                        .replace("boundary=1", "boundary=2")
                        .replace("READY", "PIN_REQUIRED"),
                )
            }
            9 => bad.boot_ns = u64::MAX,
            _ => panic!(),
        }
        assert!(Start::new(bad, SERIAL).is_err());
    }
    let near = Witness {
        boot_ns: u64::MAX - LIMIT,
        monotonic_ns: u64::MAX - LIMIT,
        ..w
    };
    let mut s = Start::new(near, SERIAL).unwrap();
    dead(&mut s, near);
}

#[test]
fn the_public_facility_bit_survives_registration_but_never_a_rollback() {
    for enabled in [false, true] {
        for (ps, cs) in [(IDLE, IDLE), (LTE, IDLE), (IDLE, LTE), (LTE, LTE)] {
            let (s, w) = finish(witness(), ps, cs, enabled);
            assert_eq!(s.proof(w).is_some(), ps == IDLE && cs == IDLE);
            let mut facility = s.into_facility().unwrap();
            let value = Some(u32::from(enabled));
            let current = alter(w, 9).event;
            assert_eq!(facility.mask(w.binding, w.owner_epoch, w.event), value);
            assert_eq!(facility.observe(w.binding, w.owner_epoch, current), value);
            assert_eq!(facility.mask(w.binding, w.owner_epoch, current), value);
            assert_eq!(facility.observe(w.binding, w.owner_epoch, w.event), None);
            assert_eq!(facility.mask(w.binding, w.owner_epoch, current), None);
        }
    }
}

#[test]
fn owner_connection_and_card_replacements_revoke_even_an_explicit_zero() {
    for enabled in [false, true] {
        for case in [0, 1, 2, 4, 5, 6, 7] {
            let (s, w) = finish(witness(), IDLE, IDLE, enabled);
            let mut facility = s.into_facility().unwrap();
            let other = alter(w, case);
            assert_eq!(
                facility.mask(other.binding, other.owner_epoch, other.event),
                None
            );
            assert_eq!(
                facility.observe(other.binding, other.owner_epoch, other.event),
                None
            );
            assert_eq!(facility.observe(w.binding, w.owner_epoch, w.event), None);
        }
    }
}

#[test]
fn no_public_facility_before_all_three_complete_replies() {
    for op in [3, 2, 1] {
        for stage in 0..6 {
            let (mut s, w) = advance(witness(), op);
            if stage != 0 {
                let q = issue(&mut s, w, op);
                if stage >= 2 {
                    s.sent(w, q, true).unwrap();
                }
                if stage >= 3 {
                    let now = after(w, WAIT);
                    s.before_read(now, q).unwrap();
                    match stage {
                        4 => assert!(matches!(
                            s.receive(now, q, pending(q).as_bytes()),
                            Ok(Step::Wait(_))
                        )),
                        5 => assert!(s.receive(now, q, b"version=1\n").is_err()),
                        _ => (),
                    }
                }
            }
            assert!(s.into_facility().is_none());
        }
    }
    let (mut s, _) = finish(witness(), IDLE, IDLE, true);
    s.abort();
    assert!(s.into_facility().is_none());
}
