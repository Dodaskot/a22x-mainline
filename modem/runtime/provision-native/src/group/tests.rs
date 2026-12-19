// SPDX-License-Identifier: GPL-2.0-or-later
//! All lookups, launches, child observations, termination and time are simulated.
use super::*;
use crate::{group_check, GROUP_LINE, SYSUSERS};
use std::collections::VecDeque;
use std::io::Cursor;

const LIMIT: Duration = Duration::from_secs(15);

struct Model {
    lookups: VecDeque<Result<bool>>,
    result: Result<()>,
    calls: Vec<&'static str>,
}

impl Model {
    fn new(lookups: &[Result<bool>], result: Result<()>) -> Self {
        Self {
            lookups: lookups.iter().copied().collect(),
            result,
            calls: Vec::new(),
        }
    }

    fn check(&mut self, system: bool, owner: u32, contents: Result<&[u8]>) -> Result<()> {
        let mut group = SystemGroup::with_runner(self);
        let result = group_check(&mut group, system, owner, || contents.map(Vec::from));
        // Reusing the same executor must not issue even a second initial
        // lookup after an error, a successful declaration or a prior hit.
        assert_eq!(
            group_check(&mut group, true, 0, || panic!("reused")),
            Err(SPENT)
        );
        result
    }
}

impl GroupRunner for Model {
    fn lookup(&mut self, name: &CStr) -> Result<bool> {
        assert_eq!(name, c"a22x-phone");
        self.calls.push("lookup");
        self.lookups.pop_front().expect("unexpected lookup")
    }

    fn run(&mut self, request: &GroupDeclaration<'_>) -> Result<()> {
        self.calls.push("run");
        let argv = [
            "/usr/bin/systemd-sysusers",
            "/run/a22x/share/sysusers.d/a22x-modem.conf",
        ];
        assert_eq!(request.argv(), argv);
        assert_eq!(request.timeout(), LIMIT);
        assert_eq!(argv[1].strip_prefix('/'), Some(SYSUSERS));
        // Inspect the production builder only. No process is spawned.
        let builder = command(request);
        assert_eq!(builder.get_program(), argv[0]);
        assert_eq!(builder.get_args().collect::<Vec<_>>(), [argv[1]]);
        assert_eq!(builder.get_envs().count(), 0);
        self.result
    }
}

#[test]
fn existing_group_and_lookup_errors_do_not_create() {
    for (lookup, expected) in [(Ok(true), Ok(())), (Err(LOOKUP), Err(LOOKUP))] {
        let mut model = Model::new(&[lookup], Err(COMMAND));
        assert_eq!(model.check(false, 1, Err("no-read")), expected);
        assert_eq!(model.calls, ["lookup"]);
    }
    assert_eq!(lookup_result(0, true), Ok(true));
    assert_eq!(lookup_result(0, false), Ok(false));
    for status in [
        libc::ERANGE,
        libc::EINTR,
        libc::EIO,
        libc::EAGAIN,
        libc::ENOENT,
        -1,
    ] {
        for found in [false, true] {
            assert_eq!(lookup_result(status, found), Err(LOOKUP));
        }
    }
}

#[test]
fn missing_group_requires_every_qualification() {
    for (system, owner, data, error) in [
        (false, 0, Ok(GROUP_LINE), "unqualified-group"),
        (true, 1, Ok(GROUP_LINE), "unqualified-group"),
        (true, 0, Ok(&b"g a22x-phone -"[..]), "unqualified-group"),
        (true, 0, Ok(&b"g a22x-phone -\n\n"[..]), "unqualified-group"),
        (true, 0, Err("missing-file"), "missing-file"),
        (true, 0, Err("untrusted-file"), "untrusted-file"),
        (true, 0, Err("changed-file"), "changed-file"),
        (true, 0, Err("bad-size"), "bad-size"),
    ] {
        let mut model = Model::new(&[Ok(false)], Ok(()));
        assert_eq!(model.check(system, owner, data), Err(error));
        assert_eq!(model.calls, ["lookup"]);
    }
    for i in 0..GROUP_LINE.len() {
        let mut data = GROUP_LINE.to_vec();
        data[i] ^= 1;
        let mut model = Model::new(&[Ok(false)], Ok(()));
        assert_eq!(model.check(true, 0, Ok(&data)), Err("unqualified-group"));
        assert_eq!(model.calls, ["lookup"]);
    }
}

#[test]
fn direct_model_hook_cannot_launch_even_after_a_missing_lookup() {
    let mut model = Model::new(&[Ok(false)], Ok(()));
    let mut group = SystemGroup::with_runner(&mut model);
    assert_eq!(group.declare_phone(LIMIT), Err("unqualified-group"));
    assert_eq!(group.present(), Ok(false));
    for budget in [Duration::ZERO, LIMIT, Duration::MAX] {
        assert_eq!(group.declare_phone(budget), Err("unqualified-group"));
    }
    assert_eq!(model.calls, ["lookup"]);
}

#[test]
fn only_checked_success_permits_one_confirmation() {
    for (lookup, expected) in [
        (Ok(true), Ok(())),
        (Ok(false), Err("missing-group")),
        (Err(LOOKUP), Err(LOOKUP)),
    ] {
        let mut model = Model::new(&[Ok(false), lookup], Ok(()));
        assert_eq!(model.check(true, 0, Ok(GROUP_LINE)), expected);
        assert_eq!(model.calls, ["lookup", "run", "lookup"]);
    }
    for error in [COMMAND, TIMEOUT, "unknown-outcome"] {
        let mut model = Model::new(&[Ok(false)], Err(error));
        assert_eq!(model.check(true, 0, Ok(GROUP_LINE)), Err(error));
        assert_eq!(model.calls, ["lookup", "run"]);
    }
}

#[derive(Default)]
struct Timeline {
    time: Duration,
    steps: VecDeque<(Duration, Result<Progress>)>,
    sleeps: Vec<Duration>,
    stops: u8,
}

impl Timeline {
    fn run(steps: &[(Duration, Result<Progress>)], expected: Result<()>, stops: u8) -> Self {
        let mut timeline = Timeline {
            steps: steps.iter().copied().collect(),
            ..Self::default()
        };
        assert_eq!(supervise(&mut timeline, LIMIT), expected);
        assert_eq!(timeline.stops, stops);
        assert!(timeline.steps.is_empty());
        timeline
    }
}

impl Process for Timeline {
    fn elapsed(&self) -> Duration {
        self.time
    }

    fn observe(&mut self) -> Result<Progress> {
        let (advance, response) = self.steps.pop_front().expect("unplanned observation");
        self.time += advance;
        response
    }

    fn pause(&mut self, delay: Duration) {
        self.sleeps.push(delay);
        self.time += delay;
    }

    fn stop_and_reap(&mut self) {
        self.stops += 1;
    }
}

#[test]
fn deadline_includes_spawn_and_the_last_observation() {
    let ns = Duration::from_nanos(1);
    Timeline::run(&[(LIMIT - ns, Ok(Progress::Exit(true)))], Ok(()), 0);
    for elapsed in [LIMIT, LIMIT + ns] {
        Timeline::run(&[(elapsed, Ok(Progress::Exit(true)))], Err(TIMEOUT), 1);
    }
    let mut already_expired = Timeline {
        time: LIMIT,
        ..Timeline::default()
    };
    assert_eq!(supervise(&mut already_expired, LIMIT), Err(TIMEOUT));
    assert_eq!(already_expired.stops, 1);
    let waited = Timeline::run(&[(LIMIT - ns, Ok(Progress::Pending))], Err(TIMEOUT), 1);
    assert_eq!(waited.sleeps, [ns]);
    assert_eq!(waited.time, LIMIT);
}

#[test]
fn nonzero_exit_and_process_errors_never_succeed() {
    Timeline::run(
        &[(Duration::ZERO, Ok(Progress::Exit(false)))],
        Err(COMMAND),
        0,
    );
    Timeline::run(&[(Duration::ZERO, Err(COMMAND))], Err(COMMAND), 1);
    let noisy = Timeline::run(
        &[(Duration::from_secs(1), Ok(Progress::Draining)); 15],
        Err(TIMEOUT),
        1,
    );
    assert!(noisy.sleeps.is_empty());
    let pending = Timeline::run(
        &[(Duration::ZERO, Ok(Progress::Pending)); 1500],
        Err(TIMEOUT),
        1,
    );
    assert_eq!(pending.sleeps, [Duration::from_millis(10); 1500]);
    assert_eq!(pending.time, LIMIT);
}

#[test]
fn bounded_pipe_slices_cannot_starve_the_deadline() {
    let mut pipe = Some(Cursor::new(vec![b'x'; 4097]));
    assert_eq!(drain(&mut pipe), Ok(true));
    assert_eq!(pipe.as_ref().unwrap().position(), 4096);
    assert_eq!(drain(&mut pipe), Ok(true));
    assert_eq!(drain(&mut pipe), Ok(false));
    assert!(pipe.is_none());
    assert_eq!(drain(&mut pipe), Ok(false));

    struct ErrorPipe(io::ErrorKind);
    impl Read for ErrorPipe {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(self.0.into())
        }
    }
    for kind in [io::ErrorKind::WouldBlock, io::ErrorKind::Interrupted] {
        assert_eq!(drain(&mut Some(ErrorPipe(kind))), Ok(false));
    }
    assert_eq!(
        drain(&mut Some(ErrorPipe(io::ErrorKind::BrokenPipe))),
        Err(COMMAND)
    );
}
