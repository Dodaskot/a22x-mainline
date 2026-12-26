use super::*;
use crate::plan::{Tool, ADDRESS};
use std::collections::VecDeque;

const A: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};
const B: Binding = Binding {
    slot: Slot::Two,
    generation: 1,
};
const ALIASES: [&str; 4] = [
    "fixture ::",
    "fixture :: v4=192.0.2.1 dns4=192.0.2.53",
    "fixture 2001:db8::1",
    "fixture 2001:db8::1 v4=192.0.2.1 dns4=192.0.2.53",
];

struct Fake {
    link: Sample,
    log: Vec<Command>,
    exits: VecDeque<Result<Exit, Error>>,
    stops: usize,
    fail_launch: bool,
    active: bool,
}

impl Fake {
    fn new(index: usize) -> Self {
        Self {
            link: Sample {
                index: 17,
                session: Session::parse(ALIASES[index]).unwrap(),
                none: true,
                fast_shape: index == 3,
            },
            log: vec![],
            exits: VecDeque::new(),
            stops: 0,
            fail_launch: false,
            active: false,
        }
    }

    fn setup(&self, binding: Binding, serial: u64) -> Setup {
        Setup {
            op: Operation { binding, serial },
            session: self.link.session,
            family: self.link.session.family().unwrap(),
        }
    }

    fn push(&mut self, value: Exit) {
        self.exits.push_back(Ok(value));
    }
}

impl Port for Fake {
    fn sample(&self) -> Result<Sample, Error> {
        Ok(self.link)
    }

    fn start(&mut self, command: Command) -> Result<(), Error> {
        assert!(!self.active);
        if self.fail_launch {
            return Err(Error::Aborted);
        }
        self.log.push(command);
        self.active = true;
        Ok(())
    }

    fn ready_inline(&self) -> bool {
        self.active && self.log.last() == Some(&ADDRESS) && self.exits.is_empty()
    }

    fn ready_probe(&mut self) -> bool {
        assert!(self.active);
        matches!(self.exits.front(), Some(Ok(Exit::Code(0))))
    }

    fn status(&mut self) -> Result<Exit, Error> {
        assert!(self.active);
        let exit = self.exits.pop_front().unwrap_or(Ok(Exit::Code(0)))?;
        self.active = matches!(exit, Exit::Running);
        Ok(exit)
    }

    fn stop(&mut self) {
        assert!(self.active);
        self.stops += 1;
    }
}

fn bound(index: usize) -> (State, Fake) {
    let mut state = State::default();
    let mut port = Fake::new(index);
    state.bind(&mut port, A).unwrap();
    state.bind(&mut port, B).unwrap();
    (state, port)
}

fn begin(state: &mut State, port: &mut Fake, owner: Binding) -> Setup {
    let setup = port.setup(owner, 1);
    assert_eq!(state.apply(port, owner, 7, 0, setup), Ok(None));
    setup
}

fn next(state: &mut State, port: &mut Fake) -> Option<Completion> {
    let now = state.job.as_ref().unwrap().next;
    state.poll(port, now).unwrap()
}

fn drain(state: &mut State, port: &mut Fake) -> Completion {
    for _ in 0..128 {
        if let Some(done) = next(state, port) {
            assert!(!port.active);
            assert!(state.job.is_none());
            return done;
        }
    }
    panic!("expected terminal receipt");
}

#[test]
fn the_two_slots_share_one_writer_and_never_switch_implicitly() {
    let (mut state, mut port) = bound(3);
    let one = begin(&mut state, &mut port, A);
    let two = port.setup(B, 2);
    assert_eq!(state.apply(&mut port, A, 8, 1, two), Err(Error::Stale));
    assert_eq!(state.apply(&mut port, B, 8, 1, two), Err(Error::InProgress));
    assert_eq!(state.poll(&mut port, 1), Ok(None));
    assert_eq!(state.poll(&mut port, 0), Err(Error::Stale));
    assert_eq!(port.log.len(), 1);
    let first = drain(&mut state, &mut port);
    assert_eq!(
        first,
        Completion {
            op: one.op,
            io_serial: 7,
            outcome: Outcome::Confirmed
        }
    );
    assert_eq!(
        state.apply(&mut port, A, 8, state.now, one),
        Err(Error::Stale)
    );
    assert_eq!(
        state.apply(&mut port, B, 7, state.now, two),
        Err(Error::Stale)
    );
    assert_eq!(state.apply(&mut port, B, 8, state.now, two), Ok(None));
    state.interrupt(&mut port, A).unwrap();
    assert_eq!(port.stops, 0);
    assert_eq!(
        drain(&mut state, &mut port),
        Completion {
            op: two.op,
            io_serial: 8,
            outcome: Outcome::Confirmed
        }
    );
    assert_eq!(port.log.len(), 8);
    assert_eq!(port.log[3], ADDRESS);
    assert_eq!(port.log[7], ADDRESS);
}

#[test]
fn family_and_fresh_interface_are_required_before_launch() {
    let (mut state, mut port) = bound(1);
    let mut effect = port.setup(A, 1);
    effect.family = Family::Ipv6;
    assert_eq!(
        state.apply(&mut port, A, 1, 1, effect),
        Err(Error::WrongState)
    );
    effect = Fake::new(3).setup(A, 1);
    assert_eq!(
        state.apply(&mut port, A, 1, 1, effect),
        Err(Error::WrongState)
    );
    let zero = Binding { generation: 0, ..A };
    assert_eq!(state.bind(&mut port, zero), Err(Error::Stale));
    let internal = port.setup(A, (1 << 63) | 1);
    assert_eq!(state.apply(&mut port, A, 1, 1, internal), Err(Error::Stale));
    let valid = port.setup(A, 1);
    assert_eq!(
        state.apply(&mut port, A, 1, u64::MAX, valid),
        Err(Error::Timeout)
    );
    assert!(port.log.is_empty());
    port.fail_launch = true;
    let rejected = state.apply(&mut port, A, 1, 1, valid).unwrap().unwrap();
    assert_eq!(rejected.outcome, Outcome::Rejected);
    assert_eq!(state.apply(&mut port, A, 2, 1, valid), Err(Error::Stale));
}

#[test]
fn replacing_a_card_discards_work_but_preserves_original_receipt() {
    let (mut state, mut port) = bound(2);
    let effect = begin(&mut state, &mut port, B);
    let new_owner = Binding { generation: 2, ..B };
    state.bind(&mut port, new_owner).unwrap();
    assert_eq!(port.stops, 1);
    assert_eq!(state.bind(&mut port, B), Err(Error::Stale));
    assert_eq!(
        state.reconcile(effect.op, 7, Outcome::Rejected),
        Err(Error::InProgress)
    );
    let done = drain(&mut state, &mut port);
    assert_eq!(
        done,
        Completion {
            op: effect.op,
            io_serial: 7,
            outcome: Outcome::Unknown
        }
    );
    assert_eq!(port.log.len(), 1);
    for owner in [A, new_owner] {
        let request = port.setup(owner, 2);
        assert_eq!(
            state.apply(&mut port, owner, 8, state.now, request),
            Err(Error::InProgress)
        );
    }
    assert_eq!(
        state.reconcile(
            Operation {
                binding: new_owner,
                serial: 1
            },
            7,
            Outcome::Confirmed
        ),
        Err(Error::Stale)
    );
    assert_eq!(
        state.reconcile(effect.op, 8, Outcome::Confirmed),
        Err(Error::Stale)
    );
    assert_eq!(
        state.reconcile(effect.op, 7, Outcome::Unknown),
        Err(Error::Stale)
    );
    state.reconcile(effect.op, 7, Outcome::Rejected).unwrap();
    assert_eq!(
        state.apply(&mut port, B, 8, state.now, effect),
        Err(Error::Stale)
    );
    assert_eq!(state.poll(&mut port, state.now), Ok(None));
    assert_eq!(port.log.len(), 1);
    state.interrupt(&mut port, new_owner).unwrap();
    assert_eq!(state.bind(&mut port, new_owner), Err(Error::Stale));
}

#[test]
fn timeout_and_lost_child_never_repeat_even_after_late_success() {
    for fault in 0..3 {
        let (mut state, mut port) = bound(2);
        let effect = begin(&mut state, &mut port, A);
        match fault {
            0 => {
                port.push(Exit::Running);
                assert_eq!(state.poll(&mut port, SETUP_NS), Ok(None));
                assert_eq!(port.stops, 1);
            }
            1 => port.push(Exit::Lost),
            _ => {
                port.exits.push_back(Err(Error::Aborted));
                assert_eq!(next(&mut state, &mut port), None);
                assert_eq!(port.stops, 1);
            }
        }
        let receipt = drain(&mut state, &mut port);
        assert_eq!(receipt.outcome, Outcome::Unknown);
        assert_eq!(receipt.op, effect.op);
        assert_eq!(state.unresolved, Some(receipt));
        assert_eq!(state.poll(&mut port, SETUP_NS * 2), Ok(None));
        assert_eq!(port.log.len(), 1);
    }
}

#[test]
fn confirmation_requires_readback_and_same_full_session() {
    for fault in 0..4 {
        let (mut state, mut port) = bound(3);
        let mut effect = port.setup(A, 1);
        effect.family = Family::Ipv4;
        assert_eq!(state.apply(&mut port, A, 7, 0, effect), Ok(None));
        for _ in 0..3 {
            assert_eq!(next(&mut state, &mut port), None);
        }
        assert_eq!(port.log.last(), Some(&ADDRESS));
        match fault {
            0 => port.link.none = false,
            1 => port.link.index += 1,
            2 => port.link.session.ipv6 = None,
            _ => port.link.session.dns4 = [None; 3],
        }
        let done = drain(&mut state, &mut port);
        assert_eq!(
            done.outcome,
            if fault == 0 {
                Outcome::Rejected
            } else {
                Outcome::Unknown
            }
        );
        assert_eq!(port.log.len(), 4);
    }
}

#[test]
fn masked_fast_ipv4_session_keeps_full_physical_alias_as_change_detector() {
    let (mut state, mut port) = bound(3);
    let effect = Fake::new(1).setup(A, 1);
    port.link.fast_shape = false;
    assert_eq!(
        state.apply(&mut port, A, 1, 0, effect),
        Err(Error::WrongState)
    );
    port.link.fast_shape = true;
    assert_eq!(state.apply(&mut port, A, 1, 0, effect), Ok(None));
    port.link.session.ipv6 = Some("2001:db8::2".parse().unwrap());
    assert_eq!(drain(&mut state, &mut port).outcome, Outcome::Unknown);
    assert_eq!(port.log.len(), 1);
}

#[test]
fn firewall_failure_or_failed_hook_verification_never_reaches_ip() {
    for codes in [
        vec![4],
        vec![1, 0, 1],
        vec![1, 1, 0, 1],
        vec![1, 0, 0, 4],
        vec![1; 10],
    ] {
        let (mut state, mut port) = bound(2);
        for code in codes {
            port.push(Exit::Code(code))
        }
        begin(&mut state, &mut port, B);
        assert_eq!(drain(&mut state, &mut port).outcome, Outcome::Rejected);
        assert!(!port.log.contains(&ADDRESS));
    }
    let (mut state, mut port) = bound(1);
    begin(&mut state, &mut port, A);
    loop {
        if matches!(state.job.as_ref().unwrap().step, Step::Verify(_)) {
            port.push(Exit::Code(1));
            break;
        }
        if port.log.len() == 1 {
            port.push(Exit::Code(1))
        }
        assert_eq!(next(&mut state, &mut port), None);
    }
    assert_eq!(drain(&mut state, &mut port).outcome, Outcome::Rejected);
    assert!(port
        .log
        .iter()
        .all(|c| c.args[0] != "-D" && c.tool != Tool::Mode));
}

#[test]
fn full_install_matches_existing_policy_and_each_removal_has_a_fresh_check() {
    let script =
        include_str!("../../../modem-userspace/root-usr/lib/a22x/lib/a22x-modem/firewall.sh");
    let (mut state, mut port) = bound(3);
    begin(&mut state, &mut port, A);
    let mut old = [2; 3];
    let mut inserted = 0;
    for _ in 0..64 {
        let step = state.job.as_ref().unwrap().step;
        let command = step.command();
        if command.tool != Tool::Mode {
            let program = if command.tool == Tool::V6 {
                "ip6tables"
            } else {
                "iptables"
            };
            let words = command.args.join(" ").replace("a22x0", "$D");
            assert!(script.contains(&format!("{program} {words}")));
        }
        let code = match step {
            // As nf_tables answers while the chain itself is missing.
            Step::Probe(_) => 2,
            Step::Install(_) if command.args[0] == "-C" => 1,
            Step::Insert(_, _) => {
                inserted += 1;
                0
            }
            Step::Legacy(n) => i32::from(old[n] == 0),
            Step::Remove(n) => {
                let previous = port.log[port.log.len() - 2];
                assert_eq!(previous.args[0], "-C");
                assert_eq!(previous.args[1..], command.args[1..]);
                old[n] -= 1;
                0
            }
            _ => 0,
        };
        port.push(Exit::Code(code));
        if let Some(receipt) = next(&mut state, &mut port) {
            assert_eq!(receipt.outcome, Outcome::Confirmed);
            assert_eq!(old, [0; 3]);
            assert_eq!(inserted, 5);
            assert_eq!(command, ADDRESS);
            return;
        }
    }
    panic!("installation did not complete");
}

#[test]
fn differential_both_connectors_and_bearer_publication() {
    use a22x_bearer_core as bearer;
    let output = std::process::Command::new("python3")
        .args(["-I", "-B", "tests/oracle.py"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("offline Python interpreter");
    assert!(output.status.success());
    let mut count = 0;
    let mut revised_dns = Vec::new();
    for row in std::str::from_utf8(&output.stdout).unwrap().lines() {
        let fields: Vec<_> = row.split_whitespace().collect();
        let [slot, index, requested, scenario, trace, published, dns] = fields.as_slice() else {
            panic!("invalid test vector")
        };
        let owner = if *slot == "1" { A } else { B };
        let index = index.parse::<usize>().unwrap();
        let options = bearer::Options {
            family: Family::requested(requested.parse().unwrap()).unwrap(),
            ..Default::default()
        };
        let (mut link, mut port) = bound(index);
        let physical = port.link.session.family();
        let mut service = bearer::State::default();
        let mut sample = bearer::Snapshot {
            selected: Some(owner.slot),
            owner: Some(owner.slot),
            mobile_enabled: true,
            radio_on: true,
            visible: true,
            present: true,
            peer_idle: true,
            session: Some(port.link.session),
            dns64: bearer::Dns64::parse(b"2001:db8::53"),
            ..Default::default()
        };
        let _ = service
            .observe(owner, 0, bearer::Event::Snapshot(sample))
            .unwrap();
        let action = service.prepare(owner, 1, 0, bearer::Request::SimpleConnect(options));
        if let Ok(intent) = action {
            let bearer::Action::Setup {
                binding,
                serial,
                activation,
            } = intent.action.unwrap()
            else {
                panic!("expected link setup")
            };
            let session = port.link.session;
            let family = select_family(session, options.family, None).unwrap();
            let request = Setup {
                op: Operation { binding, serial },
                session,
                family,
            };
            assert_eq!(link.apply(&mut port, binding, 10, 0, request), Ok(None));
            if *scenario == "firewall" {
                // Resource or lock trouble, not an absent rule or chain.
                port.push(Exit::Code(4));
            } else {
                for _ in 0..3 {
                    assert_eq!(next(&mut link, &mut port), None);
                }
                match *scenario {
                    "lost" => {
                        port.link.session = Session::default();
                        sample.session = None;
                    }
                    "switched" => sample.owner = None,
                    "already-set" => port.push(Exit::Code(1)),
                    _ => {}
                }
            }
            let receipt = drain(&mut link, &mut port);
            let result = service
                .observe(
                    receipt.op.binding,
                    link.now,
                    bearer::Event::Completed {
                        serial: receipt.op.serial,
                        outcome: receipt.outcome,
                        activation,
                        snapshot: sample,
                    },
                )
                .unwrap();
            assert_eq!(result.reply.unwrap().binding, owner);
        } else {
            assert_eq!(action, Err(Error::WrongState));
        }
        let actual = if port.log.is_empty() {
            "-"
        } else if port.log.last() == Some(&ADDRESS) {
            "FI"
        } else {
            "F"
        };
        assert_eq!(actual, *trace, "setup vector {count}");
        let config = service.config(owner.slot);
        assert_eq!(
            config.family.map_or(0, |f| f as u32),
            published.parse::<u32>().unwrap(),
            "family vector {count}"
        );
        // Python chose DNS64 from the physical session. An IPv6-only
        // publication over a dual session cannot reach its IPv4 resolvers.
        // Match the bearer-core contract for that case on both SIMs and
        // keep the original oracle everywhere else.
        let ipv6_only = physical == Some(Family::Dual) && *published == "2";
        if ipv6_only {
            assert_eq!((*requested, *dns), ("2", "0"), "legacy DNS vector {count}");
            assert!(config.ipv4.is_none());
            revised_dns.push((*slot, *scenario));
        }
        let resolver = (*dns == "1" || ipv6_only).then(|| "2001:db8::53".parse().unwrap());
        assert_eq!(
            config.ipv6.map_or([None; 2], |v| v.dns),
            [resolver, None],
            "dns vector {count}"
        );
        count += 1;
    }
    assert_eq!(count, 200);
    assert_eq!(
        revised_dns,
        [
            ("1", "ok"),
            ("1", "already-set"),
            ("2", "ok"),
            ("2", "already-set")
        ]
    );
}

#[test]
fn an_edit_during_cold_setup_reaps_one_child_and_starts_no_other() {
    // Exercise every boundary of an installation, including the last
    // successful child whose receipt must remain a confirmed receipt.
    for index in 0..64 {
        let (mut state, mut port) = bound(3);
        let setup = begin(&mut state, &mut port, B);
        for _ in 0..index {
            let code = match state.job.as_ref().unwrap().step {
                Step::Probe(_) => 2,
                Step::Legacy(_) => 1,
                _ => 0,
            };
            port.push(Exit::Code(code));
            assert_eq!(next(&mut state, &mut port), None);
        }
        let count = port.log.len();
        assert_eq!(state.retire(setup.op, 8), Err(Error::Stale));
        assert_eq!(
            state.retire(
                Operation {
                    binding: A,
                    ..setup.op
                },
                7
            ),
            Err(Error::Stale)
        );
        assert!(!state.job.as_ref().unwrap().retiring);
        state.retire(setup.op, 7).unwrap();
        port.push(Exit::Running);
        assert_eq!(next(&mut state, &mut port), None);
        state.retire(setup.op, 7).unwrap();
        let receipt = drain(&mut state, &mut port);
        assert_eq!((receipt.op, receipt.io_serial), (setup.op, 7));
        assert_eq!((port.log.len(), port.stops), (count, 0));
        assert_eq!(state.unresolved, None);
        assert_eq!(state.retire(setup.op, 7), Err(Error::Stale));
        if port.log.last() == Some(&ADDRESS) {
            assert_eq!(receipt.outcome, Outcome::Confirmed);
            return;
        }
        assert_eq!(receipt.outcome, Outcome::Rejected);
    }
    panic!("setup did not reach the final child");
}

#[test]
fn an_edit_cannot_reclassify_a_lost_timed_out_or_replaced_child() {
    for case in 0..4 {
        let (mut state, mut port) = bound(2);
        let setup = begin(&mut state, &mut port, A);
        state.retire(setup.op, 7).unwrap();
        match case {
            0 => port.push(Exit::Lost),
            1 => port.link.index += 1,
            2 => state.interrupt(&mut port, A).unwrap(),
            _ => {
                port.push(Exit::Running);
                assert_eq!(state.poll(&mut port, SETUP_NS), Ok(None));
            }
        }
        let receipt = drain(&mut state, &mut port);
        assert_eq!(receipt.outcome, Outcome::Unknown);
        assert_eq!(state.unresolved, Some(receipt));
        assert_eq!(port.log.len(), 1);
    }
}

#[test]
fn the_synchronous_mode_receipt_is_due_on_the_next_verified_turn() {
    for owner in [A, B] {
        for family in [1, 2, 3] {
            for fault in ["ok", "retired", "alias", "mode", "timeout", "interrupt"] {
                let (mut state, mut port) = bound(family);
                let setup = begin(&mut state, &mut port, owner);
                for i in 1..=3 {
                    assert_eq!(state.job.as_ref().unwrap().next, i * POLL_NS);
                    assert_eq!(next(&mut state, &mut port), None);
                }
                assert_eq!(port.log.last(), Some(&ADDRESS));
                let at = 3 * POLL_NS;
                assert_eq!(state.job.as_ref().unwrap().next, at);
                assert!(port.active && state.unresolved.is_none());
                match fault {
                    "retired" => state.retire(setup.op, 7).unwrap(),
                    "alias" => port.link.index += 1,
                    "mode" => port.link.none = false,
                    "interrupt" => state.interrupt(&mut port, owner).unwrap(),
                    _ => {}
                }
                let now = if fault == "timeout" { SETUP_NS } else { at };
                let reply = state.poll(&mut port, now).unwrap().unwrap();
                assert_eq!(reply.op, setup.op);
                assert_eq!(reply.io_serial, 7);
                let reported = match fault {
                    "ok" | "retired" => Outcome::Confirmed,
                    "mode" => Outcome::Rejected,
                    _ => Outcome::Unknown,
                };
                assert_eq!(reply.outcome, reported, "{fault}");
                assert_eq!(state.unresolved.is_some(), reported == Outcome::Unknown);
                assert_eq!(state.poll(&mut port, now).unwrap(), None);
                assert_eq!(port.log.len(), 4);
                assert_eq!(
                    state.apply(&mut port, owner, 7, now, setup),
                    Err(Error::Stale)
                );
            }
        }
    }
}

#[test]
fn a_pending_result_still_uses_normal_child_polling() {
    let (mut state, mut port) = bound(3);
    begin(&mut state, &mut port, A);
    for _ in 0..3 {
        port.push(Exit::Code(0));
    }
    port.push(Exit::Running);
    for _ in 0..3 {
        assert_eq!(next(&mut state, &mut port), None);
    }
    assert_eq!(port.log.last(), Some(&ADDRESS));
    assert_eq!(state.job.as_ref().unwrap().next, 4 * POLL_NS);
    assert_eq!(next(&mut state, &mut port), None);
    assert_eq!(state.job.as_ref().unwrap().next, 5 * POLL_NS);
    assert_eq!(
        next(&mut state, &mut port).unwrap().outcome,
        Outcome::Confirmed
    );
    assert_eq!(port.log.len(), 4);
}

// A normal MM turn may see the successful child before its fallback
// timer. The owner still verifies each step, the link and final readback.
#[test]
fn three_finished_probes_can_use_existing_turns_without_a_new_timer() {
    for owner in [A, B] {
        for family in [1, 2, 3] {
            for turn in [1_000_000, 5_000_000, POLL_NS - 1, POLL_NS] {
                let (mut state, mut port) = bound(family);
                let setup = begin(&mut state, &mut port, owner);
                for i in 1..=3 {
                    port.push(Exit::Code(0));
                    assert_eq!(state.poll(&mut port, turn * i), Ok(None));
                    assert_eq!(
                        port.log.len(),
                        1 + i as usize,
                        "extra wait for a completed probe"
                    );
                    let job = state.job.as_ref().unwrap();
                    assert_eq!(job.op, setup.op);
                    assert_eq!(job.io_serial, 7);
                    assert_eq!(job.until, SETUP_NS);
                }
                assert_eq!(port.log.last(), Some(&ADDRESS));
                let receipt = next(&mut state, &mut port).unwrap();
                assert_eq!(receipt.outcome, Outcome::Confirmed);
                assert_eq!(state.now, 3 * turn);
                assert_eq!(state.poll(&mut port, 3 * POLL_NS), Ok(None));
                assert_eq!(port.log.len(), 4);
                assert_eq!(port.stops, 0);
            }
        }
    }
}

#[test]
fn a_running_failed_or_retired_probe_keeps_its_original_deadline() {
    for case in 0..6 {
        let (mut state, mut port) = bound(3);
        let setup = begin(&mut state, &mut port, B);
        match case {
            0 => port.push(Exit::Running),
            1 => port.push(Exit::Code(1)),
            2 => port.push(Exit::Lost),
            3 => port.exits.push_back(Err(Error::Aborted)),
            4 => {
                state.retire(setup.op, 7).unwrap();
                port.push(Exit::Code(0));
            }
            _ => port.push(Exit::Code(2)),
        }
        for ns in [10, 5_000_000, POLL_NS - 1] {
            assert_eq!(state.poll(&mut port, ns), Ok(None));
            assert_eq!(state.job.as_ref().unwrap().next, POLL_NS);
            assert_eq!(port.exits.len(), 1);
            assert_eq!(port.log.len(), 1);
        }
        if case == 4 {
            assert_eq!(
                next(&mut state, &mut port).unwrap().outcome,
                Outcome::Rejected
            );
            assert_eq!(port.log.len(), 1);
        }
    }
    let (mut state, mut port) = bound(1);
    begin(&mut state, &mut port, A);
    port.push(Exit::Code(1));
    assert_eq!(next(&mut state, &mut port), None);
    assert!(matches!(state.job.as_ref().unwrap().step, Step::Install(0)));
    port.push(Exit::Code(0));
    assert_eq!(state.poll(&mut port, POLL_NS + 1), Ok(None));
    assert_eq!(port.log.len(), 2);
    assert_eq!(port.exits.len(), 1);
}

#[test]
fn a_completed_probe_never_covers_a_different_link_or_a_late_turn() {
    for case in 0..4 {
        let (mut state, mut port) = bound(3);
        let setup = begin(&mut state, &mut port, A);
        port.push(Exit::Code(0));
        match case {
            0 => port.link.index += 1,
            1 => port.link.session.dns4 = [None; 3],
            2 => state.interrupt(&mut port, A).unwrap(),
            _ => (),
        }
        let now = if case == 3 { SETUP_NS } else { 5_000_000 };
        let receipt = state.poll(&mut port, now).unwrap().unwrap();
        assert_eq!(receipt.op, setup.op);
        assert_eq!(receipt.outcome, Outcome::Unknown);
        assert_eq!(state.unresolved, Some(receipt));
        assert_eq!(port.log.len(), 1);
    }
}

#[test]
fn the_first_change_can_be_refused_only_after_the_exact_probe_receipt() {
    for owner in [A, B] {
        for (probes, code) in [(3, 0), (1, 1), (2, 1), (3, 1), (1, 2), (2, 2), (3, 2)] {
            let (mut state, mut port) = bound(3);
            let setup = begin(&mut state, &mut port, owner);
            let op = setup.op;
            let mut checked = 0;
            for step in 1..=probes {
                let t = step * POLL_NS;
                port.push(Exit::Code(if step == probes { code } else { 0 }));
                let done = state
                    .poll_bound(&mut port, t, op, 7, |until| {
                        assert_eq!((step, until), (probes, SETUP_NS));
                        checked += 1;
                        false
                    })
                    .unwrap();
                if step != probes {
                    assert_eq!(done, None);
                    continue;
                }
                assert_eq!(
                    done,
                    Some(Completion {
                        op,
                        io_serial: 7,
                        outcome: Outcome::Rejected
                    })
                );
                assert_eq!(checked, 1);
                assert_eq!(port.log.len(), probes as usize);
                assert!(!port.active && state.job.is_none() && state.unresolved.is_none());
                assert_eq!(
                    state.apply(&mut port, owner, 8, t + 1, setup),
                    Err(Error::Stale)
                );
            }
        }
    }
}

#[test]
fn the_first_change_check_never_supersedes_an_unknown_or_a_foreign_receipt() {
    for case in [
        "binding", "serial", "tag", "timeout", "lost", "alias", "index", "retired",
    ] {
        let (mut state, mut port) = bound(3);
        let op = begin(&mut state, &mut port, A).op;
        let mut asked = op;
        let mut tag = 7;
        let mut now = POLL_NS;
        match case {
            "binding" => asked.binding.generation += 1,
            "serial" => asked.serial += 1,
            "tag" => tag += 1,
            "timeout" => now = SETUP_NS,
            "alias" => port.link.session = Session::parse(ALIASES[2]).unwrap(),
            "index" => port.link.index += 1,
            "retired" => state.retire(op, 7).unwrap(),
            _ => {}
        }
        port.push(if case == "lost" {
            Exit::Lost
        } else {
            Exit::Code(1)
        });
        let result = state.poll_bound(&mut port, now, asked, tag, |_| {
            assert!(matches!(case, "alias" | "index"));
            false
        });
        if matches!(case, "binding" | "serial" | "tag") {
            assert_eq!(result, Err(Error::Stale));
            assert!(port.active && state.job.is_some());
            assert_eq!(port.exits.len(), 1);
        } else {
            let outcome = if case == "retired" {
                Outcome::Rejected
            } else {
                Outcome::Unknown
            };
            let receipt = Completion {
                op,
                io_serial: 7,
                outcome,
            };
            assert_eq!(result, Ok(Some(receipt)));
            assert_eq!(
                state.unresolved,
                (outcome == Outcome::Unknown).then_some(receipt)
            );
        }
        assert_eq!(port.log.len(), 1);
    }
}

#[test]
fn a_change_already_dispatched_still_requires_the_original_final_readback() {
    for owner in [A, B] {
        for drift in [false, true] {
            let (mut state, mut port) = bound(3);
            let op = begin(&mut state, &mut port, owner).op;
            let mut checks = 0;
            for step in 1..=3 {
                let reply = state
                    .poll_bound(&mut port, step * POLL_NS, op, 7, |until| {
                        assert_eq!((step, until), (3, SETUP_NS));
                        checks += 1;
                        true
                    })
                    .unwrap();
                assert!(reply.is_none());
            }
            assert_eq!(checks, 1);
            assert_eq!(port.log.last(), Some(&ADDRESS));
            if drift {
                port.link.index += 1;
            }
            let done = state
                .poll_bound(&mut port, 3 * POLL_NS + 1, op, 7, |_| {
                    panic!("gate after write")
                })
                .unwrap()
                .unwrap();
            assert_eq!(
                done.outcome,
                if drift {
                    Outcome::Unknown
                } else {
                    Outcome::Confirmed
                }
            );
            assert_eq!(state.unresolved, drift.then_some(done));
            assert_eq!(port.log.len(), 4);
        }
    }
}
