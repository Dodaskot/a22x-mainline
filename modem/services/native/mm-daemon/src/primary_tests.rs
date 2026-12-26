//! Synthetic inputs exercise the same HOME reader, owner and plan as R1.
//! No bus, device, service or network is opened here.
use super::*;
use a22x_telephony::subscription::LineState;

#[path = "primary_apn_tests.rs"]
mod explicit;
#[path = "primary_effect_tests.rs"]
mod profile_effects;
#[path = "profile_home_transient.rs"]
mod transient;

const OWNER: Binding = Binding {
    slot: Slot::One,
    generation: 7,
};
const RUN: u64 = 1_000_000;
const NOW: u64 = 4_000_000_000;
const STEP: u64 = 150_000_000;
const INPUTS: primary::Inputs<'static> = primary::Inputs {
    data: primary::File::Bytes(br#"{"data_profiles_v1":{"00101":["ipv4v6","Data.test"]}}"#),
    initial: primary::File::Missing,
    mbpi: b"<r/>",
    android: b"<apns/>",
    override_exists: false,
};

fn sample(secondary: &profile::Service) -> Sample<'_> {
    Sample {
        proof: None,
        key: Key {
            owner: OWNER,
            run_ns: RUN,
            card_event: 3,
        },
        epoch: 11,
        radio: sim::Radio {
            status: LineState::Home,
            unlock: 1,
            registration: 1,
            access: 1 << 14,
            packet: 2,
            circuit: true,
            quality: (0, false),
            modem_state: None,
        },
        exposed: true,
        idle: primary::Idle {
            owns_bus_name: true,
            radio_on: true,
            data_enabled: true,
            no_call: true,
            ims_voice_free: true,
            ims_unregistered: false,
            ims_not_stopping: true,
            voice_idle: true,
            outbox_empty: true,
            mms_idle: true,
            no_ussd: true,
            no_ussi: true,
            ussd_state: 1,
            allowed_modes: 0,
        },
        legacy: None,
        session: false,
        inputs: INPUTS,
        control: None,
        secondary,
    }
}

fn now(t: u64) -> Clocks {
    Clocks {
        boottime_ns: t,
        monotonic_ns: t - 1_000_000_000,
    }
}

struct Synthetic {
    t: u64,
    phase: u8,
    serial: u64,
    primary_event: u64,
    peer_event: u64,
    correct_channel: bool,
    admitted: bool,
}
impl Default for Synthetic {
    fn default() -> Self {
        Self {
            t: NOW,
            phase: 0,
            serial: 0,
            primary_event: 3,
            peer_event: 3,
            correct_channel: true,
            admitted: true,
        }
    }
}

impl home::Source for Synthetic {
    fn read(&mut self, node: home::Node, buf: &mut [u8]) -> home::Result<usize> {
        let dual = |ch, card: u64| {
            let ps = card + 1;
            format!("version=1 run_ns={RUN} channel={ch} boundary=2 card_event={card} cs_event=0 ps_event={ps} epoch=1 events={ps} status=READY cs=-1 ps=2 cs_act=-1 ps_act=33 gaps=0 card_ns=3000000 cs_ns=0 ps_ns=4000000\n")
        };
        let done = self.phase == 3;
        let raw = match node {
            home::Node::State => "t_first=1 error=0 finished=0 blocked=0 stop=0 misc=0xab\n".to_string(),
            home::Node::Head => format!("version=1 run_ns={RUN} control=2 source=2000000 head={} continuous=1\n",if done {11} else {10}),
            home::Node::Dual => dual(193,self.primary_event) + &dual(195,self.peer_event),
            home::Node::Home => format!("version=1 run_ns={RUN} channel=193 epoch=1 card_event={} serial={} phase={} event={}\nversion=1 run_ns={RUN} channel=195 epoch=1 card_event={} serial=0 phase=0 event=0\n",self.primary_event,self.serial,self.phase,if done {11} else {0},self.peer_event),
            home::Node::Sec => format!("10 opaque\n11 19 ipc{} 0a02/2 06303031303130\n",u8::from(!self.correct_channel)),
        };
        buf.get_mut(..raw.len())
            .ok_or(home::Error::Invalid)?
            .copy_from_slice(raw.as_bytes());
        Ok(raw.len())
    }
    fn clocks(&self) -> Clocks {
        now(self.t)
    }
    fn current(&self, cut: &home::Cut) -> bool {
        self.admitted
            && cut.run == RUN
            && cut.cards[0].card_event == self.primary_event
            && cut.cards[1].card_event == 3
    }
}

fn no_write(_: Effect<'_>) -> Outcome {
    panic!("unexpected write")
}

#[test]
fn primary_status_three_and_dual_five_reach_a_single_checked_home_result() {
    let mut p = Primary::default();
    p.bind(OWNER, RUN, 3).unwrap();
    let secondary = profile::Service::new(true);
    let mut data = Synthetic {
        primary_event: 5,
        ..Default::default()
    };
    let mut raw = [0; 1600];
    let n = home::Source::read(&mut data, home::Node::Dual, &mut raw).unwrap();
    let proof = sim::PrimaryPair::from_dual(3, RUN, now(NOW).monotonic_ns, &raw[..n]).unwrap();
    let frame = || Sample {
        proof: Some(proof),
        ..sample(&secondary)
    };
    let check = home::inspect(&mut data, Slot::One).unwrap();
    assert!(frame().key.matches(&check.cut(), Some(proof)));
    assert!(!frame().key.matches(&check.cut(), None));
    let mut submitted = 0;
    for step in 0..4 {
        let t = now(data.t);
        if let Some(ticket) = p.plan(frame(), t).unwrap() {
            assert_eq!(ticket.begin(), step == 1);
            p.finish(ticket, t, frame(), &mut data, |action| {
                let Effect::HomeBegin(words) = action else {
                    panic!("unexpected action")
                };
                submitted += 1;
                assert_eq!(u64::from_le_bytes(words[88..96].try_into().unwrap()), 5);
                let until = t.boottime_ns + home::MAX_CLOCK_DRIFT_NS;
                assert_eq!(home::submission_deadline(words, t.boottime_ns - 1), None);
                assert_eq!(home::submission_deadline(words, t.boottime_ns), Some(until));
                assert_eq!(home::submission_deadline(words, until - 1), Some(until));
                assert_eq!(home::submission_deadline(words, until), None);
                let mut changed = *words;
                changed[56] ^= 1;
                assert_eq!(home::submission_deadline(&changed, t.boottime_ns), None);
                Outcome::Confirmed
            })
            .unwrap();
        }
        if step == 1 {
            assert!(p.reading());
            data.phase = 3;
            data.serial = 1;
        }
        data.t += STEP;
    }
    assert_eq!(submitted, 1);
    assert_eq!(p.confirmed_home(OWNER).unwrap().as_str(), "00101");
}

#[test]
fn primary_ticket_reaches_only_the_test_home_descriptor() {
    use a22x_n084_io::{Command, Delivery, Io};
    use std::{
        fs::OpenOptions,
        io::Read,
        os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    };
    let root = std::env::temp_dir().join(format!("primary-home-{}", std::process::id()));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&root)
        .unwrap();
    let create = |name: &str, mode| {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(root.join(name))
            .unwrap()
    };
    let calls = create("test-calls", 0o600);
    let mut observation = create("test-home", 0o200);
    let mut io = Io::new(create("test-lock", 0o600), calls).unwrap();
    io.bind(OWNER).unwrap();
    let (mut p, second, mut data) = inspect();
    let t = now(data.t);
    let ticket = p.plan(sample(&second), t).unwrap().unwrap();
    let mut expected = None;
    p.finish(ticket, t, sample(&second), &mut data, |intent| {
        let Effect::HomeBegin(packet) = intent else {
            panic!("unexpected effect")
        };
        let fd = OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
            .open(root.join("test-home"))
            .unwrap();
        assert_eq!(
            io.submit_on(
                ticket.owner(),
                42,
                t.boottime_ns,
                t.boottime_ns + 100_000_000,
                fd,
                Command::HomeBegin(packet)
            ),
            Ok(Delivery::Written)
        );
        expected = Some(*packet);
        Outcome::Confirmed
    })
    .unwrap();
    let mut written = Vec::new();
    observation.read_to_end(&mut written).unwrap();
    assert_eq!(written, expected.unwrap());
    assert_eq!(written.len(), 168);
    assert_eq!(std::fs::metadata(root.join("test-calls")).unwrap().len(), 0);
    assert!(p.reading() && !p.uncertain() && p.apn(OWNER).is_none());
    data.t += 4_500_000_000;
    assert!(step(&mut p, &second, &mut data).is_err());
    assert!(p.uncertain() && p.apn(OWNER).is_none());
}

#[test]
fn suspending_an_unsent_inspection_permits_a_fresh_inspection_after_the_pause() {
    let (mut p, peer, data) = inspect();
    p.suspend();
    assert!(p.held && !p.preparing_begin());
    assert!(p.plan(sample(&peer), now(data.t)).unwrap().is_none());
    assert!(p
        .plan(sample(&peer), now(data.t + 999_999_999))
        .unwrap()
        .is_none());
    let next = p.plan(sample(&peer), now(data.t + 1_000_000_000)).unwrap();
    assert!(
        matches!(next.map(|t| t.step), Some(Step::Home(t)) if t.effect() == sim::Effect::Inspect)
    );
    assert!(!p.begun && !p.reading() && !p.uncertain());
}

#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
fn suspending_an_unsent_inspection_cannot_keep_the_card_file_result_out() {
    let (mut p, peer, mut data) = inspect();
    let home = profile::Home::new("00101").unwrap();
    p.card_home(OWNER, home);
    assert!(p.take_card_home().is_none());
    p.suspend();
    assert!(p.take_card_home() == Some(home));
    assert!(!p.recovered_for(OWNER, RUN, 3));
    step(&mut p, &peer, &mut data).unwrap();
    assert!(p.recovered_for(OWNER, RUN, 3));
    assert!(!p.begun && !p.reading() && p.pending.is_none());
}

#[test]
fn rejected_handoff_is_held_even_if_ports_recover() {
    let (mut p, second, mut data) = inspect();
    assert!(p.preparing_begin());
    p.defer_begin();
    assert!(p.preparing_begin());
    begin(&mut p, &second, &mut data, Outcome::Rejected).unwrap();
    assert!(p.held && !p.reading() && !p.uncertain());
    for _ in 0..8 {
        step(&mut p, &second, &mut data).unwrap();
        assert!(p.apn(OWNER).is_none());
    }
}

#[test]
fn unavailable_idle_gates_do_not_mint_primary_ticket() {
    for case in 0..6 {
        let mut p = Primary::default();
        p.bind(OWNER, RUN, 3).unwrap();
        let second = profile::Service::new(true);
        let mut s = sample(&second);
        match case {
            0 => s.idle.owns_bus_name = false,
            1 => s.idle.mms_idle = false,
            2 => s.radio.packet = 1,
            3 => s.idle.no_ussd = false,
            4 => s.idle.radio_on = false,
            _ => s.exposed = false,
        }
        assert!(p.plan(s, now(NOW)).unwrap().is_none(), "case {case}");
        assert!(p.pending.is_none() && !p.reading() && p.apn(OWNER).is_none());
    }
}

fn inspect() -> (Primary, profile::Service, Synthetic) {
    let mut p = Primary::default();
    let secondary = profile::Service::new(true);
    p.bind(OWNER, RUN, 3).unwrap();
    let mut data = Synthetic::default();
    let ticket = p
        .plan(sample(&secondary), now(data.t))
        .unwrap()
        .expect("Inspect");
    assert!(!ticket.mutating());
    p.finish(ticket, now(data.t), sample(&secondary), &mut data, no_write)
        .unwrap();
    assert!(p.inspected && !p.reading());
    data.t += STEP;
    (p, secondary, data)
}

fn begin(
    p: &mut Primary,
    secondary: &profile::Service,
    data: &mut Synthetic,
    output: Outcome,
) -> Result<()> {
    let ticket = p.plan(sample(secondary), now(data.t))?.expect("Begin");
    assert!(ticket.begin());
    assert_eq!(ticket.owner(), OWNER);
    let mut calls = 0;
    let result = p.finish(ticket, now(data.t), sample(secondary), data, |effect| {
        calls += 1;
        let Effect::HomeBegin(packet) = effect else {
            panic!("unapproved effect")
        };
        let expected = [
            1u64,
            193,
            RUN,
            2_000_000,
            2,
            10,
            NOW + STEP,
            NOW + STEP + 100_000_000,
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
            packet.as_slice(),
            expected
                .into_iter()
                .flat_map(u64::to_le_bytes)
                .collect::<Vec<_>>()
        );
        output
    });
    assert_eq!(calls, 1);
    assert_eq!(
        p.finish(ticket, now(data.t), sample(secondary), data, no_write),
        Err(Error::Stale)
    );
    result
}

fn step(p: &mut Primary, secondary: &profile::Service, data: &mut Synthetic) -> Result<()> {
    data.t += STEP;
    if let Some(t) = p.plan(sample(secondary), now(data.t))? {
        assert!(!t.mutating());
        p.finish(t, now(data.t), sample(secondary), data, no_write)?;
    }
    Ok(())
}

fn resolved() -> (Primary, profile::Service, Synthetic) {
    let (mut p, second, mut data) = inspect();
    begin(&mut p, &second, &mut data, Outcome::Confirmed).unwrap();
    data.serial = 1;
    data.phase = 3;
    step(&mut p, &second, &mut data).unwrap();
    step(&mut p, &second, &mut data).unwrap();
    assert_eq!(p.confirmed_home(OWNER).unwrap().as_str(), "00101");
    (p, second, data)
}

#[test]
fn primary_home_survives_manual_override_but_automatic_selection_does_not() {
    let (mut p, second, mut data) = resolved();
    let xml = br#"<apns><apn mcc="001" mnc="01" apn="data.test" type="default,supl"/></apns>"#;
    for changed in [
        primary::Inputs {
            override_exists: true,
            ..INPUTS
        },
        primary::Inputs {
            data: primary::File::Missing,
            android: xml,
            ..INPUTS
        },
        primary::Inputs {
            data: primary::File::Invalid,
            android: xml,
            ..INPUTS
        },
        primary::Inputs {
            data: primary::File::Bytes(br#"{"data_profiles_v1":{"00101":null}}"#),
            android: xml,
            ..INPUTS
        },
    ] {
        assert!(p.checked(OWNER, RUN, INPUTS, true).is_some());
        assert!(p.checked(OWNER, RUN, changed, true).is_none());
        data.t += STEP;
        let mut view = sample(&second);
        view.inputs = changed;
        assert!(p.plan(view, now(data.t)).unwrap().is_none());
        assert!(p.apn(OWNER).is_none());
        assert_eq!(p.confirmed_home(OWNER).unwrap().as_str(), "00101");
        step(&mut p, &second, &mut data).unwrap();
    }
}

#[test]
fn no_state_of_sim1_changes_the_modes_or_the_registration_of_sim2() {
    let (mut p, second, mut data) = resolved();
    let current=profile::Observation::parse(b"version=2 run_ns=1000000 channel=195 boundary=1 card_event=3 cs_event=4 ps_event=5 epoch=1 events=5 status=READY cs=2 ps=2 cs_act=3 ps_act=3\n").unwrap();
    let own = |modes, clear| {
        let mut s = Snapshot {
            current,
            evidence: profile::Evidence::default(),
        };
        s.evidence.legacy.allowed_modes = modes;
        s.evidence.legacy.ims_unregistered = clear;
        s.evidence.primary_query_done = true;
        s
    };
    let kept = |p: &Primary| {
        for modes in [0, 2, 6, 8, 14, 30] {
            for clear in [false, true] {
                let seen = p.project(own(modes, clear)).evidence.legacy;
                assert_eq!((seen.allowed_modes, seen.ims_unregistered), (modes, clear));
            }
        }
    };
    for (modes, clear) in [(0, false), (2, true), (6, false), (8, true), (30, false)] {
        data.t += STEP;
        let mut view = sample(&second);
        view.idle.allowed_modes = modes;
        view.idle.ims_unregistered = clear;
        assert!(p.plan(view, now(data.t)).unwrap().is_none());
        kept(&p);
    }
    // The card is taken out: nothing of SIM1 is left to wait for.
    p.interrupt(OWNER).unwrap();
    kept(&p);
    assert!(p.project(own(30, true)).evidence.primary_query_done);
}

#[test]
fn one_begin_then_pending_then_exact_home_selects_only_local_policy() {
    let (mut p, second, mut data) = inspect();
    begin(&mut p, &second, &mut data, Outcome::Confirmed).unwrap();
    assert!(p.reading() && p.apn(OWNER).is_none());
    assert!(p.confirmed_home(OWNER).is_none());
    data.serial = 1;
    data.phase = 2;
    step(&mut p, &second, &mut data).unwrap();
    assert!(p.reading() && p.apn(OWNER).is_none());
    data.phase = 3;
    step(&mut p, &second, &mut data).unwrap();
    assert!(!p.reading() && !p.uncertain());
    assert_eq!(
        p.reader
            .line(Slot::One)
            .unwrap()
            .identity
            .home
            .unwrap()
            .as_str(),
        "00101"
    );
    for _ in 0..5 {
        step(&mut p, &second, &mut data).unwrap()
    }
    assert_eq!(p.confirmed_home(OWNER).unwrap().as_str(), "00101");
    assert!(p
        .confirmed_home(Binding {
            generation: 8,
            ..OWNER
        })
        .is_none());
    assert!(p
        .confirmed_home(Binding {
            slot: Slot::Two,
            ..OWNER
        })
        .is_none());
    assert_eq!(
        p.checked(OWNER, RUN, INPUTS, true).unwrap().fields().1,
        "data.test"
    );
    assert!(p.checked(OWNER, RUN + 1, INPUTS, true).is_none());
    assert!(p.checked(OWNER, RUN, INPUTS, false).is_none());
    let other = Binding {
        generation: 8,
        ..OWNER
    };
    assert!(p.apn(other).is_none());
    assert!(p
        .apn(Binding {
            slot: Slot::Two,
            ..OWNER
        })
        .is_none());
    p.interrupt(OWNER).unwrap();
    assert!(p.confirmed_home(OWNER).is_none());
    assert!(p.apn(OWNER).is_none());
    p.bind(other, RUN, 4).unwrap();
    assert!(p.apn(other).is_none());
}

#[test]
fn unknown_begin_is_terminal_and_cannot_rearm_on_interrupt() {
    let (mut p, second, mut data) = inspect();
    assert_eq!(
        begin(&mut p, &second, &mut data, Outcome::Unknown),
        Err(Error::Aborted)
    );
    assert!(p.uncertain());
    assert_eq!(step(&mut p, &second, &mut data), Err(Error::Aborted));
    p.interrupt(OWNER).unwrap();
    assert_eq!(
        p.bind(
            Binding {
                generation: 8,
                ..OWNER
            },
            RUN,
            4
        ),
        Err(Error::InProgress)
    );
}

#[test]
fn stale_observations_and_unrelated_sec_cannot_acknowledge_written_begin() {
    for case in 0..6 {
        let (mut p, second, mut data) = inspect();
        begin(&mut p, &second, &mut data, Outcome::Confirmed).unwrap();
        data.phase = 3;
        data.serial = 1;
        match case {
            0 => data.serial = 2,
            1 => data.peer_event = 5,
            2 => data.correct_channel = false,
            3 => data.admitted = false,
            4 => data.t += 4_500_000_000,
            _ => data.phase = 4,
        }
        if matches!(case, 1 | 3) {
            // An owner that has not seen the newest registration yet, or that
            // still knows the earlier card of SIM2, gets no answer. But the
            // request itself only ends at its deadline.
            step(&mut p, &second, &mut data).unwrap();
            assert!(!p.uncertain() && p.apn(OWNER).is_none());
            data.t += 4_500_000_000;
        }
        assert!(step(&mut p, &second, &mut data).is_err(), "case {case}");
        assert!(p.uncertain() && p.apn(OWNER).is_none(), "case {case}");
        assert!(step(&mut p, &second, &mut data).is_err());
    }
}

#[test]
fn stale_second_view_cannot_spend_ticket() {
    for case in 0..5 {
        let (mut p, second, mut data) = inspect();
        let ticket = p.plan(sample(&second), now(data.t)).unwrap().unwrap();
        assert!(ticket.begin());
        let mut frame = sample(&second);
        match case {
            0 => frame.key.owner.generation += 1,
            1 => frame.key.card_event += 1,
            2 => frame.key.run_ns += 1,
            3 => frame.epoch += 1,
            _ => data.admitted = false,
        }
        let result = p.finish(ticket, now(data.t), frame, &mut data, no_write);
        assert!(result.is_err() || p.held && !p.reading());
        assert!(p.apn(OWNER).is_none());
        assert_eq!(
            p.finish(ticket, now(data.t), sample(&second), &mut data, no_write),
            Err(Error::Stale)
        );
    }
}

#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
fn cold_primary_sa_only_selects_a_confirmed_local_home() {
    struct PacketSa(Synthetic);
    impl home::Source for PacketSa {
        fn read(&mut self, node: home::Node, buf: &mut [u8]) -> home::Result<usize> {
            assert!(node != home::Node::Sec);
            let n = self.0.read(node, buf)?;
            if node == home::Node::Dual {
                let both = std::str::from_utf8(&buf[..n]).unwrap();
                let sa = both.replacen("ps_act=33", "ps_act=36", 1);
                assert_ne!(sa, both);
                buf[..n].copy_from_slice(sa.as_bytes());
            }
            Ok(n)
        }
        fn clocks(&self) -> Clocks {
            self.0.clocks()
        }
        fn current(&self, cut: &home::Cut) -> bool {
            self.0.current(cut)
        }
    }
    for case in [
        "cold",
        "wrong-owner",
        "data-off",
        "override",
        "unknown-profile",
        "verified",
    ] {
        let mut p = Primary::default();
        p.bind(OWNER, RUN, 3).unwrap();
        let other = profile::Service::new(true);
        let at = NOW + 20_000_000_000;
        let mut src = PacketSa(Synthetic {
            t: at,
            ..Default::default()
        });
        let mut dual = [0; 1600];
        let n = home::Source::read(&mut src, home::Node::Dual, &mut dual).unwrap();
        let proof = sim::PrimaryPair::from_dual(3, RUN, now(at).monotonic_ns, &dual[..n]).unwrap();
        let frame = || {
            let mut view = sample(&other);
            view.proof = Some(proof);
            view.radio.access = a22x_radio_core::access::NR;
            view.radio.circuit = false;
            view.idle.data_enabled = case != "data-off";
            view.inputs.override_exists = case == "override";
            if case == "unknown-profile" {
                view.inputs.data = primary::File::Missing;
            }
            view
        };
        let request = p
            .plan(frame(), now(at))
            .unwrap()
            .expect("passive inspection");
        assert!(!request.mutating());
        p.finish(request, now(at), frame(), &mut src, no_write)
            .unwrap();
        assert!(p.held && !p.begun && !p.reading() && !p.uncertain());
        assert!(p.apn(OWNER).is_none());
        if case != "cold" {
            let mut owner = OWNER;
            if case == "wrong-owner" {
                owner.generation += 1;
            }
            p.card_home(owner, profile::Home::new("00101").unwrap());
        }
        let bound = !matches!(case, "cold" | "wrong-owner");
        assert_eq!(p.take_card_home().is_some(), bound, "{case}");
        for dt in [STEP, 2 * STEP] {
            assert!(p.plan(frame(), now(at + dt)).unwrap().is_none());
            assert_eq!(p.recovered_for(OWNER, RUN, 3), bound, "{case}");
            assert!(!p.recovered_for(OWNER, RUN + 1, 3));
            assert!(!p.recovered_for(OWNER, RUN, 4));
            assert_eq!(
                p.checked(OWNER, RUN, frame().inputs, frame().idle.data_enabled)
                    .is_some(),
                case == "verified",
                "{case}"
            );
            assert!(!p.begun && !p.reading() && p.pending.is_none());
        }
    }
}
