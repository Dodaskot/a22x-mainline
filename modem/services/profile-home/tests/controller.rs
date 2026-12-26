// SPDX-License-Identifier: MIT
//! Synthetic network 00101. No operating-system clock, files or modem access.
use a22x_profile_home::*;
use std::cell::Cell;

const CHANNELS: [u64; 2] = [193, 195];

#[test]
fn pin_one_handle_before_live_read_and_drop_it_once_even_on_failure() {
    use std::cell::RefCell;

    struct Traced<'a>(Fixture, &'a RefCell<String>, u8);
    impl Source for Traced<'_> {
        fn confirm_root(&mut self) -> Result<()> {
            self.1.borrow_mut().push('v');
            if self.2 > 0 {
                self.2 -= 1;
                if self.2 == 0 {
                    return Err(Error::Stale);
                }
            }
            Ok(())
        }
        fn read(&mut self, node: Node, dst: &mut [u8]) -> Result<usize> {
            self.1.borrow_mut().push('r');
            self.0.read(node, dst)
        }
        fn clocks(&self) -> Clocks {
            self.1.borrow_mut().push('t');
            self.0.clocks()
        }
        fn current(&self, cut: &Cut) -> bool {
            self.1.borrow_mut().push('g');
            self.0.current(cut)
        }
    }

    struct Handle<'a>(&'a RefCell<String>);
    impl Drop for Handle<'_> {
        fn drop(&mut self) {
            self.0.borrow_mut().push('c');
        }
    }

    for slot in [Slot::One, Slot::Two] {
        for (case, order, error) in [
            ("first root", "tv", Some(Error::Stale)),
            ("open", "tvo", Some(Error::Unavailable)),
            ("first guard", "tvogc", Some(Error::Stale)),
            ("changed", "tvogrrrrrrrrtc", Some(Error::Stale)),
            ("last guard", "tvogrrrrrrrrttgc", Some(Error::Stale)),
            ("last root", "tvogrrrrrrrrttgvc", Some(Error::Stale)),
            ("rejected", "tvogrrrrrrrrttgvtsc", Some(Error::Unavailable)),
            ("short", "tvogrrrrrrrrttgvtsc", Some(Error::Unknown)),
            ("written", "tvogrrrrrrrrttgvtsc", None),
        ] {
            let log = RefCell::new(String::new());
            let mut reader = Traced(Fixture::new(), &log, 0);
            assert!(log.borrow().is_empty());
            let inspection = inspect(&mut reader, slot).unwrap();
            assert_eq!(log.replace(String::new()), "rrrrrrrrt");
            match case {
                "first root" => reader.2 = 1,
                "last root" => reader.2 = 2,
                "first guard" => reader.0.reject_at = 1,
                "last guard" => reader.0.reject_at = 2,
                "changed" => reader.0.change(Node::Head, "control=2", "control=3"),
                _ => {}
            }
            let result = inspection.begin_with(
                &mut reader,
                || {
                    log.borrow_mut().push('o');
                    if case == "open" {
                        Err(Error::Unavailable)
                    } else {
                        Ok(Handle(&log))
                    }
                },
                |handle, body| {
                    assert!(std::ptr::eq(handle.0, &log));
                    assert_eq!(body.len(), 168);
                    assert_eq!(
                        &body[8..16],
                        &CHANNELS[usize::from(slot.number() - 1)].to_le_bytes()
                    );
                    handle.0.borrow_mut().push('s');
                    match case {
                        "rejected" => Delivery::NotAttempted,
                        "short" => Delivery::Unknown,
                        "written" => Delivery::Written,
                        _ => panic!("unexpected send"),
                    }
                },
            );
            assert_eq!(result.err(), error, "{case}");
            assert_eq!(*log.borrow(), order, "{case}");
        }
    }
}

#[test]
fn restoration_is_read_only_scoped_and_guarded() {
    use a22x_profile_auto::Pair;
    let pair = Pair {
        serial: 1,
        event: 11,
        source: 2_000_000,
        control: 2,
    };
    for phase in [3, 4] {
        let mut f = Fixture::new();
        f.update(Slot::Two, 3);
        if phase == 4 {
            f.change(Node::Home, "phase=3 event=11", "phase=4 event=0");
        }
        let t = inspect(&mut f, Slot::Two).unwrap();
        assert_eq!(t.restore(&mut f, pair, known).unwrap().as_str(), "00101");
        assert_eq!((f.answers, f.guards.get()), (1, 2));
        for wrong in [
            Pair { serial: 0, ..pair },
            Pair { event: 0, ..pair },
            Pair { control: 3, ..pair },
            Pair { source: 1, ..pair },
        ] {
            let t = inspect(&mut f, Slot::Two).unwrap();
            assert!(matches!(t.restore(&mut f, wrong, known), Err(Error::Stale)));
        }
        let other = inspect(&mut f, Slot::One).unwrap();
        assert!(matches!(
            other.restore(&mut f, pair, known),
            Err(Error::Stale)
        ));
        assert_eq!(f.answers, 1);
        let t = inspect(&mut f, Slot::Two).unwrap();
        f.change(Node::Head, "control=2", "control=3");
        assert!(matches!(t.restore(&mut f, pair, known), Err(Error::Stale)));
        assert_eq!(f.answers, 1, "stale HOME must not read the result");
    }
}

#[test]
fn clock_loss_or_expiry_during_admission_drops_the_only_handle() {
    struct Timed {
        fixture: Fixture,
        calls: Cell<u8>,
        at: u8,
        sample: Clocks,
    }
    impl Source for Timed {
        fn read(&mut self, n: Node, dst: &mut [u8]) -> Result<usize> {
            self.fixture.read(n, dst)
        }
        fn clocks(&self) -> Clocks {
            let tick = self.calls.get() + 1;
            self.calls.set(tick);
            if tick == self.at {
                self.sample
            } else {
                self.fixture.now
            }
        }
        fn current(&self, cut: &Cut) -> bool {
            self.fixture.current(cut)
        }
    }
    struct Handle<'a>(&'a Cell<u8>);
    impl Drop for Handle<'_> {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }
    for slot in [Slot::One, Slot::Two] {
        let shift = |ns: i64| Clocks {
            boottime_ns: T.checked_add_signed(ns).unwrap(),
            monotonic_ns: (T - 1_000_000_000).checked_add_signed(ns).unwrap(),
        };
        for (at, sample, submit) in [
            (2, Clocks::default(), false),
            (2, shift(-1), false),
            (3, shift(-1), false),
            (4, shift(-1), false),
            (5, shift(-1), false),
            (5, shift(99_999_999), true),
            (5, shift(100_000_000), false),
        ] {
            let mut reader = Timed {
                fixture: Fixture::new(),
                calls: Cell::new(0),
                at,
                sample,
            };
            let mut writes = 0;
            let dropped = Cell::new(0);
            let ticket = inspect(&mut reader, slot).unwrap();
            let result = ticket.begin_with(
                &mut reader,
                || Ok(Handle(&dropped)),
                |_, _| {
                    writes += 1;
                    Delivery::Written
                },
            );
            assert_eq!(result.err(), (!submit).then_some(Error::Expired));
            assert_eq!(writes, usize::from(submit));
            assert_eq!(dropped.get(), u8::from(at != 2));
            assert_eq!(reader.fixture.answers, 0);
        }
    }
}

#[test]
fn both_clocks_and_owner_must_survive_each_pending_reply() {
    for slot in [Slot::One, Slot::Two] {
        for phase in [0, 2] {
            for case in 0..4 {
                let mut f = Fixture::new();
                let p = f.start(slot);
                if phase == 2 {
                    f.update(slot, phase);
                }
                f.now.boottime_ns += 500;
                f.now.monotonic_ns += 500;
                let p = waiting(p.poll(&mut f, known).unwrap());
                if case == 3 {
                    // The owner has not seen the newest registration yet. The
                    // request itself is still the same and keeps waiting.
                    f.update(slot, 3);
                    f.reject_at = f.guards.get() + 1;
                    let p = waiting(p.poll(&mut f, known).unwrap());
                    f.now.boottime_ns += 5_000_000_000;
                    f.now.monotonic_ns += 5_000_000_000;
                    assert!(matches!(p.poll(&mut f, known), Err(Error::Expired)));
                } else {
                    f.now.boottime_ns -= u64::from(case != 0);
                    f.now.monotonic_ns -= u64::from(case != 1);
                    f.update(slot, 3);
                    assert!(matches!(p.poll(&mut f, known), Err(Error::Expired)));
                }
                assert_eq!(f.answers, 0);
            }
        }
    }
}

#[test]
fn restoration_rechecks_the_peer_card_and_time_before_reading_result() {
    for case in 0..3 {
        let mut f = Fixture::new();
        f.update(Slot::Two, 3);
        let ticket = inspect(&mut f, Slot::Two).unwrap();
        let pair = a22x_profile_auto::Pair {
            serial: 1,
            event: 11,
            source: 2_000_000,
            control: 2,
        };
        match case {
            0 => f.change(Node::Dual, "card_ns=3000000", "card_ns=3000001"),
            1 => f.now.boottime_ns += 100_000_000,
            _ => {
                f.now.boottime_ns -= 1;
                f.now.monotonic_ns -= 1;
            }
        }
        let error = ticket.restore(&mut f, pair, known).err();
        assert_eq!(
            error,
            Some(if case == 0 {
                Error::Stale
            } else {
                Error::Expired
            })
        );
        assert_eq!(f.answers, 0);
    }
}

#[test]
fn reject_own_observation_rollback_even_when_newer_than_origin() {
    for case in 0..4 {
        let mut f = Fixture::new();
        if case == 3 {
            f.change(
                Node::Home,
                "serial=0 phase=0 event=0",
                "serial=1 phase=3 event=8",
            );
        }
        let p = if case == 3 {
            let p = inspect(&mut f, Slot::Two)
                .unwrap()
                .begin(&mut f, |packet| {
                    assert_eq!(&packet[14 * 8..15 * 8], &1u64.to_le_bytes());
                    Delivery::Written
                })
                .unwrap();
            f.records[3] = receipt(193, 1, 3, 8) + &receipt(195, 1, 2, 0);
            p
        } else {
            let p = f.start(Slot::Two);
            f.update(Slot::Two, 2);
            p
        };
        if case == 1 {
            f.change(Node::Head, "head=10", "head=12");
        }
        if case == 2 {
            f.records[2] = f.records[2]
                .replace("ps_event=4", "ps_event=5")
                .replace("events=4", "events=5");
        }
        let p = waiting(p.poll(&mut f, known).unwrap());
        match case {
            0 => f.change(
                Node::Home,
                "serial=1 phase=2 event=0",
                "serial=0 phase=0 event=0",
            ),
            1 => f.change(Node::Head, "head=12", "head=11"),
            2 => f.records[2] = dual(193) + &dual(195),
            _ => f.change(Node::Home, "phase=3 event=8", "phase=3 event=9"),
        }
        let next = p.poll(&mut f, known);
        if case == 3 {
            // Whatever the receipt of the other slot does, this one waits on.
            assert!(matches!(next, Ok(Poll::Waiting(_))));
        } else {
            assert!(matches!(next, Err(Error::Stale)));
        }
        assert_eq!(f.answers, 0);
    }
}

#[test]
fn reject_overlong_decimal_timestamp_before_conversion() {
    for n in [4300, 4301, 8192] {
        let input = format!("11 {} ipc1 0a02/2 06303031303130\n", "0".repeat(n));
        assert_eq!(
            resolve(input.as_bytes(), Slot::Two, 10, 11, 11, known).is_ok(),
            n == 4300
        );
    }
}
const T: u64 = 4_000_000_000;
const HEAD: &str = "version=1 run_ns=1000000 control=2 source=2000000 head=10 continuous=1\n";
const STATE: &str = "t_first=1 error=0 finished=0 blocked=0 stop=0 misc=0xab\n";

struct Fixture {
    records: [String; 5],
    now: Clocks,
    reads: usize,
    corrupt_at: Option<usize>,
    guards: Cell<usize>,
    reject_at: usize,
    answers: usize,
}
fn index(n: Node) -> usize {
    match n {
        Node::State => 0,
        Node::Head => 1,
        Node::Dual => 2,
        Node::Home => 3,
        Node::Sec => 4,
    }
}
fn dual(channel: u64) -> String {
    format!("version=1 run_ns=1000000 channel={channel} boundary=2 card_event=3 cs_event=0 ps_event=4 epoch=1 events=4 status=READY cs=-1 ps=2 cs_act=-1 ps_act=33 gaps=0 card_ns=3000000 cs_ns=0 ps_ns=4000000\n")
}
fn receipt(channel: u64, serial: u64, phase: u8, event: u32) -> String {
    format!("version=1 run_ns=1000000 channel={channel} epoch=1 card_event=3 serial={serial} phase={phase} event={event}\n")
}
impl Fixture {
    fn new() -> Self {
        Self {
            records: [
                STATE.into(),
                HEAD.into(),
                dual(193) + &dual(195),
                receipt(193, 0, 0, 0) + &receipt(195, 0, 0, 0),
                String::new(),
            ],
            now: Clocks {
                boottime_ns: T,
                monotonic_ns: T - 1_000_000_000,
            },
            reads: 0,
            corrupt_at: None,
            guards: Cell::new(0),
            reject_at: 0,
            answers: 0,
        }
    }
    fn change(&mut self, n: Node, from: &str, to: &str) {
        let s = &mut self.records[index(n)];
        assert!(s.contains(from));
        *s = s.replacen(from, to, 1)
    }
    fn update(&mut self, slot: Slot, phase: u8) {
        let i = usize::from(slot.number() - 1);
        let mut rows = [receipt(193, 0, 0, 0), receipt(195, 0, 0, 0)];
        let event = if phase == 3 { 11 } else { 0 };
        rows[i] = receipt(CHANNELS[i], 1, phase, event);
        self.records[3] = rows.concat();
        if phase == 3 {
            self.change(Node::Head, "head=10", "head=11");
            self.records[4] = format!("10 opaque\n11 19 ipc{i} 0a02/2 06303031303130\n");
        }
    }
    fn start(&mut self, slot: Slot) -> Flight {
        let ticket = inspect(self, slot).unwrap();
        let mut submitted = false;
        let pending = ticket
            .begin(self, |raw| {
                assert!(!submitted);
                submitted = true;
                let words: [u64; 21] = [
                    1,
                    CHANNELS[usize::from(slot.number() - 1)],
                    1_000_000,
                    2_000_000,
                    2,
                    10,
                    T,
                    T + 100_000_000,
                    2,
                    1,
                    2,
                    3,
                    3_000_000,
                    2,
                    0,
                    1,
                    2,
                    3,
                    3_000_000,
                    2,
                    0,
                ];
                assert_eq!(
                    raw.as_slice(),
                    words
                        .into_iter()
                        .flat_map(u64::to_le_bytes)
                        .collect::<Vec<_>>()
                );
                Delivery::Written
            })
            .unwrap();
        assert!(submitted);
        pending
    }
}
impl Source for Fixture {
    fn read(&mut self, n: Node, dst: &mut [u8]) -> Result<usize> {
        self.reads += 1;
        if n == Node::Sec {
            self.answers += 1;
        }
        let raw = self.records[index(n)].as_bytes();
        if raw.len() > dst.len() {
            return Ok(raw.len());
        }
        dst[..raw.len()].copy_from_slice(raw);
        if Some(self.reads) == self.corrupt_at {
            dst[0] = b'#';
        }
        Ok(raw.len())
    }
    fn clocks(&self) -> Clocks {
        self.now
    }
    fn current(&self, _: &Cut) -> bool {
        self.guards.set(self.guards.get() + 1);
        self.guards.get() != self.reject_at
    }
}

fn waiting(out: Poll) -> Flight {
    match out {
        Poll::Waiting(n) => n,
        Poll::Resolved { .. } | Poll::Unsent => panic!("premature answer"),
    }
}
fn known(key: &str) -> bool {
    key == "00101"
}

#[test]
fn two_independent_slots_emit_exact_request_and_match_their_own_reply() {
    for s in [Slot::One, Slot::Two] {
        let mut f = Fixture::new();
        let flight = f.start(s);
        let flight = waiting(flight.poll(&mut f, known).unwrap());
        f.update(s, 2);
        let flight = waiting(flight.poll(&mut f, known).unwrap());
        assert_eq!(f.answers, 0);
        f.update(s, 3);
        let Poll::Resolved { cut, home } = flight.poll(&mut f, known).unwrap() else {
            panic!()
        };
        assert_eq!(cut.head, 11);
        assert_eq!(home.as_str(), "00101");
        assert_eq!(f.answers, 1);
    }
}
#[test]
fn reject_torn_inputs_or_counter_changes() {
    for n in 1..=8 {
        let mut f = Fixture::new();
        f.corrupt_at = Some(n);
        assert!(inspect(&mut f, Slot::Two).is_err());
    }
    let mut f = Fixture::new();
    let ticket = inspect(&mut f, Slot::One).unwrap();
    f.change(Node::Head, "control=2", "control=3");
    assert!(matches!(
        ticket.begin(&mut f, |_| panic!()),
        Err(Error::Stale)
    ));
}
#[test]
fn do_not_authorize_with_bad_records() {
    for (node, key, new) in [
        (Node::Head, "control=2", "control=0"),
        (Node::Head, "continuous=1", "continuous=0"),
        (Node::Head, "source=2000000", "source=4000000001"),
        (Node::Head, "head=10", "head=010"),
        (Node::State, "stop=0", "stop=1"),
        (Node::State, "blocked=0", "blocked=0 blocked=0"),
        (Node::State, "t_first=1", "t_first=2"),
        (Node::State, "error=0", "error=0x0"),
        (Node::Home, "serial=0", "serial=1"),
        (Node::Home, "epoch=1", "epoch=2"),
        (Node::Home, "event=0", "event=3"),
        (Node::Home, "event=0", "event=4294967296"),
        (Node::Dual, "cs=-1", "cs=2"),
        (Node::Dual, "gaps=0", "gaps=1"),
        (Node::Dual, "channel=195", "channel=193"),
        (Node::Dual, "ps_act=33", "ps_act=7"),
        (Node::Dual, "ps_event=4", "ps_event=3"),
        (Node::Dual, "status=READY", "status=PIN_REQUIRED"),
        (Node::Dual, "ps_ns=4000000", "ps_ns=2000000"),
        (Node::Dual, "epoch=1", "epoch=18446744073709551615"),
    ] {
        let mut f = Fixture::new();
        f.change(node, key, new);
        assert!(
            inspect(&mut f, Slot::One).is_err(),
            "accepted {key} as {new}"
        );
    }
    for n in [Node::State, Node::Head, Node::Dual, Node::Home] {
        let mut f = Fixture::new();
        f.records[index(n)] = "0".repeat(n.max_len() + 1);
        assert!(inspect(&mut f, Slot::Two).is_err());
    }
}
#[test]
fn guard_before_each_irreversible_boundary() {
    for fail in 1..=4 {
        let mut f = Fixture::new();
        f.reject_at = fail;
        let t = inspect(&mut f, Slot::Two).unwrap();
        let mut writes = 0;
        let p = t.begin(&mut f, |_| {
            writes += 1;
            Delivery::Written
        });
        if fail <= 2 {
            assert!(matches!(p, Err(Error::Stale)));
            assert_eq!(writes, 0);
            continue;
        }
        f.update(Slot::Two, 3);
        let p = waiting(p.unwrap().poll(&mut f, known).unwrap());
        assert_eq!(writes, 1);
        assert_eq!(f.answers, usize::from(fail == 4));
        assert!(matches!(p.poll(&mut f, known), Ok(Poll::Resolved { .. })));
        assert_eq!(writes, 1);
    }
}
#[test]
fn unknown_commits_never_run_a_second_callback() {
    for (delivery, expected) in [
        (Delivery::NotAttempted, Error::Unavailable),
        (Delivery::Unknown, Error::Unknown),
    ] {
        let mut f = Fixture::new();
        let mut times = 0;
        let res = inspect(&mut f, Slot::Two).unwrap().begin(&mut f, |_| {
            times += 1;
            delivery
        });
        assert_eq!(res.err(), Some(expected));
        assert_eq!(times, 1);
        assert_eq!(f.answers, 0);
    }
}
/// The second half is 23.12., 506 s: SIM2 had asked for its network when
/// another card came into the slot of SIM1. The answer was thrown away.
#[test]
fn a_changed_peer_costs_no_answer_and_an_own_invalid_receipt_does() {
    for slot in [Slot::One, Slot::Two] {
        let peer = if slot == Slot::One {
            Slot::Two
        } else {
            Slot::One
        };
        let mut f = Fixture::new();
        let p = f.start(slot);
        f.update(slot, 4);
        assert!(matches!(
            p.poll_diagnosed(&mut f, known),
            Err((Error::Invalid, "poll: answer phase"))
        ));
        assert_eq!(f.answers, 0);
        // The other slot looks up its own card, or gets another one: this
        // lane waits on, and then reads its own answer.
        for card_changed in [false, true] {
            let mut f = Fixture::new();
            let p = f.start(slot);
            let (own, other) = (slot.number() as usize - 1, peer.number() as usize - 1);
            let another_card = |row: String| {
                let next = row
                    .replace("card_event=1", "card_event=2")
                    .replace("epoch=1 ", "epoch=2 ");
                assert_ne!(next, row);
                next
            };
            if card_changed {
                let mut rows = CHANNELS.map(dual);
                rows[other] = another_card(std::mem::take(&mut rows[other]));
                f.records[2] = rows.concat();
            }
            let receipts = |phase: u8, event: u32| {
                let mut rows = [String::new(), String::new()];
                rows[own] = receipt(CHANNELS[own], u64::from(phase == 3), phase, event);
                rows[other] = if card_changed {
                    another_card(receipt(CHANNELS[other], 0, 0, 0))
                } else {
                    receipt(CHANNELS[other], 1, 3, 11)
                };
                rows.concat()
            };
            f.change(Node::Head, "head=10", "head=11");
            f.records[3] = receipts(0, 0);
            let p = match p.poll_diagnosed(&mut f, known) {
                Ok(Poll::Waiting(p)) => p,
                Ok(_) => panic!("an answer of the peer"),
                Err((_, at)) => panic!("lane {own} lost its lookup: {at}"),
            };
            f.change(Node::Head, "head=11", "head=12");
            f.records[3] = receipts(3, 12);
            f.records[4] = format!(
                "10 opaque\n11 19 ipc{other} 0a02/2 06303032303230\n12 20 ipc{own} 0a02/2 06303031303130\n"
            );
            assert!(matches!(p.poll(&mut f, known), Ok(Poll::Resolved { .. })));
        }
    }
}

#[test]
fn both_receipts_fence_the_submission_and_the_own_one_the_reply() {
    for s in [Slot::One, Slot::Two] {
        let mut f = Fixture::new();
        f.update(s, 2);
        assert!(inspect(&mut f, Slot::Two)
            .unwrap()
            .begin(&mut f, |_| panic!())
            .is_err());
    }
    let mut f = Fixture::new();
    let p = f.start(Slot::Two);
    f.update(Slot::Two, 4);
    assert!(p.poll(&mut f, known).is_err());
    assert_eq!(f.answers, 0);
}
#[test]
fn torn_result_waits_for_a_whole_sample() {
    for k in [1, 5, 8] {
        let mut f = Fixture::new();
        let p = f.start(Slot::One);
        f.update(Slot::One, 3);
        f.corrupt_at = Some(f.reads + 9 + k);
        // A torn sample gives no answer. The next whole one does.
        match p.poll(&mut f, known) {
            Err(Error::Invalid) => {}
            Ok(Poll::Waiting(p)) => {
                assert!(matches!(p.poll(&mut f, known), Ok(Poll::Resolved { .. })));
            }
            _ => panic!("torn sample {k}"),
        }
    }
}
#[test]
fn drift_and_timeout_are_exclusive_bounds() {
    for (dt, drift, allowed) in [
        (0, 99_999_999, true),
        (0, 100_000_000, false),
        (4_499_999_999, 0, true),
        (4_500_000_000, 0, false),
    ] {
        let mut f = Fixture::new();
        let p = f.start(Slot::One);
        f.update(Slot::One, 3);
        f.now.boottime_ns += dt + drift;
        f.now.monotonic_ns += dt;
        assert_eq!(p.poll(&mut f, known).is_ok(), allowed);
        assert_eq!(f.answers, usize::from(allowed));
    }
}
#[test]
fn match_exactly_one_network_key_without_decoding_other_rows() {
    let raw = b"1 any\n11 opaque\n12 0 ipc1 0a02/2 06303031303130\n13 ignored\n";
    let parse = |s: Slot, known: fn(&str) -> bool| resolve(raw, s, 10, 13, 12, known);
    assert_eq!(parse(Slot::Two, known).unwrap().as_str(), "00101");
    assert_eq!(
        parse(Slot::Two, |s| s == "001010").unwrap().as_str(),
        "001010"
    );
    assert_eq!(parse(Slot::Two, |_| true).err(), Some(Error::Unavailable));
    assert!(parse(Slot::One, known).is_err());
    assert!(parse(Slot::Two, |_| false).is_err());
    assert!(resolve(raw, Slot::Two, 10, 19, 12, known).is_err());
}
#[test]
fn truncated_and_malformed_replies_have_no_effect() {
    let good = b"11 19 ipc1 0a02/2 06303031303130\n";
    for n in 0..good.len() {
        assert!(resolve(&good[..n], Slot::Two, 10, 11, 11, known).is_err());
    }
    for i in 0..good.len() {
        let mut b = *good;
        b[i] = 0xff;
        assert!(resolve(&b, Slot::Two, 10, 11, 11, known).is_err());
    }
    for row in [
        "10 any",
        "11 0 ipc1 0a02/2 10303031303130",
        "11 4294967296 ipc1 0a02/2 06303031303130",
        "11 0 ipc1 0a02/2 0730303130313040",
        "11 0 ipc1 0a02/2 06303031303130\n11 repeated",
    ] {
        assert!(resolve(format!("{row}\n").as_bytes(), Slot::Two, 10, 11, 11, known).is_err());
    }
}

#[test]
fn home_and_ready_pair_have_independent_requirements() {
    let mut f = Fixture::new();
    let absent = dual(193)
        .replace("boundary=2", "boundary=3")
        .replace("ps_event=4", "ps_event=0")
        .replace("events=4", "events=3")
        .replace("ps=2", "ps=-1")
        .replace("ps_act=33", "ps_act=-1")
        .replace("ps_ns=4000000", "ps_ns=0");
    f.records[2] = absent.clone() + &dual(195);
    // Both READY. Only SIM2 has the PS registration HOME needs.
    assert!(ready_pair(f.records[2].as_bytes(), 1_000_000, T).is_ok());
    assert!(inspect(&mut f, Slot::One).is_err());
    assert!(inspect(&mut f, Slot::Two).is_ok());
    // An absent peer remains legal for HOME on the registered line only.
    f.records[2] = absent.replace("READY", "CARD_NOT_PRESENT") + &dual(195);
    assert!(ready_pair(f.records[2].as_bytes(), 1_000_000, T).is_err());
    assert!(inspect(&mut f, Slot::Two).is_ok());
}

#[test]
fn only_two_secondary_inspections_share_a_preflight_clock() {
    for (first, last) in [
        (Slot::One, Slot::One),
        (Slot::One, Slot::Two),
        (Slot::Two, Slot::One),
    ] {
        let mut f = Fixture::new();
        let before = inspect(&mut f, first).unwrap();
        let after = inspect(&mut f, last).unwrap();
        assert!(matches!(
            CheckedBegin::second(before, after),
            Err(Error::Stale)
        ));
    }
    for rollback in [false, true] {
        let mut f = Fixture::new();
        let before = inspect(&mut f, Slot::Two).unwrap();
        f.change(Node::Head, "head=10", "head=11");
        if rollback {
            f.now.monotonic_ns -= 1;
            f.now.boottime_ns -= 1;
        } else {
            f.now.boottime_ns += MAX_CLOCK_DRIFT_NS;
        }
        let after = inspect(&mut f, Slot::Two).unwrap();
        assert!(matches!(
            CheckedBegin::second(before, after),
            Err(Error::Expired)
        ));
    }
}

#[test]
fn moving_the_head_does_not_restart_the_original_clock_sample() {
    let mut f = Fixture::new();
    let before = inspect(&mut f, Slot::Two).unwrap();
    f.change(Node::Head, "head=10", "head=11");
    f.now.boottime_ns += MAX_CLOCK_DRIFT_NS - 1;
    let after = inspect(&mut f, Slot::Two).unwrap();
    let checked = CheckedBegin::second(before, after).unwrap();
    f.now.boottime_ns += 1;
    let denied = checked.begin_with(
        &mut f,
        || -> Result<()> { panic!("opened") },
        |_, _| panic!("sent"),
    );
    assert!(matches!(denied, Err(Error::Expired)));
}

/// 24.12., a start with SIM2 alone: dual_v1 and home_v1 as they were 5 s
/// after the start. home_head_v1 was missing for a fault of the module; its
/// line is what the corrected module gives there.
#[test]
fn a_lookup_of_sim2_needs_no_card_in_the_first_slot() {
    let recorded = || {
        let mut f = Fixture::new();
        f.records = [
            STATE.replace("t_first=1 ", "t_first=10022 "),
            "version=1 run_ns=10022286076 control=2 source=10021500000 head=1 continuous=1\n".into(),
            concat!(
                "version=1 run_ns=10022286076 channel=193 boundary=5 card_event=5 cs_event=0 ps_event=0 epoch=3 events=5 status=CARD_NOT_PRESENT cs=-1 ps=-1 cs_act=-1 ps_act=-1 gaps=0 card_ns=11061481768 cs_ns=0 ps_ns=0\n",
                "version=1 run_ns=10022286076 channel=195 boundary=9 card_event=9 cs_event=15 ps_event=16 epoch=3 events=16 status=READY cs=2 ps=2 cs_act=33 ps_act=33 gaps=0 card_ns=11963403076 cs_ns=14399603307 ps_ns=14399603307\n"
            )
            .into(),
            concat!(
                "version=1 run_ns=10022286076 channel=193 epoch=0 card_event=0 serial=0 phase=0 event=0\n",
                "version=1 run_ns=10022286076 channel=195 epoch=3 card_event=9 serial=1 phase=3 event=1\n"
            )
            .into(),
            String::new(),
        ];
        f.now = Clocks {
            boottime_ns: 14_990_000_000,
            monotonic_ns: 14_990_000_000,
        };
        f
    };
    assert!(inspect(&mut recorded(), Slot::Two).is_ok());
    // The empty slot itself has nothing to look up.
    assert!(inspect(&mut recorded(), Slot::One).is_err());
    // A card which is there has to be the one of the request.
    for (from, to) in [
        (
            "channel=195 epoch=3 card_event=9",
            "channel=195 epoch=0 card_event=0",
        ),
        ("channel=195 epoch=3", "channel=195 epoch=2"),
        (
            "channel=193 epoch=0 card_event=0",
            "channel=193 epoch=0 card_event=5",
        ),
        (
            "channel=193 epoch=0 card_event=0",
            "channel=193 epoch=2 card_event=0",
        ),
    ] {
        let mut f = recorded();
        f.change(Node::Home, from, to);
        assert!(inspect(&mut f, Slot::Two).is_err(), "{to}");
    }
    let mut f = Fixture::new();
    f.change(
        Node::Home,
        "channel=193 epoch=1 card_event=3",
        "channel=193 epoch=0 card_event=0",
    );
    assert!(inspect(&mut f, Slot::Two).is_err(), "a ready SIM1 is named");
}
