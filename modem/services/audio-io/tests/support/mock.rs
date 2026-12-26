//! Test-only native process. The host test harness compiles this file directly.
//! It communicates solely through synthetic files beside its own executable.
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

static TERM: AtomicBool = AtomicBool::new(false);
extern "C" fn terminated(_: i32) {
    TERM.store(true, Ordering::Relaxed);
}

extern "C" {
    fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
}

fn unix_ms() -> u128 {
    let now = std::time::SystemTime::now();
    now.duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis()
}

fn numbers(dir: &std::path::Path, name: &str) -> Vec<u128> {
    let text = fs::read_to_string(dir.join(name)).unwrap_or_default();
    text.split_whitespace()
        .map(|n| n.parse().unwrap())
        .collect()
}

/// The way to the modem, as the driver has it: it can still be shut from the
/// call before. "patience" says how long this helper waits, 5000 ms if absent.
fn speech(dir: &std::path::Path) {
    use std::io::Write;
    let begin = unix_ms();
    let patience = numbers(dir, "patience").first().copied().unwrap_or(5000);
    let shut = numbers(dir, "shut").first().copied().unwrap_or(0);
    while unix_ms() < shut {
        if TERM.load(Ordering::Relaxed) {
            return;
        }
        if unix_ms() - begin >= patience {
            let mut log = fs::OpenOptions::new();
            let mut log = log
                .create(true)
                .append(true)
                .open(dir.join("gave-up"))
                .unwrap();
            log.write_all(b"x").unwrap();
            std::process::exit(1);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    if !dir.join("mute-modem").exists() {
        std::io::stdout().write_all(b"R").unwrap();
        std::io::stdout().flush().unwrap();
    }
}

/// "ending" holds two times in ms: until SPEECH_OFF is confirmed, and for how
/// long the way stays shut after this helper.
fn speech_off(dir: &std::path::Path) {
    if let [confirm, shut] = numbers(dir, "ending")[..] {
        std::thread::sleep(Duration::from_millis(confirm as u64));
        fs::write(dir.join("shut"), (unix_ms() + shut).to_string()).unwrap();
    }
}

fn cleaned(dir: &std::path::Path, token: &str) {
    let temp = dir.join("word");
    fs::write(&temp, format!("{token} reverted\n")).unwrap();
    fs::rename(temp, dir.join("a22x-voice-bt-status")).unwrap();
}

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args == ["off"] {
        let path = std::env::current_exe().unwrap();
        let dir = path.parent().unwrap();
        let token = std::env::var("A22X_VOICE_LEFT").unwrap();
        std::thread::sleep(Duration::from_millis(50));
        if dir.join("cannot-clean").exists() {
            std::process::exit(1);
        }
        cleaned(dir, &token);
        // The driver is switched off after the word.
        std::thread::sleep(Duration::from_millis(50));
        fs::write(dir.join("clean.done"), b"done").unwrap();
        return;
    }
    let role = if args == ["--ims-receive"] {
        "receive"
    } else if args == ["run", "earpiece"] {
        "voice"
    } else {
        assert_eq!(
            args,
            [
                "--what=sleep:idle",
                "--who=A22x",
                "--why=call",
                "--mode=block",
                "sleep",
                "infinity"
            ]
        );
        "wake"
    };
    let path = std::env::current_exe().unwrap();
    let dir = path.parent().unwrap();
    assert_eq!(std::env::var("PATH").unwrap(), "/usr/bin:/bin");
    let runtime = std::env::var("A22X_RUNTIME").unwrap_or_default();
    assert!(matches!(
        runtime.as_str(),
        "" | "/run/a22x" | "/run/a22x-selected"
    ));
    fs::write(dir.join(format!("{role}.layout")), runtime).unwrap();
    let mode = fs::read_to_string(dir.join(format!("{role}.mode"))).unwrap_or_default();
    // SAFETY: Linux SIGTERM calls a function that only sets an atomic flag.
    assert_ne!(unsafe { signal(15, terminated) }, usize::MAX);
    fs::write(
        dir.join(format!("{role}.pid")),
        std::process::id().to_string(),
    )
    .unwrap();
    fs::write(dir.join(format!("{role}.ready")), b"ready").unwrap();
    // It cleans up after one which was killed, and says so.
    if let Some(token) = std::env::var("A22X_VOICE_LEFT").ok().filter(|t| t != "0") {
        cleaned(dir, &token);
    }
    if role == "receive" {
        use std::io::Read;
        // Its strict preparation can fail before the call is active.
        if mode == "refuse" {
            fs::write(dir.join("receive.done"), b"done").unwrap();
            std::process::exit(1);
        }
        speech(dir);
        let mut grant = [0; 1];
        std::io::stdin().read_exact(&mut grant).unwrap();
        assert_eq!(grant, *b"A");
        fs::write(dir.join("receive.granted"), grant).unwrap();
    }
    if role == "voice" {
        speech(dir);
    }
    let limit = Instant::now() + Duration::from_secs(20);
    while Instant::now() < limit {
        if mode == "exit" || (mode != "ignore" && TERM.load(Ordering::Relaxed)) {
            if let Some(token) = mode.strip_prefix("revert ") {
                fs::write(
                    dir.join("a22x-voice-bt-status"),
                    format!("{token} reverted\n"),
                )
                .unwrap();
            }
            if role != "wake" {
                speech_off(dir);
            }
            fs::write(dir.join(format!("{role}.done")), b"done").unwrap();
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}
