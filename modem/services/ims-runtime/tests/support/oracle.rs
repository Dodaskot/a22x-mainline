use crate::*;
use iface::{Action, Generation, Interface, Link, Plan, Sample};
use service::dispatch::adapters::worker::wire::Lines;
use std::io;

const S: u64 = client::SECOND;
const ONE: Binding = Binding {
    slot: Slot::One,
    generation: 7,
};
const TWO: Binding = Binding {
    slot: Slot::Two,
    generation: 7,
};

fn sample(key: u64, link: Link) -> Sample {
    Sample {
        generation: Generation {
            run_ns: key,
            epoch: 1,
            card_event: 1,
        },
        sim_ready: true,
        ps: 2,
        ps_act: 33,
        helper_running: false,
        link,
    }
}

fn tx(mode: &str, dial: bool) -> (&'static str, usize) {
    let mut s = client::State::new(ONE, 0).unwrap();
    if mode != "none" {
        s.action(ONE, 0, "1 7 ready 1").unwrap();
        s.action(
            ONE,
            0,
            "1 7 exchange 1 initial 7200 9000000000 2001:db8::1 2001:db8::2 -",
        )
        .unwrap();
        let ticket = |serial, kind| client::Ticket {
            owner: ONE,
            serial,
            kind,
        };
        s.observe(
            ONE,
            1,
            0,
            Observation::Complete {
                ticket: ticket(1, client::Kind::Initial),
                result: client::ResultOf::Granted(client::Grant {
                    lifetime: 60,
                    peer: "2001:db8::2".parse().unwrap(),
                    sole_aor: true,
                    subscribe: true,
                }),
            },
            |b| Ok(b.len()),
        )
        .unwrap();
        s.action(ONE, 0, "1 7 subscribe 1").unwrap();
        s.action(ONE, 0, "1 7 confirm 2 8000000000").unwrap();
        s.observe(
            ONE,
            2,
            0,
            Observation::Complete {
                ticket: ticket(2, client::Kind::Confirm),
                result: client::ResultOf::Confirmed,
            },
            |b| Ok(b.len()),
        )
        .unwrap();
        s.action(ONE, 0, "1 7 registered 1").unwrap();
        s.legacy(ONE, 0, "registered").unwrap();
    }
    if matches!(mode, "stopped" | "exited") {
        s.interrupt(ONE).unwrap();
    }
    let mut attempts = 0;
    let cmd = if dial {
        Command::Dial("111")
    } else {
        Command::EnableMulti
    };
    let sent = s.send(ONE, 3, 0, cmd, |b| {
        attempts += 1;
        match mode {
            "write" => Err(io::ErrorKind::BrokenPipe.into()),
            "flush" => Ok(1),
            _ => Ok(b.len()),
        }
    });
    let outcome = match sent {
        Ok(Delivery::Written) => "1",
        Ok(Delivery::Unknown) => {
            assert_eq!(s.uncertain(), Some((ONE, 3)));
            assert_eq!(
                s.send(ONE, 4, 0, Command::EnableMulti, |_| panic!("retry")),
                Err(Error::WrongState)
            );
            // Legacy returned false for a non-call write failure. Retain
            // this projection while still fencing the attempted Rust write.
            if dial {
                "unknown"
            } else {
                "0"
            }
        }
        Err(Error::WrongState) => "0",
        _ => panic!("invalid state"),
    };
    (outcome, attempts)
}
fn verify_lines(n: usize, expected: &str) {
    let text = b"registered\nmulti ready\nunregistered stopped\n";
    let mut lines = Lines::default();
    let mut actual = vec![];
    for fragment in [&text[..n], &text[n..]] {
        lines
            .feed(fragment, |line| {
                actual.push(line.to_owned());
                Ok(())
            })
            .unwrap();
    }
    assert!(!lines.is_partial());
    actual.push("eof".to_owned());
    assert_eq!(actual.join(","), expected);
}
fn poll(slot: Slot, mask: u64) -> &'static str {
    let bit = |n: u32| mask & (1u64 << n) != 0;
    let demand = Demand {
        selected: !bit(9),
        switch_on: bit(0),
        radio_blocked: bit(1),
        sim_ready: bit(2),
        standalone_call: bit(3),
        interface_helper: bit(4),
        interface_retry: bit(5),
        sim2_ready: bit(7),
    };
    let mut backoff = Cooldown::default();
    if bit(6) {
        backoff.failure(71 * S);
    }
    let decision = if bit(8) {
        demand.live(
            Binding {
                slot,
                generation: 7,
            },
            false,
        )
    } else {
        backoff.candidate(slot, 100 * S, demand)
    };
    match decision {
        Decision::Start => "start",
        Decision::Running(_) => "keep",
        Decision::Stop(_) => "stop",
        Decision::Wait(_) | Decision::Disabled => "idle",
        _ => panic!("generation change"),
    }
}
#[test]
#[ignore = "explicit offline A22X_RUNTIME_ORACLE"]
fn compare_mm_selected_methods() {
    let rows = std::fs::read_to_string(std::env::var_os("A22X_RUNTIME_ORACLE").unwrap()).unwrap();
    let mut interface = Interface::new(TWO).unwrap();
    let mut serial = 0;
    let mut now = 0;
    let mut backoff = Cooldown::default();
    let mut counters = [0; 9];
    for line in rows.lines() {
        let f = line.split('|').collect::<Vec<_>>();
        let number = |i: usize| f[i].parse::<u64>().unwrap();
        let slot = |i: usize| Slot::ALL[number(i) as usize];
        let k = match f[0] {
            "lane" => {
                assert_eq!(selected_lane(number(1) == 1, Some(f[2])), slot(3));
                0
            }
            "poll" => {
                assert_eq!(poll(slot(1), number(2)), f[3], "{line}");
                1
            }
            "link" => {
                let alias = ["", "a b", "a b c", "a b c d"][number(1) as usize];
                let table = [
                    "",
                    "x 02 40 20 80 a22x2",
                    "x 02 40 00 80 a22x1",
                    "x 02 40 00 80 a22x2",
                    "x\nx 02 40 00 80 a22x2 extra",
                ][number(2) as usize];
                assert_eq!(
                    Link::from_snapshot(Some(alias), Some(table)) == Link::Ready,
                    number(3) == 1
                );
                2
            }
            "iface" => {
                let t = number(1) * S;
                let sample = sample(
                    number(2),
                    [Link::Missing, Link::Alias, Link::Ready][number(3) as usize],
                );
                let plan = interface.plan(TWO, t, Some(sample)).unwrap();
                let request = match plan {
                    Plan::Request(Action::Define) => "define",
                    Plan::Request(Action::Configure) => "configure",
                    Plan::Idle | Plan::Ready | Plan::Until(_) => "idle",
                    _ => panic!("unexpected plan"),
                };
                assert_eq!(request, f[4], "{line}");
                if let Plan::Request(action) = plan {
                    serial += 1;
                    let intent = interface.issue(TWO, serial, t, sample, action).unwrap();
                    interface.complete(intent, Outcome::Confirmed).unwrap();
                    if action == Action::Define {
                        serial += 1;
                        let next = interface
                            .issue(TWO, serial, t, sample, Action::Activate)
                            .unwrap();
                        interface.complete(next, Outcome::Confirmed).unwrap();
                    }
                }
                3
            }
            "gate" => {
                let sample = Sample {
                    sim_ready: number(1) == 1,
                    ps: number(2) as u8,
                    ps_act: number(3) as u8,
                    helper_running: number(4) == 1,
                    ..sample(1, Link::Missing)
                };
                let mut m = Interface::new(TWO).unwrap();
                assert_eq!(
                    m.plan(TWO, 0, Some(sample)).unwrap() == Plan::Request(Action::Define),
                    number(5) == 2
                );
                4
            }
            "eof" => {
                backoff.started(now);
                now += number(1) * S;
                backoff.exited(now, number(2) == 1);
                assert_eq!(backoff.until_ns().unwrap_or_default(), number(3) * S);
                assert_eq!(backoff.next_seconds(), number(4));
                5
            }
            "send" => {
                let (status, attempts) = tx(f[1], number(2) == 1);
                assert_eq!(status, f[3]);
                assert_eq!(attempts, usize::from(!f[4].is_empty()));
                6
            }
            "line" => {
                verify_lines(number(1) as usize, f[2]);
                7
            }
            "stop" => {
                // Runtime exercises EOF and nonblocking terminal phases in
                // the controlled child test below. Compare legacy deadlines
                // and ownership here, including the stale timeout callback.
                let tokens = f[2].split(',').collect::<Vec<_>>();
                assert_eq!(&tokens[..4], ["write", "flush", "close", "timer65"]);
                match f[1] {
                    "normal" | "stale" => assert_eq!(tokens.len(), 4),
                    "stuck" => assert_eq!(&tokens[4..], ["term", "timer12", "kill"]),
                    "shutdown" => assert_eq!(&tokens[4..], ["wait65", "close-out", "reap"]),
                    "timeout" => assert_eq!(&tokens[4..], ["stop12", "close-out", "reap"]),
                    _ => panic!("invalid lifecycle"),
                }
                8
            }
            _ => panic!("unknown reference case"),
        };
        counters[k] += 1;
    }
    assert_eq!(counters, [10, 1536, 20, 17, 24, 10, 12, 43, 5]);
    println!("MM reference rows {} {counters:?}", rows.lines().count());
}

#[test]
#[ignore = "explicit isolated A22X_TEST_PENDING process"]
fn timeout_escalation_and_broken_write_are_terminal() {
    use std::fs::{DirBuilder, File};
    use std::os::unix::fs::DirBuilderExt;
    use std::path::PathBuf;
    use std::time::Duration;
    let marker = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(
        ".pending-{}-{}",
        std::process::id(),
        clock().unwrap().boot_ns
    ));
    DirBuilder::new().mode(0o700).create(&marker).unwrap();
    let hex = std::env::var("A22X_PENDING_DIGEST").unwrap();
    let path = std::env::var_os("A22X_TEST_PENDING").unwrap();
    for b in [ONE, TWO] {
        let mut r = Runtime::new();
        let config = Config {
            worker: File::open(&path).unwrap(),
            digest: std::array::from_fn(|i| {
                u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap()
            }),
            marker_dir: File::open(&marker).unwrap(),
            wake: false,
        };
        r.attach(b, 1, config, |_| Ok(())).unwrap();
        for _ in 0..40 {
            if r.ready(b) {
                break;
            }
            let _ready = r
                .poll_once(&mut [], Some(Duration::from_millis(100)), &mut ())
                .unwrap();
        }
        assert!(r.ready(b));
        let before = clock().unwrap();
        if b == ONE {
            r.stop(b).unwrap();
            assert_eq!(r.stop(TWO), Err(Error::Stale));
        } else {
            let rx = r.submit(b, 2, Command::EnableMulti, |_| Ok(())).unwrap();
            assert_eq!(rx.delivery, Delivery::Unknown);
            assert_eq!(
                r.submit(b, 3, Command::EnableMulti, |_| panic!("retry")),
                Err(Error::InProgress)
            );
            assert_eq!(
                r.uncertain(b.slot),
                Some(Doubt {
                    key: rx.key,
                    space: Space::Pipe,
                    serial: Some(2)
                })
            );
        }
        let pending = r.uncertain(b.slot);
        let due = r.deadline_ns().unwrap();
        assert!((before.boot_ns + 65 * S..=clock().unwrap().boot_ns + 65 * S).contains(&due));
        let at = |boot_ns| Clock { boot_ns, ..before };
        assert!(r.turn(at(due - 1), &mut ()).is_empty());
        assert_eq!(r.phase(b), Some(Phase::Stopping));
        let v = r.turn(at(due), &mut ());
        assert!(v.iter().any(|n| n.binding == b
            && matches!(
                n.kind,
                NoticeKind::Withdraw(EventKind::Fault(client::Fault::TerminationTimeout))
            )));
        assert!(!v
            .iter()
            .any(|n| matches!(n.kind, NoticeKind::Withdraw(EventKind::Exited { .. }))));
        assert_eq!(r.phase(b), Some(Phase::Terminating));
        assert_eq!(r.deadline_ns(), Some(due + 12 * S));
        assert!(r.turn(at(due + 12 * S - 1), &mut ()).is_empty());
        let kill = r.turn(at(due + 12 * S), &mut ());
        // A timeout and a signal request do not confirm a wait status.
        assert!(!kill
            .iter()
            .any(|n| matches!(n.kind, NoticeKind::Withdraw(EventKind::Exited { .. }))));
        assert_eq!(r.phase(b), Some(Phase::Killing));
        let mut exited = 0;
        for i in 1..=64 {
            if r.drained(b) {
                break;
            }
            wait::once(r.poll_fds(), None, &mut [], Some(Duration::from_millis(25))).unwrap();
            for n in r.turn(at(due + 12 * S + i * 25_000_000), &mut ()) {
                if let NoticeKind::Withdraw(EventKind::Exited {
                    planned,
                    signal,
                    code,
                }) = n.kind
                {
                    assert_eq!(n.binding, b);
                    assert!(n.serial.is_none() && n.operation.is_none());
                    assert_eq!(code, None);
                    assert!(!planned);
                    assert_eq!(signal, Some(libc::SIGKILL));
                    exited += 1;
                }
            }
        }
        assert_eq!(exited, 1);
        assert!(r.drained(b));
        assert_eq!(r.phase(b), Some(Phase::Exited));
        assert!(r.turn(at(due + 14 * S), &mut ()).is_empty());
        assert_eq!(r.uncertain(b.slot), pending);
        assert_eq!(r.uncertain_all(b.slot).count(), usize::from(b == TWO));
    }
    std::fs::remove_dir(&marker).unwrap();
}
