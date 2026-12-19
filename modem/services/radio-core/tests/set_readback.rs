use a22x_radio_core::{
    modes::{
        n086::{AuthorizedSet, Boundary, Fault, Sample, Witness, FRESH_NS},
        Modes,
    },
    Binding, Slot,
};

const MS: u64 = 1_000_000;
const START: u64 = 437_200_000_000;
const DELAY: u64 = 520 * MS;
const LATENCY: u64 = 5_300_000;
const A: Witness = Witness {
    owner: Binding {
        slot: Slot::One,
        generation: 21,
    },
    run_ns: 41_333_789_012,
    card_epoch: 2,
    card_event: 7,
};
const B: Witness = Witness {
    owner: Binding {
        slot: Slot::Two,
        generation: 22,
    },
    card_epoch: 4,
    card_event: 15,
    ..A
};

fn record(w: Witness, id: u64, seq: u8, sent: u64, request: Option<u8>, value: i32) -> String {
    let (slot, channel, offset) = if w == A {
        (1, 193, 5_000)
    } else {
        (2, 195, 6_000)
    };
    let (phase, kind, requested, active, received) = if id == 0 {
        (0, 0, 0, 0, 0)
    } else {
        (
            2,
            if request.is_some() { 3 } else { 2 },
            request.unwrap_or_default(),
            sent + offset,
            sent + offset + LATENCY,
        )
    };
    format!("version=1 slot={slot} channel={channel} run_ns={} card_epoch={} card_event={} id={id} seq={seq} phase={phase} type={kind} requested={requested} value={value} sent_ns={sent} active_ns={active} received_ns={received} faults=0\n",w.run_ns,w.card_epoch,w.card_event)
}

fn sample(witness: Witness, line: &str) -> Sample<'_> {
    Sample {
        witness,
        line: line.as_bytes(),
    }
}

fn initial(w: Witness, value: u8, sent: u64, seq: u8) -> Modes {
    let mut modes = Modes::new(w.owner).unwrap();
    let before = record(w, 0, 0, 0, None, -1);
    let response = record(w, 1, seq, sent, None, value.into());
    modes
        .observe_n086(
            sample(w, &before),
            sample(w, &response),
            sent + 6 * MS,
            Boundary::InitialOrGet,
        )
        .result
        .unwrap();
    modes
}

fn approval(w: Witness, serial: u64, base_id: u64, expected: u8, sent: u64) -> AuthorizedSet {
    AuthorizedSet {
        witness: w,
        serial,
        base_id,
        expected,
        requested: if expected == 75 { 11 } else { 75 },
        approved_ns: sent - MS,
    }
}

// A line in the synthetic history. No operation leaves the test.
struct Sim {
    w: Witness,
    modes: Modes,
    id: u64,
    line: String,
}

impl Sim {
    fn new(w: Witness) -> Self {
        Self {
            w,
            modes: Modes::new(w.owner).unwrap(),
            id: 0,
            line: record(w, 0, 0, 0, None, -1),
        }
    }

    fn get(&mut self, sent: u64, seq: u8, value: u8, verifying: Option<u64>) {
        self.id += 1;
        let next = record(self.w, self.id, seq, sent, None, value.into());
        let before = sample(self.w, &self.line);
        let after = sample(self.w, &next);
        let now = sent + 6 * MS;
        if let Some(serial) = verifying {
            let verified = self
                .modes
                .verify_set_n086(serial, before, after, now)
                .unwrap();
            assert_eq!(verified.set.record.value, Some(32768));
            assert_eq!(verified.after.record.id, self.id);
            assert_eq!(verified.after.record.seq, seq);
            assert_eq!(
                self.modes.get_receipt_n086(self.w.owner, now),
                Some(verified.after)
            );
            assert_eq!(
                self.modes.verify_set_n086(serial, before, after, now),
                Err(Fault::Replay)
            );
        } else {
            self.modes
                .observe_n086(before, after, now, Boundary::InitialOrGet)
                .result
                .unwrap();
        }
        assert_eq!(
            self.modes.current(),
            if value == 75 { (30, 0) } else { (14, 0) }
        );
        self.line = next;
    }

    fn ack(&mut self, sent: u64, seq: u8, serial: u64, from: u8) {
        let op = approval(self.w, serial, self.id, from, sent);
        self.id += 1;
        self.line = record(self.w, self.id, seq, sent, Some(op.requested), 32768);
        let pending = self
            .modes
            .observe_set_n086(op, sample(self.w, &self.line), sent + 6 * MS)
            .unwrap();
        assert_eq!(pending.record.faults, 0);
        assert_eq!(self.modes.current(), (0, 0));
        assert!(self
            .modes
            .get_receipt_n086(self.w.owner, sent + 6 * MS)
            .is_none());
    }
}

fn transfer(old: &mut Sim, new: &mut Sim, t: u64, serial: u64) {
    // The owner reads both slots after each ACK, always previous slot first.
    old.get(t, 67, 75, None);
    new.get(t + DELAY, 26, 11, None);
    old.ack(t + 2 * DELAY, 83, serial, 75);
    old.get(t + 3 * DELAY, 9, 11, Some(serial));
    new.get(t + 4 * DELAY, 179, 11, None);
    assert_eq!(
        [old.modes.current(), new.modes.current()],
        [(14, 0), (14, 0)]
    );
    new.ack(t + 5 * DELAY, 254, serial, 11);
    old.get(t + 6 * DELAY, 53, 11, None);
    new.get(t + 7 * DELAY, 0, 75, Some(serial));
    assert_eq!(
        [old.modes.current(), new.modes.current()],
        [(14, 0), (30, 0)]
    );
}

#[test]
fn independent_get_set_get_receipts_for_both_handover_directions() {
    let (mut one, mut two) = (Sim::new(A), Sim::new(B));
    transfer(&mut one, &mut two, START, 41);
    transfer(&mut two, &mut one, START + 8 * DELAY, 42);
    assert_eq!([one.id, two.id], [8, 8]);
    println!("synthetic 1 -> 2 -> 1, each 6 GET and 2 SET, initial seq 67/26, active +5/6 us, reply +5.3 ms, interval 520 ms, faults 0");
}

#[test]
fn rejects_stale_get_invalid_owner_and_unsanctioned_change() {
    let t = START + DELAY;
    let ack = record(A, 2, 31, t, Some(11), 32768);
    let op = || approval(A, 1, 1, 75, t);
    for invalid in [
        AuthorizedSet { serial: 0, ..op() },
        AuthorizedSet { base_id: 2, ..op() },
        AuthorizedSet { witness: B, ..op() },
        AuthorizedSet {
            expected: 11,
            ..op()
        },
        AuthorizedSet {
            requested: 75,
            ..op()
        },
        AuthorizedSet {
            requested: 3,
            ..op()
        },
        AuthorizedSet {
            approved_ns: START,
            ..op()
        },
        AuthorizedSet {
            approved_ns: t + 1,
            ..op()
        },
    ] {
        let mut m = initial(A, 75, START, 67);
        assert!(m
            .observe_set_n086(invalid, sample(A, &ack), t + 6 * MS)
            .is_err());
        assert_eq!(m.current(), (0, 0));
        assert!(m
            .observe_set_n086(op(), sample(A, &ack), t + 6 * MS)
            .is_err());
    }
    let mut m = initial(A, 75, START, 67);
    assert_eq!(
        m.observe_set_n086(op(), sample(A, &ack), START + FRESH_NS + 1),
        Err(Fault::Expired)
    );
    assert_eq!(m.current(), (0, 0));
}

#[test]
fn wrong_ack_sequence_or_final_mismatch_cannot_confirm_a_change() {
    let t = START + DELAY;
    let ack = record(A, 2, 31, t, Some(11), 32768);
    let after = record(A, 3, 5, t + DELAY, None, 11);
    for bad in [
        ack.replace("faults=0", "faults=1"),
        ack.replace("value=32768", "value=0"),
        ack.replace("requested=11", "requested=75"),
        ack.replace("id=2", "id=3"),
        ack.replace("phase=2", "phase=5")
            .replace("value=32768", "value=-1"),
    ] {
        let mut m = initial(A, 75, START, 67);
        assert!(m
            .observe_set_n086(approval(A, 1, 1, 75, t), sample(A, &bad), t + 6 * MS)
            .is_err());
        assert_eq!(m.current(), (0, 0));
    }
    let now = t + DELAY + 6 * MS;
    for (serial, seen, reply, error) in [
        (2, ack.clone(), after.clone(), Fault::Authorization),
        (
            1,
            ack.replace("seq=31", "seq=30"),
            after.clone(),
            Fault::NotSetAck,
        ),
        (
            1,
            ack.clone(),
            after.replace("faults=0", "faults=1"),
            Fault::FaultsChanged,
        ),
        (
            1,
            ack.clone(),
            after.replace("id=3", "id=4"),
            Fault::Identifier,
        ),
        (
            1,
            ack.clone(),
            after.replace("value=11", "value=75"),
            Fault::SetMismatch,
        ),
    ] {
        let mut m = initial(A, 75, START, 67);
        m.observe_set_n086(approval(A, 1, 1, 75, t), sample(A, &ack), t + 6 * MS)
            .unwrap();
        assert_eq!(
            m.verify_set_n086(serial, sample(A, &seen), sample(A, &reply), now),
            Err(error)
        );
        assert_eq!(
            m.current(),
            if error == Fault::SetMismatch {
                (30, 0)
            } else {
                (0, 0)
            }
        );
        assert_eq!(
            m.verify_set_n086(1, sample(A, &ack), sample(A, &after), now),
            Err(Fault::Replay)
        );
    }
}

#[test]
fn a_previous_reply_after_idle_is_only_a_boundary_for_an_authorized_fresh_get() {
    let before = record(B, 7, 26, START, None, 75);
    let now = START + FRESH_NS + DELAY;
    let after = record(B, 8, 189, now, None, 11);
    for policy in [Boundary::InitialOrGet, Boundary::AuthorizedExpiredGet] {
        let mut m = Modes::new(B.owner).unwrap();
        let update = m.observe_n086(sample(B, &before), sample(B, &after), now + 6 * MS, policy);
        if policy == Boundary::InitialOrGet {
            assert_eq!(update.result, Err(Fault::Expired));
        } else {
            assert_eq!(update.result.unwrap().pair, (14, 0));
            assert_eq!(
                m.get_receipt_n086(B.owner, now + 6 * MS).unwrap().record.id,
                8
            );
        }
    }
}

#[test]
fn pending_ack_is_fenced_by_loss_clock_and_serial() {
    let t = START + DELAY;
    let ack = record(A, 2, 31, t, Some(11), 32768);
    let response = record(A, 3, 5, t + DELAY, None, 11);
    for lose in [true, false] {
        let mut m = initial(A, 75, START, 67);
        m.observe_set_n086(approval(A, 41, 1, 75, t), sample(A, &ack), t + 6 * MS)
            .unwrap();
        if lose {
            let _ = m.invalidate_n086();
        } else {
            let _ = m.expire_n086(t + FRESH_NS + 1);
        }
        assert_eq!(
            m.verify_set_n086(
                41,
                sample(A, &ack),
                sample(A, &response),
                t + DELAY + 6 * MS
            ),
            Err(Fault::Replay)
        );
        assert_eq!(m.current(), (0, 0));
    }
    let mut sim = Sim::new(A);
    sim.get(START, 67, 75, None);
    sim.ack(t, 31, 41, 75);
    sim.get(t + DELAY, 5, 11, Some(41));
    let now = t + 2 * DELAY;
    let reverse = record(A, 4, 27, now, Some(75), 32768);
    assert_eq!(
        sim.modes.observe_set_n086(
            approval(A, 41, 3, 11, now),
            sample(A, &reverse),
            now + 6 * MS
        ),
        Err(Fault::Authorization)
    );
}

#[test]
fn a_consistent_nonzero_fault_counter_is_not_a_handover_proof() {
    let t = START + DELAY;
    let mut modes = Modes::new(A.owner).unwrap();
    let previous = record(A, 8, 66, START, None, 75).replace("faults=0", "faults=1");
    let reply = record(A, 9, 67, t, None, 75).replace("faults=0", "faults=1");
    modes
        .observe_n086(
            sample(A, &previous),
            sample(A, &reply),
            t + 6 * MS,
            Boundary::InitialOrGet,
        )
        .result
        .unwrap();
    assert!(modes.get_receipt_n086(A.owner, t + 6 * MS).is_none());
    let ack = record(A, 10, 71, t + DELAY, Some(11), 32768).replace("faults=0", "faults=1");
    assert_eq!(
        modes.observe_set_n086(
            approval(A, 41, 9, 75, t + DELAY),
            sample(A, &ack),
            t + DELAY + 6 * MS
        ),
        Err(Fault::FaultsChanged)
    );
}
