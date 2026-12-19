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
    assert!(pair.accepts(&observed, false));
    for i in 0..2 {
        let mut newer = observed;
        newer.cards[i].card_ns += 1;
        assert!(!pair.accepts(&newer, false));
        assert!(!pair.accepts(&newer, true));
    }
    // Even an accidental equality with an actual card counter does not
    // satisfy the independent status witness captured before Inspect.
    pair.event = 5;
    assert!(!pair.accepts(&observed, false));
}

#[test]
fn two_card_cut_rejects_replaced_peer_earlier_query_and_unregistered_ps() {
    let pair = owner();
    let base = cut();
    assert!(pair.accepts(&base, false));
    let mut drain = base;
    drain.receipts[0] = home::Receipt {
        serial: 1,
        phase: 3,
        event: 11,
    };
    assert!(pair.accepts(&drain, true));
    assert!(!pair.accepts(&drain, false));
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
        assert!(!pair.accepts(&sample, false), "case {case}");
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
