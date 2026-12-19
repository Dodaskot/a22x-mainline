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

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let role = if args == ["run", "earpiece"] {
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
    fs::write(dir.join(format!("{role}.ready")), b"ready").unwrap();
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
            fs::write(dir.join(format!("{role}.done")), b"done").unwrap();
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}
