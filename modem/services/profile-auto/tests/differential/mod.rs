use super::common::*;
use a22x_profile_auto::*;

fn reference_rows() -> String {
    if let Some(path) = std::env::var_os("A22X_PROFILE_AUTO_REFERENCE") {
        return std::fs::read_to_string(path).unwrap();
    }
    let script = std::process::Command::new("python3")
        .args(["-IB", "tests/differential/reference.py"])
        .output()
        .unwrap();
    assert!(
        script.status.success(),
        "{}",
        String::from_utf8_lossy(&script.stderr)
    );
    String::from_utf8(script.stdout).unwrap()
}

fn n(s: &str) -> u8 {
    s.parse().unwrap()
}

fn registration(w: &[&str]) {
    let r = |s| match s {
        "0" => Registration::Wait,
        "1" => Registration::Packet,
        "2" => Registration::Circuit,
        _ => unreachable!(),
    };
    let s = sample(
        n(w[1]),
        n(w[2]),
        n(w[3]),
        n(w[4]),
        n(w[5]).into(),
        n(w[6]).into(),
    );
    let mut state = State::new(true);
    let _ = state.track(CARD, clock(START), s).unwrap();
    assert_eq!(state.registration(), r(w[7]));
    let t = clock(START + CS_GRACE_NS);
    let _ = state.track(CARD, t, s).unwrap();
    assert_eq!(state.registration(), r(w[8]));
    for (legacy, expected) in [(false, w[9]), (true, w[10])] {
        let gate = s.guard(s.current.key(), t, state.registration(), legacy);
        assert_eq!(gate == Gate::Open, expected == "1", "{w:?}");
    }
}

fn blockers(w: &[&str]) {
    let mut s = ready();
    let e = &mut s.evidence;
    match w[1] {
        "line" => e.current_line = false,
        "flight" => e.no_flight = false,
        "bus" | "owner" => e.same_bus_owned = false,
        "awake" => e.awake = false,
        "query" => e.query_idle = false,
        "objects" => e.objects = false,
        "idle" => e.idle = false,
        "primary" => e.primary_query_done = false,
        "port" => e.port_ready = false,
        "generation" => e.line_generation = Some(1001),
        "reg1" => e.registration_count = Some(0),
        "lost" => e.lost = Some(1),
        "witness" => e.crosscheck = None,
        "mms" => e.mms_idle = false,
        "run" => e.legacy.d_run = Some(SEC + 1),
        "apn" => e.legacy.no_apn_override = false,
        "switch" => e.legacy.data_enabled = false,
        "ims" => e.legacy.ims_unregistered = false,
        "initial" => e.legacy.no_initial_pending = false,
        _ => unreachable!(),
    }
    for (legacy, expected) in [(false, w[2]), (true, w[3])] {
        let gate = s.guard(s.current.key(), clock(START), Registration::Packet, legacy);
        assert_eq!(gate == Gate::Open, expected == "1", "{w:?}");
    }
}

fn marker(w: &[&str]) {
    let mut first = reply();
    if w[1] == "4" {
        first.receipts[1] = Receipt {
            serial: 1,
            phase: 4,
            event: 0,
        };
    }
    first.head += u32::from(n(w[2]));
    let mut stored = pair();
    match w[3] {
        "0" => {}
        "1" => stored.serial += 1,
        "2" => stored.event += 1,
        "3" => stored.source += 1,
        "4" => stored.control += 1,
        _ => unreachable!(),
    }
    assert_eq!(stored.matches(first), w[4] == "1", "{w:?}");
}

fn decision(w: &[&str]) {
    let mut state = State::new(true);
    let t = settings(&mut state);
    let mut s = if w[2] == "1" {
        sample(2, 2, 3, 3, 6, 7)
    } else {
        ready()
    };
    let now = clock(START + SEC);
    let decision = state
        .complete(t, now, s, Completion::Settings(w[1] == "1"))
        .unwrap();
    let mut claims = 0;
    if let Some(build) = decision.ticket {
        let mut bytes = body();
        match w[3] {
            "2" => bytes[0] = 0,
            "3" => bytes[110] = 0,
            "4" => bytes[319] = 1,
            _ => {}
        }
        let profile = Profile::new(1, if w[3] == "5" { &bytes[..319] } else { &bytes });
        let result = if w[3] == "1" {
            Completion::Built(None)
        } else if let Ok(p) = profile {
            Completion::Built(Some(p))
        } else {
            Completion::Failed
        };
        let built = state.complete(build, now, s, result).unwrap();
        if let Some(claim) = built.ticket {
            claims += 1;
            s.evidence.legacy.attach_exists = Some(true);
            let submit = state
                .complete(claim, now, s, Completion::Claimed(Outcome::Confirmed))
                .unwrap()
                .ticket
                .unwrap();
            let proof = Recheck::Submit {
                profile: profile.unwrap(),
                original: &bytes,
                rebuilt: &bytes,
                same_selection: true,
            };
            assert!(state.authorize(submit, now, s, proof));
            let outcome = if w[4] == "1" {
                Outcome::Confirmed
            } else {
                Outcome::Unknown
            };
            let _ = state
                .complete(submit, now, s, Completion::Submitted(outcome))
                .unwrap();
        }
    }
    let status = match w[5] {
        "policy" => Work::Policy,
        "unavailable" => Work::Unavailable,
        "submitted" => Work::Submitted,
        "uncertain" => Work::Uncertain,
        "held" => Work::Held,
        _ => unreachable!(),
    };
    assert_eq!(state.work(), status, "{w:?}");
    assert_eq!(claims, n(w[6]));
    // An allowed profile whose registration moved is prepared again at once.
    let pause = if w[1] == "1" && w[2] == "1" && w[7] == "30" {
        1
    } else {
        u64::from(n(w[7]))
    };
    assert_eq!(
        state
            .deadline_ns()
            .map_or(0, |t| (t - now.boottime_ns) / SEC),
        pause,
        "{w:?}"
    );
}

#[test]
fn automatic_profile_matches_python() {
    let rows = reference_rows();
    let mut count = 0;
    for line in rows.lines() {
        let w: Vec<_> = line.split_ascii_whitespace().collect();
        match w[0] {
            "R" => registration(&w),
            "G" => {
                let mut s = ready();
                s.evidence.legacy.flags = w[1].parse().ok();
                s.evidence.legacy.allowed_modes = n(w[2]).into();
                assert_eq!(
                    s.guard(s.current.key(), clock(START), Registration::Packet, true)
                        == Gate::Open,
                    w[3] == "1"
                );
            }
            "C" => {
                let mut s = ready();
                s.evidence.wake_offset_ns = w[1].parse().ok();
                assert_eq!(
                    s.guard(s.current.key(), clock(START), Registration::Packet, false)
                        == Gate::Open,
                    w[2] == "1"
                );
            }
            "B" => blockers(&w),
            "M" => marker(&w),
            "D" => decision(&w),
            _ => unreachable!(),
        }
        count += 1;
    }
    assert_eq!(count, 4175);
    println!("AutomaticProfile matched {count} synthetic Python cases");
}
