mod synthetic;
use a22x_ims_service::*;
use synthetic::Pair;
#[test]
#[ignore = "explicit offline A22X_TEST_WORKER"]
fn both_generations() {
    let mut p = Pair::new();
    p.online();
    // A packet session can close while both SIM bindings stay unchanged.
    // The other line keeps its accepted registration across replacements.
    for i in [0, 0, 1, 1] {
        let owner = p.owners[i];
        let other = p.owners[1 - i];
        let old = p.service.epoch(owner).unwrap();
        let peer = p.service.epoch(other).unwrap();
        assert_eq!(p.reopen(i), Err(Error::InProgress));
        p.stop(i);
        p.until(|p| p.service.drained(owner));
        p.reopen(i).unwrap();
        // A replacement may exit before any packet session is available.
        p.stop(i);
        p.until(|p| p.service.drained(owner));
        p.reopen(i).unwrap();
        p.online();
        assert_eq!(p.service.epoch(other), Some(peer));
        assert!(p.service.epoch(owner).unwrap() > old);
    }
    p.finish();
    let mut p = Pair::new();
    for generation in 7..=8 {
        if generation == 8 {
            for i in [0, 1] {
                p.reattach(i).unwrap();
            }
        }
        p.online();
        for i in [0, 1] {
            assert_eq!(p.reattach(i), Err(Error::InProgress));
            assert_eq!(p.send(i, Command::EnableMulti), 114);
            assert_eq!(p.send(i, Command::Dial("+12025550123")), 121);
        }
        p.until(|p| p.t.iter().all(|t| t.has("group")));
        for i in [0, 1] {
            assert!(p.t[i].has("enabled-114"));
            assert!(p.t[i].has("out-121-121"));
            assert!(p.service.owns_voice(p.owners[i]));
            p.send(i, Command::DropAll);
        }
        p.until(|p| p.t.iter().all(|t| t.has("done")));
        p.finish();
        for i in [0, 1] {
            assert!(p.t[i].has("withdraw"));
            assert_eq!(p.service.uncertain(p.owners[i].slot), None);
        }
    }
}

#[test]
#[ignore = "explicit offline A22X_TEST_WORKER"]
fn unknown_fences_only_one_slot() {
    for cp in [true, false] {
        let mut p = Pair::new();
        p.t[0].unknown_cp = cp;
        p.t[0].unknown_send = !cp;
        let old = p.owners[0];
        p.until(|p| p.t[0].uncertain && p.service.drained(old) && p.t[1].has("ussi"));
        assert!(p.service.usable(p.owners[1]));
        assert_eq!(p.reattach(0), Err(Error::InProgress));
        let d = p.service.uncertain(old.slot).unwrap();
        assert_eq!(d.space, Space::Dispatch);
        assert_eq!(
            p.service
                .reconcile(old, d.space, d.key.serial, Outcome::Unknown),
            Err(Error::InvalidArgs)
        );
        assert_eq!(
            p.service
                .reconcile(p.owners[1], d.space, d.key.serial, Outcome::Confirmed),
            Err(Error::Stale)
        );
        p.service
            .reconcile(old, d.space, d.key.serial, Outcome::Rejected)
            .unwrap();
        assert_eq!(
            p.service
                .reconcile(old, d.space, d.key.serial, Outcome::Rejected),
            Err(Error::Stale)
        );
        assert_eq!(
            p.t[0]
                .lines
                .iter()
                .filter(|v| v.starts_with("unknown"))
                .count(),
            1
        );
        p.reattach(0).unwrap();
        p.online();
        p.finish();
    }
}

#[test]
#[ignore = "explicit offline A22X_TEST_WORKER"]
fn wait_radio_and_validate_inputs() {
    let mut p = Pair::new();
    p.online();
    assert_eq!(p.feed(0, Input::Tick), Err(Error::InvalidArgs));
    p.radio(0, false, true);
    p.packet(0, "OPTIONS").unwrap();
    assert_eq!(p.packet(0, "OPTIONS"), Err(Error::InProgress));
    p.turn();
    assert!(!p.t[0].has("200"));
    assert!(p.service.deadline_ns().is_some());
    p.packet(1, "OPTIONS").unwrap();
    p.until(|p| p.t[1].has("200"));
    p.radio(0, true, true);
    p.until(|p| p.t[0].has("200"));
    p.finish();
}

fn exercise(name: &str, life: u32) -> [String; 2] {
    let mut p = Pair::new();
    for t in &mut p.t {
        t.life = life;
    }
    p.online();
    for t in &mut p.t {
        t.lines.clear();
    }
    for i in [0, 1] {
        let b = p.owners[i];
        let epoch = p.service.epoch(b).unwrap();
        match name {
            "priority" => {
                p.packet(i, "OPTIONS").unwrap();
                p.send(i, Command::EnableMulti);
                p.send(i, Command::Dial("+12025550123"));
            }
            "quit" => {
                p.packet(i, "OPTIONS").unwrap();
                p.stop(i);
            }
            "radio" => {
                p.radio(i, false, true);
                p.packet(i, "OPTIONS").unwrap();
            }
            "removed" => p.observe(
                i,
                Observation::Removed {
                    epoch,
                    event: client::Loss::Rejected,
                    matches: true,
                },
            ),
            "offline" | "error" => {
                if name == "offline" {
                    p.radio(i, false, true);
                }
                p.observe(i, Observation::Error { epoch });
            }
            "refresh" => {
                p.t[i].life = 600;
            }
            "changed" => p.observe(
                i,
                Observation::Network(client::Network {
                    lte: true,
                    session: None,
                }),
            ),
            _ => panic!("unsupported paired scenario"),
        }
    }
    match name {
        "priority" => {
            p.until(|p| p.t.iter().all(|t| t.has("group") && t.has("200")));
            for i in [0, 1] {
                let t = &p.t[i];
                let pos = |v: &str| t.lines.iter().position(|s| s == v).unwrap();
                assert!(pos("multi") < pos("active"));
                p.send(i, Command::DropAll);
            }
            p.until(|p| p.t.iter().all(|t| t.has("done")));
        }
        "quit" => p.until(|p| p.t.iter().all(|t| t.exit)),
        "radio" => {
            p.turn();
            for i in [0, 1] {
                assert!(!p.t[i].has("200"));
                assert!(!p.service.reader_available(p.owners[i]));
                assert!(!p.service.usable(p.owners[i]));
                p.t[i].lines.push("wait".into());
                p.radio(i, true, true);
            }
            p.until(|p| p.t.iter().all(|t| t.has("200")));
        }
        "removed" => {
            p.until(|p| p.t.iter().all(|t| t.has("reg-rejected")));
            for i in [0, 1] {
                p.packet(i, "INVITE").unwrap();
            }
            p.until(|p| p.t.iter().all(|t| t.has("480")));
        }
        "offline" => p.until(|p| p.t.iter().all(|t| t.has("error"))),
        "error" => p.until(|p| p.t.iter().all(|t| t.has("error") && t.has("withdraw"))),
        "refresh" => p.until(|p| p.t.iter().all(|t| t.has("refresh") && t.has("release"))),
        "changed" => p.until(|p| p.t.iter().all(|t| t.has("session-changed"))),
        _ => unreachable!(),
    }
    p.finish();
    p.t.each_ref().map(|t| {
        let mut v = t
            .lines
            .iter()
            .map(|s| s.as_str())
            .filter_map(|s| match s {
                "invite" => Some("call"),
                "progress" | "active" | "group" | "done" | "exit" | "exchange" | "release" => None,
                s if s.starts_with("enabled-") || s.starts_with("out-") => None,
                x => Some(x),
            })
            .collect::<Vec<_>>();
        v.sort_unstable();
        v.join(",")
    })
}

#[test]
#[ignore = "explicit offline A22X_TEST_WORKER + A22X_SERVICE_ORACLE"]
fn compare_real_pairs_to_both_python_services() {
    let corpus = std::fs::read_to_string(std::env::var_os("A22X_SERVICE_ORACLE").unwrap()).unwrap();
    let mut pairs = std::collections::BTreeMap::new();
    let mut counts = [0; 2];
    for line in corpus.lines() {
        let [slot, kind, life, mode, _, expected]: [&str; 6] =
            line.split('|').collect::<Vec<_>>().try_into().unwrap();
        if kind != "process" {
            continue;
        }
        let i = slot.parse::<usize>().unwrap() - 1;
        counts[i] += 1;
        let actual = pairs
            .entry(mode)
            .or_insert_with(|| exercise(mode, life.parse().unwrap()));
        assert_eq!(expected, actual[i], "{line}");
    }
    assert_eq!(counts, [8; 2]);
    println!("Paired Python/worker scenarios by SIM {counts:?}");
}

#[test]
#[ignore = "explicit offline A22X_TEST_WORKER"]
fn revoked_unacknowledged_dial_requires_its_exact_pipe_key() {
    let mut p = Pair::new();
    p.online();
    let b = p.owners[0];
    let count = p.t[0].keys.len();
    let request = p
        .service
        .submit(
            b,
            u64::MAX,
            synthetic::boot(),
            Command::Dial("+12025550123"),
        )
        .unwrap();
    assert_eq!(request.delivery, Delivery::Written);
    p.service.interrupt(b).unwrap();
    let d = p.service.uncertain(b.slot).unwrap();
    assert_eq!(
        d,
        Doubt {
            key: request.key,
            space: Space::Pipe,
            serial: Some(u64::MAX)
        }
    );
    p.until(|p| p.service.drained(b));
    assert_eq!(count, p.t[0].keys.len());
    assert_eq!(p.reattach(0), Err(Error::InProgress));
    assert_eq!(
        p.service
            .reconcile(b, Space::Dispatch, d.key.serial, Outcome::Confirmed),
        Err(Error::Stale)
    );
    p.service
        .reconcile(b, Space::Pipe, d.key.serial, Outcome::Rejected)
        .unwrap();
    assert!(p.service.usable(p.owners[1]));
    p.reattach(0).unwrap();
    p.online();
    p.finish();
}

#[test]
#[ignore = "explicit offline A22X_TEST_WORKER"]
fn unacknowledged_dispatch_times_out_without_replay() {
    let mut p = Pair::new();
    let b = p.owners[0];
    p.t[0].defer_send = true;
    p.until(|p| p.t[0].has("deferred") && p.service.usable(p.owners[1]));
    assert!(!p.t[0].uncertain);
    p.packet(1, "OPTIONS").unwrap();
    p.until(|p| p.t[1].has("200"));
    assert!(!p.t[0].uncertain);
    p.until(|p| p.t[0].uncertain && p.service.drained(b));
    assert_eq!(p.t[0].lines.iter().filter(|v| *v == "deferred").count(), 1);
    let d = p.service.uncertain(b.slot).unwrap();
    assert_eq!(d.space, Space::Dispatch);
    assert_eq!(
        p.feed(
            0,
            Input::Delivery {
                key: d.key,
                outcome: Outcome::Confirmed
            }
        ),
        Err(Error::WrongState)
    );
    p.service
        .reconcile(b, d.space, d.key.serial, Outcome::Rejected)
        .unwrap();
    p.finish();
}

#[test]
#[ignore = "explicit offline A22X_TEST_WORKER"]
fn external_serial_and_ussi_cancellation_are_scoped() {
    let mut p = Pair::new();
    p.online();
    for i in [0, 1] {
        let b = p.owners[i];
        assert_eq!(
            p.service
                .submit(b, 107, synthetic::boot(), Command::EnableMulti),
            Err(Error::Stale)
        );
        assert_eq!(
            p.service.submit(b, 114, 0, Command::EnableMulti),
            Err(Error::Stale)
        );
        assert_eq!(
            p.service.observe(
                b,
                114,
                synthetic::boot(),
                Observation::Incoming { epoch: 1 }
            ),
            Err(Error::InvalidArgs)
        );
        assert_eq!(
            p.feed(
                i,
                Input::Packet {
                    epoch: 0,
                    text: "bad"
                }
            ),
            Err(Error::Stale)
        );
        let start = client::UssiCommand::Start {
            cookie: 9,
            token: 20,
            deadline_ms: synthetic::boot() / 1_000_000 + 10000,
            text: "*0000000#",
        };
        assert_eq!(p.send(i, Command::Ussi(start)), 114);
        let cancel = client::UssiCommand::Cancel {
            cookie: 9,
            token: 20,
        };
        assert_eq!(p.send(i, Command::Ussi(cancel)), 121);
    }
    p.until(|p| p.t.iter().all(|t| t.has("ussi-121")));
    p.finish();
}

#[test]
#[ignore = "explicit offline A22X_TEST_WORKER"]
fn subscription_pauses_on_radio_gap_without_starving_peer_or_spinning() {
    for paused in 0..2 {
        let peer = paused ^ 1;
        let mut p = Pair::new();
        p.online();
        p.until(|p| (0..2).all(|s| p.subscribe_requests(s) > 0));
        p.radio(paused, false, true);
        p.send(paused, Command::EnableMulti);
        p.until(|p| p.t[paused].has("multi"));
        let before = [p.subscribe_requests(0), p.subscribe_requests(1)];
        p.until(|p| p.subscribe_requests(peer) > before[peer]);
        assert!(p.service.registered(p.owners[paused]) && !p.service.usable(p.owners[paused]));
        assert!(p.service.usable(p.owners[peer]));
        // Cross both initial deadlines, allowing one more independent peer
        // transmission. A hidden but expired timer must not force busy wakeups.
        p.until(|p| p.subscribe_requests(peer) > before[peer] + 1);
        assert_eq!(p.subscribe_requests(paused), before[paused]);
        p.turn();
        assert!(p
            .service
            .deadline_ns()
            .is_none_or(|t| t > synthetic::boot()));
        p.radio(paused, true, true);
        assert!(p
            .service
            .deadline_ns()
            .is_some_and(|t| t <= synthetic::boot()));
        p.turn();
        assert_eq!(p.subscribe_requests(paused), before[paused] + 1);
        assert!(p.service.usable(p.owners[paused]));
        p.finish();
        assert!(p.t.iter().all(|t| !t.uncertain));
    }
}

#[test]
#[ignore = "explicit offline A22X_TEST_WORKER"]
fn delayed_drain_drops_expired_registration_and_unsent_refresh() {
    for late in 0..2 {
        let mut p = Pair::new();
        p.t[late].life = 2;
        p.until(|p| p.t[late].confirm_written());
        assert!(!p.t[late].has("registered"));
        // Delay the reader only. The original process schedules renewal at
        // 1 s and expires at 2 s without an intervening external receipt.
        std::thread::sleep(std::time::Duration::from_millis(2200));
        p.until(|p| p.t[late].has("registration-expired") && p.t[late].has("withdraw"));
        for event in ["registered", "ussi", "refresh", "exchange"] {
            assert!(!p.t[late].has(event), "{event} appeared after expiry");
        }
        assert!(!p.service.registered(p.owners[late]));
        assert!(p.service.uncertain(p.owners[late].slot).is_none());
        p.until(|p| p.service.usable(p.owners[late ^ 1]));
        p.finish();
        assert_eq!(
            p.t[late].lines.iter().filter(|v| *v == "withdraw").count(),
            1
        );
    }
}
#[test]
#[ignore = "explicit offline A22X_TEST_WORKER"]
fn ussi_lost_precedes_withdrawal_once_and_stop_keeps_pipe_uncertainty() {
    for case in 0..4 {
        let mut p = Pair::new();
        p.online();
        for i in [0, 1] {
            p.t[i].lines.clear();
            let start = client::UssiCommand::Start {
                cookie: 9,
                token: 20 + i as u64,
                deadline_ms: synthetic::boot() / 1_000_000 + 10000,
                text: "*0000000#",
            };
            assert_eq!(p.send(i, Command::Ussi(start)), 114);
        }
        p.until(|p| (0..2).all(|i| p.ussi_invites(i) == 1));
        if case < 3 {
            for i in [0, 1] {
                let epoch = p.service.epoch(p.owners[i]).unwrap();
                match case {
                    0 => p.observe(
                        i,
                        Observation::Removed {
                            epoch,
                            event: client::Loss::Rejected,
                            matches: true,
                        },
                    ),
                    1 => p.observe(
                        i,
                        Observation::Failure {
                            epoch,
                            dialog: None,
                            cause: client::Failure::Io,
                        },
                    ),
                    _ => p.radio(i, true, false),
                }
            }
            p.until(|p| {
                p.t.iter()
                    .all(|t| t.has(["reg-rejected", "error", "session-changed"][case]))
            });
        }
        p.finish();
        for i in [0, 1] {
            let lost = format!("ussi-{}-Lost-114", 20 + i);
            let order = &p.t[i].lines;
            let lost_at = order.iter().position(|v| v == &lost).unwrap();
            let end_at = order
                .iter()
                .position(|v| v == ["reg-rejected", "error", "session-changed", "stopped"][case])
                .unwrap();
            assert!(lost_at < end_at);
            assert_eq!(order.iter().filter(|v| v.starts_with("ussi-")).count(), 1);
            assert!(!order.iter().any(|v| v == "initial"));
            assert_eq!(p.ussi_invites(i), 1);
            let doubt = p.service.uncertain(p.owners[i].slot);
            if case == 3 {
                let doubt = doubt.unwrap();
                assert_eq!(doubt.space, Space::Pipe);
                assert_eq!(doubt.serial, Some(114));
                assert_eq!(p.reattach(i), Err(Error::InProgress));
            } else {
                assert!(doubt.is_none());
            }
        }
    }
}
