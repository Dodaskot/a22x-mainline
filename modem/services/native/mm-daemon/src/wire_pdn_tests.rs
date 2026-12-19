use super::*;
use a22x_ims_runtime::iface::{Generation, Link, Plan};
use a22x_n084_io::Binding;

const SIM2: &[u8] = b"version=2 run_ns=41333789012 channel=195 boundary=7 card_event=9 cs_event=10 ps_event=11 epoch=5 events=11 status=READY cs=2 ps=6 cs_act=33 ps_act=33\n";
const OWNER: Binding = Binding {
    slot: Slot::Two,
    generation: 5,
};
const SAMPLE: Sample = Sample {
    generation: Generation {
        run_ns: 41333789012,
        epoch: 5,
        card_event: 9,
    },
    sim_ready: true,
    ps_act: 33,
    ps: 6,
    helper_running: false,
    link: Link::Missing,
};

#[test]
fn card_generation_and_packet_domain_must_be_one_witness() {
    let obs = Observation::parse(SIM2).unwrap();
    assert!(packet_matches(obs, SAMPLE));
    for field in 0..6 {
        let mut s = SAMPLE;
        match field {
            0 => s.generation.card_event += 1,
            1 => s.generation.run_ns += 1,
            2 => s.generation.epoch += 1,
            3 => s.sim_ready = false,
            4 => s.ps_act = 3,
            _ => s.ps = 2,
        }
        assert!(!packet_matches(obs, s));
    }
}

// Empty in-memory sink. Neither an MM output nor a modem reply is generated.
struct Accepted;
impl Port for Accepted {
    fn submit(&mut self, key: Reservation, command: Command<'_>) -> Result<Delivery> {
        assert!(matches!(
            (key.intent.action, command),
            (Action::Define, Command::Ims2Define) | (Action::Activate, Command::Ims2Activate)
        ));
        Ok(Delivery::Written)
    }
    fn next(&mut self, _: u32) -> Result<Option<Row>> {
        panic!("writer cannot supply its own acknowledgement")
    }
}

fn send(machine: &mut Interface, action: Action, now: u64, floor: u32) -> Reservation {
    let intent = machine.issue(OWNER, now, now, SAMPLE, action).unwrap();
    let key = Reservation {
        intent,
        tag: now + 50,
        channel: FileName::Calls1,
        floor,
        deadline_ns: now + 100,
    };
    assert!(machine.submit_pdn(key, now, SAMPLE, &mut Accepted).unwrap() == Delivery::Written);
    key
}

fn read(machine: &mut Interface, key: Reservation, now: u64, raw: &[u8]) -> Option<Outcome> {
    let ring = Ring::parse(raw.to_vec(), crate::wire::events::Kind::Calls).unwrap();
    let mut snapshot = Snapshot { key, ring };
    assert!(matches!(
        snapshot.submit(key, Command::Ims2Define),
        Err(Error::Unsupported)
    ));
    machine
        .poll_pdn(key, now, Some(SAMPLE), &mut snapshot)
        .unwrap()
}

#[test]
fn each_stage_waits_for_a_fresh_verdict_across_unrelated_calls() {
    let mut machine = Interface::new(OWNER).unwrap();
    let d = send(&mut machine, Action::Define, 1, 7);
    assert_eq!(
        read(&mut machine, d, 2, b"7 70 8001020d01030080\n8 80 020203\n"),
        None
    );
    assert_eq!(
        read(
            &mut machine,
            d,
            3,
            b"8 80 020203\n9 90 8001020d01030080\n10 100 020203\n"
        ),
        Some(Outcome::Confirmed)
    );
    machine.complete(d.intent, Outcome::Confirmed).unwrap();
    let a = send(&mut machine, Action::Activate, 4, 10);
    assert_eq!(read(&mut machine, a, 5, b"10 100 020203\n"), None);
    assert_eq!(
        read(
            &mut machine,
            a,
            6,
            b"10 100 020203\n11 110 8001020d04030080\n"
        ),
        Some(Outcome::Confirmed)
    );
    machine.complete(a.intent, Outcome::Confirmed).unwrap();
    let alias = Sample {
        link: Link::Alias,
        ..SAMPLE
    };
    assert_eq!(
        machine.plan(OWNER, 7, Some(alias)).unwrap(),
        Plan::Request(Action::Configure)
    );
}

#[test]
fn ambiguous_calls1_never_authorize_activation() {
    for input in [
        &b"9 90 8001020d01030080\n"[..],
        b"8 80 8001020d010300\n",
        b"8 80 8001020d01030081\n",
        b"6 60 020203\n",
    ] {
        let mut machine = Interface::new(OWNER).unwrap();
        let d = send(&mut machine, Action::Define, 1, 7);
        assert_eq!(read(&mut machine, d, 2, input), Some(Outcome::Unknown));
        machine.complete(d.intent, Outcome::Unknown).unwrap();
        assert_eq!(machine.uncertain(), Some(d.intent));
        assert!(machine
            .issue(OWNER, 2, 3, SAMPLE, Action::Activate)
            .is_err());
    }
}
