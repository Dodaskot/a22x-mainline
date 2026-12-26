use super::*;

fn dual_proof(event: u32, cards: [home::Card; 2]) -> PrimaryPair {
    let rows = cards.into_iter().zip([193,195]).map(|(card,channel)|{
        let home::Card {epoch,boundary,card_event,card_ns,..}=card;
        let ps_event=card_event+1;
        let ps_ns=card_ns+100_000;
        format!("version=1 run_ns=1000000 channel={channel} boundary={boundary} card_event={card_event} cs_event=0 ps_event={ps_event} epoch={epoch} events={ps_event} status=READY cs=-1 ps=2 cs_act=-1 ps_act=33 gaps=0 card_ns={card_ns} cs_ns=0 ps_ns={ps_ns}\n")
    }).collect::<String>();
    PrimaryPair::from_dual(event, 1_000_000, 20_000_000, rows.as_bytes()).unwrap()
}

fn owner() -> Pair {
    Pair {
        proof: dual_proof(3, cut().cards),
        owners: [
            Binding {
                slot: Slot::One,
                generation: 7,
            },
            Binding {
                slot: Slot::Two,
                generation: 8,
            },
        ],
        event: 3,
        ps: 2,
        peer: CardKey {
            run_ns: 1_000_000,
            epoch: 9,
            card_event: 12,
        },
        boundary: 11,
    }
}

fn cut() -> home::Cut {
    home::Cut {
        run: 1_000_000,
        source: 2_000_000,
        control: 2,
        head: 10,
        cards: [
            home::Card {
                epoch: 1,
                boundary: 2,
                card_event: 3,
                card_ns: 3_000_000,
                status: 2,
            },
            home::Card {
                epoch: 9,
                boundary: 11,
                card_event: 12,
                card_ns: 6_000_000,
                status: 2,
            },
        ],
        receipts: [home::Receipt {
            serial: 0,
            phase: 0,
            event: 0,
        }; 2],
        ps: 2,
        ps_event: 4,
    }
}

#[test]
fn primary_status_counter_is_not_the_dual_event_or_an_epoch() {
    let mut pair = owner();
    let mut observed = cut();
    observed.cards[0].epoch = 2;
    observed.cards[0].boundary = 5;
    observed.cards[0].card_event = 5;
    observed.ps_event = 6;
    pair.proof = dual_proof(3, observed.cards);
    assert!(pair.accepts(&observed, false, None));
    for i in 0..2 {
        let mut newer = observed;
        newer.cards[i].card_ns += 1;
        assert!(!pair.accepts(&newer, false, None));
        assert!(!pair.accepts(&newer, true, None));
    }
    // Even an accidental equality with an actual card counter does not
    // satisfy the independent status witness captured before Inspect.
    pair.event = 5;
    assert!(!pair.accepts(&observed, false, None));
}

#[test]
fn two_card_cut_rejects_replaced_peer_earlier_query_and_unregistered_ps() {
    let pair = owner();
    let base = cut();
    assert!(pair.accepts(&base, false, None));
    let mut drain = base;
    drain.receipts[0] = home::Receipt {
        serial: 1,
        phase: 3,
        event: 11,
    };
    assert!(pair.accepts(&drain, true, None));
    assert!(!pair.accepts(&drain, false, None));
    for case in 0..12 {
        let mut sample = base;
        match case {
            0 => sample.run += 1,
            1 => sample.cards[0].status = 0,
            2 => sample.cards[0].card_event += 1,
            3 => sample.cards[1].status = 0,
            4 => sample.cards[1].card_event += 1,
            5 => sample.cards[1].boundary += 1,
            6 => sample.cards[1].epoch += 1,
            7 => sample.ps = 6,
            8 => sample.ps_event = 3,
            9 => {
                sample.receipts[1] = home::Receipt {
                    serial: 1,
                    phase: 2,
                    event: 0,
                }
            }
            10 => {
                sample.receipts[0] = home::Receipt {
                    serial: 1,
                    phase: 4,
                    event: 0,
                }
            }
            _ => {
                sample.receipts[0] = home::Receipt {
                    serial: 1,
                    phase: 2,
                    event: 0,
                }
            }
        }
        assert!(!pair.accepts(&sample, false, None), "case {case}");
    }
}

#[test]
fn real_stamp_packet_and_idle_lane_are_required_together() {
    let pair = owner();
    let base = files::Snapshot {
        radio_on: true,
        lane: Some(files::Lane {
            slot: Slot::Two,
            step: 0,
            switches: 3,
            want: 0,
            fail: 0,
            phase: 5,
        }),
        status: files::Status {
            stamps_ms: [Some(1), None, None, None, None],
            state: Some(2),
            registered: Some(12),
            faults: [Some(0); 4],
            pdn: Some(0),
        },
        ..Default::default()
    };
    assert!(pair.healthy(base));
    // A session which the network refused earlier does not stand in the way.
    let mut refused = base;
    refused.lane.as_mut().unwrap().fail = 3;
    assert!(pair.healthy(refused));
    for case in 0..14 {
        let mut s = base;
        match case {
            0..=3 => s.status.faults[case] = Some(1),
            4 => s.status.faults[1] = None,
            5 => s.radio_on = false,
            6 => s.status.state = Some(6),
            7 => s.status.registered = Some(4),
            8 => s.status.stamps_ms[0] = Some(2),
            9 => s.lane = None,
            10 => s.lane.as_mut().unwrap().step = 1,
            11 => s.lane.as_mut().unwrap().step = 2,
            12 => s.lane.as_mut().unwrap().want = 1,
            _ => s.status.registered = None,
        }
        assert!(!pair.healthy(s), "case {case}");
    }
}

/// The home stays with the two cards of its lookup: SIM1 losing or gaining
/// its packet registration (the SIM without data in DSDS) keeps it, a new
/// card, binding or card event of either SIM drops it.
#[test]
fn the_cards_of_a_pair_do_not_depend_on_the_packet_registration() {
    let pair = owner();
    let detached = Pair {
        ps: 6,
        boundary: 15,
        ..pair
    };
    assert!(pair != detached);
    assert_eq!(pair.cards(), detached.cards());
    let replaced = Pair {
        owners: [
            pair.owners[0],
            Binding {
                slot: Slot::Two,
                generation: 9,
            },
        ],
        ..pair
    };
    let other_event = Pair { event: 4, ..pair };
    let other_peer = Pair {
        peer: CardKey {
            card_event: 13,
            ..pair.peer
        },
        ..pair
    };
    for other in [replaced, other_event, other_peer] {
        assert_ne!(pair.cards(), other.cards());
    }
}

fn after_swap() -> (Pair, home::Cut, Completed) {
    let mut before = cut();
    let mut pair = owner();
    before.receipts[0] = home::Receipt {
        serial: 1,
        phase: 3,
        event: 10,
    };
    let old = Completed::resolved(pair.owners[0], pair.event, before).unwrap();
    let mut after = before;
    after.cards[0] = home::Card {
        epoch: 5,
        boundary: 21,
        card_event: 22,
        card_ns: 8_000_000,
        status: 2,
    };
    after.ps_event = 24;
    after.head = 15;
    after.receipts[0] = home::Receipt {
        serial: 1,
        phase: 4,
        event: 0,
    };
    pair.event = 6;
    pair.owners[0].generation = 11;
    pair.proof = dual_proof(pair.event, after.cards);
    (pair, after, old)
}

#[test]
fn a_completed_read_permits_the_new_card_once_without_zeroing_the_counter() {
    let (pair, mut after, old) = after_swap();
    assert!(pair.accepts(&after, false, Some(old)));
    assert!(!pair.accepts(&after, false, None)); // a process restart
    after.receipts[0] = home::Receipt {
        serial: 2,
        phase: 2,
        event: 0,
    };
    assert!(!pair.accepts(&after, false, Some(old)));
    assert!(pair.accepts(&after, true, Some(old)));
    after.head = 16;
    after.receipts[0] = home::Receipt {
        serial: 2,
        phase: 3,
        event: 16,
    };
    assert!(pair.accepts(&after, true, Some(old)));
    let next = Completed::resolved(pair.owners[0], pair.event, after).unwrap();
    after.receipts[0] = home::Receipt {
        serial: 2,
        phase: 4,
        event: 0,
    };
    assert!(!pair.accepts(&after, false, Some(old)));
    assert!(!pair.accepts(&after, false, Some(next)));
}

#[test]
fn a_stale_counter_needs_the_entire_previous_receipt_and_a_fresh_primary_boundary() {
    for case in 0..15 {
        let (mut pair, mut after, mut old) = after_swap();
        match case {
            0 => old.run += 1,
            1 => old.source += 1,
            2 => old.control += 1,
            3 => old.head = after.head + 1,
            4 => old.owner.generation = pair.owners[0].generation,
            5 => old.event = pair.event,
            6 => old.card.epoch = after.cards[0].epoch,
            7 => old.card.card_event = after.cards[0].boundary,
            8 => old.card.card_ns = after.cards[0].card_ns,
            9 => after.receipts[0].serial += 1,
            10 => after.receipts[0].phase = 2,
            11 => after.receipts[0].event = 15,
            12 => after.receipts[1].phase = 2,
            13 => pair.owners[0].slot = Slot::Two,
            _ => after.cards[1].boundary += 1,
        }
        assert!(!pair.accepts(&after, false, Some(old)), "case {case}");
    }
}

#[test]
fn an_uncertain_or_unseen_reply_does_not_authorise_a_later_rebind() {
    for case in 0..7 {
        let mut sample = cut();
        let mut owner = owner();
        sample.receipts[0] = home::Receipt {
            serial: 1,
            phase: 3,
            event: 9,
        };
        match case {
            0 => sample.receipts[0].event = 0,
            1 => sample.receipts[0].event = sample.head + 1,
            2 => sample.receipts[0].serial = 0,
            3 => sample.receipts[0].phase = 2,
            4 => sample.receipts[0].phase = 4,
            5 => owner.owners[0].slot = Slot::Two,
            _ => sample.receipts[0].serial = u64::MAX,
        }
        assert!(Completed::resolved(owner.owners[0], owner.event, sample).is_none());
    }
}
