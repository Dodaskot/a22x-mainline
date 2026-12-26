use a22x_audio_core::{
    Bearer, Binding, Call, Calls, Command, Effect, Event, Helper, Outcome, Phase, Request, Session,
    State, Update, HFP_STOP_MS, RINGBACK,
};
use a22x_audio_io::{AudioIo, Config, Error, Notice, CONTROL, STATUS, TONE};
use a22x_telephony::{
    backend::Backend,
    subscription::{Line, LineState, Selection, Slot},
};
use std::fs::{self, File, Permissions};
use std::io::Read;
use std::num::NonZeroU32;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

#[path = "support/dir.rs"]
mod dir;
use dir::Temp;

const OWNER: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};
const OTHER: Binding = Binding {
    slot: Slot::Two,
    generation: 1,
};

fn mock() -> &'static [u8] {
    // The test executable may be running under QEMU. Build this synthetic
    // helper for the local kernel, with no cross-runner or external services.
    static IMAGE: OnceLock<Vec<u8>> = OnceLock::new();
    IMAGE.get_or_init(|| {
        let temp = Temp::new();
        let image = temp.0.join("fixture");
        let done = std::process::Command::new("rustc")
            .args([
                "--edition=2021",
                "-Cstrip=symbols",
                "-Copt-level=s",
                "tests/support/mock.rs",
                "-o",
            ])
            .arg(&image)
            .env_remove("LD_LIBRARY_PATH")
            .env("TMPDIR", &temp.0)
            .status()
            .unwrap();
        assert!(done.success());
        fs::read(image).unwrap()
    })
}

fn temp() -> Temp {
    let dir = Temp::new();
    dir.program(mock());
    dir
}

fn wait_until<T>(mut f: impl FnMut() -> Option<T>) -> T {
    let limit = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(value) = f() {
            return value;
        }
        assert!(Instant::now() < limit, "synthetic helper timed out");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn one(phase: Phase) -> Call {
    let mut backend = Backend::new(NonZeroU32::MIN);
    backend
        .update_line(Line {
            owner: OWNER,
            state: LineState::Home,
        })
        .unwrap();
    let id = backend
        .create_call(Selection::Explicit(OWNER.slot), "0".into())
        .unwrap();
    Call {
        id,
        phase,
        bearer: Bearer::Ims,
        closing: false,
    }
}

fn calls(state: &mut State, now: u64, list: &[Call]) -> Update {
    state
        .observe(
            OWNER,
            now,
            Event::Calls(Calls {
                list,
                volte_path: list.first().map(|c| c.id),
                ..Calls::default()
            }),
        )
        .unwrap()
}

fn drain(io: &mut AudioIo, state: &mut State, now: u64, mut update: Update) -> Vec<Command> {
    let mut commands = Vec::new();
    loop {
        if let Some(reply) = update.reply {
            assert!(reply.accepted);
        }
        assert!(update.fault.is_none());
        let Some(effect) = update.effect else {
            break;
        };
        assert!(commands.len() < 10);
        commands.push(effect.command);
        let done = io.execute(&effect, now).unwrap();
        let completion = match done {
            Some(done) => done,
            None => {
                let notice = wait_until(|| io.poll(now).unwrap());
                assert_eq!(notice.binding(), OWNER);
                let Notice::Completed(done) = notice else {
                    panic!("wrong notice")
                };
                done
            }
        };
        assert_eq!(completion.ticket, effect.ticket);
        assert_eq!(completion.outcome, Outcome::Confirmed);
        update = state.observe(OWNER, now, completion.event()).unwrap();
    }
    commands
}

fn start(dir: &Temp, phase: Phase) -> (AudioIo, State, Session) {
    let mut io = AudioIo::open(dir.config()).unwrap();
    let mut state = State::new(OWNER);
    let update = calls(&mut state, 1, &[one(phase)]);
    let actions = drain(&mut io, &mut state, 1, update);
    assert!(matches!(
        actions.as_slice(),
        [Command::Ringback(_), Command::Start(_), Command::Start(_)]
    ));
    wait_until(|| {
        (dir.0.join("voice.ready").exists() && dir.0.join("wake.ready").exists()).then_some(())
    });
    let session = state.session(Helper::Voice).unwrap();
    assert_eq!(io.session(Helper::Voice), Some(session));
    (io, state, session)
}

#[test]
fn staged_voice_has_a_dedicated_grant_pipe() {
    let dir = temp();
    let mut io = AudioIo::open(dir.config()).unwrap();
    let mut state = State::new(OWNER);
    let incoming = one(Phase::RingingIn);
    let stage = state
        .observe(
            OWNER,
            1,
            Event::PrepareReceive {
                calls: Calls {
                    list: &[incoming],
                    volte_path: Some(incoming.id),
                    cs_action: true,
                    ..Calls::default()
                },
                call: incoming.id,
            },
        )
        .unwrap();
    let cmds = drain(&mut io, &mut state, 1, stage);
    let session = state.session(Helper::Voice).unwrap();
    assert!(cmds.contains(&Command::PrepareReceive {
        session,
        call: incoming.id
    }));
    wait_until(|| dir.0.join("receive.ready").exists().then_some(()));
    assert!(!dir.0.join("receive.granted").exists() && !dir.0.join("voice.ready").exists());
    let active = Call {
        phase: Phase::Active,
        ..incoming
    };
    let update = calls(&mut state, 2, &[active]);
    let cmds = drain(&mut io, &mut state, 2, update);
    assert!(cmds.as_slice() == [Command::Ringback(false), Command::ActivateReceive(session)]);
    wait_until(|| {
        (fs::read(dir.0.join("receive.granted")).ok().as_deref() == Some(b"A")).then_some(())
    });
    assert_eq!(io.session(Helper::Voice), Some(session));
    let update = calls(&mut state, 3, &[]);
    let _ = drain(&mut io, &mut state, 3, update);
    assert!(state.quiescent());
    assert!(dir.0.join("receive.done").exists());
}

fn mute(state: &mut State, binding: Binding, serial: u64, on: bool) -> Effect {
    state
        .prepare(binding, serial, serial, Request::SetMute(on))
        .unwrap()
        .effect
        .unwrap()
}

#[test]
fn atomic_files_session_and_clean_handoff() {
    let dir = temp();
    let (mut io, mut state, session) = start(&dir, Phase::RingingOut);
    assert_eq!(fs::read_to_string(dir.0.join(TONE)).unwrap(), RINGBACK);
    let mut old = File::open(dir.0.join(TONE)).unwrap();
    let update = calls(&mut state, 2, &[one(Phase::RingingOut)]);
    drain(&mut io, &mut state, 2, update);
    assert_ne!(
        old.metadata().unwrap().ino(),
        dir.0.join(TONE).metadata().unwrap().ino()
    );
    let mut old_body = String::new();
    old.read_to_string(&mut old_body).unwrap();
    assert_eq!(old_body, RINGBACK);
    let update = calls(&mut state, 3, &[one(Phase::Active)]);
    drain(&mut io, &mut state, 3, update);
    assert!(!dir.0.join(TONE).exists());
    let mute_update = state.prepare(OWNER, 1, 4, Request::SetMute(true)).unwrap();
    drain(&mut io, &mut state, 4, mute_update);
    let ctl = dir.0.join(CONTROL);
    let old = File::open(&ctl).unwrap();
    assert_eq!(old.metadata().unwrap().mode() & 0o777, 0o600);
    let speaker = state
        .prepare(OWNER, 2, 5, Request::SetSpeaker(true))
        .unwrap();
    drain(&mut io, &mut state, 5, speaker);
    assert_ne!(old.metadata().unwrap().ino(), ctl.metadata().unwrap().ino());
    assert_eq!(fs::read_to_string(&ctl).unwrap(), "route=speaker\nmute=1\n");
    assert_eq!(io.release(OWNER), Err(Error::Busy));
    let mut second = State::new(OTHER);
    let next = mute(&mut second, OTHER, 10, true);
    assert!(matches!(io.execute(&next, 6), Err(Error::Busy)));
    let update = calls(&mut state, 7, &[]);
    let commands = drain(&mut io, &mut state, 7, update);
    assert!(matches!(
        commands.as_slice(),
        [
            Command::Control(None),
            Command::Ringback(false),
            Command::Stop { .. },
            Command::Stop { .. }
        ]
    ));
    assert!(dir.0.join("voice.done").exists() && dir.0.join("wake.done").exists());
    assert!(state.quiescent());
    assert!(io.deadline_ns().is_none());
    assert_eq!(io.bluetooth_status(session), Err(Error::Stale));
    io.release(OWNER).unwrap();
    assert_eq!(io.owner(), None);
    let done = io.execute(&next, 10).unwrap().unwrap();
    assert_eq!(done.outcome, Outcome::Confirmed);
    assert_eq!(io.owner(), Some(OTHER));
    assert!(matches!(io.execute(&next, 11), Err(Error::Stale)));
    assert!(io.poll(11).unwrap().is_none());
}

#[test]
fn ownership_checks_are_independent_from_mm_serials() {
    let dir = temp();
    let mut io = AudioIo::open(dir.config()).unwrap();
    assert!(matches!(AudioIo::open(dir.config()), Err(Error::Busy)));
    let mut state = State::new(OWNER);
    let first = mute(&mut state, OWNER, 1, true);
    assert!(matches!(io.apply(OTHER, 7, 1, &first), Err(Error::Stale)));
    let done = io.apply(OWNER, 7, 1, &first).unwrap().unwrap();
    assert_eq!(done.io_serial, 7);
    assert!(
        state
            .observe(OWNER, 1, done.event())
            .unwrap()
            .reply
            .unwrap()
            .accepted
    );
    let second = mute(&mut state, OWNER, 2, false);
    assert!(matches!(io.apply(OWNER, 7, 2, &second), Err(Error::Stale)));
    assert!(matches!(io.apply(OWNER, 8, 0, &second), Err(Error::Stale)));
    assert!(matches!(io.apply(OWNER, 8, 2, &first), Err(Error::Stale)));
    assert!(io.apply(OWNER, 8, 2, &second).unwrap().is_some());
    io.release(OWNER).unwrap();
    let new_owner = Binding {
        generation: 2,
        ..OWNER
    };
    let mut new_state = State::new(new_owner);
    assert!(io
        .execute(&mute(&mut new_state, new_owner, 1, false), 3)
        .unwrap()
        .is_some());
    io.release(new_owner).unwrap();
    assert!(matches!(io.execute(&first, 4), Err(Error::Stale)));
}

#[test]
fn corrupted_targets_and_lock_substitution_are_rejected() {
    let dir = temp();
    let mut io = AudioIo::open(dir.config()).unwrap();
    let target = dir.0.join(CONTROL);
    let original = dir.0.join("original");
    fs::write(&original, b"preserved").unwrap();
    for serial in 1..=4 {
        match serial {
            1 => symlink(&original, &target).unwrap(),
            2 => fs::hard_link(&original, &target).unwrap(),
            3 => {
                fs::write(&target, b"writable").unwrap();
                fs::set_permissions(&target, Permissions::from_mode(0o666)).unwrap();
            }
            _ => fs::create_dir(&target).unwrap(),
        }
        let binding = Binding {
            generation: serial,
            ..OWNER
        };
        let mut state = State::new(binding);
        let effect = mute(&mut state, binding, serial, true);
        assert!(matches!(
            io.execute(&effect, serial),
            Err(Error::UnsafeFile)
        ));
        assert_eq!(fs::read(&original).unwrap(), b"preserved");
        if serial == 4 {
            fs::remove_dir(&target).unwrap();
        } else {
            fs::remove_file(&target).unwrap();
        }
        io.release(binding).unwrap();
    }
    let lock = dir.0.join(".a22x-mm-audio.lock");
    fs::remove_file(&lock).unwrap();
    fs::write(&lock, b"").unwrap();
    let new = Binding {
        generation: 5,
        ..OWNER
    };
    let effect = mute(&mut State::new(new), new, 5, true);
    assert!(matches!(
        io.execute(&effect, 5),
        Err(Error::Stale | Error::UnsafeFile)
    ));
    assert!(!target.exists());
}

#[test]
fn reject_unsafe_directory_and_program_before_start() {
    let dir = temp();
    let mut config = dir.config();
    config.uid = config.uid.wrapping_add(1);
    assert!(matches!(AudioIo::open(config), Err(Error::UnsafeFile)));
    fs::set_permissions(&dir.0, Permissions::from_mode(0o777)).unwrap();
    assert!(matches!(
        AudioIo::open(dir.config()),
        Err(Error::UnsafeFile)
    ));
    fs::set_permissions(&dir.0, Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(dir.0.join("fixture"), Permissions::from_mode(0o777)).unwrap();
    assert!(matches!(
        AudioIo::open(dir.config()),
        Err(Error::UnsafeFile)
    ));
    dir.program(b"not an executable");
    assert!(matches!(
        AudioIo::open(dir.config()),
        Err(Error::UnsafeFile)
    ));
}

#[test]
fn bluetooth_ack_and_final_revert_are_session_bound() {
    let dir = temp();
    fs::write(dir.0.join("voice.mode"), "revert 42").unwrap();
    let (mut io, mut state, session) = start(&dir, Phase::Active);
    assert!(io.local_route_ready());
    assert!(io.headset_ready(session));
    assert!(!io.headset_ready(state.session(Helper::Inhibit).unwrap()));
    let bt = state
        .prepare(
            OWNER,
            1,
            99,
            Request::SetBluetooth {
                on: true,
                monotonic_ns: 42,
            },
        )
        .unwrap();
    drain(&mut io, &mut state, 99, bt);
    assert!(!io.local_route_ready());
    assert!(!io.headset_ready(session));
    assert_eq!(
        fs::read_to_string(dir.0.join(CONTROL)).unwrap(),
        "route=bluetooth\nmute=0\nbt=42\n"
    );
    let status_path = dir.0.join(STATUS);
    assert_eq!(io.bluetooth_status(session), Ok(None));
    fs::write(&status_path, "43 active\n").unwrap();
    assert_eq!(io.bluetooth_status(session), Ok(None));
    for malformed in [
        "42 active\n42 reverted",
        "42 other",
        "042 active",
        "42  blocked",
        &"x".repeat(513),
    ] {
        fs::write(&status_path, malformed).unwrap();
        assert_eq!(io.bluetooth_status(session), Err(Error::Malformed));
    }
    fs::remove_file(&status_path).unwrap();
    symlink(dir.0.join(CONTROL), &status_path).unwrap();
    assert_eq!(io.bluetooth_status(session), Err(Error::UnsafeFile));
    fs::remove_file(&status_path).unwrap();
    fs::write(&status_path, "42 active\n").unwrap();
    let sample = io.bluetooth_status(session).unwrap();
    let update = state
        .observe(
            OWNER,
            100,
            Event::BluetoothPoll {
                session,
                status: sample.as_deref(),
            },
        )
        .unwrap();
    drain(&mut io, &mut state, 100, update);
    assert!(state.properties().bluetooth_active);
    assert!(!io.local_route_ready());
    let update = calls(&mut state, 101, &[one(Phase::Held)]);
    let actions = drain(&mut io, &mut state, 101, update);
    assert!(actions.iter().any(|c| matches!(
        c,
        Command::Stop {
            grace_ms: HFP_STOP_MS,
            ..
        }
    )));
    assert!(state.local_audio_ready());
    assert!(io.local_route_ready());
    assert_eq!(io.bluetooth_status(session), Err(Error::Stale));
    let update = calls(&mut state, 102, &[]);
    drain(&mut io, &mut state, 102, update);
    io.release(OWNER).unwrap();
}

#[test]
fn stop_waits_nonblocking_until_deadline_then_forces_once() {
    let dir = temp();
    fs::write(dir.0.join("voice.mode"), "ignore").unwrap();
    let (mut io, mut state, _) = start(&dir, Phase::Active);
    let mut update = calls(&mut state, 10, &[one(Phase::Held)]);
    let stop = loop {
        let effect = update.effect.unwrap();
        if matches!(effect.command, Command::Stop { .. }) {
            break effect;
        }
        let done = io.execute(&effect, 10).unwrap().unwrap();
        update = state.observe(OWNER, 10, done.event()).unwrap();
    };
    let start = Instant::now();
    assert!(io.execute(&stop, 10).unwrap().is_none());
    assert!(start.elapsed() < Duration::from_secs(2));
    assert_eq!(io.deadline_ns(), Some(20_000_010));
    assert!(matches!(io.execute(&stop, 11), Err(Error::Stale)));
    assert!(io.poll(2_500_000_009).unwrap().is_none());
    assert_eq!(io.deadline_ns(), Some(2_500_000_010));
    assert!(io.poll(2_500_000_010).unwrap().is_none());
    let notice = wait_until(|| io.poll(2_500_000_011).unwrap());
    assert!(
        matches!(&notice, Notice::Completed(c) if c.ticket == stop.ticket && c.outcome == Outcome::Confirmed)
    );
    let update = state.observe(OWNER, 2_500_000_011, notice.event()).unwrap();
    drain(&mut io, &mut state, 2_500_000_011, update);
    assert!(io.session(Helper::Voice).is_none());
    assert!(!dir.0.join("voice.done").exists());
    assert!(io.poll(2_500_000_012).unwrap().is_none());
    let update = calls(&mut state, 2_500_000_013, &[]);
    drain(&mut io, &mut state, 2_500_000_013, update);
}

#[test]
fn unsolicited_exit_is_consumed_once() {
    let dir = temp();
    fs::write(dir.0.join("voice.mode"), "exit").unwrap();
    let (mut io, mut state, session) = start(&dir, Phase::Active);
    wait_until(|| (!io.headset_ready(session)).then_some(()));
    let notice = wait_until(|| io.poll(5).unwrap());
    assert!(matches!(&notice, Notice::Exited { session: s, status: None } if *s == session));
    assert!(!io.headset_ready(session));
    let update = state.observe(OWNER, 5, notice.event()).unwrap();
    drain(&mut io, &mut state, 5, update);
    assert!(io.poll(6).unwrap().is_none());
    let update = state.interrupt(OWNER).unwrap();
    drain(&mut io, &mut state, 7, update);
    assert!(state.released());
    io.release(OWNER).unwrap();
}

#[test]
fn no_handoff_after_missing_terminal_hfp_ack() {
    let dir = temp();
    let (mut io, mut state, session) = start(&dir, Phase::Active);
    let request = state
        .prepare(
            OWNER,
            1,
            150,
            Request::SetBluetooth {
                on: true,
                monotonic_ns: 105,
            },
        )
        .unwrap();
    drain(&mut io, &mut state, 150, request);
    assert!(io.pending_release().is_none());
    assert!(!io.local_route_ready());
    let update = calls(&mut state, 200, &[]);
    drain(&mut io, &mut state, 200, update);
    assert!(state.quiescent());
    assert!(state.local_audio_ready() && !io.local_route_ready());
    assert_eq!(io.release(OWNER), Err(Error::Uncertain));
    let release = io.pending_release().unwrap();
    assert_eq!(release.token, 105);
    assert_eq!(release.session, session);
    let mut wrong = release;
    wrong.token = 106;
    assert_eq!(io.reconcile_release(wrong), Err(Error::Stale));
    for status in ["105 active", "105 blocked", "106 reverted"] {
        fs::write(dir.0.join(STATUS), status).unwrap();
        assert_eq!(io.reconcile_release(release), Err(Error::Uncertain));
        assert!(!io.local_route_ready());
        assert_eq!(io.release(OWNER), Err(Error::Uncertain));
    }
    fs::write(dir.0.join(STATUS), "105 reverted\n").unwrap();
    io.reconcile_release(release).unwrap();
    assert!(io.local_route_ready());
    assert!(io.pending_release().is_none());
    assert_eq!(io.reconcile_release(release), Err(Error::Stale));
    io.release(OWNER).unwrap();
}

#[test]
fn previous_ack_allows_a_fresh_token_and_speaker_selection() {
    let dir = temp();
    let (mut io, mut state, session) = start(&dir, Phase::Active);
    for token in [42, 84] {
        let start = state
            .prepare(
                OWNER,
                token,
                token,
                Request::SetBluetooth {
                    on: true,
                    monotonic_ns: token,
                },
            )
            .unwrap();
        drain(&mut io, &mut state, token, start);
        let speaker = state
            .prepare(OWNER, token + 1, token + 1, Request::SetSpeaker(true))
            .unwrap();
        drain(&mut io, &mut state, token + 1, speaker);
        let poll = state
            .observe(
                OWNER,
                token + 2,
                Event::BluetoothPoll {
                    session,
                    status: None,
                },
            )
            .unwrap();
        drain(&mut io, &mut state, token + 2, poll);
        assert_eq!(
            fs::read_to_string(dir.0.join(CONTROL)).unwrap(),
            format!("route=speaker\nmute=0\nbt_release={token}\n")
        );
        let path = dir.0.join(STATUS);
        fs::write(&path, format!("{token} reverted\n")).unwrap();
        let reply = io.bluetooth_status(session).unwrap();
        fs::remove_file(path).unwrap();
        let poll = state
            .observe(
                OWNER,
                token + 3,
                Event::BluetoothPoll {
                    session,
                    status: reply.as_deref(),
                },
            )
            .unwrap();
        drain(&mut io, &mut state, token + 3, poll);
        assert!(state.local_audio_ready());
    }
    let cleanup = state.interrupt(OWNER).unwrap();
    drain(&mut io, &mut state, 200, cleanup);
    io.release(OWNER).unwrap();
}

#[test]
fn stale_sco_control_prevents_fresh_voice_start() {
    let dir = temp();
    fs::write(dir.0.join(CONTROL), "route=bluetooth\nmute=0\nbt=17\n").unwrap();
    let mut io = AudioIo::open(dir.config()).unwrap();
    let mut state = State::new(OWNER);
    let tone = calls(&mut state, 1, &[one(Phase::Active)]).effect.unwrap();
    let done = io.execute(&tone, 1).unwrap().unwrap();
    let start = state
        .observe(OWNER, 1, done.event())
        .unwrap()
        .effect
        .unwrap();
    assert!(matches!(io.execute(&start, 2), Err(Error::WrongState)));
    assert!(io.session(Helper::Voice).is_none());
    assert!(!dir.0.join("voice.ready").exists());
    assert!(matches!(io.execute(&start, 3), Err(Error::Stale)));
}

#[test]
fn modem_dtmf_is_outside_the_process_executor() {
    let dir = temp();
    let (mut io, mut state, _) = start(&dir, Phase::Active);
    let tone = state
        .prepare(
            OWNER,
            2,
            2,
            Request::SendDtmf {
                call: one(Phase::Active).id,
                tones: "A",
            },
        )
        .unwrap()
        .effect
        .unwrap();
    assert!(matches!(io.execute(&tone, 2), Err(Error::Unsupported)));
    let update = state
        .observe(
            OWNER,
            2,
            Event::Completed {
                ticket: tone.ticket,
                outcome: Outcome::Rejected,
                status: None,
            },
        )
        .unwrap();
    assert!(!update.reply.unwrap().accepted);
    let cleanup = state.interrupt(OWNER).unwrap();
    drain(&mut io, &mut state, 3, cleanup);
    io.release(OWNER).unwrap();
}

#[test]
fn explicit_runtime_layouts_never_fall_back() {
    for layout in ["", "/run/a22x", "/run/a22x-selected"] {
        let dir = temp();
        let mut io = match layout {
            "" => AudioIo::open(dir.config()),
            "/run/a22x" => AudioIo::open_boot(dir.config()),
            _ => AudioIo::open_selected(dir.config()),
        }
        .unwrap();
        assert_eq!(io.selected_runtime(), layout == "/run/a22x-selected");
        let mut state = State::new(OWNER);
        let update = calls(&mut state, 1, &[one(Phase::Active)]);
        drain(&mut io, &mut state, 1, update);
        wait_until(|| {
            (dir.0.join("voice.ready").exists() && dir.0.join("wake.ready").exists()).then_some(())
        });
        assert_eq!(
            fs::read_to_string(dir.0.join("voice.layout")).unwrap(),
            layout
        );
        assert!(fs::read_to_string(dir.0.join("wake.layout"))
            .unwrap()
            .is_empty());
        let update = state.interrupt(OWNER).unwrap();
        drain(&mut io, &mut state, 2, update);
        io.release(OWNER).unwrap();
    }
}

#[test]
fn preexisting_status_cannot_ack_a_new_token() {
    let dir = temp();
    let (mut io, mut state, _) = start(&dir, Phase::Active);
    fs::write(dir.0.join(STATUS), "42 active\n").unwrap();
    let effect = state
        .prepare(
            OWNER,
            1,
            200,
            Request::SetBluetooth {
                on: true,
                monotonic_ns: 42,
            },
        )
        .unwrap()
        .effect
        .unwrap();
    assert!(matches!(io.execute(&effect, 200), Err(Error::Stale)));
    assert!(!dir.0.join(CONTROL).exists());
    let refused = state
        .observe(
            OWNER,
            200,
            Event::Completed {
                ticket: effect.ticket,
                outcome: Outcome::Rejected,
                status: None,
            },
        )
        .unwrap();
    assert!(!refused.reply.unwrap().accepted);
    let cleanup = state.interrupt(OWNER).unwrap();
    drain(&mut io, &mut state, 201, cleanup);
    io.release(OWNER).unwrap();
}

#[test]
fn rejected_cleanup_requires_observed_absence() {
    let dir = temp();
    let (mut io, mut state, _) = start(&dir, Phase::Active);
    let update = state.prepare(OWNER, 1, 5, Request::SetMute(true)).unwrap();
    drain(&mut io, &mut state, 5, update);
    let ctl = dir.0.join(CONTROL);
    let other = dir.0.join("unrelated");
    fs::write(&other, "preserve").unwrap();
    fs::remove_file(&ctl).unwrap();
    symlink(&other, &ctl).unwrap();
    let clear = state.interrupt(OWNER).unwrap().effect.unwrap();
    assert!(matches!(
        io.apply(OWNER, 30, 7, &clear),
        Err(Error::UnsafeFile)
    ));
    let update = state
        .observe(
            OWNER,
            7,
            Event::Completed {
                ticket: clear.ticket,
                outcome: Outcome::Rejected,
                status: None,
            },
        )
        .unwrap();
    assert_eq!(update.fault, Some(a22x_audio_core::Error::Rejected));
    let continuation = Update {
        fault: None,
        ..update
    };
    drain(&mut io, &mut state, 8, continuation);
    assert!(!state.released());
    assert!(matches!(io.reconcile(OWNER, 30), Err(Error::UnsafeFile)));
    assert_eq!(fs::read_to_string(&other).unwrap(), "preserve");
    fs::remove_file(&ctl).unwrap();
    let event = io.reconcile(OWNER, 30).unwrap();
    let cleanup = state.observe(OWNER, 9, event).unwrap();
    drain(&mut io, &mut state, 9, cleanup);
    assert!(state.released());
    io.release(OWNER).unwrap();
}

#[test]
fn replacing_a_preselected_program_invalidates_the_start() {
    let dir = temp();
    let mut io = AudioIo::open_selected(dir.config()).unwrap();
    fs::remove_file(dir.0.join("fixture")).unwrap();
    dir.program(mock());
    let mut state = State::new(OWNER);
    let tone = calls(&mut state, 1, &[one(Phase::Active)]).effect.unwrap();
    let done = io.execute(&tone, 1).unwrap().unwrap();
    let start = state
        .observe(OWNER, 1, done.event())
        .unwrap()
        .effect
        .unwrap();
    assert!(matches!(
        io.execute(&start, 2),
        Err(Error::Stale | Error::UnsafeFile)
    ));
    assert!(!dir.0.join("voice.ready").exists());
    assert!(io.deadline_ns().is_none());
    assert_eq!(io.last_io_serial(), 2);
}

#[test]
fn initial_controls_must_belong_to_this_owner() {
    for trusted in [true, false] {
        let dir = temp();
        let mut io = AudioIo::open(dir.config()).unwrap();
        let mut state = State::new(OWNER);
        if trusted {
            let mute = state.prepare(OWNER, 1, 1, Request::SetMute(true)).unwrap();
            drain(&mut io, &mut state, 1, mute);
        } else {
            fs::write(dir.0.join(CONTROL), "route=earpiece\nmute=1\n").unwrap();
        }
        let tone = calls(&mut state, 2, &[one(Phase::Active)]).effect.unwrap();
        let done = io.execute(&tone, 2).unwrap().unwrap();
        let start = state
            .observe(OWNER, 2, done.event())
            .unwrap()
            .effect
            .unwrap();
        if trusted {
            let done = io.execute(&start, 3).unwrap().unwrap();
            let next = state.observe(OWNER, 3, done.event()).unwrap();
            drain(&mut io, &mut state, 3, next);
            let stop = state.interrupt(OWNER).unwrap();
            drain(&mut io, &mut state, 4, stop);
            io.release(OWNER).unwrap();
        } else {
            assert!(matches!(io.execute(&start, 3), Err(Error::WrongState)));
            assert!(!dir.0.join("voice.ready").exists());
        }
    }
}

#[test]
fn constructor_rejects_non_writable_output_fd() {
    let dir = temp();
    let mut config = dir.config();
    config.sink = File::open(dir.0.join("sink")).unwrap();
    assert!(matches!(AudioIo::open(config), Err(Error::UnsafeFile)));
}

#[test]
fn fixed_adapter_size() {
    let bytes = std::mem::size_of::<AudioIo>();
    println!("adapter_bytes={bytes}");
    assert!(bytes < 2048);
}

#[test]
fn fatal_exit_leaves_no_ringback_after_the_own_voice_exits_normally() {
    let dir = temp();
    let (mut io, _, voice) = start(&dir, Phase::RingingOut);
    let tone = dir.0.join(TONE);
    assert_eq!(fs::read_to_string(&tone).unwrap(), RINGBACK);
    io.finish_local_ringback(voice, || true).unwrap();
    drop(io);
    assert!(!tone.exists());
    assert!(dir.0.join("voice.done").exists());
}

#[test]
fn existing_voice_gets_its_own_latest_publication_only_once() {
    let dir = temp();
    let (mut io, mut state, voice) = start(&dir, Phase::Dialing);
    let tone = dir.0.join(TONE);
    assert!(!tone.exists());
    for now in [2, 3] {
        let u = calls(&mut state, now, &[one(Phase::RingingOut)]);
        drain(&mut io, &mut state, now, u);
        assert!(tone.exists());
    }
    let marker = dir.0.join("untouched");
    fs::write(&marker, "keep").unwrap();
    let serial = io.last_io_serial();
    io.finish_local_ringback(voice, || true).unwrap();
    assert!(dir.0.join("voice.done").exists() && !tone.exists());
    assert_eq!(io.last_io_serial(), serial);
    assert_eq!(io.owner(), Some(OWNER));
    assert_eq!(io.session(Helper::Voice), Some(voice));
    assert_eq!(io.session(Helper::Inhibit), state.session(Helper::Inhibit));
    assert!(!io.local_route_ready());
    assert!(io.release(OWNER).is_err());
    assert!(io.poll(10).is_err());
    fs::write(&tone, RINGBACK).unwrap();
    assert!(io
        .finish_local_ringback(voice, || panic!("already stopped"))
        .is_err());
    let update = calls(&mut state, 10, &[]);
    assert!(io.execute(&update.effect.unwrap(), 10).is_err());
    assert_eq!(fs::read_to_string(marker).unwrap(), "keep");
    assert_eq!(fs::read_to_string(tone).unwrap(), RINGBACK);
}

#[test]
fn no_terminal_removal_of_unpublished_or_predecessor_ringback() {
    let dir = temp();
    let voice = {
        let (io, _, voice) = start(&dir, Phase::RingingOut);
        drop(io);
        voice
    };
    let tone = dir.0.join(TONE);
    let stamp = tone.metadata().unwrap().ino();
    let mut next = AudioIo::open(dir.config()).unwrap();
    assert!(next
        .finish_local_ringback(voice, || panic!("no session"))
        .is_err());
    assert_eq!(tone.metadata().unwrap().ino(), stamp);
    let second = temp();
    let (mut io, state, _) = start(&second, Phase::Active);
    fs::write(second.0.join(TONE), RINGBACK).unwrap();
    for helper in [Helper::Voice, Helper::Inhibit] {
        let session = state.session(helper).unwrap();
        assert!(io
            .finish_local_ringback(session, || panic!("no publication"))
            .is_err());
    }
    assert!(second.0.join(TONE).exists() && !second.0.join("voice.done").exists());
}

#[test]
fn terminal_checks_inode_content_lock_and_control_before_term() {
    for case in 0..8 {
        let dir = temp();
        let (mut io, _, voice) = start(&dir, Phase::RingingOut);
        let tone = dir.0.join(TONE);
        let foreign = dir.0.join("foreign");
        fs::write(&foreign, RINGBACK).unwrap();
        match case {
            0 => fs::rename(&foreign, &tone).unwrap(),
            1 => fs::write(&tone, "modified").unwrap(),
            2 => {
                std::thread::sleep(Duration::from_millis(10));
                fs::write(&tone, RINGBACK).unwrap();
            }
            3 => fs::hard_link(&tone, dir.0.join("linked")).unwrap(),
            4 => {
                fs::remove_file(&tone).unwrap();
                symlink(&foreign, &tone).unwrap();
            }
            5 => fs::rename(&foreign, dir.0.join(".a22x-mm-audio.lock")).unwrap(),
            6 => fs::write(dir.0.join(CONTROL), "foreign").unwrap(),
            _ => fs::set_permissions(&tone, Permissions::from_mode(0o622)).unwrap(),
        }
        let stamp = tone.symlink_metadata().unwrap().ino();
        let content = fs::read(&tone).unwrap();
        assert!(
            io.finish_local_ringback(voice, || true).is_err(),
            "case {case}"
        );
        assert_eq!(tone.symlink_metadata().unwrap().ino(), stamp);
        assert_eq!(fs::read(&tone).unwrap(), content);
        assert!(!dir.0.join("voice.done").exists());
        if case == 6 {
            assert_eq!(fs::read_to_string(dir.0.join(CONTROL)).unwrap(), "foreign");
        }
    }
}

#[test]
fn terminal_owner_or_file_loss_during_grace_preserves_the_path() {
    for case in 0..3 {
        let dir = temp();
        let (mut io, _, voice) = start(&dir, Phase::RingingOut);
        let tone = dir.0.join(TONE);
        let done = dir.0.join("voice.done");
        let mut checks = 0;
        let mut inode = tone.metadata().unwrap().ino();
        let result = io.finish_local_ringback(voice, || {
            checks += 1;
            if checks == 1 {
                return case != 0;
            }
            wait_until(|| done.exists().then_some(()));
            if case == 2 {
                let other = dir.0.join("foreign");
                fs::write(&other, RINGBACK).unwrap();
                inode = other.metadata().unwrap().ino();
                fs::rename(&other, &tone).unwrap();
            }
            case == 2
        });
        assert!(result.is_err());
        assert_eq!(done.exists(), case != 0);
        assert_eq!(tone.metadata().unwrap().ino(), inode);
        assert!(io
            .finish_local_ringback(voice, || panic!("no replay"))
            .is_err());
    }
}

#[test]
fn terminal_stop_needs_a_normal_exit_and_observes_the_original_grace_limit() {
    for mode in ["ignore", "exit", "failure"] {
        let dir = temp();
        if mode == "failure" {
            // The synthetic helper fails to publish its completion and exits nonzero.
            fs::create_dir(dir.0.join("voice.done")).unwrap();
        } else {
            fs::write(dir.0.join("voice.mode"), mode).unwrap();
        }
        let (mut io, _, voice) = start(&dir, Phase::RingingOut);
        if mode == "exit" {
            wait_until(|| dir.0.join("voice.done").exists().then_some(()));
            std::thread::sleep(Duration::from_millis(20));
        }
        let started = Instant::now();
        assert!(io.finish_local_ringback(voice, || true).is_err(), "{mode}");
        if mode == "ignore" {
            let grace = Duration::from_millis(u64::from(a22x_audio_core::VOICE_STOP_MS));
            assert!(started.elapsed() >= grace && started.elapsed() < grace * 2);
        }
        assert!(dir.0.join(TONE).exists());
    }
}

#[test]
fn terminal_stop_never_claims_a_control_file_even_after_local_mute() {
    let dir = temp();
    let (mut io, mut state, voice) = start(&dir, Phase::RingingOut);
    let u = state.prepare(OWNER, 1, 2, Request::SetMute(true)).unwrap();
    drain(&mut io, &mut state, 2, u);
    let ctl = dir.0.join(CONTROL);
    let body = fs::read(&ctl).unwrap();
    assert!(io
        .finish_local_ringback(voice, || panic!("control present"))
        .is_err());
    assert_eq!(fs::read(ctl).unwrap(), body);
    assert!(dir.0.join(TONE).exists() && !dir.0.join("voice.done").exists());
}
