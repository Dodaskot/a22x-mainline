// SPDX-License-Identifier: GPL-2.0-or-later
//! Each tape specifies all expected callbacks, including payloads, results
//! and order. Unexpected calls, retries, or unused results fail the test.
use super::*;
use std::{vec, vec::Vec};

#[derive(Debug, Clone, Copy)]
enum Step<const N: usize = 2> {
    Pre(Result<()>),
    Boot(Result<Mode>),
    Count(Result<u8>),
    Write(u8, Result<()>),
    Sync(Result<()>),
    Prepare(Result<()>),
    Activate(Runtime, Result<()>),
    Ready(Result<()>),
    Tick(Result<Duration>),
    Finished(Result<bool>),
    Stopping(Result<bool>),
    Fs(Result<bool>),
    Mark(Result<()>),
    Map(Result<Links<N>>),
    Down(usize, u32, Result<()>),
    Available(Result<bool>),
    Stop(Result<()>),
    Wait(Result<()>),
    Parked(Result<bool>),
    Off(Result<bool>),
    Park(Result<()>),
}
use Step::*;

struct Tape<const N: usize = 2>(std::vec::IntoIter<Step<N>>);

impl<const N: usize> Tape<N> {
    fn next(&mut self, name: &str) -> Step<N> {
        self.0.next().unwrap_or_else(|| panic!("unexpected {name}"))
    }

    fn exhausted(mut self) {
        assert!(self.0.next().is_none(), "unused callback");
    }
}

macro_rules! observation {
    ($fn:ident, $kind:ident, $type:ty) => {
        fn $fn(&mut self) -> Result<$type> {
            match self.next(stringify!($fn)) {
                $kind(result) => result,
                got => panic!("{} invoked instead of {got:?}", stringify!($fn)),
            }
        }
    };
}

impl<const N: usize> Ports<N> for Tape<N> {
    observation!(preflight, Pre, ());
    observation!(mode, Boot, Mode);
    observation!(count, Count, u8);
    observation!(sync, Sync, ());
    observation!(prepare, Prepare, ());
    observation!(ready, Ready, ());
    observation!(finished, Finished, bool);
    observation!(stopping, Stopping, bool);
    observation!(fs_ready, Fs, bool);
    observation!(mark_stopping, Mark, ());
    observation!(links, Map, Links<N>);
    observation!(stop_available, Available, bool);
    observation!(request_stop, Stop, ());
    observation!(parked, Parked, bool);
    observation!(power_off, Off, bool);
    observation!(park, Park, ());

    fn write_count(&mut self, value: u8) -> Result<()> {
        let Write(want, result) = self.next("write") else {
            panic!("unexpected write")
        };
        assert_eq!(value, want);
        result
    }
    fn activate(&mut self, choice: Runtime) -> Result<()> {
        let Activate(want, result) = self.next("activate") else {
            panic!("unexpected activation")
        };
        assert_eq!(choice, want);
        result
    }
    fn tick(&mut self, period: Duration) -> Result<Duration> {
        assert_eq!(period, Duration::from_secs(2));
        let Tick(result) = self.next("tick") else {
            panic!("unexpected tick")
        };
        result
    }
    fn down(&mut self, slot: usize, ifindex: u32) -> Result<()> {
        let Down(i, n, result) = self.next("down") else {
            panic!("unexpected down")
        };
        assert_eq!((slot, ifindex), (i, n));
        result
    }
    fn wait_finished(&mut self, limit: Duration) -> Result<()> {
        assert_eq!(limit, Duration::from_secs(15));
        let Wait(result) = self.next("wait") else {
            panic!("unexpected wait")
        };
        result
    }
}

const GOOD: Result<()> = Ok(());
const BAD: Result<()> = Err(Error::Unknown);
const YES: Result<bool> = Ok(true);
const NO: Result<bool> = Ok(false);
const UNKNOWN: Result<bool> = Err(Error::Unknown);
const EMPTY: Links = [None, None];
const BEGIN: [Step; 2] = [Pre(GOOD), Boot(Ok(Mode::Normal0))];

fn link(ifindex: u32, up: bool) -> Option<Link> {
    Some(Link { ifindex, up })
}
fn tick(secs: u64) -> Step {
    Tick(Ok(Duration::from_secs(secs)))
}
fn check_start(script: Vec<Step>, reserve: bool, result: Result<Exit>) {
    let mut tape = Tape(script.into_iter());
    assert_eq!(start(&mut tape, reserve), result);
    tape.exhausted();
}
fn check_stop(script: Vec<Step>, result: Result<()>) {
    let mut tape = Tape(script.into_iter());
    assert_eq!(stop(&mut tape), result);
    tape.exhausted();
}
fn committed(n: u8) -> Vec<Step> {
    let mut script = BEGIN.to_vec();
    script.extend([
        Count(Ok(n)),
        Count(Ok(n)),
        Write(n + 1, GOOD),
        Count(Ok(n + 1)),
        Sync(GOOD),
    ]);
    script
}
fn ready(n: u8, choice: Runtime) -> Vec<Step> {
    let mut script = committed(n);
    script.extend([Prepare(GOOD), Activate(choice, GOOD), Ready(GOOD)]);
    script
}
fn running(tail: Vec<Step>, result: Result<Exit>) {
    let mut script = ready(0, Runtime::Primary);
    script.extend(tail);
    check_start(script, false, result);
}

#[test]
fn count_language_is_exact_and_encoding_has_no_lf() {
    assert_eq!(parse_count(&[]), Err(Error::Count));
    for n in 0u8..=255 {
        let accept = (b'0'..=b'3').contains(&n);
        let expected = if accept {
            Ok(n - b'0')
        } else {
            Err(Error::Count)
        };
        assert_eq!(parse_count(&[n]), expected);
        let encoded = if n <= 3 {
            Ok([b'0' + n])
        } else {
            Err(Error::Count)
        };
        assert_eq!(encode_count(n), encoded);
        for b in 0u8..=255 {
            assert_eq!(
                parse_count(&[n, b]),
                if b == b'\n' {
                    expected
                } else {
                    Err(Error::Count)
                }
            );
        }
        assert_eq!(parse_count(&[n, b'\n', b'\n']), Err(Error::Count));
    }
}

#[test]
fn all_count_consent_combinations_have_only_three_admissible_choices() {
    for n in 0u8..=255 {
        for reserve in [false, true] {
            let choice = match (n, reserve) {
                (0..=2, false) => Some(Runtime::Primary),
                (1, true) | (2, true) => Some(Runtime::Reserve),
                _ => None,
            };
            if let Some(choice) = choice {
                let mut script = ready(n, choice);
                script.extend([tick(2), Finished(YES), Stopping(YES)]);
                check_start(script, reserve, Ok(Exit::ExecStop));
            } else {
                let mut script = BEGIN.to_vec();
                script.push(Count(Ok(n)));
                let error = if n > 3 {
                    Error::Count
                } else if n == 3 {
                    Error::Limit
                } else {
                    Error::Consent
                };
                check_start(script, reserve, Err(error));
            }
        }
    }
}

#[test]
fn no_action_before_preflight_mode_fresh_counter_readback_and_sync() {
    check_start(vec![Pre(BAD)], false, Err(Error::Unknown));
    check_start(
        vec![Pre(GOOD), Boot(Err(Error::Unknown))],
        false,
        Err(Error::Unknown),
    );
    check_start(
        vec![Pre(GOOD), Boot(Ok(Mode::Other))],
        false,
        Err(Error::Mode),
    );
    for n in 0..=2 {
        let mut script = BEGIN.to_vec();
        let phases = [
            (Count(Ok(n)), Count(Err(Error::Unknown))),
            (Count(Ok(n)), Count(Err(Error::Unknown))),
            (Write(n + 1, GOOD), Write(n + 1, BAD)),
            (Count(Ok(n + 1)), Count(Err(Error::Unknown))),
            (Sync(GOOD), Sync(BAD)),
        ];
        for (ok, failure) in phases {
            let mut failed = script.clone();
            failed.push(failure);
            check_start(failed, n > 0, Err(Error::Unknown));
            script.push(ok);
        }
        for index in [3, 5] {
            let mut mismatch = script[..index].to_vec();
            mismatch.push(Count(Ok(if index == 3 { n + 1 } else { n })));
            check_start(mismatch, n > 0, Err(Error::CountChanged));
        }
    }
}

#[test]
fn failed_prepare_needs_positive_idle_proof_before_one_park() {
    for tail in [
        vec![Map(Err(Error::Unknown))],
        vec![Map(Ok([link(1, false), None]))],
        vec![Map(Ok([None, link(2, true)]))],
        vec![Map(Ok(EMPTY)), Available(YES)],
        vec![Map(Ok(EMPTY)), Available(UNKNOWN)],
        vec![Map(Ok(EMPTY)), Available(NO), Stopping(YES)],
        vec![Map(Ok(EMPTY)), Available(NO), Stopping(UNKNOWN)],
        vec![Map(Ok(EMPTY)), Available(NO), Stopping(NO), Park(BAD)],
        vec![Map(Ok(EMPTY)), Available(NO), Stopping(NO), Park(GOOD)],
    ] {
        let mut script = committed(0);
        script.push(Prepare(BAD));
        script.extend(tail);
        check_start(script, false, Err(Error::Unknown));
    }
}

fn full_stop() -> [Step; 11] {
    [
        Mark(GOOD),
        Map(Ok(EMPTY)),
        Finished(NO),
        Map(Ok(EMPTY)),
        Available(YES),
        Stop(GOOD),
        Wait(GOOD),
        Finished(YES),
        Map(Ok(EMPTY)),
        Parked(NO),
        Park(GOOD),
    ]
}

#[test]
fn activation_or_ready_error_stops_once_without_fallback() {
    for (n, choice) in [
        (0, Runtime::Primary),
        (1, Runtime::Reserve),
        (2, Runtime::Reserve),
    ] {
        for activated in [false, true] {
            for mark_fails in [false, true] {
                let mut script = committed(n);
                script.extend([
                    Prepare(GOOD),
                    Activate(choice, if activated { GOOD } else { BAD }),
                ]);
                if activated {
                    script.push(Ready(BAD));
                }
                if mark_fails {
                    script.push(Mark(BAD));
                } else {
                    script.extend(full_stop());
                }
                check_start(script, n > 0, Err(Error::Unknown));
            }
        }
    }
}

#[test]
fn explicit_stop_is_the_only_handoff_after_terminal_or_unknown_status() {
    for terminal in [YES, UNKNOWN] {
        running(
            vec![tick(2), Finished(terminal), Stopping(YES)],
            Ok(Exit::ExecStop),
        );
        running(
            vec![tick(2), Finished(terminal), Stopping(UNKNOWN)],
            Err(Error::Unknown),
        );
        let blocked = vec![tick(2), Finished(terminal), Stopping(NO)];
        for (tail, error) in [
            (vec![Wait(BAD)], Error::Unknown),
            (vec![Wait(GOOD), Finished(NO)], Error::Unfinished),
            (vec![Wait(GOOD), Finished(UNKNOWN)], Error::Unknown),
            (
                vec![Wait(GOOD), Finished(YES), Map(Err(Error::Unknown))],
                Error::Unknown,
            ),
            (
                vec![Wait(GOOD), Finished(YES), Map(Ok([None, link(1, true)]))],
                Error::Links,
            ),
            (
                vec![Wait(GOOD), Finished(YES), Map(Ok(EMPTY)), Stopping(UNKNOWN)],
                Error::Unknown,
            ),
        ] {
            let mut script = blocked.clone();
            script.extend(tail);
            running(script, Err(error));
        }
        for parked in [GOOD, BAD] {
            let mut script = blocked.clone();
            script.extend([
                Wait(GOOD),
                Finished(YES),
                Map(Ok([link(1, false), link(2, false)])),
                Stopping(NO),
                Park(parked),
            ]);
            running(
                script,
                Err(if parked.is_ok() {
                    Error::Finished
                } else {
                    Error::Unknown
                }),
            );
        }
        let mut race = blocked;
        race.extend([Wait(GOOD), Finished(YES), Map(Ok(EMPTY)), Stopping(YES)]);
        running(race, Ok(Exit::ExecStop));
    }
}

#[test]
fn a_bad_clock_cannot_enable_counter_reset_or_a_second_launch() {
    for clock in [
        tick(0),
        tick(1),
        tick(2),
        tick(3),
        Tick(Err(Error::Unknown)),
    ] {
        let mut script = vec![tick(2), Finished(NO), clock, Stopping(NO)];
        script.extend(full_stop());
        running(
            script,
            Err(if matches!(clock, Tick(Err(_))) {
                Error::Unknown
            } else {
                Error::Clock
            }),
        );
        running(
            vec![tick(2), Finished(NO), clock, Stopping(YES)],
            Ok(Exit::ExecStop),
        );
    }
}

#[test]
fn clear_is_strictly_after_ninety_with_fs_and_no_stop_then_keep_serving() {
    for (n, choice) in [
        (0, Runtime::Primary),
        (1, Runtime::Reserve),
        (2, Runtime::Reserve),
    ] {
        let mut script = ready(n, choice);
        for t in (2..=90).step_by(2) {
            script.extend([tick(t), Finished(NO)]);
        }
        script.extend([
            tick(92),
            Finished(NO),
            Fs(NO),
            tick(94),
            Finished(NO),
            Fs(YES),
            Stopping(NO),
            Count(Ok(n + 1)),
            Write(0, GOOD),
            Count(Ok(0)),
        ]);
        for t in (96..=200).step_by(2) {
            script.extend([tick(t), Finished(NO)]);
        }
        script.extend([tick(202), Finished(YES), Stopping(YES)]);
        check_start(script, n > 0, Ok(Exit::ExecStop));
    }
    // A terminal sample has priority over clearing even at a late tick.
    running(
        vec![tick(91), Finished(UNKNOWN), Stopping(YES)],
        Ok(Exit::ExecStop),
    );
}

#[test]
fn uncertain_or_refused_clear_consumes_the_only_opportunity() {
    for tail in [
        vec![Fs(UNKNOWN)],
        vec![Fs(YES), Stopping(YES)],
        vec![Fs(YES), Stopping(UNKNOWN)],
        vec![Fs(YES), Stopping(NO), Count(Err(Error::Unknown))],
        vec![Fs(YES), Stopping(NO), Count(Ok(2))],
        vec![Fs(YES), Stopping(NO), Count(Ok(1)), Write(0, BAD)],
        vec![
            Fs(YES),
            Stopping(NO),
            Count(Ok(1)),
            Write(0, GOOD),
            Count(Err(Error::Unknown)),
        ],
        vec![
            Fs(YES),
            Stopping(NO),
            Count(Ok(1)),
            Write(0, GOOD),
            Count(Ok(1)),
        ],
    ] {
        let mut script = vec![Tick(Ok(Duration::new(90, 1))), Finished(NO)];
        script.extend(tail);
        script.extend([
            tick(93),
            Finished(NO),
            tick(95),
            Finished(NO),
            tick(97),
            Finished(YES),
            Stopping(YES),
        ]);
        running(script, Ok(Exit::ExecStop));
    }
}

#[test]
fn stop_for_every_two_slot_map_and_permitted_disappearance() {
    let mut cases = 0;
    for a in [None, link(11, false), link(11, true)] {
        for b in [None, link(22, false), link(22, true)] {
            for gone in 0u8..4 {
                for available in [false, true] {
                    for already_parked in [false, true] {
                        let mut script = vec![Mark(GOOD), Map(Ok([a, b])), Finished(NO)];
                        let down_a = a.map(|l| Link { up: false, ..l });
                        let down_b = b.map(|l| Link { up: false, ..l });
                        if a.is_some_and(|l| l.up) {
                            script.extend([Down(0, 11, GOOD), Map(Ok([down_a, b]))]);
                        }
                        if b.is_some_and(|l| l.up) {
                            script.extend([Down(1, 22, GOOD), Map(Ok([down_a, down_b]))]);
                        }
                        if [a, b] == [down_a, down_b] {
                            script.push(Map(Ok([a, b])));
                        }
                        script.push(Available(Ok(available)));
                        if available {
                            script.push(Stop(GOOD));
                        }
                        let remaining = [
                            down_a.filter(|_| gone & 1 == 0),
                            down_b.filter(|_| gone & 2 == 0),
                        ];
                        script.extend([
                            Wait(GOOD),
                            Finished(YES),
                            Map(Ok(remaining)),
                            Parked(Ok(already_parked)),
                        ]);
                        script.push(if already_parked { Off(YES) } else { Park(GOOD) });
                        check_stop(script, GOOD);
                        cases += 1;
                    }
                }
            }
        }
    }
    assert_eq!(cases, 144);
}

#[test]
fn missing_or_replaced_links_never_authorize_another_down() {
    let original = [link(11, true), link(22, true)];
    for wrong in [
        EMPTY,
        original,
        [link(11, false), None],
        [link(11, false), link(22, false)],
        [link(33, false), link(22, true)],
        [link(11, false), link(33, true)],
        [link(11, false), link(11, true)],
        [link(0, false), link(22, true)],
    ] {
        check_stop(
            vec![
                Mark(GOOD),
                Map(Ok(original)),
                Finished(NO),
                Down(0, 11, GOOD),
                Map(Ok(wrong)),
            ],
            Err(Error::Links),
        );
    }
    for wrong in [[link(0, true), None], [link(22, true), link(22, false)]] {
        check_stop(vec![Mark(GOOD), Map(Ok(wrong))], Err(Error::Links));
    }
    check_stop(
        vec![
            Mark(GOOD),
            Map(Ok(EMPTY)),
            Finished(NO),
            Map(Ok([None, link(22, false)])),
        ],
        Err(Error::Links),
    );
}

#[test]
fn after_finish_only_loss_of_a_matching_link_is_allowed() {
    let base = [link(11, false), None];
    for wrong in [
        [link(11, true), None],
        [link(22, false), None],
        [None, link(11, false)],
        [link(11, false), link(22, false)],
    ] {
        check_stop(
            vec![Mark(GOOD), Map(Ok(base)), Finished(YES), Map(Ok(wrong))],
            Err(Error::Links),
        );
        check_stop(
            vec![
                Mark(GOOD),
                Map(Ok(base)),
                Finished(NO),
                Map(Ok(base)),
                Available(YES),
                Stop(GOOD),
                Wait(GOOD),
                Finished(YES),
                Map(Ok(wrong)),
            ],
            Err(Error::Links),
        );
    }
    check_stop(
        vec![
            Mark(GOOD),
            Map(Ok(base)),
            Finished(YES),
            Map(Ok(EMPTY)),
            Parked(YES),
            Off(YES),
        ],
        GOOD,
    );
    check_stop(
        vec![
            Mark(GOOD),
            Map(Ok(base)),
            Finished(YES),
            Map(Ok(base)),
            Parked(NO),
            Park(GOOD),
        ],
        GOOD,
    );
}

#[test]
fn stop_failures_are_terminal_including_ambiguous_writes() {
    let script = full_stop();
    for (i, failure) in [
        (0, Mark(BAD)),
        (1, Map(Err(Error::Unknown))),
        (2, Finished(UNKNOWN)),
        (3, Map(Err(Error::Unknown))),
        (4, Available(UNKNOWN)),
        (5, Stop(BAD)),
        (6, Wait(BAD)),
        (7, Finished(UNKNOWN)),
        (8, Map(Err(Error::Unknown))),
        (9, Parked(UNKNOWN)),
        (10, Park(BAD)),
    ] {
        let mut prefix = script[..i].to_vec();
        prefix.push(failure);
        check_stop(prefix, BAD);
    }
    let mut timed_out = script[..7].to_vec();
    timed_out.push(Finished(NO));
    check_stop(timed_out, Err(Error::Unfinished));
    for (proof, result) in [(UNKNOWN, BAD), (NO, Err(Error::Power))] {
        let mut parked = script[..9].to_vec();
        parked.extend([Parked(YES), Off(proof)]);
        check_stop(parked, result);
    }
    let up = [link(11, true), link(22, true)];
    let mut prefix = vec![Mark(GOOD), Map(Ok(up)), Finished(NO)];
    for (slot, index, next) in [
        (0, 11, [link(11, false), link(22, true)]),
        (1, 22, [link(11, false), link(22, false)]),
    ] {
        let mut down_failed = prefix.clone();
        down_failed.push(Down(slot, index, BAD));
        check_stop(down_failed, BAD);
        prefix.push(Down(slot, index, GOOD));
        let mut check_failed = prefix.clone();
        check_failed.push(Map(Err(Error::Unknown)));
        check_stop(check_failed, BAD);
        prefix.push(Map(Ok(next)));
    }
}

#[test]
fn every_final_map_must_be_a_down_subset_by_slot_and_identity() {
    // All possible observations for the two original ids plus one new id.
    // Includes swapped positions, duplicates, disappearance and reactivation.
    let values = [
        None,
        link(11, false),
        link(11, true),
        link(22, false),
        link(22, true),
        link(33, false),
        link(33, true),
    ];
    let mut cases = 0;
    for first in [None, link(11, false), link(11, true)] {
        for second in [None, link(22, false), link(22, true)] {
            let at_finish = [first, second];
            let before_wait = at_finish.map(|l| l.map(|v| Link { up: false, ..v }));
            for waited in [false, true] {
                let mut prefix = vec![Mark(GOOD)];
                let base = if waited {
                    prefix.extend([
                        Map(Ok(before_wait)),
                        Finished(NO),
                        Map(Ok(before_wait)),
                        Available(NO),
                        Wait(GOOD),
                        Finished(YES),
                    ]);
                    before_wait
                } else {
                    prefix.extend([Map(Ok(at_finish)), Finished(YES)]);
                    at_finish
                };
                // A slot reported up at completion can only disappear.
                let kept_a = base[0].filter(|l| !l.up);
                let kept_b = base[1].filter(|l| !l.up);
                let allowed = [EMPTY, [kept_a, None], [None, kept_b], [kept_a, kept_b]];
                for x in values {
                    for y in values {
                        let after = [x, y];
                        let mut script = prefix.clone();
                        script.push(Map(Ok(after)));
                        if allowed.contains(&after) {
                            script.extend([Parked(NO), Park(GOOD)]);
                            check_stop(script, GOOD);
                        } else {
                            check_stop(script, Err(Error::Links));
                        }
                        cases += 1;
                    }
                }
            }
        }
    }
    assert_eq!(cases, 882);
}

#[test]
fn legacy_unsized_ports_default_to_two_positions() {
    let empty: Links = [None, None];
    let mut tape: Tape = Tape(vec![Mark(GOOD), Map(Ok(empty)), Finished(UNKNOWN)].into_iter());
    let ports: &mut dyn Ports = &mut tape;
    assert_eq!(stop(ports), Err(Error::Unknown));
    tape.exhausted();
    let mut tape: Tape = Tape(vec![Pre(BAD)].into_iter());
    let ports: &mut dyn Ports = &mut tape;
    assert_eq!(start(ports, false), Err(Error::Unknown));
    tape.exhausted();
}

mod three {
    use super::*;

    type Trace = Vec<Step<3>>;
    const IDS: [u32; 3] = [31, 11, 21];
    const NONE: Links<3> = [None; 3];

    fn stop_with(script: Trace, result: Result<()>) {
        let mut tape = Tape(script.into_iter());
        let ports: &mut dyn Ports<3> = &mut tape;
        assert_eq!(stop(ports), result);
        tape.exhausted();
    }

    fn start_with(script: Trace, reserve: bool, result: Result<Exit>) {
        let mut tape = Tape(script.into_iter());
        let ports: &mut dyn Ports<3> = &mut tape;
        assert_eq!(start(ports, reserve), result);
        tape.exhausted();
    }

    fn synced(n: u8) -> Trace {
        vec![
            Pre(GOOD),
            Boot(Ok(Mode::Normal0)),
            Count(Ok(n)),
            Count(Ok(n)),
            Write(n + 1, GOOD),
            Count(Ok(n + 1)),
            Sync(GOOD),
        ]
    }

    // Every combination of absent, down and up. Index order deliberately
    // differs from position order.
    fn maps() -> impl Iterator<Item = Links<3>> {
        (0..27).map(|mut n| {
            IDS.map(|id| {
                let code = n % 3;
                n /= 3;
                match code {
                    0 => None,
                    1 => link(id, false),
                    _ => link(id, true),
                }
            })
        })
    }

    fn through_down(initial: Links<3>) -> (Trace, Links<3>) {
        let mut script = vec![Mark(GOOD), Map(Ok(initial)), Finished(NO)];
        let mut down = initial;
        for (i, entry) in initial.into_iter().enumerate() {
            if entry.is_some_and(|l| l.up) {
                down[i] = link(IDS[i], false);
                script.extend([Down(i, IDS[i], GOOD), Map(Ok(down))]);
            }
        }
        if down == initial {
            script.push(Map(Ok(initial)));
        }
        (script, down)
    }

    fn subset(map: Links<3>, mask: usize) -> Links<3> {
        core::array::from_fn(|i| map[i].filter(|l| !l.up && mask & (1 << i) != 0))
    }

    #[test]
    fn prepare_needs_every_position_absent_and_retirement_needs_every_link_down() {
        for map in maps() {
            let mut failed = synced(0);
            failed.extend([Prepare(BAD), Map(Ok(map))]);
            if map == NONE {
                failed.extend([Available(NO), Stopping(NO), Park(GOOD)]);
            }
            start_with(failed, false, Err(Error::Unknown));

            for terminal in [YES, UNKNOWN] {
                let mut exit = synced(1);
                exit.extend([
                    Prepare(GOOD),
                    Activate(Runtime::Reserve, GOOD),
                    Ready(GOOD),
                    Tick(Ok(PERIOD)),
                    Finished(terminal),
                    Stopping(NO),
                    Wait(GOOD),
                    Finished(YES),
                    Map(Ok(map)),
                ]);
                if map.into_iter().flatten().any(|entry| entry.up) {
                    start_with(exit, true, Err(Error::Links));
                } else {
                    let mut race = exit.clone();
                    race.push(Stopping(YES));
                    start_with(race, true, Ok(Exit::ExecStop));
                    exit.extend([Stopping(NO), Park(GOOD)]);
                    start_with(exit, true, Err(Error::Finished));
                }
            }
        }
    }

    #[test]
    fn failures_after_activation_use_the_same_complete_stop_without_retry() {
        for map in maps() {
            let (mut cleanup, down) = through_down(map);
            cleanup.extend([
                Available(YES),
                Stop(GOOD),
                Wait(GOOD),
                Finished(YES),
                Map(Ok(down)),
                Parked(NO),
                Park(GOOD),
            ]);
            for failure in [
                vec![Activate(Runtime::Reserve, BAD)],
                vec![Activate(Runtime::Reserve, GOOD), Ready(BAD)],
                vec![
                    Activate(Runtime::Reserve, GOOD),
                    Ready(GOOD),
                    Tick(Err(Error::Unknown)),
                    Stopping(NO),
                ],
            ] {
                let mut script = synced(2);
                script.push(Prepare(GOOD));
                script.extend(failure);
                script.extend_from_slice(&cleanup);
                start_with(script, true, Err(Error::Unknown));
            }
        }
    }

    #[test]
    fn stable_service_clears_once_and_leaves_explicit_stop_in_charge() {
        let mut script = synced(0);
        script.extend([
            Prepare(GOOD),
            Activate(Runtime::Primary, GOOD),
            Ready(GOOD),
            Tick(Ok(STABLE)),
            Finished(NO),
            Tick(Ok(STABLE + PERIOD)),
            Finished(NO),
            Fs(YES),
            Stopping(NO),
            Count(Ok(1)),
            Write(0, GOOD),
            Count(Ok(0)),
            Tick(Ok(STABLE + PERIOD * 2)),
            Finished(NO),
            Tick(Ok(STABLE + PERIOD * 3)),
            Finished(UNKNOWN),
            Stopping(YES),
        ]);
        start_with(script, false, Ok(Exit::ExecStop));
    }

    #[test]
    fn orderly_stop_covers_all_positions_and_stop_and_park_branches() {
        let mut cases = 0;
        for initial in maps() {
            let (prefix, down) = through_down(initial);
            for mask in 0..8 {
                for available in [true, false] {
                    for parked in [true, false] {
                        let mut script = prefix.clone();
                        script.push(Available(Ok(available)));
                        if available {
                            script.push(Stop(GOOD));
                        }
                        script.extend([
                            Wait(GOOD),
                            Finished(YES),
                            Map(Ok(subset(down, mask))),
                            Parked(Ok(parked)),
                            if parked { Off(YES) } else { Park(GOOD) },
                        ]);
                        stop_with(script, GOOD);
                        cases += 1;
                    }
                }
            }
        }
        assert_eq!(cases, 864);
    }

    #[test]
    fn duplicates_across_every_pair_and_zero_at_each_position_fail_before_actions() {
        for first in 0..3 {
            for up in [false, true] {
                let mut invalid = NONE;
                invalid[first] = link(0, up);
                stop_with(vec![Mark(GOOD), Map(Ok(invalid))], Err(Error::Links));
                for second in first + 1..3 {
                    for other_up in [false, true] {
                        for mut map in [NONE, IDS.map(|i| link(i, true))] {
                            map[first] = link(71, up);
                            map[second] = link(71, other_up);
                            stop_with(vec![Mark(GOOD), Map(Ok(map))], Err(Error::Links));

                            let mut script = synced(0);
                            script.extend([
                                Prepare(GOOD),
                                Activate(Runtime::Primary, GOOD),
                                Ready(GOOD),
                                Tick(Ok(PERIOD)),
                                Finished(YES),
                                Stopping(NO),
                                Wait(GOOD),
                                Finished(YES),
                                Map(Ok(map)),
                            ]);
                            start_with(script, false, Err(Error::Links));
                        }
                    }
                }
            }
        }
    }

    fn possibilities() -> [Option<Link>; 9] {
        [
            None,
            link(31, false),
            link(31, true),
            link(11, false),
            link(11, true),
            link(21, false),
            link(21, true),
            link(41, false),
            link(41, true),
        ]
    }

    #[test]
    fn down_failures_and_changes_at_any_position_abort_before_the_next_action() {
        for initial in maps() {
            let (steps, _) = through_down(initial);
            let mut prefix = steps[..3].to_vec();
            for step in &steps[3..] {
                match *step {
                    Down(i, index, GOOD) => {
                        let mut failure = prefix.clone();
                        failure.push(Down(i, index, BAD));
                        stop_with(failure, BAD);
                    }
                    Map(Ok(expected)) => {
                        let mut failure = prefix.clone();
                        failure.push(Map(Err(Error::Unknown)));
                        stop_with(failure, BAD);
                        for slot in 0..3 {
                            for replacement in possibilities() {
                                let mut changed = expected;
                                changed[slot] = replacement;
                                if changed != expected {
                                    let mut conflict = prefix.clone();
                                    conflict.push(Map(Ok(changed)));
                                    stop_with(conflict, Err(Error::Links));
                                }
                            }
                        }
                    }
                    _ => panic!("unexpected planned step"),
                }
                prefix.push(*step);
            }
        }
    }

    #[test]
    fn final_maps_allow_only_the_matching_down_subset_after_both_finish_paths() {
        let mut cases = 0;
        for initial in maps() {
            for waited in [false, true] {
                let (prefix, base) = if waited {
                    let (mut steps, down) = through_down(initial);
                    steps.extend([Available(NO), Wait(GOOD), Finished(YES)]);
                    (steps, down)
                } else {
                    (vec![Mark(GOOD), Map(Ok(initial)), Finished(YES)], initial)
                };
                let allowed: [Links<3>; 8] = core::array::from_fn(|i| subset(base, i));
                for a in possibilities() {
                    for b in possibilities() {
                        for c in possibilities() {
                            let after = [a, b, c];
                            let mut script = prefix.clone();
                            script.push(Map(Ok(after)));
                            if allowed.contains(&after) {
                                script.extend([Parked(NO), Park(GOOD)]);
                                stop_with(script, GOOD);
                            } else {
                                stop_with(script, Err(Error::Links));
                            }
                            cases += 1;
                        }
                    }
                }
            }
        }
        assert_eq!(cases, 39_366);
    }
}
