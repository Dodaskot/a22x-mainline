// SPDX-License-Identifier: MIT
use a22x_sim_observation::*;

const START: u64 = 10_000_000_000;

fn snapshot(events: u64) -> Snapshot {
    Snapshot::parse(format!(
        "version=2 run_ns=9 channel=195 boundary=1 card_event=1 cs_event=2 ps_event=3 epoch=1 events={events} status=READY cs=2 ps=2 cs_act=1 ps_act=33\n"
    ).as_bytes()).unwrap()
}

fn context(delta: u64) -> Context {
    Context {
        binding: Binding {
            slot: Slot::Two,
            generation: 1,
        },
        clocks: Clocks {
            boottime_ns: START + delta,
            monotonic_ns: START + delta,
        },
        radio_on: true,
    }
}

#[test]
fn session_floor_is_inclusive_and_needs_the_entire_confirmed_pair() {
    let e = snapshot(3);
    let mut d = Slot2Domains::default();
    assert!(!d.confirms_signal(e, context(0), START));
    assert!(d.begin(e, context(0)));
    let ps = DomainReply::validated(e, 3, START, START, 2, 33);
    let cs = DomainReply::validated(e, 2, START + 1, START + 2, 2, 1);
    assert!(d.receive(e, context(0), ps));
    assert!(!d.confirms_signal(e, context(0), START));
    assert!(d.receive(e, context(2), cs));
    assert!(!d.confirms_signal(e, context(2), START));
    assert!(d.confirm(e, context(2)));
    assert!(d.confirms_signal(e, context(2), START - 1));
    assert!(d.confirms_signal(e, context(2), START));
    assert!(!d.confirms_signal(e, context(2), START + 1));
    assert!(!d.confirms_signal(e, context(1), START));
    assert!(!d.confirms_signal(snapshot(4), context(3), START));
    let mut wrong = context(3);
    wrong.binding.generation += 1;
    assert!(!d.confirms_signal(e, wrong, START));
    assert!(!d.confirms_signal(
        e,
        Context {
            radio_on: false,
            ..context(3)
        },
        START
    ));
    let mut drift = context(3);
    drift.clocks.boottime_ns += MAX_CLOCK_DRIFT_NS - 1;
    assert!(d.confirms_signal(e, drift, START));
    drift.clocks.boottime_ns += 1;
    assert!(!d.confirms_signal(e, drift, START));
    assert!(d.visible(e, context(3)));
    d.clear();
    assert!(!d.confirms_signal(e, context(3), START));
}

#[test]
fn a_rewritten_or_out_of_order_domain_cannot_supply_signal_evidence() {
    let e = snapshot(3);
    for (time, act) in [(START + 1, 1), (START + 2, 33)] {
        let mut d = Slot2Domains::default();
        let ps = DomainReply::validated(e, 3, START, START + 1, 2, 33);
        let cs = DomainReply::validated(e, 2, time, time, 2, act);
        assert!(d.begin(e, context(0)));
        assert!(d.receive(e, context(1), ps));
        assert!(!d.receive(e, context(2), cs));
        assert!(!d.confirm(e, context(3)));
        assert!(!d.confirms_signal(e, context(3), START));
    }
}
