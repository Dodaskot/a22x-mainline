use a22x_mm_scheduler::*;
use std::fmt::Debug;
use std::process::Command;

fn config(mask: u32) -> Config {
    Config {
        radio_events: mask & 1 != 0,
        secondary: mask & 2 != 0,
        secondary_profile: mask & 4 != 0,
        secondary_data: mask & 8 != 0,
        native_source: false,
    }
}

fn facts(mask: u32) -> Facts {
    let flag = |n: u32| mask & (1_u32 << n) != 0;
    Facts {
        state_available: flag(4),
        present: flag(5),
        connected: flag(6),
        link_missing: flag(7),
        locked: flag(8),
        data_off: flag(9),
        recovery_bound: flag(10),
        state_changed: flag(11),
        session: flag(12),
        secondary_ims: flag(13),
        addresses_changed: flag(14),
        recovery_due: flag(15),
        authority_current: flag(16),
    }
}

fn reading(value: &str) -> Option<bool> {
    match value {
        "0" => Some(false),
        "1" => Some(true),
        "2" => None,
        _ => panic!("unexpected reading"),
    }
}

fn labels<T: Debug>(steps: impl IntoIterator<Item = T>) -> String {
    let list = steps
        .into_iter()
        .map(|step| format!("{step:?}"))
        .collect::<Vec<_>>();
    if list.is_empty() {
        "-".to_owned()
    } else {
        list.join(",")
    }
}

fn network(config: Config, event: NetworkEvent) -> String {
    let mut scheduler = Scheduler::default();
    scheduler
        .start_owned(124, Clock::default(), config)
        .unwrap();
    let plan = scheduler.network(124, event).unwrap();
    if let Some(value) = plan.enable {
        return format!("Enable({value})");
    }
    let mut actions = Vec::new();
    if plan.cancel_prepare {
        actions.push("CancelPrepare");
    }
    if plan.invalidate_settings {
        actions.push("Invalidate");
    }
    if plan.forget_binding {
        actions.push("ForgetRecovery");
    }
    if actions.is_empty() {
        actions.push("-");
    }
    actions.join(",")
}

fn run(config: Config, case: &str, code: &str) -> String {
    let mut scheduler = Scheduler::claiming(config);
    if matches!(case, "3" | "4") {
        scheduler
            .start_owned(124, Clock::default(), config)
            .unwrap();
    }
    let exit = match case {
        "0" | "3" => Exit::NameLost { bus_open: true },
        "1" => Exit::NameLost { bus_open: false },
        "2" => Exit::StartupFailed,
        "4" => Exit::Terminate,
        _ => panic!("unexpected exit"),
    };
    let stop = scheduler.shutdown(exit).unwrap();
    assert_eq!(stop.code.to_string(), code);
    format!("{},{}", labels(CLAIM_ORDER), labels(stop.order()))
}

#[test]
fn match_original_poll_startup_network_ownership_and_timers() {
    let mut oracle = Command::new("python3");
    oracle.args(["-IB", "tests/oracle.py"]);
    if let Some(path) = std::env::var_os("MM_SCHEDULER_SOURCE") {
        oracle.arg(path);
    }
    let out = oracle.output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut counts = [0; 6];
    let mut timer = Scheduler::default();
    for row in std::str::from_utf8(&out.stdout).unwrap().lines() {
        let fields = row.split_ascii_whitespace().collect::<Vec<_>>();
        let mask: u32 = fields[1].parse().unwrap();
        let cfg = config(mask);
        let observed = match fields[0] {
            "P" => {
                counts[0] += 1;
                labels(cfg.poll_order(facts(mask)))
            }
            "S" => {
                counts[1] += 1;
                let start = Scheduler::default()
                    .start_owned(124, Clock::default(), cfg)
                    .unwrap();
                let wwan = reading(fields[2]);
                assert_eq!(start.legacy_seed().to_string(), fields[3]);
                assert_eq!(start.paired_off(mask & 16 != 0, wwan), fields[4] == "1");
                labels(start.order(wwan))
            }
            "R" => {
                counts[2] += 1;
                run(cfg, fields[2], fields[3])
            }
            "W" => {
                counts[3] += 1;
                network(cfg, NetworkEvent::Wwan(reading(fields[2])))
            }
            "N" => {
                counts[4] += 1;
                network(
                    cfg,
                    NetworkEvent::Owner {
                        occupied: fields[2] == "1",
                        changed: fields[3] == "1",
                    },
                )
            }
            "T" => {
                counts[5] += 1;
                let appear: u64 = fields[2].parse().unwrap();
                let ms: u64 = fields[3].parse().unwrap();
                let now = Clock {
                    boot_ns: ms * 1_000_000,
                    monotonic_ns: ms * 1_000_000,
                };
                if ms == 0 {
                    timer = Scheduler::default();
                    timer.start_owned(124, now, cfg).unwrap();
                    // The synthetic event reader has already acquired its watch.
                    timer.activity(now, Activity::default()).unwrap();
                }
                let plan = timer
                    .turn(
                        now,
                        Input {
                            present: ms >= appear,
                            ..Input::default()
                        },
                    )
                    .unwrap();
                assert_eq!(plan.poll, plan.general || plan.initial);
                labels(plan.timers())
            }
            _ => panic!("unexpected fixture {row}"),
        };
        assert_eq!(observed, *fields.last().unwrap(), "{row}");
    }
    assert_eq!(counts, [8192, 96, 160, 288, 384, 670]);
    println!(
        "Python differential PASS {} rows {counts:?}",
        counts.iter().sum::<usize>()
    );
}
