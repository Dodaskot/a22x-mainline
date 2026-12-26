// SPDX-License-Identifier: GPL-2.0-or-later
//! Counters of two starts of the phone, without addresses, and a model.
use super::*;

const DEAD: &str = "v=1 tx=928 tx_err=0 lost=0 pre_empty=783 pre_busy=89 pre_unsynced=0 pre_used=0 isolated_drained=710 isolated_waiting=65 late4=0 late6=0 rx=41 bad=0 multi=0 polls=10204 reorder=0 reload=0 reopen=0 lane=0 phase=5 cfg4=0 cfg6=1 prefix=1 rs=1 ra=4 published=1 alias_err=0 bound=1 selected_pio=0 pio=4 withdrawn=0 deprecated=0 invalid=0 no_auto=0 drift=0 post=3 same6=867 other6=2 unknown6=0 v4=3 unclassified=0 tx_ch=0 ra_ch=0\n";
const LATER: [&str; 2] = ["same6=867", "same6=1033"];

const FIRST: Session = Session {
    slot: Slot::One,
    stamps_ms: [Some(9914), Some(5642), Some(5669), Some(6471), Some(6821)],
    switches: 0,
};
const SECOND: Session = Session {
    slot: Slot::One,
    stamps_ms: [Some(9914), Some(95_000), Some(95_030), Some(95_800), None],
    switches: 0,
};

fn seen(sent: u64, received: u64, announced: u64) -> Counters {
    Counters {
        sent,
        received,
        announced,
        reopened: 0,
        renewed: None,
        alone6: false,
        deaf6: false,
    }
}

#[test]
fn the_dead_session_of_two_starts_is_opened_exactly_once_again() {
    let read = |text: &str| Counters::parse(text, ["3\n", "3\n"], Slot::One).unwrap();
    let (a, b) = (read(DEAD), read(&DEAD.replace(LATER[0], LATER[1])));
    assert_eq!((a.sent, a.received, a.announced), (867, 3, 4));
    let mut stall = Stall::default();
    // 219 s between the two readings, taken every 2 s by the service.
    let (mut opened, mut at) = (0, 0);
    for t in (0..=218_000u64).step_by(2_000) {
        let sent = a.sent + (b.sent - a.sent) * t / 218_000;
        if !stall.wants(FIRST) {
            continue;
        }
        if stall.observe(FIRST, seen(sent, 3, 4), true, t) == Verdict::Reopen {
            stall.reopened(FIRST, t);
            (opened, at) = (opened + 1, t);
        }
    }
    assert_eq!(opened, 1);
    assert!((20_000..=30_000).contains(&at), "{at}");
    eprintln!("dead session: before never, after {at} ms at 0.76 packets a second");
    // The named session answers at once and is then left alone.
    let mut next = seen(b.sent, 3, 1);
    next.reopened = 1;
    assert_eq!(stall.observe(SECOND, next, true, 230_000), Verdict::Wait);
    next.received = 5;
    assert_eq!(
        stall.observe(SECOND, next, true, 232_000),
        Verdict::Alive(true)
    );
    assert!(!stall.wants(SECOND));
}

#[test]
fn a_session_with_any_answer_is_left_alone() {
    // Already answered before the first look at the first session.
    let mut stall = Stall::default();
    assert_eq!(
        stall.observe(FIRST, seen(40, 9, 4), true, 0),
        Verdict::Alive(false)
    );
    assert!(!stall.wants(FIRST));
    // One answer among any number of packets, however late.
    for answer in [1, 9, 14] {
        let mut stall = Stall::default();
        for i in 0..100 {
            let rx = 3 + u64::from(i >= answer);
            if !stall.wants(FIRST) {
                assert_eq!(i, answer + 1);
                break;
            }
            let verdict = stall.observe(FIRST, seen(i, rx, 3), true, i * 1_000);
            assert_eq!(verdict == Verdict::Alive(false), i == answer);
            assert_ne!(verdict, Verdict::Reopen);
        }
        assert!(!stall.wants(FIRST));
    }
}

#[test]
fn silence_announcements_and_a_fresh_burst_are_no_evidence() {
    let mut stall = Stall::default();
    // Nothing was sent for a day, only the router announced itself.
    for i in 0..1_440 {
        assert_eq!(
            stall.observe(FIRST, seen(9, 3 + i, 4 + i), true, i * 60_000),
            Verdict::Wait
        );
    }
    // Then a burst. Its answers have the whole time from now on.
    let t = 86_400_000;
    let (rx, ra) = (3 + 1_439, 4 + 1_439);
    assert_eq!(
        stall.observe(FIRST, seen(60, rx, ra), true, t),
        Verdict::Wait
    );
    assert_eq!(
        stall.observe(FIRST, seen(61, rx, ra), true, t + SILENT_MS - 1),
        Verdict::Wait
    );
    assert_eq!(
        stall.observe(FIRST, seen(61, rx + 1, ra), true, t + SILENT_MS),
        Verdict::Alive(false)
    );
}

#[test]
fn an_interruption_starts_the_evidence_again() {
    for cut in 0..5 {
        let mut stall = Stall::default();
        assert_eq!(stall.observe(FIRST, seen(0, 3, 4), true, 0), Verdict::Wait);
        assert_eq!(
            stall.observe(FIRST, seen(20, 3, 4), true, 1_000),
            Verdict::Wait
        );
        let (mut session, mut now) = (FIRST, seen(30, 3, 4));
        match cut {
            // A call or no registration, a new session, a restarted counter.
            0 => stall.pause(),
            1 => session = SECOND,
            2 => now.reopened = 1,
            3 => now.sent = 5,
            _ => now.received = 1,
        }
        assert_eq!(
            stall.observe(session, now, true, 60_000),
            Verdict::Wait,
            "{cut}"
        );
        now.sent += SENT;
        assert_eq!(
            stall.observe(session, now, true, 61_000),
            Verdict::Wait,
            "{cut}"
        );
        // One which was opened again must also be old enough.
        let verdict = stall.observe(session, now, true, 61_000 + SILENT_MS);
        assert_eq!(verdict == Verdict::Reopen, cut != 2, "{cut}");
        let old = 9_914 + 5_642 + SPACING_MS;
        assert_eq!(
            stall.observe(session, now, true, old),
            Verdict::Reopen,
            "{cut}"
        );
    }
}

#[test]
fn repeats_are_rare_and_end_even_if_the_service_fails_each_time() {
    // No new session ever helps. One look each 2 s for a day.
    for crashing in [false, true] {
        let mut stall = Stall::default();
        let (mut opened, mut def) = (Vec::new(), 0u64);
        for t in (20_000..86_400_000u64).step_by(2_000) {
            let session = Session {
                slot: Slot::One,
                stamps_ms: [Some(10_000), Some(def), None, None, None],
                switches: 0,
            };
            let mut now = seen(t / 1_000, 0, 0);
            now.reopened = opened.len() as u64;
            if stall.wants(session) && stall.observe(session, now, true, t) == Verdict::Reopen {
                stall.reopened(session, t);
                opened.push(t);
                def = t - 10_000 + 2_000;
                if crashing {
                    stall = Stall::default();
                }
            }
        }
        assert!(opened.windows(2).all(|w| w[1] - w[0] >= SPACING_MS));
        // The total then ends with the module's count, see `renew`.
        if !crashing {
            assert_eq!(opened.len(), FAILURES as usize);
        }
    }
}

#[test]
fn an_unknown_age_never_opens_a_second_time() {
    let session = Session {
        slot: Slot::One,
        stamps_ms: [None; 5],
        switches: 0,
    };
    let mut now = seen(0, 0, 0);
    now.reopened = 1;
    let mut stall = Stall::default();
    for t in 0..2_000 {
        now.sent = t;
        assert_eq!(stall.observe(session, now, true, t * 1_000), Verdict::Wait);
    }
}

#[test]
fn random_sessions_never_lose_a_working_one() {
    let mut x = 0x1234_5678_9abc_def1u64;
    let mut random = |n: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % n
    };
    let (mut dead_opened, mut dead) = (0, 0);
    for case in 0..20_000 {
        let works = case % 2 == 0;
        let mut stall = Stall::default();
        let (mut now, mut t, mut unanswered) = (seen(random(50), 3, 4), 0, 0);
        let mut opened = 0;
        for _ in 0..60 {
            t += 1 + random(4_000);
            // The answers of the last interval come first.
            if works && unanswered > 0 {
                now.received += 1 + random(unanswered);
            }
            unanswered = random(8);
            now.sent += unanswered;
            if random(20) == 0 {
                now.received += 1;
                now.announced += 1;
            }
            if random(200) == 0 {
                stall.pause();
            }
            if stall.wants(FIRST) && stall.observe(FIRST, now, true, t) == Verdict::Reopen {
                stall.reopened(FIRST, t);
                opened += 1;
            }
        }
        assert!(opened <= u32::from(!works));
        dead += u32::from(!works);
        dead_opened += opened;
    }
    assert!(dead_opened > dead * 9 / 10, "{dead_opened} of {dead}");
}

#[test]
fn an_ambiguous_record_is_no_evidence() {
    let read = |text: &str, rx| Counters::parse(text, rx, Slot::One);
    assert!(read(DEAD, ["3\n", "3\n"]).is_some());
    for rx in [["3\n", "4\n"], ["", ""], ["-3", "-3"], ["x", "x"]] {
        assert_eq!(read(DEAD, rx), None);
    }
    for (old, new) in [
        ("lane=0", "lane=1"),
        ("phase=5", "phase=4"),
        ("v=1 ", "v=2 "),
        ("v=1 ", ""),
        ("cfg6=1", "cfg6=0"),
        ("cfg4=0", "cfg4=2"),
        ("ra=4", "ra="),
        ("ra=4", "ra=4 ra=4"),
        ("same6=867", "same6=0x3"),
        ("same6=867", "same6"),
        ("reopen=0", ""),
    ] {
        assert!(DEAD.contains(old));
        assert_eq!(read(&DEAD.replacen(old, new, 1), ["3", "3"]), None, "{new}");
    }
    // Packets without an address of this session do not count.
    let both = DEAD.replace("cfg4=0", "cfg4=1");
    assert_eq!(read(&both, ["3", "3"]).unwrap().sent, 870);
    assert_eq!(read(DEAD, ["3", "3"]).unwrap().sent, 867);
}

#[test]
fn only_an_undisturbed_lte_registration_counts() {
    let good = "stop=0 error=0 blocked=0 state=2 registered=12 act=33 pdn=5 t_first=1";
    assert!(attached(good, None));
    assert!(attached(&good.replace("state=2", "state=6"), None));
    for (old, new) in [
        ("stop=0", "stop=1"),
        ("error=0", "error=7"),
        ("blocked=0", "blocked=1"),
        ("blocked=0", ""),
        ("state=2", "state=1"),
        ("registered=12", "registered=4"),
        ("act=33", "act=3"),
        ("act=33", "act=33 act=33"),
        ("pdn=5", "pdn=3"),
    ] {
        assert!(!attached(&good.replace(old, new), None), "{new}");
    }
}

/// A nameless first session as seen at both starts which were watched.
fn suspect(sent: u64) -> Counters {
    Counters {
        alone6: true,
        ..seen(sent, 3, 4)
    }
}

/// The service with its real pacing on a session which opens at 0 and
/// stays silent. Milliseconds until it is opened again.
fn silent(paced: bool, dual: bool, packets_s: f64) -> Option<u64> {
    use crate::{
        calm::{Calm, Step},
        source::Mark,
    };
    const MS: u64 = 1_000_000;
    let (mut calm, mut stall) = (Calm::default(), Stall::default());
    let (mut now, mut access) = (0u64, 1_500 * MS);
    while now < 600_000 * MS {
        let left = if paced && stall.paced(FIRST, now / MS) {
            access.saturating_sub(now)
        } else {
            3_600_000 * MS
        };
        let rest = || Some(std::time::Duration::from_nanos(left));
        match calm.decide(now, true, rest, || Some(Mark::fixture(0))) {
            Step::Rest(sleep) => now += sleep.as_nanos() as u64,
            Step::Turn => {
                if now >= access {
                    let ms = now / MS;
                    access = now + if paced { 1_000 } else { 2_000 } * MS;
                    stall.seen(FIRST, ms);
                    let sent = (packets_s * ms as f64 / 1_000.0) as u64;
                    if stall.observe(FIRST, suspect(sent), dual, ms) == Verdict::Reopen {
                        return Some(ms);
                    }
                }
                now += 150 * MS;
            }
        }
    }
    None
}

#[test]
fn a_silent_first_session_is_found_in_seconds_at_the_real_pace_of_the_service() {
    for rate in [0.76, 1.0, 2.0, 5.0] {
        let before = silent(false, false, rate).unwrap();
        let after = silent(true, true, rate).unwrap();
        eprintln!("silent session, {rate} packets/s: before {before} ms, after {after} ms");
        assert!(before >= 20_000, "{before}");
        assert!(after <= 11_000, "{after}");
    }
}

#[test]
fn the_shorter_rule_is_only_for_the_first_nameless_looking_session() {
    let run = |session, now: Counters, dual| {
        let mut stall = Stall::default();
        (0..=9_000)
            .step_by(1_000)
            .any(|t| stall.observe(session, now, dual, t) == Verdict::Reopen)
    };
    assert!(run(FIRST, suspect(5), true));
    assert!(!run(FIRST, suspect(4), true));
    // Only one family was wanted, both came, or it is a later session.
    assert!(!run(FIRST, suspect(50), false));
    assert!(!run(FIRST, seen(50, 3, 4), true));
    let switched = Session {
        switches: 1,
        ..FIRST
    };
    assert!(!run(switched, suspect(50), true));
    let again = Counters {
        reopened: 1,
        ..suspect(50)
    };
    assert!(!run(FIRST, again, true));
    // An answer within its time keeps the session, also a slow one.
    for answer in [1, 2_000, 4_900] {
        let mut stall = Stall::default();
        for t in (0..60_000).step_by(100) {
            let mut now = suspect(t / 100);
            now.received += u64::from(t >= answer);
            if stall.wants(FIRST) {
                assert_ne!(stall.observe(FIRST, now, true, t), Verdict::Reopen);
            }
        }
        assert!(!stall.wants(FIRST));
    }
}

#[test]
fn the_service_does_not_watch_an_undecided_session_for_ever() {
    let mut stall = Stall::default();
    assert!(stall.paced(FIRST, 5));
    stall.seen(FIRST, 1_000);
    assert!(stall.paced(FIRST, 1_000 + PACED_MS - 1));
    stall.seen(FIRST, 50_000);
    assert!(!stall.paced(FIRST, 1_000 + PACED_MS));
    assert!(stall.paced(SECOND, 1_000 + PACED_MS));
    stall.reopened(SECOND, 70_000);
    assert!(!stall.paced(SECOND, 70_000));
}

/// The switch which failed on a phone: IPv4 and IPv6 were configured, no
/// router answered, and nothing came back.
const SECOND_DEAD: &str = "v=1 tx=521 tx_err=0 lost=0\nrx=362 bad=0 multi=0 polls=18453 reorder=0 reload=0 reopen=1 renewed=0\nlane=1 phase=5 cfg4=1 cfg6=1 prefix=0 rs=4 ra=0\nsame6=72 other6=41 unknown6=10 v4=289\n";

fn switched(n: u64) -> Session {
    Session {
        slot: Slot::Two,
        stamps_ms: [Some(10_063), Some(2_599_176 + n), None, None, None],
        switches: n,
    }
}

#[test]
fn a_dead_session_of_the_other_sim_is_opened_again_once_after_each_switch() {
    let read = |text: &str, slot| Counters::parse(text, ["131\n", "131\n"], slot);
    // Before: the record of SIM2 was no evidence at all.
    assert!(read(SECOND_DEAD, Slot::One).is_none());
    let dead = read(SECOND_DEAD, Slot::Two).unwrap();
    assert!(dead.deaf6 && !dead.alone6 && dead.renewed == Some(0));
    let mut stall = Stall::default();
    let mut t = 2_618_700;
    for n in [1, 3, 5, 7, 9] {
        let mut now = dead;
        (now.reopened, now.renewed) = (n, Some(0));
        let (start, mut opened) = (t, None);
        for _ in 0..600 {
            t += 1_000;
            now.sent += 1;
            if stall.wants(switched(n))
                && stall.observe(switched(n), now, true, t) == Verdict::Reopen
            {
                stall.reopened(switched(n), t);
                assert!(opened.replace(t - start).is_none());
            }
        }
        let after = opened.unwrap();
        eprintln!("dead SIM2 session after switch {n}: opened again after {after} ms");
        assert!((5_000..=9_000).contains(&after));
        // The next one is just as dead. It waits, and three times is all.
        for (k, limit) in [(1, 600_000), (2, 600_000), (3, u64::MAX)] {
            let mut next = switched(n);
            next.stamps_ms[1] = Some(t - 10_063);
            (now.reopened, now.renewed) = (n + k, Some(k));
            let begin = t;
            let mut again = None;
            for _ in 0..1_000 {
                t += 1_000;
                now.sent += 1;
                if stall.wants(next) && stall.observe(next, now, true, t) == Verdict::Reopen {
                    stall.reopened(next, t);
                    again = Some(t - begin);
                }
            }
            assert_eq!(again.is_some(), limit != u64::MAX, "{n} {k}");
            assert!(again.is_none_or(|ms| ms >= limit));
        }
    }
}

#[test]
fn a_working_session_after_a_switch_is_left_alone() {
    let mut stall = Stall::default();
    let mut now = Counters {
        renewed: Some(0),
        reopened: 1,
        ..seen(300, 131, 4)
    };
    for t in 0..100 {
        now.sent += 3;
        now.received += u64::from(t == 4);
        if stall.wants(switched(1)) {
            assert_ne!(
                stall.observe(switched(1), now, true, t * 1_000),
                Verdict::Reopen
            );
        }
    }
    assert!(!stall.wants(switched(1)));
    // An older module: refused, and never asked again for this session.
    let mut old = Stall::default();
    old.unsupported(switched(1));
    assert!(!old.wants(switched(1)) && old.wants(switched(2)));
}

#[test]
fn the_registration_of_the_sim_with_the_session_counts() {
    let away = "stop=0 error=0 blocked=0 state=0 registered=0 act=255 pdn=5";
    let here = "stop=0 error=0 blocked=0 state=2 registered=12 act=33 pdn=5";
    assert!(attached(away, Some(true)) && attached(here, Some(true)));
    assert!(!attached(here, Some(false)) && !attached(away, None));
    assert!(!attached(&here.replace("pdn=5", "pdn=0"), Some(true)));
    assert!(!attached(&here.replace("stop=0", "stop=1"), Some(true)));
}
