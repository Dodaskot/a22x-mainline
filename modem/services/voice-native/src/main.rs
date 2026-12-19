// SPDX-License-Identifier: GPL-2.0-or-later
mod bus;
mod controls;
mod desktop;
mod engine;
#[cfg(feature = "native-r")]
mod native_r;
mod platform;
mod process;
mod protocol;
mod screen;
mod sensor;
#[cfg(feature = "native-r")]
#[clippy::msrv = "1.89.0"]
#[path = "../../native/mm-daemon/src/sha.rs"]
mod sha;
mod switch;

use controls::Local;
use engine::Engine;
use platform::Linux;
use std::io::{self, ErrorKind};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};

type Result<T> = io::Result<T>;
fn invalid(message: &'static str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, message)
}

static STOP: AtomicBool = AtomicBool::new(false);
fn stopping() -> bool {
    STOP.load(Ordering::Relaxed)
}
extern "C" fn signal_stop(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}
fn signals() -> Result<()> {
    // SAFETY: our handler only sets an atomic flag. No allocations or
    // callbacks into the driver occur from a signal context.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = signal_stop as *const () as libc::sighandler_t;
        if libc::sigemptyset(&mut action.sa_mask) < 0 {
            return Err(io::Error::last_os_error());
        }
        for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            if libc::sigaction(sig, &action, std::ptr::null_mut()) < 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum Mode {
    Run,
    Off,
    Answer,
}
#[derive(Debug, PartialEq, Eq)]
enum Action {
    Session(Mode, Local),
    Panel(i32),
    Signals(u32),
    Version,
    Help,
}

const USAGE: &str =
    "Usage: a22x-voice [run [earpiece|speaker|headset] | off | answer [earpiece|speaker|headset]]
       a22x-voice --help | --version
Default: run earpiece until stopped. The diagnostic answer command answers a real incoming call.";

fn parse(args: &[&str]) -> Option<Action> {
    match args {
        ["--help"] | ["-h"] => Some(Action::Help),
        ["--version"] => Some(Action::Version),
        [] | ["run"] => Some(Action::Session(Mode::Run, Local::Earpiece)),
        ["off"] => Some(Action::Session(Mode::Off, Local::Earpiece)),
        ["answer"] => Some(Action::Session(Mode::Answer, Local::Earpiece)),
        ["answer", local] => Some(Action::Session(Mode::Answer, Local::parse(local)?)),
        ["run", local] => Some(Action::Session(Mode::Run, Local::parse(local)?)),
        ["--earpiece-panel", fd] => fd.parse().ok().filter(|&n| n > 2).map(Action::Panel),
        ["--earpiece-signal", pid] => pid
            .parse()
            .ok()
            .filter(|&n| n > 1 && n <= i32::MAX as u32)
            .map(Action::Signals),
        _ => None,
    }
}

fn main() -> ExitCode {
    let Ok(args) = std::env::args_os()
        .skip(1)
        .map(|s| s.into_string())
        .collect::<std::result::Result<Vec<_>, _>>()
    else {
        return ExitCode::from(2);
    };
    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
    let Some(action) = parse(&args) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    match action {
        Action::Version => println!("a22x-voice {}", env!("CARGO_PKG_VERSION")),
        Action::Help => println!("{USAGE}"),
        act => {
            // SAFETY: geteuid has no arguments.
            if unsafe { libc::geteuid() } != 0 || signals().is_err() {
                eprintln!("a22x-voice: cannot start voice helper");
                return ExitCode::FAILURE;
            }
            let result = match act {
                Action::Panel(fd) => screen::guard(fd),
                Action::Signals(pid) => screen::signals(pid),
                Action::Session(mode, local) => Engine::new(Linux::default(), local).execute(mode),
                _ => unreachable!(),
            };
            if result.is_err() {
                // Keep D-Bus replies, message data, paths and parameters private.
                eprintln!("a22x-voice: session ended with an error");
                return ExitCode::FAILURE;
            }
        }
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests;
