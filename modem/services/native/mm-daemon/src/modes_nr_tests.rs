// SPDX-License-Identifier: GPL-2.0-or-later
use super::*;

fn blank(i: usize) -> Record {
    let line = format!(
        "version=1 slot={} channel={} run_ns=17 card_epoch={} card_event=3 id=0 seq=0 phase=0 type=0 requested=0 value=-1 sent_ns=0 active_ns=0 received_ns=0 faults=0\n",
        i + 1, 193 + 2 * i, i + 1
    );
    Record::parse(line.as_bytes()).unwrap()
}

fn experiment(slot: Slot) -> (Pending, [Record; 2]) {
    let base = [0, 1].map(blank);
    let mut pair = base;
    let i = slot as usize;
    pair[i] = Record {
        id: 1,
        kind: Kind::Get,
        phase: Phase::Reply,
        sent_ns: 22,
        active_ns: 23,
        received_ns: 24,
        seq: 4,
        value: Some(0),
        ..base[i]
    };
    (
        Pending {
            base,
            slot,
            start: 20,
            deadline: 23 + FRESH_NS,
        },
        pair,
    )
}

#[test]
fn separate_nr_policy_get_accepts_only_the_three_stock_values() {
    for slot in Slot::ALL {
        let (sent, mut pair) = experiment(slot);
        let i = slot as usize;
        assert_eq!(sent.check(sent.base, 20), State::Wait);
        for value in 0..=255 {
            pair[i].value = Some(value);
            let want = match value {
                0 => State::Done("SA+NSA"),
                1 => State::Done("NSA"),
                2 => State::Done("SA"),
                _ => State::Reject,
            };
            assert_eq!(sent.check(pair, 24), want);
        }
    }
}

#[test]
fn nr_policy_has_no_renewal_and_cannot_reuse_a_network_receipt() {
    for slot in Slot::ALL {
        let (sent, mut pair) = experiment(slot);
        let i = slot as usize;
        let peer = Slot::ALL[1 - i];
        assert!(clean(slot, sent.base, sent.base));
        assert!(clean(peer, sent.base, pair));
        assert!(!clean(slot, sent.base, pair));
        pair[1 - i].card_event += 1;
        assert!(!clean(peer, sent.base, pair));
        assert_eq!(sent.check(pair, 24), State::Reject);
        let mut observer = Observer {
            tried: [Some(17); 2],
            pending: Some(sent),
        };
        assert!(observer.pending());
        observer.cancel();
        assert!(!observer.pending());
        assert_eq!(observer.tried, [Some(17); 2]);
    }
}

#[test]
fn nr_query_rejects_mismatched_clocks_cards_failures_and_extra_handoffs() {
    for slot in Slot::ALL {
        let (sent, mut pair) = experiment(slot);
        let i = slot as usize;
        let r = pair[i];
        assert_eq!(sent.check(pair, 22 + FRESH_NS), State::Done("SA+NSA"));
        for now in [19, 20, 23, 23 + FRESH_NS, 24 + FRESH_NS] {
            assert_eq!(sent.check(pair, now), State::Reject);
        }
        for bad in [
            Record {
                kind: Kind::Set,
                ..r
            },
            Record { id: 2, ..r },
            Record { run_ns: 16, ..r },
            Record { card_event: 1, ..r },
            Record { card_epoch: 7, ..r },
            Record {
                slot: Slot::ALL[1 - i],
                ..r
            },
            Record { sent_ns: 19, ..r },
            Record { active_ns: 21, ..r },
            Record {
                received_ns: 23,
                ..r
            },
            Record { faults: 1, ..r },
            Record {
                phase: Phase::Expired,
                value: None,
                ..r
            },
            Record { value: None, ..r },
        ] {
            pair[i] = bad;
            assert_eq!(sent.check(pair, 24), State::Reject);
        }
    }
}
